//! Only explicit user selections are read. Keep file access and JSON parsing off
//! the UI thread, retain previous results across incomplete writes, and never
//! follow paths, images or links from inside reports.
use super::*;
use std::io::Read;
use std::time::SystemTime;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Stamp(u64, SystemTime);
#[derive(Default, Clone)]
pub(super) struct Feed {
    pub path: Option<PathBuf>,
    pub stamp: Option<Stamp>,
}
impl Feed {
    fn read(&self, force: bool) -> R<Option<(Stamp, Vec<u8>)>> {
        let Some(p) = &self.path else { return Ok(None) };
        if !p.is_absolute()
            || p.to_string_lossy().starts_with(r"\\")
            || !p
                .extension()
                .and_then(|v| v.to_str())
                .is_some_and(|x| x.eq_ignore_ascii_case("json"))
        {
            return Err("Choose a local JSON file.".into());
        }
        let mut options = fs::OpenOptions::new();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // Do not follow a replacement reparse point at the watched path.
            options.custom_flags(0x00200000);
        }
        let f = options
            .open(p)
            .map_err(|_| "Report unavailable. Retrying.")?;
        let stamp = || -> R<Stamp> {
            let m = f.metadata().map_err(|_| "Could not inspect report.")?;
            if !m.is_file() || m.file_type().is_symlink() || m.len() > 16 * 1024 * 1024 {
                return Err("Choose a regular file up to 16 MiB.".into());
            }
            Ok(Stamp(
                m.len(),
                m.modified().map_err(|_| "File time missing.")?,
            ))
        };
        let before = stamp()?;
        if !force && self.stamp.as_ref() == Some(&before) {
            return Ok(None);
        }
        let mut bytes = Vec::new();
        (&f).take(before.0 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| "Report incomplete. Retrying.")?;
        if before != stamp()? || bytes.len() as u64 != before.0 {
            return Err("File is being updated. Retrying.".into());
        }
        Ok(Some((before, bytes)))
    }
}
fn xbox_rows(data: &[u8], id: &str) -> R<crate::data::ParsedReport> {
    let doc: V = serde_json::from_slice(data.strip_prefix(&[239, 187, 191]).unwrap_or(data))
        .map_err(|_| "Invalid Xbox JSON. Retrying.")?;
    let tid = |v: &V| {
        v.as_str()
            .map(str::to_string)
            .or_else(|| v.as_u64().map(|n| n.to_string()))
    };
    let parent_scope = crate::data::report_scope(&doc);
    let doc = if let Some(games) = doc.get("games").and_then(V::as_array) {
        let mut found = games
            .iter()
            .filter(|g| tid(&g["titleId"]).as_deref() == Some(id));
        let game = found
            .next()
            .ok_or("The Xbox collection lacks this title.")?;
        if found.next().is_some() {
            return Err("Duplicate Xbox title in collection.".into());
        }
        game
    } else {
        &doc
    };
    let top = tid(&doc["titleId"]).or_else(|| tid(&doc["Game"]["Id"]));
    if top.as_ref().is_some_and(|v| v != id) {
        return Err("Xbox report title mismatch.".into());
    }

    for page in std::iter::once(doc).chain(doc["pages"].as_array().into_iter().flatten()) {
        for row in page["achievements"].as_array().into_iter().flatten() {
            let row_id = tid(&row["titleId"]).or_else(|| tid(&row["titleAssociations"][0]["id"]));
            if row_id.or_else(|| top.clone()).as_deref() != Some(id) {
                return Err("An Xbox row has no matching title ID.".into());
            }
        }
    }
    let mut rows = crate::data::parse_report(doc, id)?;
    if rows.scope.is_empty() {
        rows.scope = parent_scope
    } else if !parent_scope.is_empty() && parent_scope != rows.scope {
        return Err("The collection and the report identify different players.".into());
    }
    rows.rows.retain(|v| v.1 == "Achievement");
    if rows.is_empty()
        || rows.len() > 5000
        || rows
            .iter()
            .any(|(n, _, v)| n.len() > 2048 || v.len() > 2048)
    {
        return Err("Invalid Xbox achievement list.".into());
    }
    Ok(rows)
}

#[derive(Default)]
pub(super) struct Batch {
    pub left: Option<(Stamp, crate::data::ParsedReport)>,
    pub right: Option<(Stamp, platform::PlatformGame)>,
}
pub(super) fn load(a: &Feed, b: &Feed, id: &str, other: &str, force: bool) -> R<Batch> {
    let mut result = Batch::default();
    if let Some((stamp, bytes)) = a.read(force)? {
        result.left = Some((stamp, xbox_rows(&bytes, id)?))
    }
    if let Some((stamp, bytes)) = b.read(force)? {
        let g = platform::PlatformGame::parse_at(&bytes, b.path.as_deref())?;
        if g.key() != other || g.achievements.is_empty() {
            return Err("Snapshot game, platform or account mismatch.".into());
        }
        result.right = Some((stamp, g));
    }
    Ok(result)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn xbox_reports_reject_wrong_identity_unknown_and_duplicates() {
        let sample = include_bytes!("../../../qa/modern-export.json");
        assert_eq!(xbox_rows(sample, "123456789").unwrap().len(), 1);
        assert!(xbox_rows(sample, "987").is_err());
        assert!(xbox_rows(br#"{"achievements":[{"name":"No identity"}]}"#, "12").is_err());
        assert!(xbox_rows(br#"{"games":[{"titleId":1},{"titleId":1}]}"#, "1").is_err());
        let d=br#"{"games":[{"titleId":"12","report":[["Time","Player statistic","10"],["Medal","Achievement","Locked"]]}]}"#;
        assert_eq!(
            xbox_rows(d, "12").unwrap(),
            vec![(
                "Medal".to_string(),
                "Achievement".to_string(),
                "Locked".to_string()
            )]
        );
    }
    #[test]
    fn follows_replacements_skips_unchanged_files_and_retains_prior_on_partial_write() {
        let folder = std::env::temp_dir().join(format!(
            "lab-watch-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        fs::create_dir(&folder).unwrap();
        let p = folder.join("fixture.json");
        let body = include_bytes!("../../../qa/platform-export.json");
        let g = platform::PlatformGame::parse(body).unwrap();
        fs::write(&p, body).unwrap();
        let mut b = Feed {
            path: Some(p.clone()),
            stamp: None,
        };
        let a = Feed::default();
        assert!(load(&a, &b, "123", "other", false).is_err());
        let data = load(&a, &b, "123", &g.key(), false).unwrap();
        b.stamp = Some(data.right.unwrap().0);
        assert!(load(&a, &b, "123", &g.key(), false)
            .unwrap()
            .right
            .is_none());
        assert!(load(&a, &b, "123", &g.key(), true).unwrap().right.is_some());
        fs::write(&p, b"{").unwrap();
        assert!(load(&a, &b, "123", &g.key(), false).is_err());
        let mut changed = g.clone();
        changed.achievements[0].unlocked = Some(false);
        fs::write(&p, serde_json::to_vec(&changed).unwrap()).unwrap();
        let (_, read) = load(&a, &b, "123", &g.key(), false).unwrap().right.unwrap();
        assert_eq!(read.achievements[0].unlocked, Some(false));
        fs::remove_file(p).unwrap();
        let steam = folder.join("620.json");
        let doc = br#"{"playerstats":{"success":true,"gameName":"A test","steamID":"76561198000000000","achievements":[{"apiname":"GO","achieved":1,"unlocktime":1200}]}}"#;
        fs::write(&steam, doc).unwrap();
        let key = platform::PlatformGame::parse_at(doc, Some(&steam))
            .unwrap()
            .key();
        let feed = Feed {
            path: Some(steam.clone()),
            stamp: None,
        };
        let (_, imported) = load(&a, &feed, "123", &key, false).unwrap().right.unwrap();
        assert_eq!(imported.game_id, "620");
        assert_eq!(imported.achievements[0].unlocked, Some(true));
        fs::remove_file(steam).unwrap();
        fs::remove_dir(folder).unwrap();
    }
}
#[cfg(test)]
#[test]
fn parity_audit_wrong_identity_change() {
    let first=br#"{"titleId":"123","accountId":"A","achievements":[{"id":"1","name":"Jump","progressState":"Locked"}]}"#;
    let next=br#"{"titleId":"123","accountId":"B","achievements":[{"id":"2","name":"Jump","progressState":"Achieved"}]}"#;
    let a = xbox_rows(first, "123").unwrap();
    let b = xbox_rows(next, "123").unwrap();
    let mut state = None;
    assert!(super::update(&mut state, super::xbox_state(&a), "Xbox").is_empty());
    let changes = super::update(&mut state, super::xbox_state(&b), "Xbox");
    println!("OBS mirror file replacement: different account label and achievement ID, same name, change count={}",changes.len());
    assert!(changes.is_empty());
}
#[cfg(test)]
#[test]
fn parity_audit_paged_legacy() {
    let bytes = include_bytes!("../../../qa/legacy-export.json");
    let doc: serde_json::Value = serde_json::from_slice(bytes).unwrap();
    let rows = crate::report(&doc, "123456789").unwrap();
    let watched = xbox_rows(bytes, "123456789");
    println!("OBS legacy report: normal={rows:?} monitor={watched:?}");
    assert!(watched.is_ok() && rows.iter().any(|r| crate::records::earned(&r.2)));
}
#[test]
#[cfg(test)]
fn no_identity_handoff_for_same_achievement_id_in_another_account() {
    let rows = |account: &str, state: &str| {
        let doc = serde_json::json!({"titleId":"12","accountId":account,"achievements":[{"id":"7","name":"Same","progressState":state}]});
        xbox_rows(&serde_json::to_vec(&doc).unwrap(), "12").unwrap()
    };
    let mut before = None;
    for (a, v, n) in [("A", "Locked", 0), ("B", "Earned", 0), ("B", "Locked", 1)] {
        let now = super::xbox_state(&rows(a, v));
        assert_eq!(super::update(&mut before, now, "Xbox").len(), n);
    }
}
