//! Multi-game reminders. A lineup stores only ordered title IDs and a checkpoint.
//! The individual saved plans remain authoritative and are never merged or replaced.
use super::*;

const STORE: &str = "session-lineup-v1";
const MAX_GAMES: usize = 128;
const MAX_TARGETS: usize = 20_000;

#[derive(Default, Debug, Serialize, Deserialize)]
struct Order {
    ids: Vec<String>,
    gap: u32,
    next: Option<Position>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Position {
    game: String,
    key: String,
    wait_ms: u64,
}

impl Order {
    fn load(db: &Db, owner: &str) -> R<Self> {
        let data = db.get(STORE, owner);
        if data.is_empty() {
            return Ok(Self::default());
        }
        let invalid = "Multi-game queue is unreadable. The saved data was left intact.";
        let order: Self = serde_json::from_str(&data).map_err(|_| invalid)?;
        let mut seen = HashSet::new();
        if order.gap > 86400
            || order.ids.len() > MAX_GAMES
            || order
                .ids
                .iter()
                .any(|id| id.parse::<u32>().unwrap_or(0) == 0 || !seen.insert(id))
            || order
                .next
                .as_ref()
                .is_some_and(|p| !order.ids.contains(&p.game) || p.wait_ms > 172_800_000)
        {
            return Err(invalid.into());
        }
        Ok(order)
    }

    fn save(&self, db: &Db, owner: &str) -> R<()> {
        db.set(STORE, owner, &serde_json::to_string(self).map_err(err)?)
    }

    fn append(&mut self, id: String) -> R<usize> {
        if self.ids.contains(&id) {
            return Err("That game is already in this lineup.".into());
        }
        if self.ids.len() >= MAX_GAMES {
            return Err(format!("A lineup can hold at most {MAX_GAMES} games."));
        }
        self.ids.push(id);
        Ok(self.ids.len() - 1)
    }

    fn edit(&mut self, index: usize, op: &str) -> R<usize> {
        if index >= self.ids.len() {
            return Err("Choose a game in the lineup first.".into());
        }
        let dest = match op {
            "lineup-up" => index.saturating_sub(1),
            "lineup-down" => (index + 1).min(self.ids.len() - 1),
            "lineup-remove" => {
                let id = self.ids.remove(index);
                if self.next.as_ref().is_some_and(|p| p.game == id) {
                    self.next = None;
                }
                return Ok(index.min(self.ids.len().saturating_sub(1)));
            }
            _ => return Err("Unknown lineup action.".into()),
        };
        if dest != index {
            self.ids.swap(index, dest);
            self.next = None;
        }
        Ok(dest)
    }
}

struct Reminder {
    index: usize,
    key: String,
    name: String,
    at: u64,
}

struct Run {
    owner: String,
    order: Order,
    reminders: Vec<Reminder>,
    cursor: usize,
    base: u64,
    started: Option<Instant>,
}

impl Run {
    fn build(
        db: &Db,
        owner: &str,
        order: Order,
        start: usize,
        now: Instant,
        mut earned: impl FnMut(&str) -> HashSet<String>,
    ) -> R<Self> {
        if start >= order.ids.len() {
            return Err("Add a saved game to the lineup first.".into());
        }
        let mut reminders = vec![];
        let mut at = 0u64;
        for (index, id) in order.ids.iter().enumerate().skip(start) {
            let plan = Plan::load(db, &queue_key(owner, id))?;
            if plan.items.is_empty() {
                return Err(format!("Queue for game {id} is empty. Save its targets or remove the game from the lineup."));
            }
            let resume = order
                .next
                .as_ref()
                .filter(|p| index == start && p.game == *id);
            let first = if let Some(pos) = resume {
                plan.items
                    .iter()
                    .position(|item| item.key == pos.key)
                    .ok_or("The saved game changed. Choose a starting game and use Start here.")?
            } else {
                0
            };
            let done = earned(id);
            let mut first_pending = true;
            let mut pace_ms = 0u64;
            let speed = u64::from(plan.speed());
            for (i, target) in plan.items.iter().enumerate().skip(first) {
                if done.contains(&target.key) {
                    continue;
                }
                if reminders.len() >= MAX_TARGETS {
                    return Err(format!("Limit a run to {MAX_TARGETS} reminders."));
                }
                if first_pending && !reminders.is_empty() {
                    // The gap between games is in real seconds, independent of title pace.
                    at += u64::from(order.gap) * 1000;
                }
                first_pending = false;
                if let Some(pos) = resume.filter(|_| i == first) {
                    at += pos.wait_ms;
                } else {
                    pace_ms += u64::from(target.secs()) * 1000;
                    at += pace_ms / speed;
                    pace_ms %= speed;
                }
                reminders.push(Reminder {
                    index,
                    key: target.key.clone(),
                    name: target.title.clone(),
                    at,
                });
            }
        }
        if reminders.is_empty() {
            return Err("No pending targets from the chosen game onward.".into());
        }
        Ok(Self {
            owner: owner.into(),
            order,
            reminders,
            cursor: 0,
            base: 0,
            started: Some(now),
        })
    }

    fn elapsed(&self, now: Instant) -> u64 {
        self.base
            + self
                .started
                .map_or(0, |t| now.saturating_duration_since(t).as_millis() as u64)
    }

    fn checkpoint(&mut self, db: &Db, now: Instant) -> R<()> {
        let elapsed = self.elapsed(now);
        self.order.next = self.reminders.get(self.cursor).map(|cue| Position {
            game: self.order.ids[cue.index].clone(),
            key: cue.key.clone(),
            wait_ms: cue.at.saturating_sub(elapsed),
        });
        self.order.save(db, &self.owner)
    }

    fn pause(&mut self, now: Instant) {
        self.base = self.elapsed(now);
        self.started = None;
    }

    fn advance(&mut self, db: &Db, now: Instant) -> R<usize> {
        if self.started.is_none() {
            return Ok(0);
        }
        let elapsed = self.elapsed(now);
        let before = self.cursor;
        while self
            .reminders
            .get(self.cursor)
            .is_some_and(|cue| cue.at <= elapsed)
        {
            self.cursor += 1;
        }
        if self.cursor != before {
            if let Err(e) = self.checkpoint(db, now) {
                self.cursor = before;
                self.pause(now);
                return Err(format!("Lineup paused. Could not save progress. {e}"));
            }
        }
        Ok(self.cursor - before)
    }
}

#[derive(Default)]
pub(crate) struct Lineup {
    run: Option<Run>,
    delete_id: Option<(String, String, Instant)>,
}

impl Lineup {
    pub(crate) fn active(&self) -> bool {
        self.run.is_some()
    }
    pub(crate) fn is_paused(&self) -> bool {
        self.run.as_ref().is_some_and(|r| r.started.is_none())
    }
    pub(crate) fn pause_active(&mut self, now: Instant) {
        if let Some(r) = &mut self.run {
            r.pause(now);
        }
    }
}

impl App {
    pub(super) fn saved_id(&self, u: &Labs) -> R<String> {
        let idx = usize::try_from(u.get_saved_queue_index()).unwrap_or_default();
        idx.checked_sub(1)
            .and_then(|i| self.sessions.saved.get(i))
            .map(|(_, id)| id.clone())
            .ok_or_else(|| "Choose a saved game queue first.".into())
    }

    pub(crate) fn lineup_title(&self, id: &str) -> String {
        self.hub
            .titles
            .iter()
            .chain(self.lib.iter())
            .chain(self.catalog.iter())
            .find(|g| g.id == id)
            .map(|g| g.name.clone())
            .unwrap_or_else(|| format!("Game {id}"))
    }

    pub(super) fn refresh_lineup(&self, u: &Labs) -> R<()> {
        let scope = &self.sessions.scope;
        let order = Order::load(&self.db, scope)?;
        let labels = order
            .ids
            .iter()
            .enumerate()
            .map(|(i, id)| {
                let name = self.lineup_title(id);
                let saved = self.sessions.saved.iter().any(|(_, sid)| sid == id);
                let status = if !saved {
                    " · empty"
                } else if order.next.as_ref().is_some_and(|p| p.game == *id) {
                    " · resume"
                } else {
                    ""
                };
                SharedString::from(format!("{}. {name} · {id}{status}", i + 1))
            })
            .collect::<Vec<_>>();
        let current = u
            .get_lineup_index()
            .max(0)
            .min((labels.len() as i32 - 1).max(0));
        u.set_lineup_titles(model(labels));
        u.set_lineup_index(current);
        u.set_lineup_gap(order.gap.to_string().into());
        u.set_lineup_resume(order.next.is_some());
        self.lineup_display(u, Instant::now());
        Ok(())
    }

    fn lineup_display(&self, u: &Labs, now: Instant) {
        let run = self
            .sessions
            .lineup
            .run
            .as_ref()
            .filter(|r| r.owner == self.sessions.scope);
        u.set_lineup_running(run.is_some());
        u.set_lineup_paused(run.is_some_and(|r| r.started.is_none()));
        let mut status = String::new();
        if let Some(r) = run {
            if let Some(cue) = r.reminders.get(r.cursor) {
                let wait = hms(cue.at.saturating_sub(r.elapsed(now)).div_ceil(1000));
                let mode = if r.started.is_none() {
                    "Paused"
                } else {
                    "Next"
                };
                status = format!(
                    "{mode} {wait} · Game {}/{} · {} · {}",
                    cue.index + 1,
                    r.order.ids.len(),
                    self.lineup_title(&r.order.ids[cue.index]),
                    cue.name
                );
            }
        }
        u.set_lineup_status(status.into());
    }

    pub(crate) fn lineup_display_now(&self, u: &Labs, now: Instant) {
        self.lineup_display(u, now);
    }

    pub(super) fn lineup_tick(&mut self, u: &Labs, now: Instant) {
        let Some(run) = &mut self.sessions.lineup.run else {
            return;
        };
        if run.owner != "local" && run.owner != self.hub.profile_key() {
            self.sessions.lineup.run = None;
            self.stop_auto_unlock_jobs(u, true);
            self.lineup_display(u, now);
            return;
        }
        let owner = run.owner.clone();
        let before = run.cursor;
        let count = match run.advance(&self.db, now) {
            Ok(n) => n,
            Err(e) => {
                button_msg(u, e);
                0
            }
        };
        if count > 0 {
            let live_auto = self.is_live_auto_unlock_ready(&owner);
            let run = self.sessions.lineup.run.as_ref().unwrap();
            let due_items: Vec<(String, String, String)> = run.reminders[before..run.cursor]
                .iter()
                .map(|c| (run.order.ids[c.index].clone(), c.key.clone(), c.name.clone()))
                .collect();
            let finished = run.cursor == run.reminders.len();
            let active = owner == self.sessions.scope;
            if finished {
                self.sessions.lineup.run = None;
                if active {
                    u.set_lineup_resume(false);
                }
            }
            if live_auto {
                for (title_id, key, name) in due_items {
                    self.hub.auto_unlock_queue.push_back(hub::PendingAutoUnlock {
                        title_id,
                        key,
                        name,
                        from_lineup: true,
                    });
                }
                if finished {
                    self.hub.auto_unlock_finish_lineup = true;
                }
                self.pump_auto_unlock(u);
            } else if let Some((title_id, _, target)) = due_items.first() {
                let others = if count > 1 {
                    format!(" and {} more", count - 1)
                } else {
                    String::new()
                };
                let msg = format!("{} · {target}{others}", self.lineup_title(title_id));
                if finished && self.controls.on("complete") {
                    self.controls
                        .alert(u, "Lineup reminders complete", &msg, self.qa);
                } else if self.controls.on("due") {
                    self.controls.alert(u, "Lineup reminder", &msg, self.qa);
                }
            }
            if finished && active {
                let _ = self.refresh_lineup(u);
            }
        }
        self.lineup_display(u, now);
    }

    pub(super) fn lineup_cmd(&mut self, u: &Labs, op: &str) -> R<String> {
        let owner = self.scope(u);
        if !u.get_detail()
            || u.get_tab() != 6
            || owner != self.sessions.scope
            || self.sessions.id != u.get_game().id.as_str()
        {
            return Err("Reopen Game session for this game.".into());
        }
        let mut order = Order::load(&self.db, &owner)?;
        let selected = usize::try_from(u.get_lineup_index()).unwrap_or(usize::MAX);
        let now = Instant::now();
        let armed = self.sessions.lineup.delete_id.take();
        if matches!(op, "load-saved-queue" | "lineup-open") {
            let id = if op == "lineup-open" {
                order
                    .ids
                    .get(selected)
                    .ok_or("Choose a lineup entry.")?
                    .clone()
            } else {
                self.saved_id(u)?
            };
            self.lookup_scoped_session(u, &id, u.get_page() == 6)?;
            u.set_saved_queues_open(false);
            return Ok("Saved game loaded.".into());
        }
        if let Some(r) = &mut self.sessions.lineup.run {
            if r.owner != owner {
                return Err("Stop the lineup in its original library first.".into());
            }
            match op {
                "lineup-pause" if r.started.is_none() => {
                    r.started = Some(now);
                    self.pump_auto_unlock(u);
                }
                "lineup-pause" | "lineup-stop" => {
                    r.pause(now);
                    r.checkpoint(&self.db, now)?;
                    if op == "lineup-stop" {
                        self.sessions.lineup.run = None;
                        self.stop_auto_unlock_jobs(u, true);
                    }
                }
                _ => return Err("Stop the running lineup before editing it.".into()),
            }
            self.refresh_lineup(u)?;
            return Ok(if op == "lineup-stop" {
                "Stopped. Resume from the saved position.".into()
            } else {
                String::new()
            });
        }
        if op == "delete-saved-queue" {
            let target = self.saved_id(u)?;
            if self.sessions.schedule.active() && self.sessions.schedule.same(&target, &owner) {
                return Err("Stop the game’s auto unlock before deleting its queue.".into());
            }
            if order.ids.contains(&target) {
                return Err(
                    "Remove this game from the lineup before deleting its saved queue.".into(),
                );
            }
            if !armed.is_some_and(|(scope, id, deadline)| {
                scope == owner && id == target && now < deadline
            }) {
                self.sessions.lineup.delete_id =
                    Some((owner.clone(), target.clone(), now + Duration::from_secs(8)));
                return Ok(format!(
                    "Press Delete again within 8 seconds to remove the saved queue for {}.",
                    self.lineup_title(&target)
                ));
            }
            self.db
                .set("game-session-queue", &queue_key(&owner, &target), "")?;
            if self.sessions.id == target {
                self.sessions.plan = Plan::default();
                self.render_plan(u);
            }
            u.set_saved_queue_index(0);
            self.saved_games(u);
            return Ok("Saved queue deleted.".into());
        }
        if matches!(
            op,
            "append-saved-queue" | "lineup-up" | "lineup-down" | "lineup-remove"
        ) {
            let index = if op == "append-saved-queue" {
                order.append(self.saved_id(u)?)?
            } else {
                order.edit(selected, op)?
            };
            order.save(&self.db, &owner)?;
            self.refresh_lineup(u)?;
            u.set_lineup_index(index as i32);
            return Ok(format!(
                "{} games in this lineup. Single-game queues are unchanged.",
                order.ids.len()
            ));
        }
        order.gap = u
            .get_lineup_gap()
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|g| *g <= 86400)
            .ok_or("Enter a gap from 0 to 86400 seconds.")?;
        if op == "lineup-gap" {
            order.save(&self.db, &owner)?;
            return Ok("Time between games saved.".into());
        }
        if self.sessions.schedule.active() {
            return Err("Stop single-game auto unlock before starting a lineup.".into());
        }
        let start = match op {
            "lineup-start" => {
                order.next = None;
                0
            }
            "lineup-here" => {
                order.next = None;
                selected
            }
            "lineup-resume" => order
                .next
                .as_ref()
                .and_then(|p| order.ids.iter().position(|id| id == &p.game))
                .ok_or("No pending target to resume.")?,
            _ => return Err("Select a saved game or start a lineup.".into()),
        };
        let mut run = Run::build(&self.db, &owner, order, start, now, |id| {
            self.game_awards(id, owner != "local")
                .into_iter()
                .filter(Award::done)
                .map(|a| a.key)
                .collect()
        })?;
        let first_title = run
            .reminders
            .first()
            .and_then(|c| run.order.ids.get(c.index))
            .cloned();
        run.checkpoint(&self.db, now)?;
        self.sessions.lineup.run = Some(run);
        self.hub.auto_unlock_queue.retain(|item| !item.from_lineup);
        self.hub.auto_unlock_finish_lineup = false;
        self.hub.auto_unlock_failures = 0;
        self.hub.auto_unlock_spoof_tried = None;
        if self.is_live_auto_unlock_ready(&owner) {
            if let Some(tid) = first_title {
                let _ = self.maybe_start_auto_spoof(u, &tid);
            }
            self.lineup_tick(u, now);
        }
        self.refresh_lineup(u)?;
        Ok(if self.is_live_auto_unlock_ready(&owner) {
            "Multi-game auto unlock started. Each game keeps its own queue and speed.".into()
        } else {
            "Local reminders started. Each game keeps its own queue and speed.".into()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (Db, Order) {
        let db = Db::open(None).unwrap();
        let mut order = Order {
            gap: 7,
            ..Default::default()
        };
        for id in ["100", "200"] {
            let plan = Plan {
                items: vec![Target {
                    key: "n/win".into(),
                    title: format!("Win in {id}"),
                    minutes: 0,
                    seconds: Some(4),
                }],
                speed: if id == "100" { 1 } else { 2 },
            };
            plan.save(&db, &queue_key("p", id)).unwrap();
            order.append(id.into()).unwrap();
        }
        order.save(&db, "p").unwrap();
        (db, order)
    }

    #[test]
    fn profile_scoped_lineup_preserves_ids_and_independent_pacing() {
        let (db, order) = setup();
        assert!(Order::load(&db, "q").unwrap().ids.is_empty());
        let now = Instant::now();
        let run = Run::build(&db, "p", order, 0, now, |_| HashSet::new()).unwrap();
        assert_eq!(run.reminders.len(), 2);
        assert_eq!(run.reminders[0].at, 4000);
        assert_eq!(run.reminders[1].at, 13000);
        assert_eq!(run.reminders[1].index, 1);
        assert_eq!(run.reminders[1].key, run.reminders[0].key);
        assert_eq!(run.reminders[1].name, "Win in 200");
        for id in ["100", "200"] {
            let plan = Plan::load(&db, &queue_key("p", id)).unwrap();
            assert_eq!(plan.items.len(), 1);
            assert_eq!(plan.items[0].title, format!("Win in {id}"));
        }
    }

    #[test]
    fn pause_restart_and_finish_checkpoint_during_game_gap() {
        let (db, order) = setup();
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        let mut run = Run::build(&db, "p", order, 0, start, |_| HashSet::new()).unwrap();
        run.checkpoint(&db, start).unwrap();
        assert_eq!(run.advance(&db, at(3)).unwrap(), 0);
        assert_eq!(run.advance(&db, at(4)).unwrap(), 1);
        run.pause(at(5));
        run.checkpoint(&db, at(5)).unwrap();
        assert_eq!(run.advance(&db, at(500)).unwrap(), 0);
        let saved = Order::load(&db, "p").unwrap();
        assert_eq!(saved.next.as_ref().unwrap().game, "200");
        let mut next = Run::build(&db, "p", saved, 1, at(500), |_| HashSet::new()).unwrap();
        assert_eq!(next.advance(&db, at(507)).unwrap(), 0);
        assert_eq!(next.advance(&db, at(508)).unwrap(), 1);
        assert_eq!(next.advance(&db, at(509)).unwrap(), 0);
        assert!(Order::load(&db, "p").unwrap().next.is_none());
    }

    #[test]
    fn reordering_or_removing_a_game_never_deletes_the_saved_queue() {
        let (db, mut order) = setup();
        assert!(order.append("100".into()).is_err());
        assert!(order.edit(2, "lineup-up").is_err());
        assert_eq!(order.edit(1, "lineup-up").unwrap(), 0);
        assert_eq!(order.ids, ["200", "100"]);
        assert_eq!(order.edit(0, "lineup-down").unwrap(), 1);
        order.edit(0, "lineup-remove").unwrap();
        order.save(&db, "p").unwrap();
        assert_eq!(Order::load(&db, "p").unwrap().ids, ["200"]);
        assert_eq!(
            Plan::load(&db, &queue_key("p", "100")).unwrap().items.len(),
            1
        );
    }

    #[test]
    fn completed_games_skip_the_gap_and_missing_plans_do_not_start() {
        let (db, order) = setup();
        let run = Run::build(&db, "p", order, 0, Instant::now(), |id| {
            if id == "100" {
                HashSet::from(["n/win".into()])
            } else {
                HashSet::new()
            }
        })
        .unwrap();
        assert_eq!(run.reminders.len(), 1);
        assert_eq!(run.reminders[0].at, 2000);
        db.set("game-session-queue", &queue_key("p", "200"), "")
            .unwrap();
        assert!(Run::build(
            &db,
            "p",
            Order::load(&db, "p").unwrap(),
            0,
            Instant::now(),
            |_| HashSet::new()
        )
        .is_err());
        assert!(Order::load(&db, "p").unwrap().next.is_none());
        db.set(STORE, "p", "broken").unwrap();
        assert!(Order::load(&db, "p").is_err());
        assert_eq!(db.get(STORE, "p"), "broken");
    }
}
