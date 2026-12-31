use rusqlite::{params, Connection, OptionalExtension};
use serde::Deserialize;
#[cfg(test)]
use serde_json::json;
use serde_json::Value as V;
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
};
pub type R<T> = Result<T, String>;
pub fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}
pub fn local() -> PathBuf {
    PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default())
}
pub fn group(n: usize) -> String {
    let mut v = n.to_string();
    let mut i = v.len();
    while i > 3 {
        i -= 3;
        v.insert(i, ',')
    }
    v
}
pub use crate::title::{enrich, normalize, Game};
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct List {
    titles: Vec<Game>,
}
pub fn checked(bytes: &[u8]) -> R<Vec<Game>> {
    if bytes.len() > 16777216 {
        return Err("Library file exceeds 16 MiB.".into());
    }
    let mut list =
        serde_json::from_slice::<List>(bytes.strip_prefix(&[239, 187, 191]).unwrap_or(bytes))
            .map_err(|_| "Expected an Achievement Labs display snapshot with a Titles list.")?
            .titles;
    let mut seen = HashSet::new();
    if list.is_empty()
        || list.len() > 20000
        || list.iter().any(|g| {
            g.id.parse::<u32>().unwrap_or_default() == 0
                || g.name.trim().is_empty()
                || !seen.insert(g.id.clone())
        })
    {
        return Err("Incomplete library or duplicate title IDs.".into());
    }
    enrich(&mut list);
    Ok(list)
}
pub fn load_file(p: &Path) -> R<Vec<Game>> {
    if p.metadata().map_err(err)?.len() > 16777216 {
        return Err("File too large".into());
    }
    checked(&fs::read(p).map_err(err)?)
}
pub fn snapshots() -> Vec<PathBuf> {
    let mut files = vec![];
    for dir in [
        "AchievementLabs-Rust-1310",
        "AchievementLabs",
        "UltimateAchievementLabs",
    ] {
        let mut set = fs::read_dir(local().join(dir).join("LibraryCache"))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| {
                e.file_type().is_ok_and(|t| t.is_file())
                    && e.file_name()
                        .to_str()
                        .is_some_and(|s| s.starts_with("library-snapshot-") && s.ends_with(".json"))
            })
            .collect::<Vec<_>>();
        set.sort_by_key(|e| std::cmp::Reverse(e.metadata().and_then(|m| m.modified()).ok()));
        files.extend(set.into_iter().map(|e| e.path()));
    }
    files
}
fn unzip(bytes: &[u8]) -> Vec<u8> {
    let mut b = vec![];
    flate2::read::GzDecoder::new(bytes)
        .read_to_end(&mut b)
        .expect("Bundled catalogue");
    b
}
// This private table is generated from bundled source files at compile time.
// Never use this reader for imports or network responses.
pub fn catalogue() -> Vec<Game> {
    let mut input = include_bytes!(concat!(env!("OUT_DIR"), "/catalogue.bin")).as_slice();
    fn word(bytes: &mut &[u8]) -> usize {
        let (head, rest) = bytes.split_at(4);
        *bytes = rest;
        u32::from_le_bytes(head.try_into().unwrap()) as usize
    }
    fn text(bytes: &mut &[u8]) -> String {
        let n = word(bytes);
        let (part, rest) = bytes.split_at(n);
        *bytes = rest;
        std::str::from_utf8(part)
            .expect("catalogue text")
            .to_owned()
    }
    let count = word(&mut input);
    let mut games = Vec::with_capacity(count);
    for _ in 0..count {
        let id = text(&mut input);
        let name = text(&mut input);
        let key = text(&mut input);
        let platform = text(&mut input);
        let stats = text(&mut input);
        let kind = text(&mut input);
        let total = word(&mut input) as u32;
        let has_total = word(&mut input) != 0;
        let legacy = word(&mut input) != 0;
        let definitions = word(&mut input);
        let devices = (0..word(&mut input)).map(|_| text(&mut input)).collect();
        games.push(Game {
            id,
            sort_name: Game::sort_key(&name),
            name,
            devices,
            total,
            total_achievements: has_total.then_some(total),
            achievements_type: (!kind.is_empty()).then_some(kind),
            definitions,
            legacy,
            stats,
            key,
            platform,
            ..Game::default()
        });
    }
    assert!(input.is_empty());
    games
}
#[test]
fn catalogue_matches_all_original_fields() {
    let mut original: List =
        serde_json::from_slice(&unzip(include_bytes!("../assets/titles.gz"))).unwrap();
    enrich(&mut original.titles);
    original
        .titles
        .sort_unstable_by(|a, b| a.key.cmp(&b.key).then_with(|| a.id.cmp(&b.id)));
    let rebuilt = catalogue();
    assert_eq!(rebuilt.len(), original.titles.len());
    for (old, new) in original.titles.iter().zip(rebuilt.iter()) {
        assert_eq!(old, new);
    }
}
pub fn demo() -> Vec<Game> {
    let mut v = vec![];
    for (n, (id, name, c, t, score)) in [
        ("2030093255", "Forza Horizon 5", 113, 164, 2315),
        ("2043073184", "Halo Infinite", 81, 144, 965),
        ("1659804324", "Ori and the Will of the Wisps", 37, 37, 1000),
        ("2079794073", "Starfield", 29, 82, 490),
        ("1791712750", "Minecraft", 54, 125, 1240),
        ("374923716", "Gears 5", 58, 181, 735),
        ("333628240", "Quantum Break", 24, 42, 480),
        ("2105342780", "Grounded", 10, 47, 215),
    ]
    .into_iter()
    .enumerate()
    {
        let mut g = Game {
            id: id.into(),
            name: name.into(),
            completed: c,
            total: t,
            score,
            devices: if n == 3 {
                vec!["PC".into()]
            } else {
                vec!["XboxSeries".into(), "PC".into()]
            },
            progress_known: true,
            last_played: Some(format!("2026-12-{:02}", 17 - n)),
            ..Default::default()
        };
        g.finish();
        v.push(g)
    }
    enrich(&mut v);
    v
}
#[cfg(test)]
mod order_tests;

pub fn filtered(
    games: &[Game],
    stars: &HashSet<String>,
    notes: &HashSet<String>,
    page: i32,
    q: &str,
    filter: &str,
    sort: i32,
) -> Vec<usize> {
    let raw = q.trim();
    let query = normalize(raw);
    // Punctuation-only searches have no normalized tokens. Use the actual
    // text instead of matching the empty string against the entire library.
    let literal = if query.is_empty() { raw.to_lowercase() } else { String::new() };
    let mut v: Vec<usize> = games
        .iter()
        .enumerate()
        .filter(|(_, g)| {
            (match page {
                1 => stars.contains(&g.id),
                2 => g.percent() == 100,
                4 => notes.contains(&g.id),
                _ => true,
            }) && g.allowed(filter)
                && (raw.is_empty() || g.id == raw || if query.is_empty() {
                    g.name.to_lowercase().contains(&literal)
                } else { g.key.contains(&query) })
        })
        .map(|(i, _)| i)
        .collect();
    v.sort_unstable_by(|a, b| {
        let a = &games[*a];
        let b = &games[*b];
        match sort {
            0 => b.last_played.cmp(&a.last_played),
            2 => b.sort_name.cmp(&a.sort_name),
            3 => b.percent().cmp(&a.percent()),
            4 => b.score.cmp(&a.score),
            5 => b.completed.cmp(&a.completed),
            6 => b
                .total
                .saturating_sub(b.completed)
                .cmp(&a.total.saturating_sub(a.completed)),
            _ => std::cmp::Ordering::Equal,
        }
        .then_with(|| if sort == 2 { std::cmp::Ordering::Equal } else { a.sort_name.cmp(&b.sort_name) })
        .then_with(|| a.id.cmp(&b.id))
    });
    v
}
pub struct Db {
    pub conn: Connection,
}
impl Db {
    pub fn open(path: Option<&Path>) -> R<Self> {
        let conn = if let Some(p) = path {
            fs::create_dir_all(p).map_err(err)?;
            Connection::open(p.join("desk.sqlite"))
        } else {
            Connection::open_in_memory()
        }
        .map_err(err)?;
        conn.busy_timeout(std::time::Duration::from_secs(2))
            .map_err(err)?;
        conn.execute_batch("PRAGMA cache_size=-512;PRAGMA secure_delete=ON;CREATE TABLE IF NOT EXISTS items(k TEXT,id TEXT,v TEXT NOT NULL,PRIMARY KEY(k,id)) WITHOUT ROWID;").map_err(err)?;
        Ok(Self { conn })
    }
    pub fn keys(&self, k: &str) -> HashSet<String> {
        let mut s = self
            .conn
            .prepare("SELECT id FROM items WHERE k=?1")
            .unwrap();
        let list = s.query_map([k], |r| r.get(0)).unwrap().flatten().collect();
        list
    }
    pub fn get(&self, k: &str, id: &str) -> String {
        self.conn
            .query_row("SELECT v FROM items WHERE k=?1 AND id=?2", [k, id], |row| {
                row.get(0)
            })
            .optional()
            .ok()
            .flatten()
            .unwrap_or_default()
    }
    pub fn set(&self, k: &str, id: &str, v: &str) -> R<()> {
        if v.is_empty() {
            self.conn
                .execute("DELETE FROM items WHERE k=?1 AND id=?2", [k, id])
        } else {
            self.conn.execute(
                "INSERT OR REPLACE INTO items VALUES (?1,?2,?3)",
                params![k, id, v],
            )
        }
        .map_err(err)?;
        Ok(())
    }
    pub fn changes(&self, id: &str, rows: &[(String, String, String)]) -> R<usize> {
        let tx = self.conn.unchecked_transaction().map_err(err)?;
        let n=self.save_rows(id, rows, "")?;
        tx.commit().map_err(err)?;
        Ok(n)
    }
    pub(crate) fn import_report(&self, id: &str, parsed: &ParsedReport) -> R<usize> {
        let tx = self.conn.unchecked_transaction().map_err(err)?;
        let n=self.import_parsed(id,parsed)?;
        tx.commit().map_err(err)?;
        Ok(n)
    }
    // Keep an entire grouped file atomic. A malformed title or a database
    // error must not leave the first part of the collection imported.
    pub(crate) fn import_collection(&self, entries: &[(String,ParsedReport)]) -> R<()> {
        let tx = self.conn.unchecked_transaction().map_err(err)?;
        for (id,report) in entries {
            self.import_parsed(id,report)?;
        }
        tx.commit().map_err(err)
    }
    fn import_parsed(&self,id:&str,parsed:&ParsedReport)->R<usize>{
        let meta = ReportIds {
            digest: achievement_digest(&parsed.rows),
            scope: parsed.scope.clone(),
            ids: parsed.ids.clone(),
        };
        if !valid_ids(&meta) || meta.ids.len()!=parsed.rows.iter().filter(|r|r.1=="Achievement").count(){
            return Err("Invalid achievement identities in report.".into())
        }
        self.save_rows(
            id,
            &parsed.rows,
            &serde_json::to_string(&meta).map_err(err)?,
        )
    }
    fn save_rows(&self, id: &str, rows: &[(String, String, String)], identity: &str) -> R<usize> {
        let last = self.get("report", id);
        let mut combined: Facts = serde_json::from_str(&last).unwrap_or_default();
        let mut previous: Facts =
            serde_json::from_str(&self.get("previous", id)).unwrap_or_default();
        for kind in ["Achievement", "Player statistic"] {
            if !rows.iter().any(|r| r.1 == kind) {
                continue;
            }
            previous.retain(|r| r.1 != kind);
            previous.extend(combined.iter().filter(|r| r.1 == kind).cloned());
            combined.retain(|r| r.1 != kind);
        }
        combined.extend_from_slice(rows);
        let data = serde_json::to_string(&combined).map_err(err)?;
        if data.len() > 4000000 {
            return Err("Report too large".into());
        }
        if !previous.is_empty() {
            self.set(
                "previous",
                id,
                &serde_json::to_string(&previous).map_err(err)?,
            )?
        }
        self.set("report", id, &data)?;
        if rows.iter().any(|r| r.1 == "Achievement") {
            self.set("report-ids-v1", id, identity)?;
        }
        Ok(rows.len())
    }
}
pub type Facts = Vec<(String, String, String)>;
const PACKS: &[(u32, usize, usize)] = include!(concat!(env!("OUT_DIR"), "/titles.rs"));
fn one_pack(id: &str) -> Option<&'static [u8]> {
    let key = id.parse::<u32>().ok()?;
    let i = PACKS.binary_search_by_key(&key, |k| k.0).ok()?;
    let (_, start, end) = PACKS[i];
    include_bytes!(concat!(env!("OUT_DIR"), "/definitions.bin")).get(start..end)
}
#[test]
fn verify_all_definitions() {
    let bytes = unzip(include_bytes!("../assets/packs.gz"));
    let data: BTreeMap<&str, &serde_json::value::RawValue> =
        serde_json::from_slice(&bytes).unwrap();
    assert_eq!(PACKS.len(), data.len());
    for (id, raw) in data {
        assert_eq!(unzip(one_pack(id).unwrap()), raw.get().as_bytes());
        assert_eq!(
            packs(id).len(),
            serde_json::from_str::<V>(raw.get())
                .unwrap()
                .as_object()
                .unwrap()
                .len()
        );
    }
    assert!(one_pack("bad").is_none());
}
pub fn packs(id: &str) -> Facts {
    crate::catalogue::grouping(id).unwrap_or_else(|| bundled(id))
}
pub fn bundled(id: &str) -> Facts {
    let Some(pack) = one_pack(id) else {
        return vec![];
    };
    let rows: BTreeMap<String, [String; 2]> =
        serde_json::from_slice(&unzip(pack)).unwrap_or_default();
    let mut list: Facts = rows
        .into_iter()
        .map(|(n, [name, group])| (name, group, n))
        .collect();
    list.sort_by_key(|t| t.2.parse::<u32>().unwrap_or(u32::MAX));
    list
}
fn scalar(d: &V) -> String {
    match d {
        V::String(s) => s.chars().filter(|c| !c.is_control()).take(200).collect(),
        V::Number(n) => n.to_string(),
        V::Bool(b) => b.to_string(),
        _ => String::new(),
    }
}

#[derive(Default, Debug)]
pub(crate) struct ParsedReport {
    pub rows: Facts,
    pub scope: String,
    pub ids: Vec<String>,
}
impl std::ops::Deref for ParsedReport {
    type Target = Facts;
    fn deref(&self) -> &Facts {
        &self.rows
    }
}
#[cfg(test)]
impl PartialEq<Facts> for ParsedReport {
    fn eq(&self, rhs: &Facts) -> bool {
        self.rows == *rhs
    }
}
#[derive(serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReportIds {
    digest: String,
    ids: Vec<String>,
    scope: String,
}
fn fingerprint(b: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(b))
}
fn achievement_digest(rows: &Facts) -> String {
    let achievements: Vec<_> = rows.iter().filter(|r| r.1 == "Achievement").collect();
    fingerprint(&serde_json::to_vec(&achievements).unwrap())
}
fn valid_ids(m: &ReportIds) -> bool {
    let digest = |s: &str| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit());
    let mut ids = HashSet::new();
    digest(&m.digest)
        && (m.scope.is_empty() || digest(&m.scope))
        && m.ids.len() <= 5000
        && m.ids.iter().all(|s| {
            s.is_empty() || (s.len() <= 256 && !s.chars().any(char::is_control) && ids.insert(s))
        })
}
pub(crate) fn valid_report_ids(raw: &str) -> bool {
    serde_json::from_str::<ReportIds>(raw).is_ok_and(|m| valid_ids(&m))
}
pub(crate) fn saved_identity(db: &Db, id: &str, rows: &Facts) -> (String, Vec<String>) {
    let raw = db.get("report-ids-v1", id);
    if let Ok(m) = serde_json::from_str::<ReportIds>(&raw) {
        if valid_ids(&m)
            && m.ids.len() == rows.iter().filter(|r| r.1 == "Achievement").count()
            && m.digest == achievement_digest(rows)
        {
            return (m.scope, m.ids);
        }
    }
    Default::default()
}
pub(crate) fn report_scope(d: &V) -> String {
    if let Some(scope)=d.get("identityScope").and_then(V::as_str)
        .filter(|s| s.len()==64 && s.bytes().all(|b|b.is_ascii_hexdigit())) {
        return scope.to_ascii_lowercase();
    }
    raw_scope(d)
}
fn raw_scope(d: &V) -> String {
    let mut identity = Vec::new();
    for field in [
        "Account",
        "account",
        "accountId",
        "AccountId",
        "xuid",
        "Xuid",
        "XUID",
        "userId",
    ] {
        let v = &d[field];
        if v.is_string() || v.is_number() {
            identity.push((field, v))
        }
    }
    if identity.is_empty() {
        String::new()
    } else {
        fingerprint(&serde_json::to_vec(&identity).unwrap())
    }
}
fn report_id(v: &V) -> R<String> {
    let s = match v {
        V::String(s) => s.trim().to_owned(),
        V::Number(n) if n.is_u64() => n.to_string(),
        V::Null => String::new(),
        _ => return Err("Invalid identifier in achievement report.".into()),
    };
    if s.len() > 256 || s.chars().any(char::is_control) {
        return Err("Invalid achievement identifier.".into());
    }
    Ok(s)
}
fn belongs(v: &V, id: &str) -> R<()> {
    if !v.is_null() && report_id(v)? != id {
        return Err("This report belongs to a different game.".into());
    }
    Ok(())
}
pub(crate) fn checked_scope(d:&V)->R<String>{
    let derived=raw_scope(d);
    if let Some(value)=d.get("identityScope"){
        let v=value.as_str().ok_or("Invalid report scope.")?;
        if !v.is_empty() && (v.len()!=64 || !v.bytes().all(|b|b.is_ascii_hexdigit()) ||
            !derived.is_empty() && !derived.eq_ignore_ascii_case(v)){
            return Err("Report account identifiers disagree.".into())
        }
    }
    Ok(report_scope(d))
}
// Completion uses DateTimeOffset.Year in the recorded offset, including on
// New Year's Day. Check the offset but do not shift the date to UTC.
fn verified_unlock_date(s: &str) -> bool {
    let s = s.trim();
    if !s.is_ascii() || !(20..=35).contains(&s.len()) || s.as_bytes()[4] != b'-'
        || !s[..4].parse::<u16>().is_ok_and(|year| year >= 2005)
    {
        return false;
    }
    if s.ends_with('Z') {
        return crate::xbox::parse_rfc3339_utc(s).is_some();
    }
    let (local, offset) = s.split_at(s.len() - 6);
    let [b'+' | b'-', h1, h2, b':', m1, m2] = *offset.as_bytes() else {
        return false;
    };
    if ![h1, h2, m1, m2].iter().all(u8::is_ascii_digit) {
        return false;
    }
    let hour = (h1 - b'0') * 10 + (h2 - b'0');
    let minute = (m1 - b'0') * 10 + (m2 - b'0');
    minute < 60 && (hour < 14 || (hour == 14 && minute == 0))
        && crate::xbox::parse_rfc3339_utc(&format!("{local}Z")).is_some()
}
pub(crate) fn parse_report(d: &V, id: &str) -> R<ParsedReport> {
    if let Some(games)=d.get("games"){
        let games=games.as_array().filter(|a|!a.is_empty() && a.len()<=50000)
            .ok_or("Invalid report collection.")?;
        let mut found=games.iter().filter(|g| report_id(&g["titleId"]).as_deref()==Ok(id));
        let one=found.next().ok_or("This collection does not contain the selected title.")?;
        if found.next().is_some() || one.get("games").is_some(){
            return Err("Duplicate or nested title in collection.".into())
        }
        let mut report=parse_report(one,id)?;
        report.inherit_scope(&checked_scope(d)?)?;
        return Ok(report);
    }
    belongs(&d["titleId"], id)?;
    let mut result = ParsedReport {
        scope: checked_scope(d)?,
        ..Default::default()
    };
    if d.get("Rows").is_some() || d.get("Game").is_some() {
        if d["Version"] != 1 || report_id(&d["Game"]["Id"])? != id {
            return Err("The bulk report version or game ID does not match.".into());
        }
        let items = d["Rows"]
            .as_array()
            .filter(|v| !v.is_empty() && v.len() <= 5000)
            .ok_or("Expected 1 to 5,000 achievements in this C# export.")?;
        // Original AchievementExport.Legacy includes both PC-only and shared GFWL titles.
        let legacy = crate::title::platforms::GFWL.contains(&id)
            || crate::title::platforms::SHARED.contains(&id)
            || scalar(&d["Game"]["Platform"]).split(", ").any(|p| {
                ["Xbox360", "Mobile", "WindowsPhone", "Win8", "Windows8"]
                    .iter().any(|v| p.eq_ignore_ascii_case(v))
            });
        let mut unique = HashSet::new();
        for row in items {
            let key = report_id(&row["Id"])?;
            let name = scalar(&row["Name"]);
            if key.is_empty() || !unique.insert(key.clone()) || name.trim().is_empty() {
                return Err(
                    "Missing or repeated achievement identifier or empty name in C# export.".into(),
                );
            }
            let mut status = scalar(&row["Status"]);
            // Completion treats the legacy placeholder as unknown, never as positive evidence.
            if legacy && status == "Unlocked" && row["LegacyProgressVerified"] != true
                && !row["UnlockedAt"].as_str().is_some_and(verified_unlock_date)
            {
                status = "Unverified".into();
            }
            result.rows.push((name, "Achievement".into(), status));
            result.ids.push(key);
        }
        return Ok(result);
    }
    if let Some(raw) = d.get("report").filter(|_| !d["titleId"].is_null()) {
        let rows: Facts =
            serde_json::from_value(raw.clone()).map_err(|_| "Invalid Native report.")?;
        if rows.len() > 5000
            || rows.iter().any(|(n, k, _)| {
                n.trim().is_empty() || (k != "Achievement" && k != "Player statistic")
            })
        {
            return Err("Invalid Native report fields.".into());
        }
        if !rows.is_empty() {
            let count=rows.iter().filter(|r| r.1 == "Achievement").count();
            if let Some(keys)=d.get("achievementIds") {
                let keys=keys.as_array().ok_or("Invalid Native achievement identity list.")?;
                if !keys.is_empty() && keys.len()!=count{return Err("Mismatched Native achievement IDs.".into())}
                let mut unique=HashSet::new();
                for v in keys {
                    let key=report_id(v)?;
                    if !key.is_empty() && !unique.insert(key.clone()){return Err("Repeated Native achievement ID.".into())}
                    result.ids.push(key);
                }
            }
            result.ids.resize(count,String::new());
            result.rows = rows;
            return Ok(result);
        }
    }
    let mut stats = Vec::new();
    let mut seen = HashSet::new();
    let mut positions = BTreeMap::<String, usize>::new();
    let mut definitions = HashSet::new();
    let mut earned = HashSet::new();
    let mut has_definitions = false;
    for page in std::iter::once(d).chain(d["pages"].as_array().into_iter().flatten()) {
        belongs(&page["titleId"], id)?;
        let source = scalar(&page["source"]);
        let is_earned = source.eq_ignore_ascii_case("earned");
        let is_definition = source.eq_ignore_ascii_case("definitions");
        has_definitions |= is_definition;
        if let Some(list) = page["achievements"].as_array() {
            for row in list {
                belongs(&row["titleId"], id)?;
                if let Some(titles) = row["titleAssociations"]
                    .as_array()
                    .filter(|a| !a.is_empty())
                {
                    if !titles
                        .iter()
                        .any(|t| report_id(&t["id"]).is_ok_and(|v| v == id))
                    {
                        return Err("Achievement title mismatch.".into());
                    }
                }
                let key = report_id(&row["id"])?;
                let name = scalar(&row["name"]);
                if key.is_empty() && (is_earned || is_definition) {
                    return Err("A legacy page is missing an achievement ID.".into());
                }
                if is_definition {
                    definitions.insert(key.clone());
                }
                if is_earned {
                    if row["unlocked"] == false {
                        return Err("Contradictory status in the earned list.".into());
                    }
                    earned.insert(key.clone());
                }
                let mut value = scalar(&row["progressState"]);
                let dated = row["timeUnlocked"].as_str().is_some_and(verified_unlock_date);
                if is_earned || row["unlocked"] == true || row["unlockedOnline"] == true || dated {
                    value = "Earned".into()
                } else if row["unlocked"] == false || is_definition && value.is_empty() {
                    value = "Locked".into()
                } else if value.is_empty() {
                    value = scalar(&row["gamerscore"]);
                    if !value.is_empty() {
                        value.push_str(" G")
                    }
                }
                if let Some(a) = row
                    .pointer("/progression/requirements/0")
                    .filter(|_| !crate::records::earned(&value))
                {
                    let (cur, tar) = (scalar(&a["current"]), scalar(&a["target"]));
                    if !cur.is_empty() && !tar.is_empty() {
                        value = format!("{cur} / {tar}")
                    }
                }
                if !key.is_empty() {
                    if let Some(&i) = positions.get(&key) {
                        let old = &mut result.rows[i];
                        if !is_definition
                            && !is_earned
                            && !name.is_empty()
                            && !old.0.is_empty()
                            && name != old.0
                        {
                            return Err("Conflicting achievement IDs.".into());
                        }
                        if old.0.is_empty() || (is_definition && !name.is_empty()) {
                            old.0 = name
                        }
                        if crate::records::earned(&value) || old.2.is_empty() {
                            old.2 = value
                        }
                        continue;
                    }
                    positions.insert(key.clone(), result.rows.len());
                }
                if key.is_empty() && name.trim().is_empty() {
                    continue;
                }
                result.ids.push(key);
                result.rows.push((name, "Achievement".into(), value));
                if result.rows.len() > 5000 {
                    return Err("Too many achievements.".into());
                }
            }
        }
        for path in [
            "/user/stats",
            "/responses/userStatsByScid/user/stats",
            "/stats",
        ] {
            if let Some(list) = page.pointer(path).and_then(V::as_array) {
                for r in list {
                    let name = scalar(&r["statname"]);
                    if !name.is_empty() && seen.insert(name.clone()) {
                        stats.push((name, "Player statistic".into(), scalar(&r["value"])))
                    }
                }
            }
        }
    }
    if has_definitions && !earned.is_subset(&definitions) {
        return Err("An earned achievement has no corresponding definition.".into());
    }
    result.rows.extend(stats);
    if result.rows.is_empty()
        || result.rows.len() > 5000
        || result.rows.iter().any(|r| r.0.trim().is_empty())
    {
        return Err(
            "Choose an Achievement Labs achievements or player statistics JSON export.".into(),
        );
    }
    Ok(result)
}
impl ParsedReport {
    pub(crate) fn inherit_scope(&mut self, parent:&str)->R<()>{
        if self.scope.is_empty(){self.scope=parent.to_owned()}
        else if !parent.is_empty() && self.scope!=parent {
            return Err("The collection and report identify different players.".into());
        }
        Ok(())
    }
}
pub fn report(d: &V, id: &str) -> R<Facts> {
    Ok(parse_report(d, id)?.rows)
}
pub fn compare(now: &Facts, old: &Facts) -> Facts {
    // Match equal values first, independently of order. Historical Native
    // reports carry display names only; never overwrite another row's state.
    let mut exact = BTreeMap::<_, Vec<usize>>::new();
    let mut kinds = HashSet::new();
    let mut used = vec![false; old.len()];
    for (i, row) in old.iter().enumerate() {
        kinds.insert(&row.1);
        exact.entry(row).or_default().push(i);
    }
    let mut unmatched = Vec::new();
    for row in now {
        if !kinds.contains(&row.1) {
            continue;
        }
        if let Some(i) = exact.get_mut(&row).and_then(Vec::pop) {
            used[i] = true
        } else {
            unmatched.push(row)
        }
    }
    let mut previous = BTreeMap::<_, Vec<usize>>::new();
    for (i, (name, kind, _)) in old.iter().enumerate().rev() {
        if !used[i] {
            previous.entry((name, kind)).or_default().push(i)
        }
    }
    let mut diff = Vec::new();
    for (name, kind, value) in unmatched {
        let before = if let Some(i) = previous.get_mut(&(name, kind)).and_then(Vec::pop) {
            used[i] = true;
            old[i].2.as_str()
        } else {
            "absent"
        };
        diff.push((
            name.clone(),
            format!("{kind}  ·  was {before}"),
            value.clone(),
        ));
    }
    for (i, (name, kind, value)) in old.iter().enumerate() {
        if !used[i] {
            diff.push((
                name.clone(),
                format!("{kind}  ·  was {value}"),
                "Absent".into(),
            ))
        }
    }
    diff
}
#[test]
fn comparing_same_name_rows_does_not_invent_changes_when_reordered() {
    let old: Facts = ["Locked", "Earned"]
        .map(|v| ("Repeat".into(), "Achievement".into(), v.into()))
        .to_vec();
    let mut next = old.clone();
    next.reverse();
    assert!(compare(&next, &old).is_empty());
    next[1].2 = "Earned".into();
    let changes = compare(&next, &old);
    assert_eq!(changes.len(), 1);
    assert!(changes[0].1.ends_with("Locked"));
}
#[test]
fn comparing_same_name_rows_detects_a_missing_copy() {
    let old: Facts = vec![("Repeat".into(), "Achievement".into(), "Earned".into()); 2];
    let changes = compare(&vec![old[0].clone()], &old);
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].2, "Absent");
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mixed_reports() {
        let db = Db::open(None).unwrap();
        for (k, num) in [
            ("Achievement", "1"),
            ("Player statistic", "2"),
            ("Achievement", "3"),
        ] {
            db.changes("77", &[("Name".into(), k.into(), num.into())])
                .unwrap();
        }
        let now: Facts = serde_json::from_str(&db.get("report", "77")).unwrap();
        let old: Facts = serde_json::from_str(&db.get("previous", "77")).unwrap();
        assert_eq!(now.len(), 2);
        assert_eq!(old.len(), 1);
        assert_eq!(compare(&now, &old).len(), 1);
    }
    #[test]
    fn legacy_saved_placeholder_cannot_establish_completion() {
        let mut game: V = serde_json::from_str(include_str!("../qa/bulk-example.json")).unwrap();
        for (id, platform, when, verified, status) in [
            ("123", "PC", "", false, "Unlocked"),
            ("123", "PC, xbox360", "", false, "Unverified"),
            ("123", "Mobile", "2004-01-02T00:00:00Z", false, "Unverified"),
            ("123", "WindowsPhone", "2005-01-02T00:00:00Z", false, "Unlocked"),
            ("123", "Mobile", "2005-01-01T00:00:00+14:00", false, "Unlocked"),
            ("123", "Mobile", "2004-12-31T23:59:59-08:00", false, "Unverified"),
            ("123", "Mobile", "2024-02-29T23:59:59.125-03:30", false, "Unlocked"),
            ("123", "Mobile", "2024-02-29T23:59:59+00:00", false, "Unlocked"),
            ("123", "Mobile", "2024-02-29T23:59:59+14:01", false, "Unverified"),
            ("123", "Mobile", "2024-02-29T23:59:59-00:60", false, "Unverified"),
            ("123", "Mobile", "2023-02-29T23:59:59-05:00", false, "Unverified"),
            ("123", "Win8", "", true, "Unlocked"),
            ("1297287434", "PC", "", false, "Unverified"),
            ("1096288213", "PC", "invalid", false, "Unverified"),
        ] {
            game["Game"]["Id"] = json!(id);
            game["Game"]["Platform"] = json!(platform);
            game["Rows"][0]["UnlockedAt"] = json!(when);
            game["Rows"][0]["LegacyProgressVerified"] = json!(verified);
            assert_eq!(parse_report(&game, id).unwrap().rows[0].2, status);
        }
    }
    #[test]
    fn import_original_fixtures() {
        for (s, id) in [
            (include_str!("../qa/modern-export.json"), "123456789"),
            (include_str!("../qa/legacy-export.json"), "123456789"),
            (
                include_str!("../qa/player-statistics-export.json"),
                "309062877",
            ),
        ] {
            let data: V = serde_json::from_str(s.trim_start_matches('\u{feff}')).unwrap();
            assert!(!report(&data, id).unwrap().is_empty())
        }
    }
    #[test]
    fn platform_filters() {
        let list = catalogue();
        for f in [
            "GFWL",
            "Xbox 360",
            "Windows 8",
            "Windows 8/Legacy",
            "PC",
            "With definitions",
            "Without definitions",
        ] {
            assert!(list.iter().any(|g| g.allowed(f)), "{f}")
        }
    }
    #[test]
    fn trial() {
        let g = demo();
        assert_eq!(g[0].percent(), 68);
        assert_eq!(
            filtered(&g, &HashSet::new(), &HashSet::new(), 2, "", "", 1).len(),
            1
        );
        assert_eq!(normalize("Gears V"), "gears 5");
        assert_eq!(normalize("I am 友"), "i am 友");
    }
    #[test]
    fn completion_markers_require_valid_progress() {
        let mut game = demo().remove(0);
        game.total = 100;
        game.definitions = 100;
        game.completed = 99;
        game.progress_known = true;
        game.mythic = None;
        assert!(!game.base_complete());
        assert_eq!(game.percent(), 99);
        game.completed = 100;
        assert!(game.base_complete());
        assert_eq!(game.percent(), 100);
        game.definitions = 101;
        assert!(!game.base_complete());
        game.definitions = 100;
        game.mythic = Some(false);
        assert!(!game.base_complete());
        game.mythic = None;
        game.completed = 101;
        assert!(!game.base_complete());
        assert_eq!(game.percent(), -1);
        game.mythic = Some(true);
        assert!(game.base_complete());
    }
    #[test]
    fn data_bundle() {
        assert!(catalogue().len() > 14000);
        assert!(!packs("572802557").is_empty())
    }
    #[test]
    fn checks() {
        assert!(
            checked(br#"{"Titles":[{"Id":"1","Name":"test"},{"Id":"1","Name":"test"}]}"#).is_err()
        );
        assert!(checked(br#"{"Titles":[]}"#).is_err())
    }
    #[test]
    fn reports() {
        let j = json!({"titleId":"3","authorization":"do not keep","user":{"stats":[{"statname":"Jump","value":2}]}});
        assert!(report(&j, "4").is_err());
        let rows = report(&j, "3").unwrap();
        assert_eq!(rows.len(), 1);
        let db = Db::open(None).unwrap();
        db.changes("3", &rows).unwrap();
        assert!(!db.get("report", "3").contains("do not keep"));
        assert!(compare(&rows, &rows).is_empty());
        db.changes("3", &rows).unwrap();
        assert_eq!(compare(&vec![], &rows).len(), 1);
        assert!(!db.get("previous", "3").is_empty());
    }
}
#[cfg(test)]
#[test]
fn parity_audit_distinct_ids() {
    let doc = serde_json::json!({"titleId":"123","achievements":[{"id":"1","name":"Jump","progressState":"Locked"},{"id":"2","name":"Jump","progressState":"Achieved"}]});
    let rows = report(&doc, "123").unwrap();
    println!("OBS two achievement IDs and same name: {:?}", rows);
    assert_eq!(rows.len(), 2);
}
#[cfg(test)]
#[test]
fn parity_audit_bulk_csharp() {
    let doc = serde_json::from_str::<V>(include_str!("../qa/bulk-example.json")).unwrap();
    let x = report(&doc, "123");
    println!("OBS C# bulk import={x:?}");
    assert!(x.is_ok());
    assert_eq!(x.unwrap()[0].2, "Unlocked");
    assert!(report(&doc, "666").is_err());
}

#[cfg(test)]
#[test]
fn report_identity_is_bound_to_matching_rows_and_survives_stats() {
    let db = Db::open(None).unwrap();
    let mut v: V = serde_json::from_str(include_str!("../qa/bulk-example.json")).unwrap();
    let r = parse_report(&v, "123").unwrap();
    db.import_report("123", &r).unwrap();
    db.changes(
        "123",
        &[("Speed".into(), "Player statistic".into(), "8".into())],
    )
    .unwrap();
    let raw = db.get("report-ids-v1", "123");
    assert!(valid_report_ids(&raw) && !raw.contains("synthetic"));
    assert_eq!(saved_identity(&db, "123", &r.rows).1, vec!["1"]);
    assert!(saved_identity(&db, "123", &vec![]).1.is_empty());
    let copy = v["Rows"][0].clone();
    v["Rows"].as_array_mut().unwrap().push(copy);
    assert!(parse_report(&v, "123").is_err());
    let unknown = json!({"titleId":"123","pages":[{"source":"definitions","achievements":[{"id":"1","name":"One"}]},{"source":"earned","achievements":[{"id":"2","name":"Two"}]}]});
    assert!(parse_report(&unknown, "123").is_err());
    let reversed = json!({"titleId":"123","pages":[{"source":"earned","achievements":[{"id":"1"}]},{"source":"definitions","achievements":[{"id":"1","name":"One"}]}]});
    assert_eq!(
        report(&reversed, "123").unwrap()[0],
        ("One".into(), "Achievement".into(), "Earned".into())
    );
}
