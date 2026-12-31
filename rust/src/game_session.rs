//! Per-game sessions. The clock, targets and pacing are local. Only a
//! verified transition in the same profile's Xbox report counts as a gain.
use super::*;
use serde::{Deserialize, Serialize};
use std::time::Instant;
#[path = "planner.rs"]
mod planner;
#[path = "lineup.rs"]
mod lineup;
#[path = "queue_transfer.rs"]
mod queue_transfer;

#[derive(Default, Clone, Debug)]
struct Award {
    key: String,
    name: String,
    detail: String,
    pack: String,
    state: String,
    points: u32,
}
impl Award {
    fn done(&self) -> bool {
        records::earned(&self.state)
    }
    fn locked(&self) -> bool {
        records::locked(&self.state)
    }
}
fn awards(rows: &Facts, info: &[xbox::AwardInfo], defs: &Facts) -> Vec<Award> {
    let layout = sections::Layout::new(rows, defs, info);
    let mut keys = HashMap::<String, usize>::new();
    let mut result = Vec::new();
    for &i in &layout.order {
        let (name, desc, state) = &rows[i];
        let meta = info.get(i);
        let key = if let Some(a) = meta.filter(|a| !a.id.is_empty()) {
            format!("x/{}/{}", a.config, a.id)
        } else {
            format!("n/{}", name.trim().to_lowercase())
        };
        *keys.entry(key.clone()).or_default() += 1;
        result.push(Award {
            key,
            name: name.clone(),
            detail: desc.clone(),
            pack: layout.name(i).to_owned(),
            state: state.clone(),
            points: meta.map_or(0, |v| v.points),
        });
    }
    for a in &mut result {
        if keys[&a.key] != 1 {
            a.key.clear();
        }
    }
    result
}
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Target {
    key: String,
    title: String,
    minutes: u32,
    #[serde(default)]
    seconds: Option<u32>,
}
#[derive(Clone, Default, Debug, Serialize, Deserialize)]
struct Plan {
    items: Vec<Target>,
    speed: u8,
}
impl Plan {
    fn speed(&self) -> u8 {
        match self.speed {
            1..=16 => self.speed,
            _ => 1,
        }
    }
    fn add(&mut self, row: &Award) {
        if !row.key.is_empty() && !row.done() && !self.items.iter().any(|a| a.key == row.key) {
            self.items.push(Target {
                key: row.key.clone(),
                title: row.name.clone(),
                minutes: 15,
                seconds: None,
            });
        }
    }
    fn save(&self, db: &Db, k: &str) -> R<()> {
        if self.items.len() > 5000 || self.items.iter().any(|t| {
            (t.minutes == 0 && t.seconds.is_none()) || t.minutes > 1440 ||
                t.seconds.is_some_and(|s| s > 86400)
        }) {
            return Err("Queue exceeds 5,000 targets or contains invalid delays. Previous queue retained.".into());
        }
        db.set(
            "game-session-queue",
            k,
            &serde_json::to_string(self).map_err(err)?,
        )
    }
    fn load(db: &Db, k: &str) -> R<Self> {
        let s = db.get("game-session-queue", k);
        if s.is_empty() {
            return Ok(Self::default());
        }
        let p: Self = serde_json::from_str(&s)
            .map_err(|_| "Saved queue unreadable. It has been left intact.")?;
        if p.items.len() > 5000
            || p.items.iter().any(|t| {
                (t.minutes == 0 && t.seconds.is_none())
                    || t.minutes > 1440
                    || t.seconds.is_some_and(|x| x > 86400)
            })
        {
            return Err("Saved queue contains invalid times.".into());
        }
        Ok(p)
    }
}
#[derive(Default)]
struct Clock {
    owner: String,
    id: String,
    name: String,
    running: Option<Instant>,
    elapsed: Duration,
    ended: bool,
    baseline: Option<HashSet<String>>,
    gains: Vec<Award>,
    last_check: Option<Instant>,
}
fn hms(t: u64) -> String {
    format!("{:02}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60)
}
fn duration(m: u64) -> String {
    format!("{} h {:02} min", m / 60, m % 60)
}
impl Clock {
    fn active(&self) -> bool {
        !self.id.is_empty() && !self.ended
    }
    fn time(&self) -> Duration {
        self.elapsed + self.running.map_or(Duration::ZERO, |t| t.elapsed())
    }
    fn pause(&mut self) {
        self.elapsed = self.time();
        self.running = None;
    }
    fn points(&self) -> u64 {
        self.gains.iter().map(|a| u64::from(a.points)).sum()
    }
    fn observe(&mut self, owner: &str, id: &str, rows: &[Award]) {
        if self.running.is_none() || self.owner != owner || self.id != id || rows.is_empty() {
            return;
        }
        self.last_check = Some(Instant::now());
        // Unknowns, new DLC and late additions must not be reported as gains.
        if let Some(keys) = &mut self.baseline {
            for a in rows {
                if a.done() && keys.remove(&a.key) && !self.gains.iter().any(|g| g.key == a.key) {
                    self.gains.push(a.clone());
                }
            }
        } else if rows.iter().any(|a| a.done() || a.locked()) {
            self.baseline = Some(
                rows.iter()
                    .filter(|a| a.locked() && !a.key.is_empty())
                    .map(|a| a.key.clone())
                    .collect(),
            );
        }
    }
}
#[derive(Default)]
pub struct Sessions {
    pub(crate) schedule: planner::Schedule,
    pub(crate) lineup: lineup::Lineup,
    qr: Option<queue_transfer::Job>,
    id: String,
    scope: String,
    clock: Clock,
    plan: Plan,
    available: Vec<Award>,
    failed: HashSet<String>,
    last: HashMap<String, Instant>,
    played: HashMap<String, Option<u64>>,
    check_play: Option<String>,
    clear: bool,
    pub initial_game: Option<String>,
    saved: Vec<(String, String)>,
}
fn queue_key(scope: &str, id: &str) -> String {
    format!("{}:{scope}:{id}", scope.len())
}
fn minutes(rows: &Facts) -> Option<u64> {
    rows.iter()
        .find(|r| r.0.eq_ignore_ascii_case("MinutesPlayed"))
        .and_then(|r| r.2.parse::<f64>().ok())
        .filter(|v| v.is_finite() && (0.0..=100_000_000.).contains(v))
        .map(|n| n as u64)
}

impl App {
    fn scope(&self, u: &Labs) -> String {
        if u.get_page() == 6 {
            self.hub.profile_key()
        } else {
            "local".into()
        }
    }
    fn game_awards(&self, id: &str, live: bool) -> Vec<Award> {
        let defs = packs(id);
        if live {
            let Some(rows) = self.hub.reports.get(&(id.to_owned(), 0)) else {
                return vec![];
            };
            awards(
                rows,
                self.hub
                    .awards
                    .get(id)
                    .map(Vec::as_slice)
                    .unwrap_or_default(),
                &defs,
            )
        } else {
            let mut rows: Facts = serde_json::from_str::<Facts>(&self.db.get("report", id))
                .unwrap_or_default()
                .into_iter()
                .filter(|a| a.1 == "Achievement")
                .collect();
            if rows.is_empty() {
                rows = defs
                    .iter()
                    .map(|(n, p, i)| (n.clone(), p.clone(), format!("#{i}")))
                    .collect();
            }
            awards(&rows, &[], &defs)
        }
    }
    pub fn cancel_retries(&mut self) {
        self.sessions.schedule.retry = None;
        self.sessions.schedule.attempts = 0;
    }
    pub fn auto_track(&mut self, u: &Labs) {
        if !self.qa
            && self.controls.on("auto-track")
            && !self.sessions.clock.active()
            && !self.sessions.schedule.active()
            && u.get_detail()
            && u.get_page() == 6
            && u.get_tab() == 0
            && u.get_signed()
        {
            let g = u.get_game();
            if g.id.is_empty() {
                return;
            }
            let owner = self.hub.profile_key();
            let mut c = Clock {
                id: g.id.to_string(),
                owner: owner.clone(),
                name: g.title.to_string(),
                running: Some(Instant::now()),
                last_check: Some(Instant::now()),
                ..Default::default()
            };
            if self
                .sessions
                .last
                .get(g.id.as_str())
                .is_some_and(|t| t.elapsed().as_secs() < 60)
                && !self.sessions.failed.contains(g.id.as_str())
            {
                c.observe(&owner, &g.id, &self.game_awards(&g.id, true));
            }
            self.sessions.clock = c;
        }
    }
    pub fn session_read(&mut self, u: &Labs, id: &str, success: bool) {
        if success {
            self.sessions.failed.remove(id);
            self.sessions.last.insert(id.into(), Instant::now());
            if self
                .sessions
                .schedule
                .retry
                .as_ref()
                .is_none_or(|r| r.0 == id)
            {
                self.cancel_retries();
            }
            let owner = self.hub.profile_key();
            let rows = self.game_awards(id, true);
            if self.sessions.schedule.same(id, &owner) && self.sessions.schedule.active() {
                self.sessions.schedule.reconcile(&rows);
            }
            let c = &mut self.sessions.clock;
            if c.id == id && c.running.is_some() {
                let n = c.gains.len();
                c.observe(&owner, id, &rows);
                if n < c.gains.len() && self.controls.on("earned") {
                    self.controls.alert(
                        u,
                        "Verified progress",
                        &format!(
                            "{} new in {} · {}G this session",
                            c.gains.len() - n,
                            c.name,
                            c.points()
                        ),
                        self.qa,
                    );
                }
            }
        } else {
            self.sessions.failed.insert(id.into());
        }
        if u.get_page() == 6 && u.get_game().id.as_str() == id {
            u.set_read_failed(!success);
            if u.get_detail() && u.get_tab() == 6 {
                self.session_view(u);
            }
        }
    }
    pub fn retry_visible(&self, id: &str) -> bool {
        self.sessions.failed.contains(id)
    }
    pub fn session_view(&mut self, u: &Labs) {
        let g = u.get_game();
        let id = g.id.to_string();
        let scope = self.scope(u);
        let live = u.get_page() == 6;
        let switched = self.sessions.id != id || self.sessions.scope != scope;
        let queue = match Plan::load(&self.db, &queue_key(&scope, &id)) {
            Ok(p) => p,
            Err(e) => {
                button_msg(u, e);
                return;
            }
        };
        if switched || u.get_tab() != 6 {
            self.sessions.schedule.reset_edit();
            u.set_queue_options(false);
            u.set_saved_queues_open(false);
            u.set_saved_queue_index(0);
            self.frost(u);
            u.set_queue_search("".into());
            u.set_building(false);
            u.set_lookup_id(g.id.clone());
            self.sessions.clear = false;
        }
        u.set_tab(6);
        self.sessions.available = self.game_awards(&id, live);
        self.sessions.plan = queue;
        self.sessions.id = id.clone();
        self.sessions.scope = scope;
        self.saved_games(u);
        u.set_read_failed(live && self.sessions.failed.contains(&id));
        if let Some(game) = self.selected(u) {
            u.set_devices(
                if game.devices.is_empty() {
                    game.platform.clone()
                } else {
                    game.devices.join(", ")
                }
                .into(),
            );
            u.set_package(
                game.package
                    .as_deref()
                    .filter(|v| !v.is_empty())
                    .unwrap_or("Unavailable")
                    .into(),
            );
            u.set_kind(
                game.kind
                    .as_deref()
                    .filter(|v| !v.is_empty())
                    .unwrap_or("Game")
                    .into(),
            );
        }
        let total: u64 = self
            .sessions
            .available
            .iter()
            .map(|a| u64::from(a.points))
            .sum();
        u.set_score_text(
            if total > 0
                && live
                && self.selected(u).is_some_and(|game| {
                    game.total > 0
                        && game.total as usize == self.sessions.available.len()
                        && game.progress_known
                        && u64::from(game.score) <= total
                })
            {
                format!("{} / {} G", g.score, group(total as usize))
            } else {
                format!("{} G", g.score)
            }
            .into(),
        );
        self.render_plan(u);
        self.render_time(u);
        if live
            && !self.qa
            && !u.get_job_busy()
            && !self.sessions.failed.contains(&id)
            && !self.sessions.available.is_empty()
            && !self.sessions.played.contains_key(&id)
        {
            self.check_minutes(u, &id);
        }
    }
    fn saved_games(&mut self, u: &Labs) {
        let prefix = queue_key(&self.sessions.scope, "");
        let selected = self.saved_id(u).ok();
        let mut saved = vec![];
        for k in self.db.keys("game-session-queue") {
            let Some(id) = k.strip_prefix(&prefix) else {
                continue;
            };
            if id.parse::<u32>().is_err() {
                continue;
            }
            let Ok(plan) = Plan::load(&self.db, &k) else {
                continue;
            };
            if plan.items.is_empty() {
                continue;
            }
            let name = self.lineup_title(id);
            let count = plan.items.len();
            let noun = if count == 1 { "achievement" } else { "achievements" };
            saved.push((format!("{name} · {count} {noun} · {id}"), id.to_string()));
        }
        saved.sort();
        u.set_saved_queues(model(
            std::iter::once(SharedString::from("Saved game queues"))
                .chain(saved.iter().map(|(k, _)| SharedString::from(k.as_str())))
                .collect(),
        ));
        let cur_idx = saved
            .iter()
            .position(|(_, id)| id == selected.as_ref().unwrap_or(&self.sessions.id))
            .map(|i| (i + 1) as i32)
            .unwrap_or(0);
        u.set_saved_queue_index(cur_idx);
        self.sessions.saved = saved;
        if let Err(e) = self.refresh_lineup(u) {
            button_msg(u, e);
        }
    }
    pub(crate) fn apply_reference_queue(&mut self, u: &Labs, res: xbox::ReferenceQueueResult) -> R<String> {
        let id = u.get_game().id.to_string();
        if res.title_id != id || self.sessions.id != id || self.sessions.scope != self.scope(u) {
            return Err("Game changed while loading reference queue.".into());
        }
        if self.sessions.schedule.active() && self.sessions.schedule.same(&id,&self.sessions.scope) {
            return Err("Stop auto unlock before replacing this game's queue.".into());
        }
        if self.sessions.available.is_empty() {
            return Err("Load achievements for this game first before building a reference queue.".into());
        }
        let (plan, skipped) = planner::build_plan_from_reference(&res.unlocks, &self.sessions.available, true)?;
        let count = plan.items.len();
        let store = queue_key(&self.sessions.scope, &self.sessions.id);
        plan.save(&self.db, &store)?;
        self.sessions.plan = plan;
        u.set_building(false);
        u.set_queue_search("".into());
        self.saved_games(u);
        self.render_plan(u);
        Ok(format!(
            "Built queue of {count} achievements from {} ({}). {skipped} skipped.",
            res.gamertag, res.source
        ))
    }
    pub(crate) fn session_refresh_plan(&self, u: &Labs) {
        self.render_plan(u);
    }
    fn render_plan(&self, u: &Labs) {
        let s = &self.sessions;
        let map: HashMap<_, _> = s.available.iter().map(|a| (a.key.as_str(), a)).collect();
        let indices: HashSet<_> = s.plan.items.iter().map(|a| a.key.as_str()).collect();
        let mut rows = Vec::new();
        let mut q_unlock_rows = Vec::new();
        let q = u.get_queue_search().trim().to_lowercase();
        let mut done = 0;
        let mut next = None;
        let mut planned = 0u64;
        let mut missing = 0;
        for t in &s.plan.items {
            let item = map.get(t.key.as_str());
            let complete = item.is_some_and(|a| a.done());
            if complete {
                done += 1;
            } else if let Some(a) = item {
                if next.is_none() {
                    next = Some(a.name.clone());
                }
                planned += u64::from(t.secs());
            } else {
                missing += 1;
            }
            if u.get_building() {
                continue;
            }
            let name = item.map_or(&t.title, |r| &r.name);
            let pack = item.map_or("Awaiting a report", |a| &a.pack);
            if !q.is_empty()
                && !name.to_lowercase().contains(&q)
                && !pack.to_lowercase().contains(&q)
            {
                continue;
            }
            let (u_state, u_note) = self
                .hub
                .unlock_states
                .get(&t.key)
                .cloned()
                .unwrap_or((0, String::new()));
            q_unlock_rows.push(UnlockRow {
                key: t.key.as_str().into(),
                state: u_state,
                note: u_note.into(),
            });
            rows.push(PlanRow {
                key: t.key.as_str().into(),
                title: name.as_str().into(),
                info: pack.into(),
                done: complete,
                added: true,
                state: item.map_or("Unknown", |a| a.state.as_str()).into(),
                delay: t.delay().into(),
                picked: s.schedule.selected.contains(&t.key),
            });
        }
        if u.get_building() {
            for a in &s.available {
                if a.done() || a.key.is_empty() {
                    continue;
                }
                if !q.is_empty()
                    && ![&a.name, &a.pack, &a.detail]
                        .iter()
                        .any(|v| v.to_lowercase().contains(&q))
                {
                    continue;
                }
                q_unlock_rows.push(UnlockRow {
                    key: a.key.as_str().into(),
                    state: 0,
                    note: "".into(),
                });
                rows.push(PlanRow {
                    picked: false,
                    key: a.key.as_str().into(),
                    title: a.name.as_str().into(),
                    info: format!("{}   ·   {}", a.pack, a.detail).into(),
                    done: false,
                    added: indices.contains(a.key.as_str()),
                    state: if a.state.starts_with('#') {
                        "Catalogue"
                    } else {
                        &a.state
                    }
                    .into(),
                    delay: "".into(),
                });
            }
        }
        u.set_plan_rows(model(rows));
        u.set_queue_unlock_rows(model(q_unlock_rows));
        u.set_failed_unlock_count(self.hub.failed_unlock_count() as i32);
        u.set_clear_armed(s.clear);
        u.set_queue_count(format!("{} / {} earned", done, s.plan.items.len()).into());
        u.set_next_goal(
            next.unwrap_or_else(|| {
                if missing > 0 {
                    "Waiting for a report".into()
                } else if done > 0 {
                    "Queue completed".into()
                } else {
                    "Choose Build queue".into()
                }
            })
            .into(),
        );
        let mins = planned.div_ceil(60 * u64::from(s.plan.speed()));
        u.set_plan_time(
            format!(
                "{} planned{}",
                duration(mins),
                if missing == 0 {
                    String::new()
                } else {
                    format!("   ·   {missing} unknown")
                }
            )
            .into(),
        );
        u.set_plan_speed(format!("{}× pace", s.plan.speed()).into());
        u.set_plan_empty(
            if s.available.is_empty() && u.get_job_busy() {
                "Checking Xbox for this game…"
            } else if !q.is_empty() {
                "No matching achievements. Clear the search to see the rest."
            } else if s.available.is_empty() && u.get_page() == 6 {
                "Refresh Xbox to load this game’s achievements."
            } else if s.available.is_empty() {
                "Open Achievements to import a report for this game."
            } else if u.get_building() {
                "No remaining individual targets in this report."
            } else {
                "Build a queue to track your next achievements. Your choices are saved on this PC."
            }
            .into(),
        );
        self.schedule_ui(u);
    }
    fn render_time(&self, u: &Labs) {
        if !u.get_detail() || u.get_tab() != 6 {
            return;
        }
        let s = &self.sessions;
        let c = &s.clock;
        let here = c.id == s.id && c.owner == s.scope;
        let active = here && c.active();
        let blocked = c.active() && !here;
        u.set_game_running(active && c.running.is_some());
        u.set_game_active(active);
        u.set_other_active(blocked);
        u.set_elapsed(hms(if here { c.time().as_secs() } else { 0 }).into());
        u.set_timer_state(
            if blocked {
                format!("Active · {}", c.name)
            } else if !here {
                "Ready to start".to_string()
            } else if c.ended {
                "Session ended".into()
            } else if c.running.is_none() {
                "Paused".into()
            } else {
                "Tracking".into()
            }
            .into(),
        );
        u.set_gained(
            if here && c.baseline.is_some() {
                format!("+{} achievements   ·   +{} G", c.gains.len(), c.points())
            } else if here && u.get_page() == 6 {
                "Waiting for verified progress".into()
            } else {
                "Local session timer".into()
            }
            .into(),
        );
        let played = s.played.get(&s.id);
        u.set_recorded(
            if u.get_page() != 6 {
                "Offline".to_owned()
            } else if let Some(Some(m)) = played {
                duration(*m)
            } else if s.check_play.as_deref() == Some(&s.id) {
                "Checking…".into()
            } else if played.is_some() {
                "Unavailable".into()
            } else {
                "—".into()
            }
            .into(),
        );
        u.set_sync_note(
            if u.get_page() != 6 {
                "Saved game data".to_string()
            } else if s.failed.contains(&s.id) {
                "Read failed · retry to resume".into()
            } else if let Some(t) = s.last.get(&s.id) {
                format!("Checked {} ago", hms(t.elapsed().as_secs()))
            } else if u.get_job_busy() {
                "Reading Xbox…".into()
            } else {
                "No live report yet".into()
            }
            .into(),
        );
    }
    pub fn session_tick(&mut self, u: &Labs) {
        self.render_time(u);
        self.spoof_heartbeat_tick(u);
        let c = &self.sessions.clock;
        if self.qa
            || u.get_job_busy()
            || !u.get_signed()
            || c.running.is_none()
            || c.owner != self.hub.profile_key()
            || self.sessions.failed.contains(&c.id)
            || !c
                .last_check
                .is_some_and(|t| t.elapsed() >= Duration::from_secs(300))
        {
            return;
        }
        let id = c.id.clone();
        self.sessions.clock.last_check = Some(Instant::now());
        self.sessions.played.remove(&id);
        if let Err(e) = self.watch_title(u, &id) {
            self.read_issue(u, &id, &e);
            button_msg(u, e);
        }
    }
    pub fn session_minutes(&mut self, u: &Labs, id: &str, rows: &Facts) {
        self.sessions.check_play = None;
        self.sessions.played.insert(id.into(), minutes(rows));
        self.render_time(u);
    }
    pub fn session_cancel(&mut self, u: &Labs) {
        self.cancel_retries();
        if let Some(id) = self.sessions.check_play.take() {
            self.sessions.played.entry(id).or_default();
            self.render_time(u);
        }
    }
    fn check_minutes(&mut self, u: &Labs, id: &str) {
        if self.qa {
            return;
        }
        if self.watch_minutes(u, id).is_ok() {
            self.sessions.check_play = Some(id.into());
        } else {
            self.sessions.played.entry(id.into()).or_default();
        }
        self.render_time(u);
    }
    fn lookup_session(&mut self, u: &Labs, arg: &str) -> R<()> {
        self.lookup_scoped_session(u, arg, u.get_signed() && !self.qa)
    }
    fn lookup_scoped_session(&mut self, u: &Labs, arg: &str, connected: bool) -> R<()> {
        let id = arg
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|n| *n > 0)
            .ok_or("Enter a numeric Xbox title ID.")?
            .to_string();
        let home = u.get_page() == 7;
        if connected {
            self.open_session_game(u, &id)?;
        } else {
            let (g, p) = if let Some(g) = self.lib.iter().find(|g| g.id == id) {
                (g.clone(), 0)
            } else {
                let g = catalogue()
                    .into_iter()
                    .find(|g| g.id == id)
                    .ok_or("This title is missing from the saved library and catalogue.")?;
                (g, 3)
            };
            u.set_page(p);
            u.set_query("".into());
            u.set_filter(0);
            self.refresh(u, true);
            sync::set_game(u, &g, self.stars.contains(&id));
            u.set_notes(self.db.get("note", &id).into());
            u.set_tracking(!self.db.get("tracker", &id).is_empty());
            self.ask_selected_cover(u);
            u.set_detail(true);
        }
        u.set_return_home(home);
        self.session_view(u);
        Ok(())
    }
    pub fn session_cmd(&mut self, u: &Labs, op: &str, key: &str) -> R<String> {
        if op == "from-list" {
            u.set_queue_options(false);
            return self.queue_from_list(u, key);
        }
        if op == "sync-unlock-rows" {
            self.sync_unlock_rows(u);
            return Ok(String::new());
        }
        if op == "unlock" {
            return self.start_unlock_for(u, key, false);
        }
        if op == "retry-unlock" {
            return self.start_unlock_for(u, key, true);
        }
        if op == "tick" {
            self.poll_platform(u);
            let now = Instant::now();
            crate::expire_status(u, now);
            self.controls.expire_notice(u, now);
            self.reminders_tick(u, now);
            self.lineup_tick(u, now);
            self.queue_transfer_tick(u);
            self.render_time(u);
            return Ok(String::new());
        }
        if op == "saved" {
            if let Some((_, id)) = self.sessions.saved.iter().find(|(k, _)| k == key).cloned() {
                self.lookup_scoped_session(u, &id, u.get_page() == 6)?;
            }
            return Ok(String::new());
        }
        if op == "build-from-gamertag" {
            let gt = u.get_reference_gamertag().trim().to_owned();
            let tid_override = u.get_reference_title_id().trim().to_owned();
            if !tid_override.is_empty() && tid_override != u.get_game().id.as_str() {
                self.lookup_session(u, &tid_override)?;
            }
            return self.start_reference_queue_cmd(u, &gt);
        }
        if op.starts_with("lineup-") || matches!(op, "append-saved-queue" | "load-saved-queue" | "delete-saved-queue") {
            return self.lineup_cmd(u, op);
        }
        if op == "save-game-queue" {
            let id = self.sessions.id.clone();
            let owner = self.sessions.scope.clone();
            if id.is_empty() || owner != self.scope(u) || id != u.get_game().id.as_str() {
                return Err("Reopen Game session for this game.".into());
            }
            if self.sessions.plan.items.is_empty() {
                return Err("Add achievements to the queue before saving.".into());
            }
            self.sessions
                .plan
                .save(&self.db, &queue_key(&owner, &id))?;
            u.set_saved_queue_index(0);
            self.saved_games(u);
            return Ok("Saved queue for this game.".into());
        }
        if matches!(op, "export-queue-qr" | "import-queue-qr" | "export-queue-original") {
            return self.queue_transfer(u, op);
        }
        if op == "export-queue-sync" {
            let id = self.sessions.id.clone();
            if id.is_empty() || self.sessions.plan.items.is_empty() {
                return Err("Build or load a queue before exporting.".into());
            }
            return export(
                json!({"titleId": id, "queue": self.sessions.plan}),
                &format!("queue-sync-{id}.json"),
            );
        }
        if op == "import-queue-sync" {
            return self.session_cmd(u, "import-ref", "");
        }
        if op == "open" {
            let id = if self.sessions.clock.active() {
                self.sessions.clock.id.clone()
            } else if u.get_detail() {
                u.get_game().id.to_string()
            } else if !self.sessions.id.is_empty() {
                self.sessions.id.clone()
            } else if u.get_page() == 7 && !u.get_hero().id.is_empty() {
                u.get_hero().id.to_string()
            } else {
                u.get_rows()
                    .row_data(0)
                    .map(|g| g.id.to_string())
                    .or_else(|| {
                        self.hub
                            .titles
                            .first()
                            .or_else(|| self.lib.first())
                            .map(|g| g.id.clone())
                    })
                    .ok_or("Choose a game in Library first.")?
            };
            self.lookup_session(u, &id)?;
            return Ok(String::new());
        }
        if op == "lookup" {
            self.lookup_session(u, key)?;
            return Ok(String::new());
        }
        let id = u.get_game().id.to_string();
        let owner = self.scope(u);
        let live = u.get_page() == 6;
        if !u.get_detail()
            || u.get_tab() != 6
            || self.sessions.id != id
            || self.sessions.scope != owner
        {
            return Err("Reopen Game session for this game.".into());
        }
        if op == "sync" {
            self.cancel_retries();
        }
        if op != "clear" {
            self.sessions.clear = false;
            u.set_clear_armed(false);
        }
        if let Some(msg) = self.schedule_cmd(u, op, key)? {
            return Ok(msg);
        }
        if matches!(op, "build" | "list" | "reload") {
            self.sessions.schedule.reset_edit()
        }
        let s = &mut self.sessions;
        let c = &mut s.clock;
        match op {
            "timer" => {
                if c.active() && (c.owner != owner || c.id != id) {
                    return Err("Return to the active game and stop its session first.".into());
                }
                let mut should_start_spoof = false;
                let mut should_stop_spoof = false;
                let title_name = u.get_game().title.to_string();
                if c.running.is_some() {
                    c.pause();
                    if live && !self.qa && !s.schedule.same(&id, &owner) {
                        should_stop_spoof = true;
                    }
                } else {
                    let resuming = c.active();
                    if resuming {
                        // Do not count progress observed while the timer was paused.
                        c.baseline = None;
                    }
                    if !resuming {
                        *c = Clock {
                            id: id.clone(),
                            owner: owner.clone(),
                            name: title_name.clone(),
                            ..Default::default()
                        };
                    }
                    c.running = Some(Instant::now());
                    c.last_check = Some(Instant::now());
                    if live {
                        if (!resuming || self.qa)
                            && s.last.get(&id).is_some_and(|t| t.elapsed().as_secs() < 60)
                            && !s.failed.contains(&id)
                        {
                            c.observe(&owner, &id, &s.available);
                        } else if !self.qa && !u.get_job_busy() {
                            self.watch_title(u, &id)?;
                        }
                        if !self.qa && u.get_signed() {
                            should_start_spoof = true;
                        }
                    }
                }
                if should_stop_spoof && self.hub.is_spoofing_title(&id) {
                    self.request_stop_spoof(u);
                } else if should_start_spoof && !self.hub.is_spoofing_title(&id) {
                    let is_360 = self
                        .hub
                        .titles
                        .iter()
                        .find(|g| g.id == id)
                        .is_some_and(|g| g.devices.iter().any(|d| d.eq_ignore_ascii_case("Xbox360")));
                    if !is_360 {
                        self.request_spoof_for(u, &id, &title_name, false);
                    }
                }
            }
            "spoof" => {
                let title = u.get_game().title.to_string();
                return self.start_spoof_for(u, &id, &title);
            }
            "spoof-stop" => {
                return self.stop_spoof(u);
            }
            "event-token" => {
                return self.acquire_event_token_cmd(u, true);
            }
            "unlock-next" => {
                let next_key = s
                    .plan
                    .items
                    .iter()
                    .find(|t| {
                        s.available
                            .iter()
                            .find(|a| a.key == t.key)
                            .is_some_and(|a| !a.done())
                    })
                    .map(|t| t.key.clone())
                    .ok_or("No remaining locked achievements in this queue.")?;
                return self.start_unlock_for(u, &next_key, false);
            }
            "retry-failed" => {
                let failed_key = s
                    .plan
                    .items
                    .iter()
                    .find(|t| {
                        self.hub
                            .unlock_states
                            .get(&t.key)
                            .is_some_and(|(st, _)| *st == 3)
                    })
                    .map(|t| t.key.clone())
                    .or_else(|| {
                        self.hub
                            .unlock_states
                            .iter()
                            .find(|(_, (st, _))| *st == 3)
                            .map(|(k, _)| k.clone())
                    })
                    .ok_or("No failed unlocks to retry.")?;
                return self.start_unlock_for(u, &failed_key, true);
            }
            "end" if c.active() && c.owner == owner && c.id == id => {
                c.pause();
                c.ended = true;
                let stop_auto = self.controls.on("stop-session") && s.schedule.same(&id, &owner);
                if stop_auto {
                    s.schedule.stop();
                }
                s.schedule.retry = None;
                let report = json!({"name":c.name,"elapsedSeconds":c.time().as_secs(),"points":c.points(),"earned":c.gains.iter().map(|a|&a.name).collect::<Vec<_>>()});
                self.db.set(
                    "game-session-last",
                    &queue_key(&owner, &id),
                    &report.to_string(),
                )?;
                if stop_auto {
                    self.stop_auto_unlock_jobs(u, false);
                }
                if self.hub.is_spoofing_title(&id) && !self.qa {
                    self.request_stop_spoof(u);
                }
            }
            "report" => {
                let mut summary = serde_json::from_str::<V>(
                    &self.db.get("game-session-last", &queue_key(&owner, &id)),
                )
                .unwrap_or(V::Null);
                if c.id == id && c.owner == owner {
                    summary = json!({"name":c.name,"elapsedSeconds":c.time().as_secs(),"points":c.points(),"earned":c.gains.iter().map(|a|&a.name).collect::<Vec<_>>()});
                }
                return export(
                    json!({"titleId":id,"session":summary,"queue":s.plan}),
                    &format!("session-{id}.json"),
                );
            }
            "sync" if live && !self.qa => {
                if u.get_job_busy() {
                    return Err("Please wait for the current request.".into());
                }
                s.played.remove(&id);
                self.watch_title(u, &id)?;
            }
            "minutes" if live && !self.qa => {
                if u.get_job_busy() {
                    return Err("Please wait for the current request.".into());
                }
                self.check_minutes(u, &id);
            }
            "filter" => {
                self.render_plan(u);
                return Ok(String::new());
            }
            "reload" => {
                self.session_view(u);
                return Ok("Saved queue loaded.".into());
            }
            "build" | "list" => {
                u.set_building(op == "build");
                u.set_queue_search("".into());
            }
            _ => {
                let mut p = s.plan.clone();
                let pos = || {
                    s.plan
                        .items
                        .iter()
                        .position(|v| v.key == key)
                        .ok_or("The queue changed. Choose a target again.")
                };
                match op {
                    "add" => {
                        let item = s
                            .available
                            .iter()
                            .find(|r| r.key == key)
                            .ok_or("This achievement is unavailable.")?;
                        p.add(item);
                    }
                    "all" => {
                        for a in &s.available {
                            if a.locked() || (!live && a.state.starts_with('#')) {
                                p.add(a);
                            }
                        }
                        u.set_building(false);
                        u.set_queue_search("".into());
                    }
                    "remove" => {
                        p.items.remove(pos()?);
                    }
                    "up" => {
                        let i = pos()?;
                        if i > 0 {
                            p.items.swap(i - 1, i);
                        }
                    }
                    "down" => {
                        let i = pos()?;
                        if i + 1 < p.items.len() {
                            p.items.swap(i, i + 1);
                        }
                    }
                    "plus" | "minus" => {
                        let t = &mut p.items[pos()?];
                        t.seconds = None;
                        t.minutes = if op == "plus" {
                            (t.minutes + 5).min(1440)
                        } else {
                            t.minutes.saturating_sub(5).max(1)
                        };
                    }
                    "completed" => p
                        .items
                        .retain(|v| !s.available.iter().any(|a| a.key == v.key && a.done())),
                    "speed" => {
                        p.speed = match p.speed() {
                            1 => 2,
                            2 => 4,
                            _ => 1,
                        };
                    }
                    "clear" if !s.clear => {
                        s.clear = true;
                        u.set_clear_armed(true);
                        return Ok(String::new());
                    }
                    "clear" => {
                        p.items.clear();
                        s.clear = false;
                    }
                    _ => return Err("This action isn't available for the selected game.".into()),
                }
                p.save(&self.db, &queue_key(&owner, &id))?;
                let changed = s.plan.items.len() != p.items.len();
                s.plan = p;
                if changed {
                    self.saved_games(u);
                }
            }
        }
        self.render_time(u);
        self.render_plan(u);
        Ok(String::new())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn a(k: &str, v: &str) -> Award {
        Award {
            key: k.into(),
            state: v.into(),
            name: k.into(),
            points: 25,
            ..Default::default()
        }
    }
    #[test]
    fn earned_transitions_are_verified_once_and_isolated() {
        let mut c = Clock {
            id: "1".into(),
            owner: "a".into(),
            running: Some(Instant::now()),
            ..Default::default()
        };
        c.observe(
            "a",
            "1",
            &[a("A", "Locked"), a("B", "Unverified"), a("C", "Earned")],
        );
        let changed = [
            a("A", "Earned"),
            a("B", "Earned"),
            a("C", "Earned"),
            a("D", "Earned"),
        ];
        c.observe("b", "1", &changed);
        c.observe("a", "2", &changed);
        assert_eq!(c.points(), 0);
        c.observe("a", "1", &changed);
        c.observe("a", "1", &changed);
        assert_eq!(c.points(), 25);
        c.pause();
        let elapsed = c.time();
        assert_eq!(c.time(), elapsed);
        assert_eq!(hms(3700), "01:01:40");
    }
    #[test]
    fn queue_survives_reload_by_profile_and_title() {
        let db = Db::open(None).unwrap();
        let mut p = Plan::default();
        p.add(&a("1", "Locked"));
        p.add(&a("1", "Locked"));
        p.add(&a("2", "Earned"));
        p.save(&db, &queue_key("p", "1")).unwrap();
        assert_eq!(
            Plan::load(&db, &queue_key("p", "1")).unwrap().items.len(),
            1
        );
        for k in [queue_key("q", "1"), queue_key("p", "2")] {
            assert!(Plan::load(&db, &k).unwrap().items.is_empty());
        }
        assert_eq!(
            minutes(&vec![(
                "MinutesPlayed".into(),
                "Integer".into(),
                "244".into()
            )]),
            Some(244)
        );
        assert_eq!(minutes(&vec![]), None);
    }
    #[test]
    fn invalid_queue_save_does_not_replace_a_valid_title() {
        let db = Db::open(None).unwrap();
        let key = queue_key("p","99");
        let mut p = Plan::default();
        p.add(&a("1", "Locked"));
        p.save(&db, &key).unwrap();
        p.items[0].seconds = Some(86401);
        assert!(p.save(&db, &key).is_err());
        p.items[0].seconds = None;
        p.items = vec![p.items[0].clone(); 5001];
        assert!(p.save(&db, &key).is_err());
        let old = Plan::load(&db, &key).unwrap();
        assert_eq!(old.items.len(), 1);
        assert_eq!(old.items[0].secs(), 900);
    }
    #[test]
    fn simultaneous_zero_second_delay_survives_save_and_reload() {
        let db = Db::open(None).unwrap();
        let mut p = Plan::default();
        p.add(&a("1", "Locked"));
        p.items[0].minutes = 0;
        p.items[0].seconds = Some(0);
        p.save(&db, &queue_key("p", "99")).unwrap();
        let loaded = Plan::load(&db, &queue_key("p", "99")).unwrap();
        assert_eq!(loaded.items.len(), 1);
        assert_eq!(loaded.items[0].secs(), 0);
    }
}
