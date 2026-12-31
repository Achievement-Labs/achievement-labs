use super::*;
use std::collections::BTreeMap;

pub fn earned(v: &str) -> bool {
    matches!(
        v.to_ascii_lowercase().as_str(),
        "earned" | "achieved" | "unlocked" | "true"
    )
}
pub fn locked(v: &str) -> bool {
    matches!(
        v.to_ascii_lowercase().as_str(),
        "locked" | "notstarted" | "inprogress" | "false"
    ) || v.contains(" / ")
}
pub fn breakdown(definitions: &Facts, imported: &Facts) -> Facts {
    let mut names = HashMap::<String, usize>::new();
    for (name, _, _) in definitions {
        *names.entry(name.trim().to_lowercase()).or_default() += 1;
    }
    let mut rows = HashMap::new();
    for (n, k, v) in imported {
        if k == "Achievement" {
            let key = n.trim().to_lowercase();
            if rows.insert(key.clone(), Some(v)).is_some() {
                rows.insert(key, None);
            }
        }
    }
    let mut groups = BTreeMap::<String, (usize, usize, usize)>::new();
    for (n, group, _) in definitions {
        let name = n.trim().to_lowercase();
        let k = if group.trim().is_empty() {
            "Base game"
        } else {
            group
        };
        let item = groups.entry(k.to_owned()).or_default();
        item.2 += 1;
        if names[&name] != 1 {
            continue;
        }
        if let Some(Some(state)) = rows.get(&name) {
            if earned(state) {
                item.0 += 1;
                item.1 += 1
            } else if locked(state) {
                item.1 += 1
            }
        }
    }
    let mut out: Facts = groups
        .into_iter()
        .map(|(name, (done, known, n))| {
            let status = if known == 0 {
                "No verified progress".into()
            } else if known < n {
                format!("{} unverified", n - known)
            } else if done == n {
                "Complete".into()
            } else {
                format!("{} remaining", n - done)
            };
            (
                name,
                format!("{n} definitions   ·   {status}"),
                if known == 0 {
                    "—".into()
                } else {
                    format!("{done} / {n} earned")
                },
            )
        })
        .collect();
    out.sort_by_key(|r| !r.0.eq_ignore_ascii_case("base game"));
    out
}
#[derive(Default)]
pub struct Merge {
    pub changes: Facts,
    pub next: Vec<Game>,
    pub matched: usize,
    pub skipped: usize,
    pub added: usize,
}
pub fn merge(base: &[Game], incoming: &[Game]) -> Merge {
    let mut m = Merge {
        next: base.to_owned(),
        ..Default::default()
    };
    let pos: HashMap<_, _> = base
        .iter()
        .enumerate()
        .map(|(i, g)| (g.id.as_str(), i))
        .collect();
    for new in incoming {
        if !new.progress_known || new.total > 0 && new.completed > new.total {
            m.skipped += 1;
            continue;
        }
        if let Some(&i) = pos.get(new.id.as_str()) {
            let old = &base[i];
            m.matched += 1;
            // Do not reduce a player's saved progress when an export is partial or older.
            if old.progress_known && (new.completed < old.completed || new.score < old.score) {
                m.skipped += 1;
                continue;
            }
            let total = new.total.max(old.total);
            let name = old.name.clone();
            if total > 0 && new.completed > total {
                m.skipped += 1;
                continue;
            }
            if old.progress_known
                && old.completed == new.completed
                && old.score == new.score
                && old.total == total
            {
                continue;
            }
            let g = &mut m.next[i];
            g.completed = new.completed;
            g.score = new.score;
            g.total = total;
            g.progress_known = true;
            let previous = if old.progress_known {
                format!("{} earned · {} G", old.completed, old.score)
            } else {
                "No recorded progress".into()
            };
            m.changes.push((
                name,
                format!("{previous}  →  {} earned · {} G", new.completed, new.score),
                "Update".into(),
            ));
        } else {
            m.next.push(new.clone());
            m.added += 1;
            m.changes.push((
                new.name.clone(),
                format!("{} earned · {} G", new.completed, new.score),
                "New".into(),
            ));
        }
    }
    m
}
const KEYS: [&str; 11] = [
    "star",
    "tracker",
    "note",
    "report",
    "previous",
    "goals-v4",
    "local-stat-values-v1",
    "discovered-stats-v1",
    "report-ids-v1",
    "mirror-links-v1",
    "mirror-pair-v1",
];
fn platform_digest(s:&str)->bool{
    s.len()==64 && s.bytes().all(|c|c.is_ascii_digit()||matches!(c,b'a'..=b'f'))
}
fn valid_key(k:&str,id:&str)->bool{
    let title=|s:&str|s.parse::<u32>().is_ok_and(|n|n>0 && n.to_string()==s);
    if k!="mirror-links-v1"{return title(id);}
    let Some((length,ids))=id.split_once(':') else{return false};
    let Some((title_id,platform))=ids.split_once(':') else{return false};
    length==title_id.len().to_string() && title(title_id) && platform_digest(platform)
}
fn valid_links(data:&str)->bool{
    fn identity(s:&str)->bool{
        if s.is_empty() || s.len()>16384{return false}
        let Some(tail)=s.strip_prefix("\u{1f}v2/") else{return !s.chars().any(char::is_control)};
        if tail=="ignored"{return true}
        let mut fields=tail.splitn(3,'/');
        let Some(scope)=fields.next() else{return false};
        (scope.is_empty()||platform_digest(scope))
            && matches!(fields.next(),Some("name"|"id"))
            && fields.next().is_some_and(|v|!v.is_empty() && !v.chars().any(char::is_control))
    }
    serde_json::from_str::<Vec<(String,String)>>(data).is_ok_and(|pairs|pairs.len()<=50000 &&
        pairs.iter().all(|(l,r)|identity(l)&&identity(r)))
}
type Item = (String, String, String);
pub fn bundle(db: &Db, selected: Option<&HashSet<String>>) -> R<V> {
    let mut q = db
        .conn
        .prepare("SELECT k,id,v FROM items ORDER BY k,id")
        .map_err(err)?;
    let items = q
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .map_err(err)?;
    let mut out = vec![];
    let mut bytes = 0;
    for item in items {
        let (k, id, v) = item.map_err(err)?;
        if !KEYS.contains(&k.as_str()) || selected.is_some_and(|s| !s.contains(&id) || k.starts_with("mirror-")) {
            continue;
        }
        bytes += k.len() + id.len() + v.len();
        if bytes > 48 * 1024 * 1024 {
            return Err("This backup is too large. Export a smaller tracker list.".into());
        }
        out.push((k, id, v))
    }
    drop(q);
    let platforms = if selected.is_none() {
        platform::backup_games(db)?
    } else {
        json!([])
    };
    let expected = out.len() + platforms.as_array().map_or(0, Vec::len);
    let data = json!({"format":"Achievement Labs Native / 2","records":out,"platforms":platforms});
    drop(out);
    drop(platforms);
    if serde_json::to_vec_pretty(&data).map_err(err)?.len() > 64 * 1024 * 1024 {
        return Err("Export exceeds 64 MiB.".into());
    }
    // Validate the actual restore path, including relationships across record
    // types. Never offer an export which would lose data in an empty profile.
    let probe = Db::open(None)?;
    let (saved, skipped) = restore_from(&probe, &data)
        .map_err(|why| format!("Backup failed its restore check. {why}"))?;
    if saved != expected || skipped != 0 {
        return Err(
            "Backup failed its restore check. Some records lack their source report.".into(),
        );
    }
    Ok(data)
}
pub fn restore(db: &Db, v: V) -> R<(usize, usize)> {
    restore_from(db, &v)
}
fn restore_from(db: &Db, v: &V) -> R<(usize, usize)> {
    let v2 = v["format"] == "Achievement Labs Native / 2";
    if !v2 && v["format"] != "Achievement Labs Native / 1" {
        return Err("Choose a Native backup or tracked report bundle.".into());
    }
    let items: Vec<Item> =
        serde_json::from_value(v["records"].clone()).map_err(|_| "Invalid backup entries.")?;
    if items.len() > 120000 {
        return Err("Too many entries.".into());
    }
    let tx = db.conn.unchecked_transaction().map_err(err)?;
    let mut count = 0;
    let mut skip = 0;
    let mut seen = HashSet::new();
    let mut inserted_reports = HashSet::new();
    let mut items = items;
    items.sort_by_key(|(k, _, _)| k == "report-ids-v1");
    for (k, id, data) in items {
        if !KEYS.contains(&k.as_str())
            || !valid_key(&k,&id)
            || data.is_empty()
            || data.len() > 4000000
            || !seen.insert((k.clone(), id.clone()))
        {
            return Err("Unexpected field in backup. Nothing was imported.".into());
        }
        let valid = match k.as_str() {
            "mirror-pair-v1" => v2 && platform_digest(&data),
            "mirror-links-v1" => v2 && valid_links(&data),
            "report-ids-v1" => v2 && crate::data::valid_report_ids(&data),
            "local-stat-values-v1" => {
                v2 && serde_json::from_str::<BTreeMap<String, String>>(&data).is_ok_and(|values| {
                    values.len() <= 10000
                        && values.iter().all(|(name, val)| {
                            !name.trim().is_empty()
                                && name.len() <= 2048
                                && !name.chars().any(char::is_control)
                                && val.len() <= 2048
                                && !val.chars().any(char::is_control)
                        })
                })
            }
            "discovered-stats-v1" => {
                v2 && serde_json::from_str::<Vec<String>>(&data).is_ok_and(|names| {
                    names.len() <= 5000
                        && names.iter().all(|n| {
                            !n.trim().is_empty()
                                && n.len() <= 96
                                && !n.chars().any(char::is_control)
                        })
                })
            }
            "star" => data.len() < 30,
            "note" => data.len() <= 131072,
            "tracker" => data.len() <= 4096,
            "goals-v4" => serde_json::from_str::<Facts>(&data).is_ok_and(|v| {
                v.len() <= 5000
                    && v.iter()
                        .all(|(n, _, s)| !n.is_empty() && (s == "Done" || s == "To do"))
            }),
            _ => serde_json::from_str::<Facts>(&data).is_ok_and(|v| {
                v.len() <= 10000
                    && v.iter()
                        .all(|(_, kind, _)| kind == "Achievement" || kind == "Player statistic")
            }),
        };
        if !valid {
            return Err("Backup contains invalid items. Nothing was imported.".into());
        }
        if !db.get(&k, &id).is_empty()
            || k == "previous"
                && !db.get("report", &id).is_empty()
                && !inserted_reports.contains(&id)
            || k == "report-ids-v1" && !inserted_reports.contains(&id)
        {
            skip += 1;
            continue;
        }
        db.set(&k, &id, &data)?;
        if k=="report-ids-v1" {
            let rows:Facts=serde_json::from_str(&db.get("report",&id)).map_err(err)?;
            if rows.iter().any(|r|r.1=="Achievement") && data::saved_identity(db,&id,&rows).1.is_empty(){
                return Err("The backup achievement IDs do not match their report.".into());
            }
        }
        if k == "report" {
            inserted_reports.insert(id);
        }
        count += 1;
    }
    if v2 {
        let (new, existing) = platform::restore_games(db, v["platforms"].clone())?;
        count += new;
        skip += existing;
    }
    tx.commit().map_err(err)?;
    Ok((count, skip))
}
pub fn goals(db: &Db, id: &str) -> Facts {
    serde_json::from_str(&db.get("goals-v4", id)).unwrap_or_default()
}
#[test]
fn v2_restores_stats_and_rolls_back_invalid_platform_data() {
    let src = Db::open(None).unwrap();
    src.set("local-stat-values-v1", "32", r#"{"wins":"42"}"#)
        .unwrap();
    src.set("discovered-stats-v1", "32", r#"["wins"]"#).unwrap();
    let b = bundle(&src, None).unwrap();
    let dst = Db::open(None).unwrap();
    let mut bad = b.clone();
    bad["platforms"] = json!([{"current":"{}"}]);
    assert!(restore(&dst, bad).is_err());
    assert!(dst.get("local-stat-values-v1", "32").is_empty());
    assert_eq!(restore(&dst, b.clone()).unwrap(), (2, 0));
    assert_eq!(workspace::saved(&dst, "32"), ["wins"]);
    assert_eq!(dst.get("local-stat-values-v1", "32"), r#"{"wins":"42"}"#);
    assert_eq!(restore(&dst, b).unwrap(), (0, 2));
    assert_eq!(
        restore(
            &dst,
            json!({"format":"Achievement Labs Native / 1","records":[["note","55","old"]]})
        )
        .unwrap(),
        (1, 0)
    );
}
pub fn set_goals(db: &Db, id: &str, goals: &Facts) -> R<()> {
    if id.parse::<u32>().unwrap_or_default() == 0 {
        return Err("Select a title first.".into());
    }
    if goals.len() > 5000 {
        return Err("This checklist has reached 5,000 goals.".into());
    }
    if goals.is_empty() {
        return db.set("goals-v4", id, "");
    }
    let v = serde_json::to_string(goals).map_err(err)?;
    if v.len() > 4000000 {
        return Err("Checklist too large.".into());
    }
    db.set("goals-v4", id, &v)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn full_backup_restores_scoped_mirror_decisions_without_overwriting_newer_pins() {
        let db=Db::open(None).unwrap();
        let report=parse_report(&json!({"titleId":"42","xuid":"demo","achievements":[{"id":"7","name":"First"}]}),"42").unwrap();
        db.import_report("42",&report).unwrap();
        let platform="a".repeat(64);
        let key=format!("2:42:{platform}");
        let token=format!("\u{1f}v2/{}/id/7",report.scope);
        let pairs=json!([[token,"\u{1f}v2//id/8"],["Bonus","\u{1f}v2/ignored"]]).to_string();
        db.set("mirror-links-v1",&key,&pairs).unwrap();
        db.set("mirror-pair-v1","42",&platform).unwrap();
        let full=bundle(&db,None).unwrap();
        let target=Db::open(None).unwrap();
        assert_eq!(restore(&target,full.clone()).unwrap(),(4,0));
        assert_eq!(target.get("mirror-links-v1",&key),pairs);
        assert_eq!(target.get("mirror-pair-v1","42"),platform);
        assert_eq!(saved_identity(&target,"42",&report.rows),(report.scope,vec!["7".to_string()]));
        target.set("mirror-pair-v1","42",&"b".repeat(64)).unwrap();
        assert_eq!(restore(&target,full.clone()).unwrap(),(0,4));
        assert_eq!(target.get("mirror-pair-v1","42"),"b".repeat(64));
        let subset=bundle(&db,Some(&HashSet::from(["42".into()]))).unwrap();
        assert!(!subset.to_string().contains("mirror-"));
        let mut bad=full;
        bad["records"].as_array_mut().unwrap().push(json!(["mirror-links-v1","2:77:bad",pairs]));
        let fresh=Db::open(None).unwrap();
        assert!(restore(&fresh,bad).is_err());
        assert!(fresh.get("report","42").is_empty());
        assert!(fresh.get("mirror-links-v1",&key).is_empty());
    }
    #[test]
    fn merging_history_preserves_library_and_prevents_regressions() {
        let base = demo();
        let mut update = base.clone();
        update[0].completed += 1;
        update[0].total = 0;
        update[1].score = 0;
        update.pop();
        let mut extra = base[0].clone();
        extra.id = "99".into();
        update.push(extra);
        let m = merge(&base, &update);
        assert_eq!(m.next.len(), base.len() + 1);
        assert_eq!(m.next[0].completed, base[0].completed + 1);
        assert_eq!(m.next[1].score, base[1].score);
        assert_eq!(m.next[0].total, base[0].total);
        assert_eq!(m.added, 1);
        assert_eq!(m.skipped, 1);
        assert_eq!(m.changes.len(), 2);
        let fresh = checked(&library_copy(&m.next).unwrap()).unwrap();
        assert_eq!(fresh.len(), m.next.len());
    }
    #[test]
    fn backup_refuses_unrestorable_rows_without_changing_originals() {
        let src = Db::open(None).unwrap();
        let oversized = "x".repeat(131073);
        src.set("note", "12", &oversized).unwrap();
        src.set("note", "13", "Good").unwrap();
        assert!(bundle(&src, None).unwrap_err().contains("restore check"));
        assert_eq!(src.get("note", "12"), oversized);
        let subset = bundle(&src, Some(&HashSet::from(["13".into()]))).unwrap();
        let fresh = Db::open(None).unwrap();
        assert_eq!(restore(&fresh, subset).unwrap(), (1, 0));
        assert_eq!(fresh.get("note", "13"), "Good");
        assert!(fresh.get("note", "12").is_empty());
        src.set("note", "12", "").unwrap();
        src.set("previous", "13", &"x".repeat(4_000_001)).unwrap();
        assert!(bundle(&src, None).unwrap_err().contains("restore check"));
    }
    #[test]
    fn bundle_rolls_back_and_excludes_preferences() {
        let src = Db::open(None).unwrap();
        src.set("note", "12", "A game note").unwrap();
        src.set("pref", "xbox-client", "omitted").unwrap();
        src.set("star", "12", "yes").unwrap();
        let data = bundle(&src, None).unwrap();
        assert!(!data.to_string().contains("omitted"));
        let dest = Db::open(None).unwrap();
        let mut bad = data.clone();
        bad["records"]
            .as_array_mut()
            .unwrap()
            .push(json!(["pref", "12", "a"]));
        assert!(restore(&dest, bad).is_err());
        assert!(dest.get("note", "12").is_empty());
        dest.set("note", "12", "Newer note").unwrap();
        assert_eq!(restore(&dest, data).unwrap(), (1, 1));
        assert_eq!(dest.get("note", "12"), "Newer note");
    }
    #[test]
    fn partial_expansion_never_appears_complete() {
        let f = |name: &str, pack: &str, status: &str| {
            (name.to_string(), pack.to_string(), status.to_string())
        };
        let defs = vec![f("A", "Pack", "1"), f("B", "Pack", "2")];
        let r = breakdown(&defs, &vec![f("a", "Achievement", "Achieved")]);
        assert!(r[0].1.contains("unverified"));
        assert_eq!(r[0].2, "1 / 2 earned");
    }
}
