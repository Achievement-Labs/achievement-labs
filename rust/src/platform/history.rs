//! Store a reversible copy per player, platform and game. A refresh and its
//! backup commit atomically, including during multi-file imports.
use super::*;
use rusqlite::OptionalExtension;
use std::time::UNIX_EPOCH;

pub(super) fn seconds(a: &Badge) -> Option<u64> {
    let v = a.unlock_time.as_deref()?;
    v.parse::<u64>()
        .ok()
        .filter(|n| *n > 0 && *n <= 253402300799)
        .or_else(|| {
            crate::xbox::parse_rfc3339_utc(v)?
                .duration_since(UNIX_EPOCH)
                .ok()
                .map(|d| d.as_secs())
        })
}
pub(super) fn time_text(value: &str) -> String {
    value
        .parse::<u64>()
        .ok()
        .and_then(crate::legacy::utc_stamp)
        .map(|s| format!("{} UTC", s.trim_end_matches('Z').replace('T', " ")))
        .unwrap_or_else(|| value.to_owned())
}
pub(super) fn setup(db: &Db) -> R<()> {
    db.conn.execute_batch("
     CREATE TABLE IF NOT EXISTS platform_revisions(k TEXT PRIMARY KEY, body TEXT NOT NULL) WITHOUT ROWID;
     CREATE TRIGGER IF NOT EXISTS platform_before_replacement
     BEFORE UPDATE OF body ON platform_games_v1
     WHEN NEW.body<>OLD.body AND json_array_length(OLD.body,'$.Achievements')>0
     BEGIN
       INSERT INTO platform_revisions(k,body) VALUES(OLD.k,OLD.body)
       ON CONFLICT(k) DO UPDATE SET body=excluded.body;
     END;").map_err(err)
}
fn prior(db: &Db, k: &str) -> R<Option<String>> {
    db.conn
        .query_row("SELECT body FROM platform_revisions WHERE k=?1", [k], |r| {
            r.get(0)
        })
        .optional()
        .map_err(err)
}
pub(crate) fn has_previous(db: &Db, game: &PlatformGame) -> bool {
    db.conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM platform_revisions WHERE k=?1)",
            [game.key()],
            |r| r.get(0),
        )
        .unwrap_or(false)
}
pub(crate) fn undo(db: &Db, game: &PlatformGame) -> R<PlatformGame> {
    let tx = db.conn.unchecked_transaction().map_err(err)?;
    let key = game.key();
    let current = get(db, &key)?;
    if serde_json::to_vec(&current).map_err(err)? != serde_json::to_vec(game).map_err(err)? {
        return Err("Snapshot changed since opening this game. Reopen it first.".into());
    }
    let previous = prior(db, &key)?.ok_or("No earlier snapshot for this player and game.")?;
    let old = PlatformGame::parse(previous.as_bytes())?;
    if old.key() != key || old.achievements.is_empty() {
        return Err("Saved snapshot does not match this game and player.".into());
    }
    put(db, &old)?;
    tx.commit().map_err(err)?;
    Ok(old)
}
pub(crate) fn snapshot_count(db: &Db) -> R<usize> {
    db.conn.query_row("SELECT COUNT(*) FROM platform_games_v1 WHERE json_array_length(body,'$.Achievements')>0",[],|r|r.get(0)).map_err(err)
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Archive {
    current: String,
    #[serde(default)]
    previous: Option<String>,
    #[serde(default)]
    plan: Vec<String>,
}
pub(crate) fn backup_games(db: &Db) -> R<V> {
    super::setup(db)?;
    let mut stmt=db.conn.prepare("SELECT g.k,g.body,r.body FROM platform_games_v1 g LEFT JOIN platform_revisions r ON r.k=g.k WHERE json_array_length(g.body,'$.Achievements')>0 ORDER BY g.k").map_err(err)?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        })
        .map_err(err)?;
    let mut used = 0usize;
    let mut games = Vec::new();
    for row in rows {
        let (key, current, previous) = row.map_err(err)?;
        used += current.len() + previous.as_ref().map_or(0, String::len);
        if used > 60 * 1024 * 1024 || games.len() >= 5000 {
            return Err(
                "Too many platform snapshots for one backup. Export snapshots individually.".into(),
            );
        }
        let raw = db.get(PLAN, &key);
        let plan = if raw.is_empty() {
            vec![]
        } else {
            serde_json::from_str(&raw).map_err(err)?
        };
        games.push(Archive {
            current,
            previous,
            plan,
        });
    }
    serde_json::to_value(games).map_err(err)
}
pub(crate) fn restore_games(db: &Db, data: V) -> R<(usize, usize)> {
    // Called inside the same transaction as the title records.
    super::setup(db)?;
    let rows: Vec<Archive> =
        serde_json::from_value(data).map_err(|_| "Invalid platform backup.")?;
    if rows.len() > 5000 {
        return Err("Too many platform records.".into());
    }
    let mut keys = HashSet::new();
    let (mut added, mut kept) = (0, 0);
    for row in rows {
        let game = PlatformGame::parse(row.current.as_bytes())?;
        let key = game.key();
        if game.achievements.is_empty()
            || !keys.insert(key.clone())
            || row.plan.len() > 20000
            || row
                .plan
                .iter()
                .any(|id| id.is_empty() || id.len() > 4096 || id.chars().any(|c| c.is_control()))
        {
            return Err("Invalid or repeated platform record.".into());
        }
        let previous = if let Some(body) = row.previous {
            let backup = PlatformGame::parse(body.as_bytes())?;
            if backup.key() != key || backup.achievements.is_empty() {
                return Err("Mismatched player or game in prior snapshot.".into());
            }
            Some(serde_json::to_string(&backup).map_err(err)?)
        } else {
            None
        };
        let existing:bool=db.conn.query_row("SELECT EXISTS(SELECT 1 FROM platform_games_v1 WHERE k=?1 AND json_array_length(body,'$.Achievements')>0)",[&key],|r|r.get(0)).map_err(err)?;
        if existing {
            kept += 1;
            continue;
        }
        put(db, &game)?;
        if let Some(s) = previous {
            db.conn
                .execute(
                    "INSERT OR IGNORE INTO platform_revisions(k,body) VALUES(?1,?2)",
                    params![key, s],
                )
                .map_err(err)?;
        }
        if !row.plan.is_empty() && db.get(PLAN, &key).is_empty() {
            db.set(PLAN, &key, &serde_json::to_string(&row.plan).map_err(err)?)?;
        }
        added += 1;
    }
    Ok((added, kept))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn game() -> PlatformGame {
        PlatformGame::parse_at(
            include_bytes!("../../qa/620.json"),
            Some(Path::new("620.json")),
        )
        .unwrap()
    }
    #[test]
    fn history_is_reversible_and_backed_up_with_plan() {
        let db = Db::open(None).unwrap();
        super::super::setup(&db).unwrap();
        let mut g = game();
        put(&db, &g).unwrap();
        g.toggle_plan(&db, "B").unwrap();
        assert!(!has_previous(&db, &g));
        g.achievements[0].unlocked = Some(false);
        put(&db, &g).unwrap();
        put(&db, &g).unwrap();
        assert!(has_previous(&db, &g));
        let copy = records::bundle(&db, None).unwrap();
        let fresh = Db::open(None).unwrap();
        assert_eq!(records::restore(&fresh, copy.clone()).unwrap(), (1, 0));
        assert_eq!(g.plan(&fresh), ["B"]);
        let previous = undo(&fresh, &g).unwrap();
        assert_eq!(previous.achievements[0].unlocked, Some(true));
        assert!(undo(&fresh, &g).is_err());
        assert_eq!(records::restore(&fresh, copy).unwrap(), (0, 1));
        assert_eq!(
            undo(&fresh, &previous).unwrap().achievements[0].unlocked,
            Some(false)
        );
    }
    #[test]
    fn ordering_matches_export_and_unknowns_sort_last() {
        let mut g = game();
        g.achievements[1].global_percent = Some(0.7);
        g.achievements[1].name = "A".into();
        for (sort, expected) in [
            (0, "First"),
            (1, "A"),
            (2, "A"),
            (3, "First"),
            (4, "First"),
            (5, "First"),
            (6, "First"),
            (7, "A"),
            (8, "A"),
        ] {
            let view = g.ordered_rows(0, "", &[], sort);
            assert_eq!(view[0].title.as_str(), expected);
            assert_eq!(sorted_csv_rows(&g, 0, "", &[], sort)[0][4], expected);
        }
        assert_eq!(time_text("99"), "1970-01-01 00:01:39 UTC");
    }
}
