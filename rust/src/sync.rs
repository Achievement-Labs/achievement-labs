//! Presentation and read-only sync. Never put saved progress into a live response.
use super::*;

/// A separate account-scoped display cache. This is intentionally never used
/// to mark a row earned or to replace the connected player's counts.
const BASE_CACHE: &str = "library-base-v1";

fn account_key(xuid: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("{:X}", Sha256::digest(xuid.as_bytes()))
}

fn base_badges(db: &Db, key: &str) -> HashSet<String> {
    serde_json::from_str(&db.get(BASE_CACHE,key)).unwrap_or_default()
}

pub(crate) fn apply_badges(db: &Db, xuid: &str, games: &mut [Game]) -> usize {
    let badges=base_badges(db,&account_key(xuid));
    let mut count=0;
    for g in games {
        g.cached_base=g.mythic.is_none() && badges.contains(&g.id);
        if g.cached_base {count+=1;}
    }
    count
}

pub(crate) fn remember_base(db:&Db,xuid:&str,id:&str) -> R<()> {
    let key=account_key(xuid);
    let mut all=base_badges(db,&key);
    if all.insert(id.to_owned()){
        db.set(BASE_CACHE,&key,&serde_json::to_string(&all).map_err(err)?)?;
    }
    Ok(())
}

/// Match by both ID and normalized name. A reused ID that belongs to a
/// different edition, an unknown row, or a duplicate must not award a badge.
pub(crate) fn earned_base(defs:&[(String,String,String)], rows:&[(String,String,String)], ids:&[String])->bool {
    if defs.is_empty() || rows.is_empty() || rows.len()!=ids.len(){return false;}
    let clean=|s:&str|s.chars().filter(|c|c.is_alphanumeric()).flat_map(char::to_lowercase).collect::<String>();
    let mut by_id:std::collections::HashMap<&str,Option<usize>>=std::collections::HashMap::new();
    for (pos,id) in ids.iter().enumerate(){
        if !id.trim().is_empty(){by_id.entry(id.as_str()).and_modify(|p|*p=None).or_insert(Some(pos));}
    }
    let mut seen=std::collections::HashSet::new();
    for (name,pack,id) in defs {
        let group=pack.trim();
        if !group.is_empty() && !group.eq_ignore_ascii_case("Base game") && !group.eq_ignore_ascii_case("Main game"){continue}
        let Some(Some(i))=by_id.get(id.as_str()) else{return false};
        let normalized=clean(name);
        if !seen.insert(id) || normalized.is_empty() || clean(&rows[*i].0)!=normalized || !records::earned(&rows[*i].2){return false}
    }
    !seen.is_empty()
}

/// Import only explicitly scoped, already-local reports. An unrelated or
/// unscoped report must never affect the connected library's presentation.
pub(crate) fn restore_badges(db:&Db,xuid:&str,games:&mut [Game])->R<usize>{
    let key=account_key(xuid);
    let allowed=[
        data::report_scope(&json!({"Account":&key[..16]})),
        data::report_scope(&json!({"xuid":xuid})),
        data::report_scope(&json!({"Xuid":xuid})),
        data::report_scope(&json!({"XUID":xuid})),
    ];
    let mut badges=base_badges(db,&key);
    let reports=db.keys("report-ids-v1");
    let mut remaining=64usize*1024*1024;
    for g in games.iter().filter(|g| g.mythic.is_none() && reports.contains(&g.id)) {
        let text=db.get("report",&g.id);
        remaining=remaining.checked_sub(text.len()).ok_or("More than 64 MiB of reports. No badges imported.")?;
        let Ok(all)=serde_json::from_str::<Facts>(&text) else{continue};
        let (scope,ids)=data::saved_identity(db,&g.id,&all);
        if scope.is_empty() || !allowed.contains(&scope){continue}
        let rows:Facts=all.into_iter().filter(|r|r.1=="Achievement").collect();
        if earned_base(&packs(&g.id),&rows,&ids){badges.insert(g.id.clone());}
    }
    db.set(BASE_CACHE,&key,&serde_json::to_string(&badges).map_err(err)?)?;
    Ok(apply_badges(db,xuid,games))
}

#[test]
fn base_badge_checks_ids_names_and_states_independently_of_dlc() {
    let defs: Facts = vec![
        ("First Steps".into(), "Base game".into(), "1".into()),
        ("Extra".into(), "Season".into(), "2".into()),
    ];
    let mut rows: Facts = vec![
        ("first-steps".into(), "Achievement".into(), "Earned".into()),
        ("Extra".into(), "Achievement".into(), "Locked".into()),
    ];
    let ids = ["1".into(), "2".into()];
    assert!(earned_base(&defs, &rows, &ids));
    assert!(!earned_base(&defs, &rows, &["1".into(), "1".into()]));
    assert!(!earned_base(&defs, &rows, &ids[..1]));
    assert!(!earned_base(&defs[1..], &rows, &ids));
    rows[0].2 = "Unverified".into();
    assert!(!earned_base(&defs, &rows, &ids));
    rows[0].2 = "Unlocked".into();
    rows[0].0 = "Different edition".into();
    assert!(!earned_base(&defs, &rows, &ids));
}

#[test]
fn saved_base_badges_are_scoped_display_only_and_never_override_a_marker() {
    let db = Db::open(None).unwrap();
    let mut games = [Game {id: "123".into(), ..Game::default()}];
    remember_base(&db, "101", "123").unwrap();
    assert_eq!(apply_badges(&db, "101", &mut games), 1);
    assert!(games[0].base_complete());
    assert!(!games[0].allowed("Unverified"));
    assert!(!games[0].progress_known);
    assert!(games[0].export()["Mythic"].is_null());
    assert_eq!(apply_badges(&db, "102", &mut games), 0);
    assert!(!games[0].base_complete());
    games[0].mythic = Some(false);
    assert_eq!(apply_badges(&db, "101", &mut games), 0);
    assert!(!games[0].base_complete());
}

pub fn set_profile(ui: &Labs, tag: &str, score: &str) {
    let points = score
        .trim()
        .parse::<usize>()
        .ok()
        .map(group)
        .unwrap_or_default();
    ui.set_profile_name(tag.into());
    ui.set_profile_points(points.as_str().into());
    ui.set_xbox_label(if points.is_empty() {
        tag.into()
    } else {
        format!("{tag}   ·   {points} G").into()
    });
}

/// Only use an automatically discovered snapshot for this exact profile.
/// Load its owner and games from the same bytes. An unrelated export is ignored.
pub fn matching_cache(tag: &str) -> Vec<Game> {
    if tag.trim().is_empty() {
        return vec![];
    }
    #[derive(serde::Deserialize)]
    struct Owner {
        #[serde(rename = "Profile")]
        profile: Tag,
    }
    #[derive(serde::Deserialize)]
    struct Tag {
        #[serde(rename = "Gamertag")]
        gamer: String,
    }
    for path in snapshots().into_iter().take(8) {
        if !path.metadata().is_ok_and(|m| m.len() <= 16 * 1024 * 1024) {
            continue;
        }
        let Ok(raw) = fs::read(path) else { continue };
        let raw = raw.strip_prefix(&[239, 187, 191]).unwrap_or(&raw);
        let Ok(owner) = serde_json::from_slice::<Owner>(raw) else {
            continue;
        };
        if !owner.profile.gamer.trim().eq_ignore_ascii_case(tag.trim()) {
            continue;
        }
        if let Ok(games) = checked(raw) {
            return games;
        }
    }
    vec![]
}

// A partial history can omit even previously completed games. Present a union
// by exact title ID for this session. Never write it into a saved snapshot.
pub fn include_saved(titles: &mut Vec<Game>, saved: Vec<Game>, partial: bool) -> HashSet<String> {
    let by_id: HashMap<_, _> = titles
        .iter()
        .enumerate()
        .map(|(i, g)| (g.id.clone(), i))
        .collect();
    let mut cached = HashSet::new();
    for old in saved {
        if let Some(i) = by_id.get(&old.id) {
            let g = &mut titles[*i];
            if g.last_played.is_none() {
                g.last_played = old.last_played;
            }
            if g.total == 0
                && old.total > 0
                && old.completed <= old.total
                && old.completed == g.completed
                && g.progress_known
                && old.progress_known
            {
                g.total = old.total;
            }
            if g.image.as_deref().and_then(art::cover_url).is_none() {
                g.image = old.image;
            }
        } else if partial && cached.insert(old.id.clone()) {
            titles.push(old);
        }
    }
    cached
}

pub fn attach_metadata(titles: &mut [Game], local: &[Game]) {
    let by_id: HashMap<_, _> = local.iter().map(|g| (g.id.as_str(), g)).collect();
    for g in titles {
        let Some(old) = by_id.get(g.id.as_str()) else {
            continue;
        };
        if g.image.as_deref().and_then(art::cover_url).is_none() {
            g.image = old.image.clone();
        }
        if g.name == g.id {
            g.name.clone_from(&old.name);
        }
        if g.devices.is_empty() {
            g.devices.clone_from(&old.devices);
        }
        g.finish();
    }
}

pub fn set_game(u: &Labs, g: &Game, star: bool) {
    let current = u.get_game();
    let hero = u.get_hero();
    let image = [&current, &hero]
        .into_iter()
        .find(|r| r.has_art && r.id.as_str() == g.id)
        .map(|r| &r.art);
    u.set_game(entry(g, star, image));
}

impl App {
    pub fn ask_selected_cover(&mut self, u: &Labs) {
        let game = u.get_game();
        if game.has_art {
            return;
        }
        let source = self
            .hub
            .titles
            .iter()
            .chain(self.lib.iter())
            .find(|g| g.id == game.id.as_str());
        if let (Some(c), Some(g)) = (&mut self.covers, source) {
            c.ask(g);
        }
    }

    pub fn update_live_entry(&mut self, u: &Labs) {
        if let Some(g) = self
            .hub
            .titles
            .iter()
            .find(|g| g.id == u.get_game().id.as_str())
        {
            set_game(u, g, self.stars.contains(&g.id));
        }
        self.ask_selected_cover(u);
    }

    pub fn queue_badges(&mut self, u: &Labs) {
        if let Some(c) = &mut self.covers {
            c.badges(u);
        }
    }

    pub fn visible_badges(&self, u: &Labs, indices: &[usize]) -> Vec<Badge> {
        let slots: Vec<Option<usize>> = indices.iter().copied().map(Some).collect();
        self.visible_badges_slots(u, &slots)
    }

    pub fn visible_badges_slots(&self, u: &Labs, slots: &[Option<usize>]) -> Vec<Badge> {
        if u.get_page() != 6 || u.get_tab() != 0 {
            return vec![];
        }
        let game = u.get_game();
        let Some(info) = self.hub.awards.get(game.id.as_str()) else {
            return vec![];
        };
        slots
            .iter()
            .map(|slot| {
                let mut item = Badge {
                    percent: -1,
                    ..Badge::default()
                };
                let Some(i) = *slot else {
                    return item;
                };
                if let Some(extra) = info.get(i) {
                item.caption = extra.caption.as_str().into();
                item.number = extra.id.as_str().into();
                item.target_key=format!("x/{}/{}",extra.config,extra.id).into();
                item.mapping = support::mapping(&game.id,&extra.id);
                item.reward = extra.reward.as_str().into();
                    item.percent = extra.percent.unwrap_or(-1);
                    if let Some(url) = extra.image.as_deref().and_then(art::cover_url) {
                        item.key = art::icon_key(&url).into();
                        item.url = url.as_str().into();
                    }
                }
                item
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn same_profile_history_fill_keeps_live_progress_and_other_games_visible() {
        let local = Game {
            id: "1".into(),
            completed: 8,
            total: 10,
            progress_known: true,
            last_played: Some("2026-01-10".into()),
            score: 880,
            ..Game::default()
        };
        let mut other = local.clone();
        other.id = "2".into();
        let mut live = vec![Game {
            id: "1".into(),
            completed: 9,
            progress_known: true,
            score: 900,
            ..Game::default()
        }];
        let saved = include_saved(&mut live, vec![local.clone(), other.clone()], true);
        assert!(saved.contains("2") && !saved.contains("1"));
        assert_eq!(live.len(), 2);
        assert_eq!(
            (live[0].completed, live[0].score, live[0].total),
            (9, 900, 0)
        );
        assert_eq!(live[0].last_played, local.last_played);
        let mut full = vec![Game {
            id: "1".into(),
            completed: 8,
            progress_known: true,
            ..Game::default()
        }];
        assert!(include_saved(&mut full, vec![local, other], false).is_empty());
        assert_eq!(full.len(), 1);
        assert_eq!(full[0].total, 10);
    }

    #[test]
    fn only_art_and_public_title_metadata_can_come_from_saved_games() {
        let old = Game {
            id: "42".into(),
            name: "Game A".into(),
            image: Some("http://store-images.s-microsoft.com/a".into()),
            score: 230,
            completed: 18,
            total: 24,
            progress_known: true,
            last_played: Some("2026-01-01".into()),
            ..Game::default()
        };
        let mut live = vec![
            Game {
                id: "42".into(),
                name: "42".into(),
                ..Game::default()
            },
            Game {
                id: "43".into(),
                name: "Other".into(),
                ..Game::default()
            },
        ];
        attach_metadata(&mut live, &[old]);
        assert_eq!(live[0].name, "Game A");
        assert!(live[0].image.is_some());
        assert!(!live[0].progress_known && live[0].last_played.is_none());
        assert_eq!((live[0].score, live[0].total, live[0].completed), (0, 0, 0));
        assert!(live[1].image.is_none());
    }
}
