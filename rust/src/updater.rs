//! Signed, offline, side-by-side updates for this particular Rust build.
use super::*;
use ring::signature::{UnparsedPublicKey, ECDSA_P256_SHA256_FIXED};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::sync::mpsc::{channel, Receiver, TryRecvError};
const PUBLIC: &[u8] = include_bytes!("../assets/updates.p256");
const PRODUCT: &str = "achievement-labs-classic-win-x64";
const EXE: &str = "Achievement Labs.exe";
const LIMIT: u64 = 192 * 1024 * 1024;
const CURRENT: &str = env!("CARGO_PKG_VERSION");
#[derive(serde::Deserialize, Debug, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
struct Manifest {
    product: String,
    version: String,
    bytes: u64,
    sha256: String,
}
fn version(s: &str) -> R<[u32; 3]> {
    let mut parts = s.split('.');
    let mut v = [0; 3];
    for x in &mut v {
        let text = parts
            .next()
            .ok_or("Expected a three-part release version.")?;
        *x = text.parse().map_err(|_| "Invalid version.")?;
        if text != x.to_string() {
            return Err("Use a canonical release version.".into());
        }
    }
    if parts.next().is_some() {
        return Err("Unexpected version suffix.".into());
    }
    Ok(v)
}
fn local_dir(p: &Path) -> R<()> {
    use std::os::windows::fs::MetadataExt;
    use std::path::{Component, Prefix};
    let Some(Component::Prefix(d)) = p.components().next() else {
        return Err("Choose a local update folder.".into());
    };
    let Prefix::Disk(letter) = d.kind() else {
        return Err("Network paths and device paths are unsupported.".into());
    };
    if !p.is_absolute() || p.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err("Choose a local update folder.".into());
    }
    let path = [letter as u16, 58, 92, 0];
    let drive = unsafe { windows_sys::Win32::Storage::FileSystem::GetDriveTypeW(path.as_ptr()) };
    if !matches!(drive, 2 | 3) {
        return Err("Use a local or removable drive.".into());
    }
    for parent in p.ancestors() {
        let meta = fs::symlink_metadata(parent).map_err(|_| "Update folder not available.")?;
        if !meta.is_dir() || meta.file_attributes() & 0x400 != 0 {
            return Err("Choose a real folder without links.".into());
        }
    }
    Ok(())
}
fn checked_file(p: &Path, limit: u64) -> R<fs::File> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    let f = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .custom_flags(0x00200000)
        .open(p)
        .map_err(|_| {
            format!(
                "Cannot read {}.",
                p.file_name().unwrap_or_default().to_string_lossy()
            )
        })?;
    let m = f.metadata().map_err(err)?;
    if !m.is_file() || m.file_attributes() & 0x400 != 0 || m.len() > limit {
        return Err("Unexpected update file or size.".into());
    }
    Ok(f)
}
fn small(p: &Path, n: u64) -> R<Vec<u8>> {
    let mut v = vec![];
    checked_file(p, n)?
        .take(n + 1)
        .read_to_end(&mut v)
        .map_err(err)?;
    if v.len() as u64 > n {
        return Err("Oversize update metadata.".into());
    }
    Ok(v)
}
fn parse(bytes: &[u8], signature: &[u8], key: &[u8]) -> R<Manifest> {
    UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, key)
        .verify(bytes, signature)
        .map_err(|_| "Untrusted release signature. No files installed.")?;
    let m: Manifest = serde_json::from_slice(bytes).map_err(|_| "Malformed release manifest.")?;
    if m.product != PRODUCT
        || m.bytes < 2
        || m.bytes > LIMIT
        || m.sha256.len() != 64
        || !m.sha256.bytes().all(|c| c.is_ascii_hexdigit())
    {
        return Err("Not a compatible Achievement Labs Windows release.".into());
    }
    if version(&m.version)? < version(CURRENT)? {
        return Err("An older package cannot update this build.".into());
    }
    Ok(m)
}
fn verify_and_copy(manifest: &Manifest, mut input: impl Read, mut target: impl Write) -> R<()> {
    let mut block = [0u8; 65536];
    let mut h = Sha256::new();
    let mut total = 0;
    let mut header = [0u8; 2];
    input
        .read_exact(&mut header)
        .map_err(|_| "Truncated package.")?;
    if header != *b"MZ" {
        return Err("The file is not a Windows program.".into());
    }
    h.update(header);
    target.write_all(&header).map_err(err)?;
    loop {
        let count = input.read(&mut block).map_err(err)?;
        if count == 0 {
            break;
        }
        total += count as u64;
        if total + 2 > manifest.bytes {
            return Err("File is larger than advertised.".into());
        }
        h.update(&block[..count]);
        target.write_all(&block[..count]).map_err(err)?;
    }
    if total + 2 != manifest.bytes
        || !format!("{:x}", h.finalize()).eq_ignore_ascii_case(&manifest.sha256)
    {
        return Err("File size or SHA-256 mismatch. Original installation retained.".into());
    }
    Ok(())
}
fn inspect(dir: &Path, key: &[u8]) -> R<Manifest> {
    local_dir(dir)?;
    let m = parse(
        &small(&dir.join("release.json"), 4096)?,
        &small(&dir.join("release.sig"), 64)?,
        key,
    )?;
    verify_and_copy(&m, checked_file(&dir.join(EXE), LIMIT)?, std::io::sink())?;
    Ok(m)
}
fn install(dir: &Path, root: &Path, expected: &Manifest, key: &[u8]) -> R<PathBuf> {
    local_dir(dir)?;
    let body = small(&dir.join("release.json"), 4096)?;
    let sig = small(&dir.join("release.sig"), 64)?;
    let actual = parse(&body, &sig, key)?;
    if actual != *expected {
        return Err("The selected release changed. Check again.".into());
    }
    local_dir(root)?;
    let versions = root.join("Versions");
    if !versions.exists() {
        fs::create_dir(&versions).map_err(err)?;
    }
    local_dir(&versions)?;
    let home = versions.join(&actual.version);
    if home.exists() {
        if inspect(&home, key)? != actual {
            return Err("The version folder is occupied. No files replaced.".into());
        }
        return Ok(home);
    }
    let pending = versions.join(format!("pending-{:016x}", rand::random::<u64>()));
    fs::create_dir(&pending).map_err(err)?;
    let stage = || -> R<()> {
        local_dir(&pending)?;
        let mut f = fs::File::create_new(pending.join(EXE)).map_err(err)?;
        verify_and_copy(&actual, checked_file(&dir.join(EXE), LIMIT)?, &mut f)?;
        f.sync_all().map_err(err)?;
        drop(f);
        for (name, data) in [("release.json", body), ("release.sig", sig)] {
            let mut output = fs::File::create_new(pending.join(name)).map_err(err)?;
            output.write_all(&data).map_err(err)?;
            output.sync_all().map_err(err)?;
        }
        if inspect(&pending, key)? != actual {
            return Err("The staged package failed verification.".into());
        }
        // MoveFileW never replaces an existing version.
        use std::os::windows::ffi::OsStrExt;
        let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
        let (from, to) = (wide(&pending), wide(&home));
        if unsafe { windows_sys::Win32::Storage::FileSystem::MoveFileW(from.as_ptr(), to.as_ptr()) }
            == 0
        {
            return Err("Could not finalize the new folder. Previous build retained.".into());
        }
        Ok(())
    };
    if let Err(e) = stage() {
        if local_dir(&pending).is_ok() {
            for name in [EXE, "release.json", "release.sig"] {
                let _ = fs::remove_file(pending.join(name));
            }
            let _ = fs::remove_dir(&pending);
        }
        return Err(e);
    }
    Ok(home)
}
#[derive(Default)]
pub(crate) struct Updates {
    checked: Option<Manifest>,
    job: Option<Receiver<R<(Manifest, Option<PathBuf>)>>>,
    installed: Option<PathBuf>,
}
impl App {
    pub(crate) fn update_setup(&self, u: &Labs) {
        let enabled = !self.qa && self.db.get("pref", "auto-local-release") == "yes";
        u.set_release_auto(enabled);
        u.set_release_chosen(!self.qa && !self.db.get("pref", "local-release").is_empty());
        u.set_release_status(
            "Select a folder containing a signed Rust release. Older versions stay available."
                .into(),
        );
    }
    pub(crate) fn update_command(&mut self, u: &Labs, op: &str) -> R<()> {
        if self.qa || self.mock {
            return Err("Updates are disabled in offline preview.".into());
        }
        let state = &mut self.hub.updates;
        if op == "poll" {
            let Some(rx) = &state.job else { return Ok(()) };
            let reply = match rx.try_recv() {
                Ok(reply) => reply,
                Err(TryRecvError::Empty) => return Ok(()),
                Err(_) => Err("Update worker stopped. Previous installation retained.".into()),
            };
            state.job = None;
            u.set_release_busy(false);
            let (m, path) = reply?;
            let label = if path.is_some() {
                format!(
                    "{} installed in a separate folder. Open it when ready.",
                    m.version
                )
            } else if m.version == CURRENT {
                format!("Version {CURRENT} verified. You can install a separate copy.")
            } else {
                format!("Version {} verified and ready to install.", m.version)
            };
            u.set_release_status(label.into());
            u.set_release_ready(path.is_none());
            u.set_release_installed(path.is_some());
            state.checked = Some(m);
            state.installed = path;
            return Ok(());
        }
        if state.job.is_some() {
            return Ok(());
        }
        if op == "choose" {
            let Some(p) = rfd::FileDialog::new()
                .set_title(
                    "Select the folder with release.json, release.sig and Achievement Labs.exe",
                )
                .pick_folder()
            else {
                return Ok(());
            };
            local_dir(&p)?;
            self.db.set(
                "pref",
                "local-release",
                p.to_str().ok_or("Choose a folder with a readable name.")?,
            )?;
            u.set_release_chosen(true);
        }
        if op == "auto" {
            let enabled = !u.get_release_auto();
            self.db.set(
                "pref",
                "auto-local-release",
                if enabled { "yes" } else { "no" },
            )?;
            u.set_release_auto(enabled);
            return Ok(());
        }
        if op == "open" {
            let home = state
                .installed
                .as_ref()
                .ok_or("No installed copy in this session.")?;
            if !u.get_release_installed() || state.checked.as_ref() != Some(&inspect(home, PUBLIC)?)
            {
                return Err("The installed file changed. Launch blocked.".into());
            }
            if u.get_job_busy()
                || u.get_planning()
                || u.get_local_dirty() > 0
                || u.get_session_active()
                || u.get_detail()
            {
                return Err("Finish your session and save edits before switching versions.".into());
            }
            // User-initiated only. Never automatically execute a downloaded file.
            Command::new(home.join(EXE))
                .current_dir(home)
                .spawn()
                .map_err(err)?;
            u.set_release_status("New build launched. Close this window when ready.".into());
            return Ok(());
        }
        if op == "startup" && (!u.get_release_auto() || !u.get_release_chosen()) {
            return Ok(());
        }
        if !matches!(op, "startup" | "choose" | "check" | "install") {
            return Err("Unknown update action.".into());
        }
        let dir = PathBuf::from(self.db.get("pref", "local-release"));
        let root = self.root.clone();
        let wanted = if op == "install" {
            Some(state.checked.clone().ok_or("Check the package first.")?)
        } else {
            None
        };
        let automatic = op == "startup";
        let (tx, rx) = channel();
        std::thread::Builder::new()
            .name("release-check".into())
            .spawn(move || {
                let run = || -> R<(Manifest, Option<PathBuf>)> {
                    let m = inspect(&dir, PUBLIC)?;
                    if let Some(expected) = &wanted {
                        if expected != &m {
                            return Err("Source changed. Check the package again.".into());
                        }
                    }
                    let path = if wanted.is_some()
                        || (automatic && version(&m.version)? > version(CURRENT)?)
                    {
                        Some(install(&dir, &root, &m, PUBLIC)?)
                    } else {
                        None
                    };
                    Ok((m, path))
                };
                let _ = tx.send(run());
            })
            .map_err(err)?;
        state.job = Some(rx);
        u.set_release_installed(false);
        u.set_release_ready(false);
        u.set_release_busy(true);
        u.set_release_status("Verifying signed metadata and program…".into());
        Ok(())
    }
}
#[cfg(test)]
mod tests;
