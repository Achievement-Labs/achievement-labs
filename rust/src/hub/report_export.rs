//! Local, per-profile scan checkpoints. They are only export input, never
//! evidence of a current account result. No profile identifier is exported.
use super::*;
use std::collections::{BTreeMap, VecDeque};

fn namespace(scope: &str) -> R<String> {
    if scope.len() != 64 || !scope.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Sign in before starting an export scan.".into());
    }
    Ok(format!("scan-report-v1/{scope}"))
}

fn signature(g: &Game) -> V {
    json!([
        g.id,
        g.completed,
        g.total,
        g.score,
        g.progress_known,
        g.last_played
    ])
}
fn saved_game(db: &Db, scope: &str, g: &Game) -> R<Option<V>> {
    let raw = db.get(&namespace(scope)?, &g.id);
    if raw.is_empty() {
        return Ok(None);
    }
    let Ok(v) = serde_json::from_str::<V>(&raw) else {
        return Ok(None);
    };
    let item = &v["game"];
    if v["stamp"] != signature(g)
        || item["titleId"] != g.id
        || item["identityScope"] != scope
        || parse_report(item, &g.id).is_err()
    {
        return Ok(None);
    }
    Ok(Some(item.clone()))
}
fn checkpoint(db: &Db, scope: &str, g: &Game, item: V) -> R<()> {
    let key = namespace(scope)?;
    if item["titleId"] != g.id || item["identityScope"] != scope {
        return Err("The export game or profile has changed. Scan stopped.".into());
    }
    parse_report(&item, &g.id)?;
    let raw = serde_json::to_string(&json!({"stamp":signature(g),"game":item})).map_err(err)?;
    if raw.len() > 16 * 1024 * 1024 {
        return Err("Individual report exceeds 16 MiB.".into());
    }
    db.set(&key, &g.id, &raw)?;
    db.conn
        .execute(
            "DELETE FROM items WHERE k=?1 AND id=?2",
            rusqlite::params![error_key(scope)?, g.id],
        )
        .map_err(err)?;
    Ok(())
}
fn clear(db: &Db, scope: &str) -> R<()> {
    db.conn
        .execute("DELETE FROM items WHERE k=?1", [namespace(scope)?])
        .map_err(err)?;
    Ok(())
}
impl Hub {
    pub(super) fn export_scope(&self) -> String {
        self.session
            .as_ref()
            .map(|s| report_scope(&json!({"xuid":s.xuid()})))
            .unwrap_or_default()
    }
    pub(super) fn export_achievements(&self, id: &str, rows: &Facts) -> Vec<V> {
        let details = self.awards.get(id).filter(|a| a.len() == rows.len());
        rows.iter().enumerate().map(|(i,(n,d,v))|
            json!({"id":details.map(|items|&items[i].id),"points":details.map(|items|items[i].points),"details":details.map(|items|&items[i].caption),"name":n,"description":d,"progressState":v,"titleId":id})
        ).collect()
    }
    fn export_game(&self, id: &str, scope: &str) -> Option<V> {
        let rows = self
            .reports
            .get(&(id.to_owned(), 0))
            .filter(|rows| !rows.is_empty())?;
        Some(
            json!({"titleId":id,"identityScope":scope,"achievements":self.export_achievements(id,rows)}),
        )
    }
}
impl App {
    pub(super) fn prepare_export(
        &mut self,
        pending: &mut VecDeque<(u32, bool)>,
        fresh: bool,
    ) -> R<bool> {
        let scope = self.hub.export_scope();
        let key = namespace(&scope)?;
        let prior = self.hub.export_reset.take();
        if fresh
            && !self.db.keys(&key).is_empty()
            && !prior
                .is_some_and(|(owner, at)| owner == scope && at.elapsed() < Duration::from_secs(8))
        {
            self.hub.export_reset = Some((scope, Instant::now()));
            return Ok(false);
        }
        let tx = self.db.conn.unchecked_transaction().map_err(err)?;
        if fresh {
            clear(&self.db, &scope)?;
            self.db
                .conn
                .execute("DELETE FROM items WHERE k=?1", [error_key(&scope)?])
                .map_err(err)?;
        }
        let mut done = HashSet::new();
        for g in &self.hub.titles {
            if let Some(item) = self.hub.export_game(&g.id, &scope) {
                checkpoint(&self.db, &scope, g, item)?;
            } else if saved_game(&self.db, &scope, g)?.is_some() {
                done.insert(g.id.clone());
            }
        }
        pending.retain(|(id, _)| !done.contains(&id.to_string()));
        tx.commit().map_err(err)?;
        Ok(true)
    }
    pub(super) fn checkpoint_export(&self, id: &str) -> R<()> {
        let scope = self.hub.export_scope();
        if let Some(g) = self.hub.titles.iter().find(|g| g.id == id) {
            if let Some(item) = self.hub.export_game(id, &scope) {
                checkpoint(&self.db, &scope, g, item)?;
            }
        }
        Ok(())
    }
    pub(crate) fn save_loaded_reports(&self, resume: bool) -> R<String> {
        let scope = self.hub.export_scope();
        let mut games = BTreeMap::new();
        let mut resumed = 0;
        if resume {
            for g in &self.hub.titles {
                if let Some(item) = self.hub.export_game(&g.id, &scope) {
                    games.insert(g.id.clone(), item);
                } else if !self.hub.empty_titles.contains(&g.id) {
                    if let Some(item) = saved_game(&self.db, &scope, g)? {
                        games.insert(g.id.clone(), item);
                        resumed += 1;
                    }
                }
            }
        } else {
            for (id, tab) in self.hub.reports.keys() {
                if *tab == 0 {
                    if let Some(item) = self.hub.export_game(id, &scope) {
                        games.insert(id.clone(), item);
                    }
                }
            }
        }
        if games.is_empty() {
            return Err("No Xbox achievement reports loaded yet.".into());
        }
        let n = games.len();
        let doc = json!({"games":games.into_values().collect::<Vec<_>>(),"scope":"loaded Xbox reports only",
            "identityScope":scope,"loaded":n,"library":self.hub.titles.len()});
        if serde_json::to_vec_pretty(&doc).map_err(err)?.len() > 64 * 1024 * 1024 {
            return Err(
                "Export exceeds the 64 MiB import limit. Save individual reports instead.".into(),
            );
        }
        let saved = export(doc, "achievement-reports.json")?;
        if saved.is_empty() {
            return Ok(if resume {
                "Save cancelled. Resume export to retry.".into()
            } else {
                String::new()
            });
        }
        if resume {
            clear(&self.db, &scope)?;
            return Ok(format!(
                "Saved {n} reports, including {resumed} from an earlier scan."
            ));
        }
        Ok(format!("Saved {n} achievement reports."))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn export_checkpoint_cannot_cross_profiles_or_stale_progress() {
        let db = Db::open(None).unwrap();
        let mut g = Game {
            id: "42".into(),
            ..Default::default()
        };
        let a = report_scope(&json!({"xuid":"first"}));
        let b = report_scope(&json!({"xuid":"second"}));
        let item = json!({"titleId":"42","identityScope":a,"achievements":[{"id":"7","name":"First","progressState":"Locked"}]});
        checkpoint(&db, &a, &g, item.clone()).unwrap();
        assert_eq!(saved_game(&db, &a, &g).unwrap(), Some(item.clone()));
        assert!(saved_game(&db, &b, &g).unwrap().is_none());
        assert!(checkpoint(&db, &b, &g, item).is_err());
        assert!(records::bundle(&db, None).unwrap()["records"]
            .as_array()
            .unwrap()
            .is_empty());
        g.completed = 1;
        assert!(saved_game(&db, &a, &g).unwrap().is_none());
        clear(&db, &a).unwrap();
        assert!(db.keys(&namespace(&a).unwrap()).is_empty());
    }
}

// Folder exports never send requests or consume scan checkpoints. Failure
// categories are local and fixed. Never persist or export raw service errors.
fn error_key(scope: &str) -> R<String> {
    namespace(scope)?;
    Ok(format!("scan-errors-v1/{scope}"))
}

impl App {
    pub(super) fn note_export_failure(&self, id: u32, kind: &'static str) -> R<()> {
        self.db
            .set(&error_key(&self.hub.export_scope())?, &id.to_string(), kind)
    }

    pub(crate) fn report_folder(&self) -> R<String> {
        let scope = self.hub.export_scope();
        let mut games = BTreeMap::<&str, Option<&Game>>::new();
        for g in &self.hub.titles {
            games.insert(&g.id, Some(g));
        }
        for (id, tab) in self.hub.reports.keys() {
            if *tab == 0 {
                games.entry(id).or_default();
            }
        }
        if games.is_empty() {
            return Err("Load a game or library before exporting.".into());
        }
        let Some(parent) = rfd::FileDialog::new()
            .set_title("Choose where to create a new reports folder")
            .pick_folder()
        else {
            return Ok(String::new());
        };
        let mut out = Folder::start(&parent).map_err(err)?;
        let key = error_key(&scope).ok();
        for (id, g) in games {
            let name = g.map(|v| v.name.as_str()).unwrap_or_default();
            let mut item = self.hub.export_game(id, &scope);
            if item.is_none() && key.is_some() && !self.hub.empty_titles.contains(id) {
                if let Some(game) = g {
                    item = saved_game(&self.db, &scope, game)?;
                }
            }
            let issue = if item.is_none() {
                if self.hub.empty_titles.contains(id) {
                    "empty".into()
                } else {
                    key.as_ref().map(|k| self.db.get(k, id)).unwrap_or_default()
                }
            } else {
                String::new()
            };
            out.add(id, name, item.as_ref(), &scope, &issue)
                .map_err(err)?;
        }
        out.finish().map_err(err)
    }
}

use std::io::{self, BufWriter, Write};
fn csv_line(w: &mut impl Write, fields: &[&str]) -> io::Result<()> {
    for (i, s) in fields.iter().enumerate() {
        if i != 0 {
            w.write_all(b",")?;
        }
        w.write_all(b"\"")?;
        // Quoting alone does not stop spreadsheet formula evaluation.
        let s: String = s
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        if s.trim_start_matches(|c: char| {
            c.is_whitespace() || matches!(c, '\u{feff}' | '\u{200b}'..='\u{200f}')
        })
        .starts_with(['=', '+', '-', '@', '＝', '＋', '－', '＠'])
        {
            w.write_all(b"'")?;
        }
        w.write_all(s.replace('"', "\"\"").as_bytes())?;
        w.write_all(b"\"")?;
    }
    w.write_all(b"\r\n")
}
struct Folder {
    root: PathBuf,
    csv: BufWriter<fs::File>,
    issues: BufWriter<fs::File>,
    written: usize,
    skipped: usize,
}
impl Folder {
    fn start(parent: &Path) -> io::Result<Self> {
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let mut index = 0;
        let root = loop {
            let path = parent.join(format!("Achievement reports {timestamp}-{index}"));
            match fs::create_dir(&path) {
                Ok(()) => break path,
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists && index < 999 => index += 1,
                Err(e) => return Err(e),
            }
        };
        fs::create_dir(root.join("games"))?;
        fs::create_dir(root.join("debug"))?;
        let mut csv = BufWriter::new(fs::File::create_new(root.join("achievements.csv"))?);
        let mut issues = BufWriter::new(fs::File::create_new(
            root.join("debug").join("scan-errors.csv"),
        )?);
        csv.write_all(b"\xef\xbb\xbf")?;
        issues.write_all(b"\xef\xbb\xbf")?;
        csv_line(
            &mut csv,
            &[
                "Title ID",
                "Game",
                "Achievement ID",
                "Achievement",
                "Description",
                "Progress",
                "Points",
                "Details",
            ],
        )?;
        csv_line(&mut issues, &["Title ID", "Game", "Reason"])?;
        Ok(Self {
            root,
            csv,
            issues,
            written: 0,
            skipped: 0,
        })
    }
    fn skip(&mut self, id: &str, name: &str, reason: &str) -> io::Result<()> {
        csv_line(&mut self.issues, &[id, name, reason])?;
        self.skipped += 1;
        Ok(())
    }
    fn add(
        &mut self,
        id: &str,
        name: &str,
        item: Option<&V>,
        scope: &str,
        issue: &str,
    ) -> io::Result<()> {
        let Ok(title) = valid_id(id) else {
            return self.skip(id, name, "Invalid title ID");
        };
        if title.to_string() != id {
            return self.skip(id, name, "Invalid title ID");
        }
        let Some(item) = item else {
            return self.skip(
                id,
                name,
                match issue {
                    "empty" => "No achievements returned",
                    "auth" => "Sign-in expired during scan",
                    "read" => "Could not read achievements. Retry the scan",
                    "cancel" => "Scan cancelled",
                    _ => "No report loaded or checkpoint available",
                },
            );
        };
        if item["titleId"] != id
            || item["identityScope"] != scope
            || parse_report(item, id).is_err()
        {
            return self.skip(id, name, "Invalid or mismatched report");
        }
        let Some(rows) = item["achievements"].as_array().filter(|a| !a.is_empty()) else {
            return self.skip(id, name, "No achievement rows");
        };
        // Whitelist the specific fields even for local checkpoint JSON.
        let mut clean = Vec::with_capacity(rows.len());
        for a in rows {
            clean.push(
                json!({"titleId":id,"id":a["id"].as_str(),"name":a["name"].as_str(),
                "description":a["description"].as_str(),"progressState":a["progressState"].as_str(),
                "points":a["points"].as_u64(),"details":a["details"].as_str()}),
            );
        }
        let doc = json!({"titleId":id,"name":name,"identityScope":scope,"achievements":clean});
        let bytes = serde_json::to_vec(&doc).map_err(io::Error::other)?;
        if bytes.len() > 16 * 1024 * 1024 || parse_report(&doc, id).is_err() {
            return self.skip(id, name, "Invalid or oversized report");
        }
        let path = self.root.join("games").join(format!("{title}.json"));
        let Ok(mut f) = fs::File::create_new(path) else {
            return self.skip(id, name, "Could not create game file");
        };
        if let Err(e) = f.write_all(&bytes).and_then(|_| f.flush()) {
            self.skip(id, name, "Could not finish game file")?;
            self.issues.flush()?;
            return Err(e);
        }
        for a in clean {
            let points = a["points"]
                .as_u64()
                .map(|v| v.to_string())
                .unwrap_or_default();
            let field = |k: &str| a[k].as_str().unwrap_or_default();
            csv_line(
                &mut self.csv,
                &[
                    id,
                    name,
                    field("id"),
                    field("name"),
                    field("description"),
                    field("progressState"),
                    &points,
                    field("details"),
                ],
            )?;
        }
        self.written += 1;
        Ok(())
    }
    fn finish(mut self) -> io::Result<String> {
        self.issues.flush()?;
        self.csv.flush()?;
        Ok(format!(
            "Saved {} reports. {} skipped. See debug/scan-errors.csv in {}.",
            self.written,
            self.skipped,
            self.root.file_name().unwrap_or_default().to_string_lossy()
        ))
    }
}

#[cfg(test)]
mod folder_tests {
    use super::*;
    #[test]
    fn folder_keeps_ids_escapes_cells_and_reports_missing_titles() {
        let path = std::env::temp_dir();
        let mut folder = Folder::start(&path).unwrap();
        let root = folder.root.clone();
        let mut another = Folder::start(&path).unwrap();
        assert_ne!(root, another.root);
        let scope = report_scope(&json!({"xuid":"fixture"}));
        let item = json!({"titleId":"123","identityScope":scope,"token":"secret-marker","achievements":[{"name":"=SUM(2,3)","description":"quote \" and\nnewline","progressState":"Locked","id":"7","points":10,"details":"Secret","key":"secret-marker"}]});
        folder
            .add("123", "\t+formula", Some(&item), &scope, "")
            .unwrap();
        folder
            .add("123", "duplicate", Some(&item), &scope, "")
            .unwrap();
        folder
            .add("../bad", "@formula", None, &scope, "secret-marker")
            .unwrap();
        folder.add("456", "-formula", None, &scope, "read").unwrap();
        folder
            .add("457", "Normal", None, &scope, "secret-marker")
            .unwrap();
        folder
            .add(
                "458",
                "Wrong profile",
                Some(&json!({"titleId":"458","identityScope":"wrong"})),
                &scope,
                "",
            )
            .unwrap();
        assert_eq!((folder.written, folder.skipped), (1, 5));
        folder.finish().unwrap();
        let raw = fs::read_to_string(root.join("games/123.json")).unwrap();
        let doc: V = serde_json::from_str(&raw).unwrap();
        assert_eq!(doc["name"], "\t+formula");
        let result = parse_report(&doc, "123").unwrap();
        assert_eq!(result.ids, ["7"]);
        assert_eq!(result.scope, scope);
        assert_eq!(doc["achievements"][0]["points"], 10);
        let csv = fs::read_to_string(root.join("achievements.csv")).unwrap();
        assert_eq!(csv.lines().count(), 2);
        assert!(csv.contains("\"'=SUM(2,3)\"") && csv.contains("\"' +formula\""));
        assert!(csv.contains("quote \"\" and newline"));
        let errors = fs::read_to_string(root.join("debug/scan-errors.csv")).unwrap();
        assert_eq!(errors.lines().count(), 6);
        assert!(
            errors.contains("Could not read achievements")
                && errors.contains("'@formula")
                && errors.contains("'-formula")
        );
        assert!(![raw, csv, errors]
            .iter()
            .any(|s| s.contains("secret-marker")));
        another
            .add("123", "New game", Some(&item), &scope, "")
            .unwrap();
        let other = another.root.clone();
        another.finish().unwrap();
        assert_ne!(
            fs::read(root.join("games/123.json")).unwrap(),
            fs::read(other.join("games/123.json")).unwrap()
        );
        for dir in [root, other] {
            assert!(dir.parent() == Some(path.as_path()));
            fs::remove_dir_all(dir).unwrap();
        }
    }
}
