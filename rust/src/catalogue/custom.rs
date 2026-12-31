//! Imported packs and their immediately preceding revision. The custom store
//! never replaces official files, an Events folder or an account database.
use super::{err, fs, pack, support, Path, R};
use rusqlite::{params, Connection, OpenFlags, TransactionBehavior};
use std::io::Read;

const FILE: &str = "custom-event-packs.sqlite3";
const MAX_CACHE: usize = 128 * pack::MB;

pub struct ResultView {
    pub message: String,
    pub data: Option<support::Imported>,
    pub can_undo: bool,
}

fn open(root: &Path) -> R<Connection> {
    fs::create_dir_all(root).map_err(err)?;
    let c = Connection::open(root.join(FILE)).map_err(err)?;
    c.execute_batch("PRAGMA trusted_schema = OFF;
        CREATE TABLE IF NOT EXISTS custom(id TEXT PRIMARY KEY, title TEXT NOT NULL, ids TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS previous(id TEXT PRIMARY KEY, title TEXT NOT NULL, ids TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS history(singleton INTEGER PRIMARY KEY CHECK(singleton=1));").map_err(err)?;
    Ok(c)
}

fn read_only(root: &Path) -> R<Connection> {
    let c = Connection::open_with_flags(root.join(FILE), OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|_| "No custom pack data is available.")?;
    c.execute_batch("PRAGMA trusted_schema = OFF;")
        .map_err(err)?;
    Ok(c)
}

fn check_limits(c: &Connection) -> R<()> {
    let (n,size):(i64,i64)=c.query_row("SELECT COUNT(*), COALESCE(SUM(length(CAST(title AS BLOB)) + length(CAST(ids AS BLOB))),0) FROM custom",
        [],|r|Ok((r.get(0)?,r.get(1)?))).map_err(err)?;
    if n > pack::MAX_TITLES as i64 || size > MAX_CACHE as i64 {
        return Err("The combined custom catalog exceeds 5,000 titles or 128 MiB.".into());
    }
    Ok(())
}

fn read_index(c: &Connection) -> R<ResultView> {
    check_limits(c)?;
    let mut index = support::Imported::new();
    let mut stmt = c.prepare("SELECT id, ids FROM custom").map_err(err)?;
    let mut rows = stmt.query([]).map_err(err)?;
    let mut inactive = 0;
    while let Some(row) = rows.next().map_err(err)? {
        let id: String = row.get(0).map_err(err)?;
        let json: String = row.get(1).map_err(err)?;
        let keys: Vec<String> =
            serde_json::from_str(&json).map_err(|_| "Invalid custom pack cache.")?;
        let digits =
            |s: &str| !s.is_empty() && s.len() <= 10 && s.bytes().all(|c| c.is_ascii_digit());
        if !digits(&id)
            || id.starts_with('0')
            || keys.len() > 2000
            || keys.iter().any(|k| !digits(k))
        {
            return Err("Invalid IDs in custom pack cache.".into());
        }
        if support::official(&id) {
            inactive += 1;
            continue;
        }
        index.insert(id, keys.into_iter().collect());
    }
    let can_undo = c
        .query_row("SELECT EXISTS(SELECT 1 FROM history)", [], |r| r.get(0))
        .map_err(err)?;
    let n: usize = index.values().map(|ids| ids.len()).sum();
    let mut message = format!("Custom catalog · {} titles · {n} mappings", index.len());
    if inactive > 0 {
        message.push_str(&format!(" · {inactive} superseded by official data"));
    }
    Ok(ResultView {
        message,
        can_undo,
        data: Some(index),
    })
}

pub fn load(root: &Path) -> R<ResultView> {
    read_index(&read_only(root)?)
}
pub fn exists(root: &Path) -> bool {
    root.join(FILE).is_file()
}

fn read_pack(file: &Path) -> R<Vec<u8>> {
    let f = fs::File::open(file).map_err(|_| "Cannot open the selected pack.")?;
    if !f.metadata().map_err(err)?.is_file() {
        return Err("Choose a local JSON file.".into());
    }
    let mut b = Vec::new();
    f.take((pack::MAX_FILE + 1) as u64)
        .read_to_end(&mut b)
        .map_err(err)?;
    if b.len() > pack::MAX_FILE {
        return Err("Event pack exceeds 64 MiB.".into());
    }
    Ok(b)
}

pub fn from_file(file: &Path, destination: Option<&Path>) -> R<ResultView> {
    let b = read_pack(file)?;
    let pack = match pack::parse(&b) {
        Ok(pack) => pack,
        Err(e) if destination.is_none() && b.len() <= 16 * pack::MB => {
            // Preserve support for the older one-game ID inspector.
            let parsed: super::V =
                serde_json::from_slice(b.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&b))
                    .map_err(|_| e.clone())?;
            if parsed.get("schemaVersion").is_some() || parsed.get("titles").is_some() {
                return Err(e);
            }
            return Ok(ResultView {
                message: super::event_count(&parsed).map_err(|_| e)?,
                data: None,
                can_undo: false,
            });
        }
        Err(e) => return Err(e),
    };
    drop(b);
    process(pack, destination)
}

pub(super) fn process(pack: pack::Pack, destination: Option<&Path>) -> R<ResultView> {
    let mut db = destination.map(open).transpose()?;
    // The full batch, history snapshot and summary commit together.
    let tx = db
        .as_mut()
        .map(|db| db.transaction_with_behavior(TransactionBehavior::Immediate))
        .transpose()
        .map_err(err)?;
    let mut budget = pack::WORK;
    let (mut protected, mut legacy, mut changed, mut unchanged) = (0, 0, 0, 0);
    let mut samples = 0;
    let mut skipped = Vec::new();
    let count = pack.titles.len();
    let old = pack.version == 1;
    for (id, title) in pack.titles {
        if tx.is_some() && support::official(&id) {
            protected += 1;
            if skipped.len() < 3 {
                skipped.push(id);
            }
            continue;
        }
        if let Some(t) = &tx {
            if old
                && t.query_row(
                    "SELECT EXISTS (SELECT 1 FROM custom WHERE id=?1)",
                    [&id],
                    |r| r.get::<_, bool>(0),
                )
                .map_err(err)?
            {
                legacy += 1;
                if skipped.len() < 3 {
                    skipped.push(id);
                }
                continue;
            }
        }
        samples += pack::validate(&id, &title, old, &mut budget)
            .map_err(|e| format!("Title {id} · {e}"))?;
        let Some(t) = &tx else { continue };
        let raw = serde_json::to_string(&title).map_err(err)?;
        let ids = serde_json::to_string(&title.recipes.recipes.keys().collect::<Vec<_>>())
            .map_err(err)?;
        if t.query_row(
            "SELECT EXISTS(SELECT 1 FROM custom WHERE id=?1 AND title=?2 AND ids=?3)",
            params![id, raw, ids],
            |r| r.get::<_, bool>(0),
        )
        .map_err(err)?
        {
            unchanged += 1;
            continue;
        }
        if changed == 0 {
            t.execute_batch(
                "DELETE FROM previous;
                INSERT INTO previous SELECT id,title,ids FROM custom;
                INSERT OR REPLACE INTO history VALUES(1);",
            )
            .map_err(err)?;
        }
        t.execute(
            "INSERT OR REPLACE INTO custom(id,title,ids) VALUES(?1,?2,?3)",
            params![id, raw, ids],
        )
        .map_err(err)?;
        changed += 1;
    }
    let Some(tx) = tx else {
        return Ok(ResultView {
            message: format!(
                "Preview only · {count} titles · {samples} sample replacements validated locally."
            ),
            data: None,
            can_undo: false,
        });
    };
    let mut summary = read_index(&tx)?;
    summary.message=format!("Imported {changed} · unchanged {unchanged} · skipped {protected} official, {legacy} legacy");
    if !skipped.is_empty() {
        summary.message += &format!(" · IDs {}", skipped.join(", "));
    }
    tx.commit().map_err(err)?;
    Ok(summary)
}

pub fn undo(root: &Path) -> R<ResultView> {
    let mut db = open(root)?;
    let t = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(err)?;
    if t.execute("DELETE FROM history", []).map_err(err)? != 1 {
        return Err("There is no import to undo.".into());
    }
    t.execute_batch(
        "DELETE FROM custom;
        INSERT INTO custom SELECT id,title,ids FROM previous;
        DELETE FROM previous;",
    )
    .map_err(err)?;
    let mut view = read_index(&t)?;
    t.commit().map_err(err)?;
    view.message = format!("Previous revision restored · {}", view.message);
    Ok(view)
}

pub fn inspect_saved(root: &Path) -> R<ResultView> {
    let mut db = read_only(root)?;
    let t = db.transaction().map_err(err)?;
    let mut view = read_index(&t)?;
    let mut stmt = t.prepare("SELECT id,title,ids FROM custom").map_err(err)?;
    let mut rows = stmt.query([]).map_err(err)?;
    let mut samples = 0;
    while let Some(row) = rows.next().map_err(err)? {
        let id: String = row.get(0).map_err(err)?;
        let raw: String = row.get(1).map_err(err)?;
        let ids: String = row.get(2).map_err(err)?;
        let title: pack::Title =
            serde_json::from_str(&raw).map_err(|_| format!("Invalid cached title {id}."))?;
        let mut budget = pack::WORK;
        samples += pack::validate(&id, &title, true, &mut budget)
            .map_err(|e| format!("Title {id} · {e}"))?;
        if ids
            != serde_json::to_string(&title.recipes.recipes.keys().collect::<Vec<_>>())
                .map_err(err)?
        {
            return Err(format!(
                "Title {id} · cached IDs differ from saved mappings."
            ));
        }
    }
    view.message = format!("Validated {samples} samples locally · {}", view.message);
    Ok(view)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};
    use std::path::PathBuf;

    struct Scratch(PathBuf);
    impl Scratch {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!(
                "labs-custom-{}-{}",
                std::process::id(),
                rand::random::<u64>()
            ));
            fs::create_dir(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            for name in [FILE, "preview.json"] {
                let _ = fs::remove_file(self.0.join(name));
            }
            let _ = fs::remove_dir(&self.0);
        }
    }

    const A: &str = "4219910001";
    const B: &str = "4219910002";
    const BUNDLED: &str = "1115757811";
    fn title(key: &str) -> Value {
        json!({
            "template":"{\"value\":\"SAMPLE\"}",
            "recipes":{"recipes":{(key):[[{"target":"SAMPLE","value":"worked"}]]}},
            "status":{"classification":"Testing","count":1}
        })
    }
    fn import(root: &Path, version: u8, entries: Value) -> R<ResultView> {
        let b = serde_json::to_vec(&json!({"schemaVersion":version,"titles":entries})).unwrap();
        process(pack::parse(&b)?, Some(root))
    }
    #[test]
    fn preview_without_import_and_bom() {
        let root = Scratch::new();
        let file = root.0.join("preview.json");
        let pack = json!({"schemaVersion":2,"titles":{(A):title("0")}});
        fs::write(&file, format!("\u{feff}{pack}")).unwrap();
        assert!(from_file(&file, None).unwrap().data.is_none());
        assert!(!exists(&root.0));
        from_file(&file, Some(&root.0)).unwrap();
        assert!(load(&root.0).unwrap().data.unwrap()[A].contains("0"));
        assert!(inspect_saved(&root.0)
            .unwrap()
            .message
            .contains("Validated 1"));
        assert!(undo(&root.0).unwrap().data.unwrap().is_empty());
        assert!(undo(&root.0).is_err());
        fs::write(&file, r#"{"titleId":"9","data":{"Achievements":{"2":{}}}}"#).unwrap();
        assert!(from_file(&file, None)
            .unwrap()
            .message
            .contains("1 numeric"));
        assert!(from_file(&file, Some(&root.0)).is_err());
    }

    #[test]
    fn official_protected_legacy_additive_schema_two_updates_and_undo_survives_noop() {
        let d = Scratch::new();
        assert!(support::official(BUNDLED));
        let mut legacy = title("0");
        legacy.as_object_mut().unwrap().remove("status");
        let loaded = import(&d.0, 1, json!({(A):legacy,(BUNDLED):title("5")})).unwrap();
        assert!(loaded.message.contains("skipped 1 official"));
        let data = loaded.data.unwrap();
        assert!(!data.contains_key(BUNDLED));
        assert_eq!(support::mapping(BUNDLED, "13"), 1);
        assert!(data[A].contains("0"));
        let merged = import(&d.0, 1, json!({(A):title("7"),(B):title("1")})).unwrap();
        assert!(merged.message.contains("1 legacy"));
        let merged = merged.data.unwrap();
        assert!(merged[A].contains("0") && merged[B].contains("1"));
        let replacement = json!({(A):title("11")});
        import(&d.0, 2, replacement.clone()).unwrap();
        let noop = import(&d.0, 2, replacement).unwrap();
        assert!(noop.message.contains("unchanged 1"));
        assert!(load(&d.0).unwrap().data.unwrap()[A].contains("11"));
        let restored = undo(&d.0).unwrap();
        assert!(!restored.can_undo);
        assert_eq!(restored.data.unwrap(), merged);
    }

    #[test]
    fn invalid_second_title_rolls_back_first_and_keeps_history() {
        let d = Scratch::new();
        import(&d.0, 2, json!({(A):title("11")})).unwrap();
        let mut bad = title("42");
        bad["template"] = json!("{}");
        let result = import(&d.0, 2, json!({(A):title("23"),(B):bad}));
        assert!(result.err().unwrap().contains("target was absent"));
        let saved = load(&d.0).unwrap().data.unwrap();
        assert_eq!(saved.len(), 1);
        assert!(saved[A].contains("11"));
        assert!(undo(&d.0).unwrap().data.unwrap().is_empty());
    }

    #[test]
    fn duplicate_ids_invalid_status_and_expansion_limits() {
        let entry = title("0").to_string();
        let bad = format!(r#"{{"schemaVersion":2,"titles":{{"1":{entry},"1":{entry}}}}}"#);
        assert!(pack::parse(bad.as_bytes()).is_err());
        let bad = bad.replace("\"1\":", "\"../\":");
        assert!(pack::parse(bad.as_bytes()).is_err());
        let mut x = title("0");
        x["status"]["count"] = json!(2);
        let v: pack::Title = serde_json::from_value(x).unwrap();
        let mut budget = pack::WORK;
        assert!(pack::validate(A, &v, false, &mut budget).is_err());
        let mut x = title("0");
        x["template"] = json!("SAMPLESAMPLESAMPLE");
        x["recipes"]["recipes"]["0"][0][0]["value"] = json!("x".repeat(pack::MB));
        let v: pack::Title = serde_json::from_value(x).unwrap();
        assert!(pack::validate(A, &v, false, &mut budget)
            .unwrap_err()
            .contains("2 MiB"));
    }

    #[test]
    fn disabled_custom_title_has_no_mappings() {
        let d = Scratch::new();
        import(&d.0, 2, json!({(A):title("11")})).unwrap();
        let disabled = json!({"template":"","recipes":{"recipes":{}},
            "status":{"classification":"Unsupported","count":0,"reason":"retired"}});
        let saved = import(&d.0, 2, json!({(A):disabled})).unwrap();
        assert!(saved.data.unwrap()[A].is_empty());
        assert!(inspect_saved(&d.0).unwrap().message.contains("Validated 0"));
    }
}
