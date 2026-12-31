//! Offline Steam GetPlayerAchievements responses. Only import recognized
//! achievement fields. No file paths or raw player IDs are saved.
use super::*;

#[derive(Deserialize)]
struct Report {
    #[serde(default, alias = "appId", alias = "appID")]
    appid: Option<V>,
    playerstats: Stats,
}
#[derive(Deserialize)]
struct Stats {
    #[serde(default, alias = "appId", alias = "appID")]
    appid: Option<V>,
    #[serde(default, alias = "steamId", alias = "steamID")]
    steamid: Option<V>,
    #[serde(default, rename = "gameName")]
    name: Option<String>,
    success: Option<bool>,
    achievements: Option<Vec<Row>>,
}
#[derive(Deserialize)]
struct Row {
    apiname: String,
    achieved: V,
    unlocktime: Option<u64>,
    name: Option<String>,
    description: Option<String>,
}

fn number(v: &V) -> Option<u64> {
    v.as_u64()
        .or_else(|| {
            let s = v.as_str()?;
            s.bytes()
                .all(|b| b.is_ascii_digit())
                .then(|| s.parse().ok())
                .flatten()
        })
        .filter(|n| *n > 0)
}
fn app_id(report: &Report, path: Option<&Path>) -> R<u32> {
    let stem = path
        .filter(|p| {
            p.extension()
                .and_then(|v| v.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
        })
        .and_then(Path::file_stem)
        .and_then(|s| s.to_str())
        .filter(|s| s.bytes().all(|b| b.is_ascii_digit()));
    let filename = stem.map(|s| V::String(s.into()));
    let mut result = None;
    for id in [
        report.appid.as_ref(),
        report.playerstats.appid.as_ref(),
        filename.as_ref(),
    ]
    .into_iter()
    .flatten()
    {
        let id = number(id)
            .and_then(|x| u32::try_from(x).ok())
            .ok_or("Invalid Steam app ID.")?;
        if result.replace(id).is_some_and(|old| old != id) {
            return Err("Steam app IDs disagree. Check the filename and report.".into());
        }
    }
    result.ok_or_else(|| {
        "Steam app ID missing. Name the file <appid>.json, for example 620.json.".into()
    })
}

pub(super) fn player(bytes: &[u8], path: Option<&Path>) -> R<PlatformGame> {
    let report: Report = serde_json::from_slice(bytes).map_err(|_| {
        "Expected an Achievement Labs snapshot or a Steam playerstats achievement report."
    })?;
    if report.playerstats.success == Some(false) {
        return Err("Steam reported a failed or private result. No progress imported.".into());
    }
    let id = app_id(&report, path)?;
    let stats = report.playerstats;
    let rows = stats
        .achievements
        .filter(|r| !r.is_empty() && r.len() <= 20_000)
        .ok_or("Steam report has no valid achievement list.")?;
    let mut achievements = Vec::with_capacity(rows.len());
    for r in rows {
        let earned = match (r.achieved.as_u64(), r.achieved.as_bool()) {
            (Some(0), _) | (_, Some(false)) => false,
            (Some(1), _) | (_, Some(true)) => true,
            _ => return Err("Steam achieved must be 0 or 1.".into()),
        };
        let name = r
            .name
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| r.apiname.clone());
        let unlock_time = r
            .unlocktime
            .filter(|t| earned && *t > 0 && *t <= 253_402_300_799)
            .map(|t| t.to_string());
        achievements.push(Badge {
            id: r.apiname,
            name,
            description: r.description.unwrap_or_default(),
            unlocked: Some(earned),
            unlock_time,
            ..Default::default()
        });
    }
    let key = if let Some(value) = stats.steamid {
        let user = number(&value).ok_or("Invalid Steam player ID.")?;
        format!(
            "steam-player:{:x}",
            Sha256::digest(format!("Steam/{id}/{user}").as_bytes())
        )
    } else {
        // A redacted report cannot safely replace any other player's progress.
        let snapshot = serde_json::to_vec(&achievements).map_err(err)?;
        format!("steam-anonymous:{:x}", Sha256::digest(snapshot))
    };
    Ok(PlatformGame {
        schema_version: 1,
        platform: "Steam".into(),
        game_id: id.to_string(),
        title: stats
            .name
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| format!("Steam app {id}")),
        account_id: Some(key),
        catalog_complete: stats.success == Some(true),
        achievements,
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample() -> V {
        json!({"playerstats":{"success":true,"gameName":"Sample","steamID":"76561198000000001",
              "achievements":[{"apiname":"A","achieved":1,"unlocktime":99,"name":"First","description":"Goal"},
              {"apiname":"B","achieved":0,"unlocktime":101}],"privateField":"unused"}})
    }
    fn parse(doc: &V, name: &str) -> R<PlatformGame> {
        PlatformGame::parse_at(&serde_json::to_vec(doc).unwrap(), Some(Path::new(name)))
    }
    #[test]
    fn imports_player_achievements_and_only_saves_selected_fields() {
        let mut v = sample();
        let g = parse(&v, "620.json").unwrap();
        assert_eq!(g.title, "Sample");
        assert_eq!(g.game_id, "620");
        assert_eq!(g.achievements[0].name, "First");
        assert_eq!(g.achievements[0].unlock_time.as_deref(), Some("99"));
        assert_eq!(g.achievements[1].name, "B");
        assert_eq!(g.achievements[1].unlock_time, None);
        assert_eq!(g.state(), "1 / 2");
        let s = serde_json::to_string(&g).unwrap();
        assert!(!s.contains("76561198000000001") && !s.contains("unused"));
        v["playerstats"]["appid"] = json!(620);
        let same = PlatformGame::parse(&serde_json::to_vec(&v).unwrap()).unwrap();
        assert_eq!(g.key(), same.key());
        let db = Db::open(None).unwrap();
        setup(&db).unwrap();
        put(&db, &g).unwrap();
        assert_eq!(get(&db, &g.key()).unwrap().state(), "1 / 2");
    }
    #[test]
    fn rejects_missing_or_conflicting_id_failed_bad_state_and_duplicate_rows() {
        let mut v = sample();
        assert!(parse(&v, "export.json").err().unwrap().contains("<appid>"));
        assert!(parse(&v, "0.json").is_err());
        v["appid"] = json!("620");
        assert!(parse(&v, "export.json").is_ok());
        assert!(parse(&v, "621.json").is_err());
        v["playerstats"]["success"] = json!(false);
        assert!(parse(&v, "620.json").is_err());
        v["playerstats"]["success"] = json!(true);
        v["playerstats"]["achievements"][1]["achieved"] = json!(2);
        assert!(parse(&v, "620.json").is_err());
        v["playerstats"]["achievements"][1]["achieved"] = json!(0);
        v["playerstats"]["achievements"][1]["apiname"] = json!("A");
        assert!(parse(&v, "620.json").is_err());
    }
    #[test]
    fn player_keys_survive_progress_changes_while_redacted_reports_are_isolated() {
        let mut v = sample();
        let key = |v: &V| parse(v, "620.json").unwrap().key();
        let first = key(&v);
        v["playerstats"]["achievements"][1]["achieved"] = json!(1);
        assert_eq!(key(&v), first);
        v["playerstats"]["steamID"] = json!(76561198000000002_u64);
        assert_ne!(key(&v), first);
        v["playerstats"]["steamID"] = V::Null;
        let anon = key(&v);
        assert_ne!(anon, first);
        v["playerstats"]["achievements"][1]["achieved"] = json!(0);
        assert_ne!(key(&v), anon);
    }
}
