//! Offline library filters, catalog scheduling and the Stats inspector.
use super::*;
const DEFINITIONS: &str = "discovered-stats-v1";

fn definition_report(s: &stats_editor::LoadedStats, q: &str) -> R<String> {
    let q = q.trim().to_lowercase();
    let rows: Vec<_> = s.items.iter().filter(|r| {
        q.is_empty() || [&r.name, &r.display_name, &r.source, &r.current_value]
            .iter().any(|text| text.to_lowercase().contains(&q))
    }).map(|r| json!({
        "name":r.name, "display":r.display_name, "type":r.stat_type,
        "source":r.source, "confidence":r.confidence, "editable":r.is_editable,
        "suggestedValue":r.suggested_value, "titleId":if r.title_id.is_empty() {&s.title_id} else {&r.title_id},
        "kind":if r.is_event_based {"Event"} else if r.is_title_based {"Title"} else {"Reported"}
    })).collect();
    serde_json::to_string_pretty(
        &json!({"game":s.game_name,"titleId":s.title_id,"definitions":rows}),
    )
    .map_err(err)
}

fn matches(game: &Game, platforms: &[SharedString], known: bool, defined: bool) -> bool {
    (!known || game.total > 0) && (!defined || game.definitions > 0) && {
        let ids = title::platforms::groups(&game.devices);
        platforms
            .iter()
            .any(|f| title::platforms::matches_group(&ids, f))
    }
}

fn discoveries(stats: &stats_editor::LoadedStats) -> Vec<String> {
    let mut keys = Vec::new();
    let mut seen = HashSet::new();
    for row in &stats.items {
        let n = row.name.trim();
        if !n.is_empty()
            && n.len() <= 96
            && !n.chars().any(char::is_control)
            && !n.eq_ignore_ascii_case("unknown")
            && seen.insert(n.to_lowercase())
        {
            keys.push(n.to_owned());
        }
    }
    keys
}
pub(crate) fn saved(db: &Db, title: &str) -> Vec<String> {
    let v: Vec<String> = serde_json::from_str(&db.get(DEFINITIONS, title)).unwrap_or_default();
    v.into_iter()
        .filter(|n| !n.trim().is_empty() && n.len() <= 96 && !n.chars().any(char::is_control))
        .take(5000)
        .collect()
}
fn save_discoveries(db: &Db, stats: &stats_editor::LoadedStats) -> R<usize> {
    if !stats.live_loaded || stats.title_id.is_empty() {
        return Err("Refresh connected statistics before saving names.".into());
    }
    let mut keys = discoveries(stats);
    if keys.is_empty() {
        return Err("No stat names to save.".into());
    }
    let mut seen: HashSet<_> = keys.iter().map(|n| n.to_lowercase()).collect();
    keys.extend(
        saved(db, &stats.title_id)
            .into_iter()
            .filter(|n| seen.insert(n.to_lowercase())),
    );
    if keys.len() > 5000 {
        return Err("Too many names. Previous definitions kept.".into());
    }
    db.set(
        DEFINITIONS,
        &stats.title_id,
        &serde_json::to_string(&keys).map_err(err)?,
    )?;
    Ok(keys.len())
}
pub(crate) fn prioritize(mut known: Vec<String>, catalog: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    known.extend(catalog);
    known.retain(|v| seen.insert(v.to_lowercase()));
    known
}
impl App {
    pub(crate) fn setup_workspace(&self, u: &Labs) {
        u.set_catalog_auto(!self.qa && self.db.get("pref", "catalog-auto") == "yes");
        u.set_catalog_platforms(model(
            title::platforms::CATALOG_FILTERS
                .into_iter()
                .map(|label| SwitchRow {
                    label: label.into(),
                    checked: true,
                    ..Default::default()
                })
                .collect(),
        ));
    }
    pub(crate) fn restrict_catalog(&mut self, u: &Labs) {
        let rows = u.get_catalog_platforms();
        let all = rows.row_count();
        let names: Vec<_> = rows.iter().filter(|r| r.checked).map(|r| r.label).collect();
        let count = names.len();
        u.set_platform_count(if all == count {
            "All platforms".into()
        } else if count == 1 {
            names[0].clone()
        } else {
            format!("{count} platforms").into()
        });
        let known = u.get_only_totals();
        let defined = u.get_only_defined();
        if count == all {
            self.order.retain(|&i| {
                (!known || self.catalog[i].total > 0)
                    && (!defined || self.catalog[i].definitions > 0)
            });
        } else {
            self.order
                .retain(|&i| matches(&self.catalog[i], &names, known, defined));
        }
    }
    fn inspect_stats(&self, u: &Labs, op: &str) -> R<String> {
        let definitions=op=="stat-defs";
        let id = u.get_game().id;
        let s = self
            .hub
            .loaded_stats
            .get(id.as_str())
            .ok_or("Open connected Stats first.")?;
        let body = if op=="stat-sources" {
            if u.get_private_mode(){return Err("Source rows are hidden in privacy mode.".into())}
            serde_json::to_string_pretty(&json!({"titleId":s.title_id,"readSummary":s.raw_summary,
                "beforeMerge":s.source_rows,"note":"Observed stat fields only. Service identifiers, headers and drafts are excluded."})).map_err(err)?
        } else if definitions {
            definition_report(s, &u.get_fact_query())?
        } else {
            let values: Vec<_> = s
                .items
                .iter()
                .map(|r| {
                    json!({
                        "name":r.name,"value":r.current_value,"type":r.stat_type,"source":r.source
                    })
                })
                .collect();
            serde_json::to_string_pretty(&json!({"titleId":s.title_id,
             "mode":s.mode,"readSummary":s.raw_summary,"savedNames":saved(&self.db,&id),"stats":values})).map_err(err)?
        };
        u.set_definition_view(definitions);
        let mut view: String = body.chars().take(120000).collect();
        if view.len() < body.len() {
            view.push_str(if definitions {
                "\n… Display shortened. Filter the stats list to narrow the results."
            } else {
                "\n… Display shortened. Use Export details for the full list."
            })
        }
        u.set_stat_report(view.into());
        u.set_stats_lookup(id);
        u.set_stat_inspector(true);
        Ok(String::new())
    }
    pub(crate) fn workspace(&mut self, u: &Labs, op: &str, i: i32) -> R<String> {
        match op {
            "open-stat-title" => {
                if u.get_job_busy() {
                    return Err("Wait for the current request to finish.".into());
                }
                if !u.get_signed() || self.qa {
                    return Err("Open a connected title first.".into());
                }
                let id = u
                    .get_stats_lookup()
                    .trim()
                    .parse::<u32>()
                    .ok()
                    .filter(|x| *x != 0)
                    .ok_or("Enter a numeric Xbox title ID.")?
                    .to_string();
                if id != u.get_game().id.as_str() {
                    self.open_connected_tab(u, &id, 1)?;
                }
                u.set_stat_inspector(false);
                u.set_stat_report("".into());
            }
            "converter" => {
                if self.qa {
                    return Ok(String::new());
                }
                let base = std::env::current_exe().map_err(err)?;
                let mut dirs = Vec::new();
                let name = "Steam to Xbox save converter";
                if let Some(dir) = base.parent() {
                    dirs.push(dir.join(name));
                    dirs.push(dir.join("AchievementLabs").join(name));
                }
                let chosen = dirs.into_iter().find(|p| p.is_dir()).or_else(|| {
                    rfd::FileDialog::new()
                        .set_title("Choose your Steam to Xbox save converter workspace")
                        .pick_folder()
                });
                if let Some(path) = chosen {
                    if !path.is_dir() || !path.is_absolute() {
                        return Err("Choose an existing folder.".into());
                    }
                    std::process::Command::new("explorer.exe")
                        .arg(path)
                        .spawn()
                        .map_err(err)?;
                    return Ok("Opened the workspace folder.".into());
                }
            }
            "backup-tick" => {
                if let Some(result) = self.hub.legacy.poll() {
                    u.set_backup_label(self.hub.legacy.summary().into());
                    u.set_backup_selected(self.hub.legacy.selected());
                    u.set_backup_busy(false);
                    return result;
                }
            }
            "select" | "verify" | "copy" => {
                if self.qa || self.mock {
                    return Err("File operations are disabled in preview mode.".into());
                }
                let result = self.hub.legacy.action(op);
                u.set_backup_label(self.hub.legacy.summary().into());
                u.set_backup_selected(self.hub.legacy.selected());
                u.set_backup_busy(result.as_ref().is_ok_and(|msg| !msg.is_empty()));
                return result;
            }
            "player-find" => return self.lookup_player(u),
            "player-filter" | "player-export" => {
                let games: Vec<_> = self
                    .hub
                    .player_games
                    .iter()
                    .filter(|g| {
                        (!u.get_exclude_zero() || g.score > 0)
                            && (!u.get_exclude_360() || !g.allowed("Xbox 360"))
                    })
                    .collect();
                if op == "player-export" {
                    return classic::save_csv(
                        "Visible games.csv",
                        "Title ID,Game,Platform,Gamerscore,Earned,Total",
                        games
                            .iter()
                            .map(|g| {
                                vec![
                                    g.id.clone(),
                                    g.name.clone(),
                                    g.platform.clone(),
                                    g.score.to_string(),
                                    g.completed.to_string(),
                                    g.total.to_string(),
                                ]
                            })
                            .collect(),
                    );
                }
                u.set_player_rows(model(
                    games
                        .into_iter()
                        .map(|g| {
                            desk::line(
                                g.name.as_str(),
                                format!("{}   ·   {}", g.platform, g.id),
                                g.id.as_str(),
                                format!("{} / {}    ·    {} G", g.completed, g.total, g.score),
                            )
                        })
                        .collect(),
                ));
            }
            "platforms" => {
                let rows = u.get_catalog_platforms();
                for n in 0..rows.row_count() {
                    if i == n as i32 || i < 0 {
                        let mut row = rows.row_data(n).unwrap();
                        row.checked = if i < 0 { i == -1 } else { !row.checked };
                        rows.set_row_data(n, row);
                    }
                }
                self.refresh(u, true);
            }
            "stat-data" | "stat-defs" | "stat-sources" => return self.inspect_stats(u, op),
            "save-stats" => {
                let id = u.get_game().id;
                let stats = self
                    .hub
                    .loaded_stats
                    .get(id.as_str())
                    .ok_or("Open connected Stats first.")?;
                let count = save_discoveries(&self.db, stats)?;
                u.set_stats_status(
                    format!("Saved {count} stat names on this PC for future reads.").into(),
                );
                return Ok(format!("Saved {count} stat names locally."));
            }
            "catalog-auto" => {
                let enabled = !u.get_catalog_auto();
                self.db
                    .set("pref", "catalog-auto", if enabled { "yes" } else { "no" })?;
                u.set_catalog_auto(enabled);
                self.hub.next_catalog_check = None;
                return Ok(if enabled {
                    "Catalog checks enabled. The next check runs when idle."
                } else {
                    "Automatic catalog checks are off."
                }
                .into());
            }
            "clock" => {
                if !u.get_catalog_auto()
                    || self.qa
                    || self.mock
                    || u.get_job_busy()
                    || u.get_detail()
                    || u.get_planning()
                {
                    return Ok(String::new());
                }
                let now = Instant::now();
                if self.hub.next_catalog_check.is_none_or(|t| t <= now) {
                    self.hub.next_catalog_check = Some(now + Duration::from_secs(3600));
                    return self.check_catalog_updates(u);
                }
            }
            _ => return Err("Unknown workspace action.".into()),
        }
        Ok(String::new())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inspect_definitions_keeps_drafts_and_observations_out() {
        let s = stats_editor::LoadedStats {
            game_name: "Sample game".into(),
            title_id: "437".into(),
            items: ["Steps", "Distance"]
                .map(|name| stats_editor::StatItem {
                    name: name.into(),
                    suggested_value: "7".into(),
                    confidence: "Imported".into(),
                    new_value: "private draft".into(),
                    current_value: "observed".into(),
                    scid: "session data".into(),
                    ..Default::default()
                })
                .to_vec(),
            ..Default::default()
        };
        let text = definition_report(&s, "StEp").unwrap();
        let body: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(body["definitions"][0]["suggestedValue"], "7");
        assert_eq!(body["definitions"][0]["titleId"], "437");
        assert!(text.contains("Steps") && text.contains("Imported"));
        for hidden in ["Distance", "draft", "observed", "session data"] {
            assert!(!text.contains(hidden));
        }
    }
    #[test]
    fn discovered_names_stay_local_scoped_and_exclude_values() {
        let db = Db::open(None).unwrap();
        let mut loaded = stats_editor::LoadedStats {
            title_id: "24".into(),
            items: ["Speed", "speed", "Unknown", "Wins", ""]
                .iter()
                .map(|n| stats_editor::StatItem {
                    name: n.to_string(),
                    current_value: "9999".into(),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        assert!(save_discoveries(&db, &loaded).is_err());
        loaded.live_loaded = true;
        assert_eq!(save_discoveries(&db, &loaded).unwrap(), 2);
        assert!(saved(&db, "25").is_empty());
        assert_eq!(saved(&db, "24"), ["Speed", "Wins"]);
        assert_eq!(
            prioritize(saved(&db, "24"), vec!["wins".into(), "Rank".into()]),
            ["Speed", "Wins", "Rank"]
        );
        loaded.items.clear();
        assert!(save_discoveries(&db, &loaded).is_err());
        assert_eq!(saved(&db, "24").len(), 2);
    }
    #[test]
    fn catalog_has_independent_console_choices_and_keeps_pc_specific() {
        let choices = title::platforms::CATALOG_FILTERS;
        assert_eq!(choices.len(), 17);
        assert!(choices.contains(&"Xbox One") && choices.contains(&"Xbox Series X|S"));
        let mut game = Game::default();
        for (device, one, series) in [
            ("XboxOne", true, false),
            ("Scarlett", false, true),
            ("XboxSeriesXS", false, true),
        ] {
            game.devices = vec![device.into()];
            assert_eq!(matches(&game, &["Xbox One".into()], false, false), one);
            assert_eq!(
                matches(&game, &["Xbox Series X|S".into()], false, false),
                series
            );
            assert!(game.allowed("Xbox One/Series"));
        }
        for device in ["Windows8", "GFWL"] {
            game.devices = vec![device.into()];
            assert!(game.allowed("PC") && game.uses_legacy_reader());
            assert!(!matches(&game, &["PC".into()], false, false));
        }
    }
    #[test]
    fn platform_or_with_other_filters_applied_together() {
        let mut game = demo().remove(0);
        game.devices = vec!["Xbox360".into()];
        game.total = 0;
        game.definitions = 2;
        let platforms = ["GFWL".into(), "Xbox 360".into()];
        assert!(matches(&game, &platforms, false, true));
        assert!(!matches(&game, &platforms, true, true));
        game.total = 12;
        assert!(matches(&game, &platforms, true, true));
        assert!(!matches(&game, &["PC".into()], true, true));
        game.definitions = 0;
        assert!(!matches(&game, &platforms, true, true));
    }
}
