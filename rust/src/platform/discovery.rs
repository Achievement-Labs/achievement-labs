//! User-initiated discovery reads game metadata only. The worker never touches
//! SQLite or the UI and never launches a game, client or imported command.
use super::*;
use std::collections::BTreeMap;
use std::io::Read;
use std::sync::mpsc::{self, TryRecvError};
#[cfg(test)]
mod tests;

const MAX_FILES: usize = 5000;
const MAX_MANIFEST: u64 = 1024 * 1024;
const MAX_TOTAL: u64 = 128 * 1024 * 1024;

pub(crate) struct Scan(mpsc::Receiver<Candidates>);

impl Scan {
    pub fn start(folder: Option<PathBuf>) -> R<Self> {
        let (send, recv) = mpsc::channel();
        std::thread::Builder::new()
            .name("installed-games".into())
            .spawn(move || {
                let mut candidates = Candidates::default();
                if let Some(dir) = folder {
                    candidates.manual = true;
                    candidates.folder(&dir);
                    candidates.folder(&dir.join("steamapps"));
                    candidates.folder(&dir.join("Manifests"));
                } else {
                    candidates.system();
                }
                let _ = send.send(candidates);
            })
            .map_err(err)?;
        Ok(Self(recv))
    }
    pub fn poll(&self, db: &Db) -> Option<R<String>> {
        match self.0.try_recv() {
            Ok(c) => Some(c.save(db)),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                Some(Err("Game discovery stopped. No changes were saved.".into()))
            }
        }
    }
}

#[derive(Default)]
struct Candidates {
    games: BTreeMap<(String, String), PlatformGame>,
    seen: HashSet<PathBuf>,
    skipped: usize,
    files: usize,
    total: u64,
    limited: bool,
    manual: bool,
}
fn valid(s: &str, limit: usize) -> bool {
    !s.trim().is_empty() && s.chars().count() <= limit && !s.chars().any(|c| c.is_control())
}
fn listing(platform: &str, id: &str, name: &str) -> Option<PlatformGame> {
    if !valid(id, 500) || !valid(name, 1000) {
        return None;
    }
    Some(PlatformGame {
        schema_version: 1,
        platform: platform.into(),
        game_id: id.trim().into(),
        title: name.trim().into(),
        ..Default::default()
    })
}
fn field<'a>(obj: &'a V, names: &[&str]) -> Option<&'a str> {
    names.iter().find_map(|name| {
        obj.get(*name)?
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    })
}
fn epic(obj: &V) -> Option<PlatformGame> {
    if obj["bIsIncompleteInstall"] == true || obj["bIsApplication"] == false {
        return None;
    }
    let id = field(obj, &["CatalogItemId", "ItemId", "ArtifactId", "AppName"])?;
    let title = field(obj, &["DisplayName", "AppName"])?;
    listing("Epic", id, title)
}
fn gog(obj: &V) -> Option<PlatformGame> {
    let id = field(obj, &["gameId", "gameID"])?;
    if !id.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    listing("GOG", id, field(obj, &["name", "gameName"])?)
}

fn valve_paths(bytes: &[u8]) -> Vec<PathBuf> {
    // The modern VDF uses "path", older client versions use numbered entries.
    // Numeric app-size rows inside "apps" are not absolute paths.
    String::from_utf8_lossy(bytes)
        .lines()
        .filter_map(|line| {
            let mut parts = line.split('"');
            let key = parts.nth(1)?;
            if !key.eq_ignore_ascii_case("path") && key.parse::<u32>().is_err() {
                return None;
            }
            let value = parts.nth(1)?.trim().replace("\\\\", "\\");
            let path = PathBuf::from(value);
            disk_path(&path).then_some(path)
        })
        .take(64)
        .collect()
}
#[cfg(windows)]
fn disk_path(p: &Path) -> bool {
    use std::path::{Component, Prefix};
    let mut parts = p.components();
    matches!(parts.next(),Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_)))
        && matches!(parts.next(), Some(Component::RootDir))
        && parts.all(
            |part| matches!(part,Component::Normal(name) if !name.to_string_lossy().contains(':')),
        )
}
#[cfg(not(windows))]
fn disk_path(p: &Path) -> bool {
    p.is_absolute()
        && !p
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
}

#[cfg(windows)]
fn local(p: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
    if !disk_path(p) {
        return false;
    }
    let Some(root) = p.ancestors().last() else {
        return false;
    };
    let w: Vec<u16> = root.to_string_lossy().encode_utf16().chain([0]).collect();
    // DRIVE_FIXED and DRIVE_REMOVABLE. Do not follow shares or junctions.
    if !matches!(unsafe { GetDriveTypeW(w.as_ptr()) }, 2 | 3) {
        return false;
    }
    p.ancestors()
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .all(|a| fs::symlink_metadata(a).is_ok_and(|m| m.file_attributes() & 0x400 == 0))
}
#[cfg(not(windows))]
fn local(p: &Path) -> bool {
    disk_path(p)
        && p.ancestors()
            .all(|a| fs::symlink_metadata(a).is_ok_and(|m| !m.is_symlink()))
}

impl Candidates {
    fn add(&mut self, entry: Option<PlatformGame>) {
        let Some(g) = entry else {
            self.skipped += 1;
            return;
        };
        if !valid(&g.game_id, 500) || !valid(&g.title, 1000) {
            self.skipped += 1;
            return;
        }
        if self.games.len() >= MAX_FILES {
            self.limited = true;
            return;
        }
        self.games
            .entry((g.platform.clone(), g.game_id.clone()))
            .or_insert(g);
    }

    fn read(&mut self, path: &Path) -> Option<Vec<u8>> {
        if self.files >= MAX_FILES || self.total >= MAX_TOTAL {
            self.limited = true;
            return None;
        }
        self.files += 1;
        let result = (|| {
            let meta = fs::symlink_metadata(path).ok()?;
            if !meta.is_file() || meta.len() > MAX_MANIFEST || meta.len() > MAX_TOTAL - self.total {
                return None;
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                if meta.file_attributes() & 0x400 != 0 {
                    return None;
                }
            }
            let mut bytes = Vec::new();
            fs::File::open(path)
                .ok()?
                .take(MAX_MANIFEST + 1)
                .read_to_end(&mut bytes)
                .ok()?;
            self.total += bytes.len() as u64;
            if self.total > MAX_TOTAL || bytes.len() as u64 > MAX_MANIFEST {
                return None;
            }
            Some(bytes)
        })();
        if result.is_none() {
            self.skipped += 1
        }
        result
    }
    fn folder(&mut self, dir: &Path) {
        if self.limited || !self.seen.insert(dir.to_owned()) || !local(dir) {
            return;
        }
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for item in entries.flatten().take(20001) {
            if self.limited {
                break;
            }
            let name = item.file_name().to_string_lossy().to_ascii_lowercase();
            let steam = name.starts_with("appmanifest_") && name.ends_with(".acf");
            let gog_info = name.starts_with("goggame-") && name.ends_with(".info");
            if !steam && !gog_info && !name.ends_with(".item") {
                continue;
            }
            let Some(bytes) = self.read(&item.path()) else {
                continue;
            };
            let bytes = bytes.strip_prefix(&[239, 187, 191]).unwrap_or(&bytes);
            if steam {
                self.add(acf(bytes).ok());
            } else {
                let v = serde_json::from_slice::<V>(bytes).unwrap_or_default();
                self.add(if gog_info { gog(&v) } else { epic(&v) });
            }
        }
    }
    fn steam(&mut self, root: &Path) {
        let folder = root.join("steamapps");
        if !local(&folder) {
            return;
        }
        self.folder(&folder);
        let path = folder.join("libraryfolders.vdf");
        if !local(&path) {
            return;
        }
        if let Some(v) = self.read(&path) {
            for dir in valve_paths(&v) {
                self.folder(&dir.join("steamapps"));
            }
        }
    }
    fn system(&mut self) {
        let mut paths = Vec::new();
        #[cfg(windows)]
        registry::discover(self, &mut paths);
        for key in ["ProgramFiles(x86)", "ProgramFiles"] {
            if let Some(dir) = std::env::var_os(key) {
                paths.push(PathBuf::from(dir).join("Steam"));
            }
        }
        paths.sort();
        paths.dedup();
        for dir in paths {
            self.steam(&dir)
        }
        if let Some(p) = std::env::var_os("PROGRAMDATA") {
            let base = PathBuf::from(p);
            self.folder(&base.join("Epic/EpicGamesLauncher/Data/Manifests"));
            let db = base.join("Epic/UnrealEngineLauncher/LauncherInstalled.dat");
            if local(&db) {
                if let Some(bytes) = self.read(&db) {
                    let obj = serde_json::from_slice::<V>(
                        bytes.strip_prefix(&[239, 187, 191]).unwrap_or(&bytes),
                    )
                    .unwrap_or_default();
                    if let Some(games) = obj.get("InstallationList").and_then(V::as_array) {
                        for game in games.iter().take(MAX_FILES) {
                            self.add(epic(game))
                        }
                    }
                }
            }
        }
        if let Some(p) = std::env::var_os("LOCALAPPDATA") {
            self.folder(&PathBuf::from(p).join("EpicGamesLauncher/Saved/Manifests"));
        }
    }
    fn save(self, db: &Db) -> R<String> {
        if self.games.is_empty() {
            return Err(format!(
                "No supported game records found. {} skipped. Existing entries were kept.",
                self.skipped
            ));
        }
        let tx = db.conn.unchecked_transaction().map_err(err)?;
        if !self.manual && !self.limited {
            tx.execute(
                "UPDATE platform_games_v1 SET label='Previously seen' WHERE label='Detected'",
                [],
            )
            .map_err(err)?;
        }
        let mut written = 0;
        for g in self.games.values() {
            // Only our own detected-title rows can be updated. Any imported
            // snapshot, including accountless definitions, takes precedence.
            let body = serde_json::to_string(g).map_err(err)?;
            written+=tx.execute("INSERT INTO platform_games_v1(k,platform,title,label,body)
                VALUES(?1,?2,?3,'Detected',?4)
                ON CONFLICT(k) DO UPDATE SET title=excluded.title,label=excluded.label,body=excluded.body
                WHERE platform_games_v1.label IN ('Detected','Previously seen')",
                params![g.key(),g.platform,g.title,body]).map_err(err)?;
        }
        tx.commit().map_err(err)?;
        Ok(format!(
            "Detected {} games. Refreshed {written}. Skipped {}.{}",
            self.games.len(),
            self.skipped,
            if self.limited {
                " Scan limit reached."
            } else {
                ""
            }
        ))
    }
}

// Keep registry code narrow. Only installation keys and selected public game
// metadata fields are read, and registry handles are closed on every return.
fn reg_game(
    kind: &str,
    key: &str,
    mut get: impl FnMut(&str) -> Option<String>,
) -> Option<PlatformGame> {
    if kind == "EA-uninstall" {
        let publisher = get("Publisher")?.to_lowercase();
        if !publisher.contains("electronic arts") && publisher != "ea games" {
            return None;
        }
    }
    let first = |get: &mut dyn FnMut(&str) -> Option<String>, names: &[&str]| {
        names
            .iter()
            .find_map(|name| get(name).filter(|s| valid(s, 1000)))
    };
    let title = first(&mut get, &["DisplayName", "Name", "GameName"]);
    match kind {
        "GOG" => {
            let title = title.unwrap_or_else(|| format!("GOG {key}"));
            listing("GOG", key, &title)
        }
        "Ubisoft" => {
            let id = first(&mut get, &["GameId", "ProductId", "UplayId"]).or_else(|| {
                let numbers: String = key
                    .chars()
                    .skip_while(|c| !c.is_ascii_digit())
                    .take_while(|c| c.is_ascii_digit())
                    .collect();
                (!numbers.is_empty()).then_some(numbers)
            })?;
            let title = title
                .or_else(|| {
                    let value = first(&mut get, &["InstallDir", "InstallPath", "Directory"])?;
                    Path::new(&value).file_name()?.to_str().map(str::to_owned)
                })
                .unwrap_or_else(|| format!("Ubisoft {id}"));
            listing("Ubisoft", &id, &title)
        }
        "EA" | "EA-uninstall" => {
            let name = title?;
            let lower = name.to_lowercase();
            if matches!(lower.as_str(), "ea app" | "origin" | "ea desktop")
                || lower.contains("anticheat")
                || lower.contains("anti-cheat")
            {
                return None;
            }
            let id = first(&mut get, &["OfferId", "ContentId"]).unwrap_or_else(|| key.to_owned());
            listing("EA", &id, &name)
        }
        _ => None,
    }
}

#[cfg(windows)]
mod registry {
    use super::*;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::System::Registry::*;

    struct Key(HKEY);
    fn wide(name: &str) -> Vec<u16> {
        name.encode_utf16().chain([0]).collect()
    }
    impl Drop for Key {
        fn drop(&mut self) {
            // Key always owns a handle returned from RegOpenKeyExW.
            unsafe {
                RegCloseKey(self.0);
            }
        }
    }
    impl Key {
        fn open(root: HKEY, path: &str, view: u32) -> Option<Self> {
            if path.is_empty() || path.contains('\0') {
                return None;
            }
            let mut k = null_mut();
            // The UTF-16 input and output handle are valid for this call.
            let status =
                unsafe { RegOpenKeyExW(root, wide(path).as_ptr(), 0, KEY_READ | view, &mut k) };
            if status == 0 {
                Some(Self(k))
            } else {
                None
            }
        }
        fn value(&self, name: &str) -> Option<String> {
            let mut buf = [0u16; 2048];
            let mut n = std::mem::size_of_val(&buf) as u32;
            // n is in bytes. Ignore oversized values, binary values, missing
            // keys and other types instead of interpreting them as paths.
            let status = unsafe {
                RegGetValueW(
                    self.0,
                    null(),
                    wide(name).as_ptr(),
                    RRF_RT_REG_SZ,
                    null_mut(),
                    buf.as_mut_ptr().cast(),
                    &mut n,
                )
            };
            if status != 0 {
                return None;
            }
            let val = String::from_utf16(buf.get(..n as usize / 2)?).ok()?;
            let val = val.trim_end_matches('\0').trim();
            (!val.is_empty()).then(|| val.to_owned())
        }
        fn children(&self, view: u32, mut on_child: impl FnMut(&str, &Self)) {
            let mut name = [0u16; 256];
            for index in 0..5000 {
                let mut n = name.len() as u32;
                // RegEnumKeyExW takes its capacity in UTF-16 units.
                let status = unsafe {
                    RegEnumKeyExW(
                        self.0,
                        index,
                        name.as_mut_ptr(),
                        &mut n,
                        null(),
                        null_mut(),
                        null_mut(),
                        null_mut(),
                    )
                };
                if status != 0 {
                    break;
                }
                let Ok(child) = String::from_utf16(&name[..n as usize]) else {
                    continue;
                };
                if let Some(key) = Self::open(self.0, &child, view) {
                    on_child(&child, &key);
                }
            }
        }
    }
    pub(super) fn discover(out: &mut Candidates, paths: &mut Vec<PathBuf>) {
        let mut ea_titles = HashSet::new();
        for view in [KEY_WOW64_32KEY, KEY_WOW64_64KEY] {
            for hive in [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER] {
                if let Some(key) = Key::open(hive, r"SOFTWARE\Valve\Steam", view) {
                    if let Some(p) = key.value("SteamPath").or_else(|| key.value("InstallPath")) {
                        paths.push(p.into())
                    }
                }
                for (sub, kind) in [
                    (r"SOFTWARE\GOG.com\Games", "GOG"),
                    (r"SOFTWARE\Ubisoft\Launcher\Games", "Ubisoft"),
                    (r"SOFTWARE\Ubisoft\Launcher\Installs", "Ubisoft"),
                    (r"SOFTWARE\EA Games", "EA"),
                    (r"SOFTWARE\Origin Games", "EA"),
                    (
                        r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall",
                        "EA-uninstall",
                    ),
                ] {
                    if hive == HKEY_CURRENT_USER && !kind.starts_with("EA") {
                        continue;
                    }
                    let Some(folder) = Key::open(hive, sub, view) else {
                        continue;
                    };
                    folder.children(view, |child, key| {
                        if let Some(game) = reg_game(kind, child, |n| key.value(n)) {
                            if game.platform == "EA" && !ea_titles.insert(game.title.to_lowercase())
                            {
                                return;
                            }
                            out.add(Some(game));
                        }
                    })
                }
            }
        }
    }
}
