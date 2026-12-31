//! Local reminders never write a progress state. Times are offsets from a
//! monotonic clock. The queue is snapshotted until it is stopped or finished.
use super::*;
#[derive(Clone, Debug)]
pub(super) struct Cue {
    pub(super) key: String,
    pub(super) name: String,
    pub(super) at: u64,
}
#[derive(Default)]
pub(crate) struct Schedule {
    pub(crate) scope: String,
    pub(crate) id: String,
    cues: Vec<Cue>,
    cursor: usize,
    base: u64,
    started: Option<Instant>,
    pub(super) selected: HashSet<String>,
    pub(super) selecting: bool,
    pub(super) edit: String,
    confirmed: HashSet<String>,
    pub(super) retry: Option<(String, Instant, u8)>,
    pub(super) attempts: u8,
}
impl Target {
    pub(super) fn secs(&self) -> u32 {
        self.seconds.unwrap_or(self.minutes * 60)
    }
    pub(super) fn delay(&self) -> String {
        let d = self.secs();
        if d % 60 == 0 && d > 0 {
            format!("{} min", d / 60)
        } else {
            hms(d as u64)
        }
    }
    fn change(&mut self, secs: u32) {
        self.minutes = secs.div_ceil(60).max(1);
        self.seconds = Some(secs);
    }
}
pub(super) fn parse_span(text: &str) -> R<u32> {
    let f = text
        .trim()
        .split(':')
        .map(|s| {
            s.parse::<u32>()
                .map_err(|_| "Use whole minutes or HH:MM:SS.")
        })
        .collect::<Result<Vec<_>, _>>()?;
    match f.as_slice() {
        [m] if *m <= 1440 => Ok(*m * 60),
        [h, m] if *h < 24 && *m < 60 => Ok(h * 3600 + m * 60),
        [h, m, s] if *h < 24 && *m < 60 && *s < 60 => Ok(h * 3600 + m * 60 + s),
        [24, 0, 0] | [24, 0] => Ok(86400),
        _ => Err("Choose a delay between 00:00:00 and 24:00:00.".into()),
    }
}
impl Schedule {
    pub(crate) fn active(&self) -> bool {
        self.cursor < self.cues.len()
    }
    pub(crate) fn is_paused(&self) -> bool {
        self.active() && self.started.is_none()
    }
    pub(crate) fn mark_confirmed(&mut self, key: &str) {
        self.confirmed.insert(key.to_owned());
    }
    pub(crate) fn is_confirmed(&self, key: &str) -> bool {
        self.confirmed.contains(key)
    }
    pub(crate) fn pause(&mut self, now: Instant) {
        self.base = self.elapsed(now);
        self.started = None;
    }
    pub(super) fn stop(&mut self) {
        self.cues.clear();
        self.cursor = 0;
        self.base = 0;
        self.started = None;
        self.confirmed.clear();
    }
    fn elapsed(&self, now: Instant) -> u64 {
        self.base
            + self
                .started
                .map_or(0, |t| now.saturating_duration_since(t).as_millis() as u64)
    }
    pub(super) fn same(&self, id: &str, owner: &str) -> bool {
        self.id == id && self.scope == owner
    }
    pub(super) fn reconcile(&mut self, rows: &[Award]) {
        for a in rows.iter().filter(|a| a.done()) {
            self.confirmed.insert(a.key.clone());
        }
    }
    fn start(&mut self, id: &str, owner: &str, p: &Plan, rows: &[Award], now: Instant) -> R<()> {
        if self.active() {
            return Err("A schedule is already running. Stop it before changing games.".into());
        }
        let mut acc = 0u64;
        let mut next = Vec::new();
        let data: HashMap<_, _> = rows.iter().map(|a| (&a.key, a)).collect();
        for t in &p.items {
            let Some(a) = data.get(&t.key) else { continue };
            if a.done() {
                continue;
            }
            acc += u64::from(t.secs()) * 1000;
            next.push(Cue {
                key: t.key.clone(),
                name: a.name.clone(),
                at: acc / u64::from(p.speed()),
            });
        }
        if next.is_empty() {
            return Err(
                "Add a remaining achievement to the queue or refresh this game first.".into(),
            );
        }
        self.stop();
        self.id = id.to_owned();
        self.scope = owner.to_owned();
        self.cues = next;
        self.started = Some(now);
        self.reset_edit();
        Ok(())
    }
    pub(super) fn reset_edit(&mut self) {
        self.edit.clear();
        self.selecting = false;
        self.selected.clear();
    }
    fn due_cues(&mut self, now: Instant) -> (Vec<Cue>, bool) {
        if !self.active() || self.started.is_none() {
            return (vec![], false);
        }
        let at = self.elapsed(now);
        let mut out = vec![];
        while let Some(c) = self.cues.get(self.cursor) {
            if c.at > at {
                break;
            }
            if !self.confirmed.contains(&c.key) {
                out.push(c.clone());
            }
            self.cursor += 1;
        }
        if !self.active() {
            self.pause(now);
            return (out, true);
        }
        (out, false)
    }
    #[cfg(test)]
    fn due(&mut self, now: Instant) -> (Vec<String>, bool) {
        let (cues, done) = self.due_cues(now);
        (cues.into_iter().map(|c| c.name).collect(), done)
    }
    fn display(&self, u: &Labs, s: &Sessions, now: Instant, active_unlock: Option<&str>) {
        let ours = self.same(&s.id, &s.scope);
        let unlocking_now = active_unlock.is_some();
        let busy = self.active() || (ours && unlocking_now);
        let paused = self.active() && self.started.is_none();
        u.set_planning(busy && ours);
        u.set_plan_paused(busy && ours && paused);
        u.set_plan_away(busy && !ours);
        let mut status = if ours && !self.cues.is_empty() {
            "Finished"
        } else {
            "Ready"
        }
        .to_owned();
        let mut eta = "Start to see finish time".to_string();
        let mut clock = String::new();
        if let Some(unlock_name) = active_unlock.filter(|_| ours && !self.active()) {
            status = format!("Unlocking · {}/{}", self.cues.len(), self.cues.len());
            eta = "Unlocking achievement…".into();
            u.set_next_goal(unlock_name.into());
            u.set_plan_time("Unlocking…".into());
        } else if let Some(item) = self.cues.get(self.cursor).filter(|_| ours) {
            let t = self.elapsed(now);
            let remain = self
                .cues
                .last()
                .unwrap()
                .at
                .saturating_sub(t)
                .div_ceil(1000);
            let until = item.at.saturating_sub(t).div_ceil(1000);
            clock = hms(until);
            status = format!(
                "{} · {}/{}",
                if paused {
                    "Paused"
                } else if unlocking_now {
                    "Unlocking"
                } else {
                    "Running"
                },
                self.cursor + 1,
                self.cues.len()
            );
            eta = if paused {
                "Auto unlock paused".into()
            } else {
                format!("Finish {}", controls::stamp(remain))
            };
            u.set_next_goal(active_unlock.unwrap_or(item.name.as_str()).into());
            u.set_plan_time(format!("{} left", hms(remain)).into());
        } else if busy {
            status = "Other game active".into();
        }
        u.set_schedule_state(status.into());
        u.set_until(clock.into());
        u.set_finish(eta.into());
        u.set_retry_note(
            self.retry
                .as_ref()
                .filter(|r| r.0 == s.id)
                .map(|(_, at, n)| {
                    format!(
                        "Retry {n}/2 in {}s",
                        at.saturating_duration_since(now).as_secs() + 1
                    )
                })
                .unwrap_or_default()
                .into(),
        );
    }
}

pub(super) fn add_reference_timing_variation(gap_seconds: u32, delta_choice: i32) -> u32 {
    if gap_seconds == 0 {
        return 0;
    }
    let max_var: i32 = if gap_seconds < 3600 { 60 } else { 300 };
    let clamped = delta_choice.clamp(-max_var, max_var);
    let adjusted = (gap_seconds as i64) + (clamped as i64);
    adjusted.clamp(1, 86400) as u32
}

pub(super) fn build_plan_from_reference(
    unlocks: &[xbox::ReferenceUnlock],
    rows: &[Award],
    vary: bool,
) -> R<(Plan, usize)> {
    use rand::Rng;
    let mut rng = rand::thread_rng();
    let mut by_id: HashMap<String, &Award> = HashMap::new();
    let mut by_name: HashMap<String, Vec<&Award>> = HashMap::new();
    let norm = |s: &str| -> String {
        s.chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(|c| c.to_lowercase())
            .collect()
    };
    for a in rows {
        if a.key.is_empty() {
            continue;
        }
        if let Some(aid) = a.key.strip_prefix("x/").and_then(|s| s.rsplit('/').next()) {
            if !aid.is_empty() {
                by_id.insert(aid.to_owned(), a);
            }
        }
        by_name.entry(norm(&a.name)).or_default().push(a);
    }
    let mut plan = Plan::default();
    let mut skipped = 0usize;
    let mut prev_ts: Option<u64> = None;
    for u in unlocks {
        let matched = (!u.id.is_empty())
            .then(|| by_id.get(&u.id).copied())
            .flatten()
            .or_else(|| {
                by_name
                    .get(&norm(&u.name))
                    .and_then(|v| (v.len() == 1).then_some(v[0]))
            });
        let Some(a) = matched else {
            skipped += 1;
            continue;
        };
        if a.done() || a.key.is_empty() || plan.items.iter().any(|t| t.key == a.key) {
            skipped += 1;
            continue;
        }
        let idx = plan.items.len();
        plan.add(a);
        if idx == plan.items.len() {
            skipped += 1;
            continue;
        }
        let gap: u32 = match (prev_ts, (u.timestamp > 0).then_some(u.timestamp)) {
            (Some(before), Some(cur)) => cur.saturating_sub(before).min(86400) as u32,
            (None, _) => 0,
            (_, None) => 300,
        };
        let secs = if idx == 0 {
            if gap == 0 { 60 } else { gap }
        } else if vary && gap > 0 {
            let max_var: i32 = if gap < 3600 { 60 } else { 300 };
            let delta = rng.gen_range(-max_var..=max_var);
            add_reference_timing_variation(gap, delta)
        } else {
            gap
        };
        plan.items[idx].change(secs);
        if u.timestamp > 0 {
            prev_ts = Some(u.timestamp);
        }
    }
    if plan.items.is_empty() {
        return Err("No remaining locked achievements matched that player's unlocks for this game.".into());
    }
    Ok((plan, skipped))
}

// Import only explicit same-title data. Raw exports, identity and other fields
// never enter the saved queue. Unknown and duplicate names are skipped.
fn import_reference(doc: &V, id: &str, rows: &[Award]) -> R<(Plan, usize)> {
    let invalid = "Select a queue or achievement export for this title.";
    let val = |v: &V| {
        v.as_str()
            .map(str::to_owned)
            .or_else(|| v.as_u64().map(|n| n.to_string()))
            .unwrap_or_default()
    };
    let doc = if let Some(games) = doc.get("games").and_then(V::as_array) {
        let mut matched = games.iter().filter(|v| val(&v["titleId"]) == id);
        let game = matched
            .next()
            .ok_or("This collection has no report for the current game.")?;
        if matched.next().is_some() {
            return Err("Multiple reports for this game. Choose a single export.".into());
        }
        game
    } else {
        doc
    };
    let tid = val(doc
        .get("titleId")
        .or_else(|| doc.get("TitleId"))
        .unwrap_or(&V::Null));
    if tid != id {
        return Err("Reference title ID is missing or belongs to a different game.".into());
    }
    let mut plan = Plan::default();
    let mut skipped = 0;
    let mut staged = vec![];
    let mut names: HashMap<_, Vec<&Award>> = HashMap::new();
    for a in rows {
        names
            .entry(a.name.trim().to_lowercase())
            .or_default()
            .push(a);
    }
    if let Some(q) = doc.get("queue") {
        let p: Plan = serde_json::from_value(q.clone()).map_err(|_| invalid)?;
        if p.items.len() > 5000 {
            return Err("The reference is too large.".into());
        }
        plan.speed = p.speed();
        for t in p.items {
            let Some(a) = rows
                .iter()
                .find(|r| r.key == t.key && !r.key.is_empty() && !r.done())
            else {
                skipped += 1;
                continue;
            };
            if t.minutes > 1440 || t.seconds.is_some_and(|s| s > 86400) {
                return Err("Invalid delay in saved queue.".into());
            }
            let i = plan.items.len();
            plan.add(a);
            if i == plan.items.len() {
                skipped += 1;
            } else {
                plan.items[i].change(t.secs());
            }
        }
    } else {
        let list = doc
            .get("achievements")
            .or_else(|| doc.get("Achievements"))
            .or_else(|| doc.get("report"))
            .and_then(V::as_array)
            .ok_or(invalid)?;
        if list.len() > 5000 {
            return Err("The reference is too large.".into());
        }
        for v in list {
            let n = if v.is_array() {
                val(&v[0])
            } else {
                val(v.get("name").or_else(|| v.get("Name")).unwrap_or(&V::Null))
            };
            if !v["titleId"].is_null() && val(&v["titleId"]) != id {
                return Err("The export contains a different title.".into());
            }
            let Some([a]) = names.get(&n.trim().to_lowercase()).map(Vec::as_slice) else {
                skipped += 1;
                continue;
            };
            let aid = val(&v["id"]);
            if a.done()
                || a.key.is_empty()
                || (!aid.is_empty()
                    && a.key.starts_with("x/")
                    && a.key.rsplit('/').next() != Some(aid.as_str()))
            {
                skipped += 1;
                continue;
            }
            let at = v
                .pointer("/progression/timeUnlocked")
                .or_else(|| v.get("timeUnlocked"))
                .or_else(|| v.get("TimeUnlocked"))
                .and_then(V::as_str)
                .and_then(xbox::parse_rfc3339_utc)
                .and_then(|d| d.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .filter(|v| *v > 0);
            let earned = at.is_some()
                || records::earned(&val(&v["progressState"]))
                || v["unlocked"] == true
                || (v.is_array() && records::earned(&val(&v[2])));
            if !earned {
                skipped += 1;
                continue;
            }
            staged.push((at, *a));
        }
        staged.sort_by_key(|(t, _)| t.unwrap_or(u64::MAX));
        let mut last = None;
        for (t, a) in staged {
            let i = plan.items.len();
            plan.add(a);
            if i == plan.items.len() {
                skipped += 1;
                continue;
            }
            if let (Some(before), Some(at)) = (last, t) {
                plan.items[i].change(at.saturating_sub(before).min(86400) as u32);
            }
            last = t;
        }
    }
    if plan.items.is_empty() {
        return Err(
            "No matching remaining achievements in this file. Your queue is unchanged.".into(),
        );
    }
    Ok((plan, skipped))
}

impl App {
    pub(crate) fn schedule_display_now(&self, u: &Labs, now: Instant) {
        let active_unlock = self.hub.active_auto_unlock_name(&self.sessions.id);
        self.sessions
            .schedule
            .display(u, &self.sessions, now, active_unlock);
    }
    pub(crate) fn reminders_tick(&mut self, u: &Labs, now: Instant) {
        let live_auto = self.is_live_auto_unlock_ready(&self.sessions.schedule.scope);
        let sched_id = self.sessions.schedule.id.clone();
        let (due, finished) = self.sessions.schedule.due_cues(now);
        if live_auto {
            for cue in due {
                self.hub.auto_unlock_queue.push_back(hub::PendingAutoUnlock {
                    title_id: sched_id.clone(),
                    key: cue.key,
                    name: cue.name,
                    from_lineup: false,
                });
            }
            if finished {
                self.hub.auto_unlock_finish_pending = true;
            }
            self.pump_auto_unlock(u);
        } else if !due.is_empty() || finished {
            let count = due.len();
            let text = match count {
                0 => "All scheduled items have been processed.".into(),
                1 => due[0].name.clone(),
                _ => format!("{} and {} more targets", due[0].name, count - 1),
            };
            if finished && self.controls.on("complete") {
                self.controls
                    .alert(u, "Auto unlock schedule complete", &text, self.qa)
            } else if count > 0 && self.controls.on("due") {
                self.controls
                    .alert(u, "Achievement reminder", &text, self.qa);
            }
        }
        if u.get_detail() && u.get_tab() == 6 {
            if finished {
                self.render_plan(u);
            }
            self.schedule_display_now(u, now);
        }
        if !self.qa && !u.get_job_busy() && u.get_signed() {
            if let Some((id, _, n)) = self.sessions.schedule.retry.clone().filter(|v| v.1 <= now) {
                self.sessions.schedule.retry = None;
                self.sessions.schedule.attempts = n;

                if let Err(e) = self.watch_title(u, &id) {
                    self.read_issue(u, &id, &e);
                }
            }
        }
        self.controls.expire(u, now);
    }
    pub(crate) fn read_issue(&mut self, u: &Labs, id: &str, error: &str) {
        self.session_read(u, id, false);
        let s = &mut self.sessions;
        let r = &mut s.schedule;
        let now = Instant::now();
        let same = r.same(id, &self.hub.profile_key());
        if r.active() && same && self.controls.on("stop-read") {
            r.pause(now);
        }
        let eligible = s.clock.id == id && s.clock.running.is_some() || (same && r.active());
        if let Some(wait) =
            retry_delay(error, r.attempts).filter(|_| eligible && self.controls.on("retry"))
        {
            r.retry = Some((id.into(), now + Duration::from_secs(wait), r.attempts + 1));
        } else if r.retry.as_ref().is_some_and(|job| job.0 == id) {
            r.retry = None;
        }
        let why = if error.contains("(429)") {
            "Rate limited. Wait and use Retry sync."
        } else if error.contains("(403)") {
            "Access denied. Check the game and your permissions."
        } else if error.contains("(401)") {
            "Sign in again to continue."
        } else if r.retry.is_some() {
            "Network error. A read retry is scheduled."
        } else {
            "Previous progress retained. Use Retry sync when ready."
        };
        if self.controls.on("fail") {
            self.controls.alert(u, "Xbox read failed", why, self.qa);
        }
    }
    pub(crate) fn session_lost(&mut self, u: &Labs) {
        self.hub.clear_auto_unlock();
        if self.sessions.schedule.active() || self.sessions.clock.active() {
            if self.controls.on("interrupted") {
                self.controls.alert(
                    u,
                    "Session interrupted",
                    "Your queue is saved. Sign in to resume auto unlock.",
                    self.qa,
                );
            }
        }
    }
    pub(super) fn schedule_ui(&self, u: &Labs) {
        let s = &self.sessions;
        let r = &s.schedule;
        r.display(u, s, Instant::now(), self.hub.active_auto_unlock_name(&s.id));
        u.set_selecting(r.selecting);
        u.set_remove_count(r.selected.len() as i32);
        u.set_editing(!r.edit.is_empty());
        u.set_edit_name(
            s.plan
                .items
                .iter()
                .find(|a| a.key == r.edit)
                .map(|a| a.title.as_str())
                .unwrap_or_default()
                .into(),
        );
    }
    pub(super) fn schedule_cmd(&mut self, u: &Labs, op: &str, key: &str) -> R<Option<String>> {
        if op == "run" && self.sessions.lineup.active() {
            return Err("Stop the multi-game lineup before starting single-game auto unlock.".into());
        }
        let now = Instant::now();
        let s = &mut self.sessions;
        let r = &mut s.schedule;
        let here = r.same(&s.id, &s.scope);
        let unlocking_here = here && self.hub.has_auto_unlock_for(&s.id);
        let mut msg = String::new();
        if op == "run" && r.active() && !here {
            let other = r.id.clone();
            let connected = r.scope != "local";
            if connected && r.scope != self.hub.profile_key() {
                return Err("Open the matching account to resume this queue.".into());
            }
            self.lookup_scoped_session(u, &other, connected)?;
            return Ok(Some(String::new()));
        }
        let store = queue_key(&s.scope, &s.id);
        let locked = (here && r.active()) || unlocking_here;
        if locked
            && matches!(
                op,
                "remove"
                    | "add"
                    | "all"
                    | "clear"
                    | "up"
                    | "down"
                    | "minus"
                    | "plus"
                    | "speed"
                    | "slower"
                    | "faster"
                    | "edit"
                    | "apply"
                    | "bulk"
                    | "select"
                    | "drop"
                    | "import-ref"
            )
        {
            return Err(
                "Stop auto unlock before editing. Remove completed is available while running."
                    .into(),
            );
        }
        match op {
            "run" => {
                if locked {
                    if r.started.is_some() {
                        r.pause(now)
                    } else if r.active() {
                        r.started = Some(now);
                        self.pump_auto_unlock(u);
                    }
                } else {
                    let game_id = s.id.clone();
                    let scope = s.scope.clone();
                    r.start(&game_id, &scope, &s.plan, &s.available, now)?;
                    u.set_building(false);
                    u.set_queue_search("".into());
                    self.hub.auto_unlock_queue.retain(|item| item.from_lineup);
                    self.hub.auto_unlock_finish_pending = false;
                    self.hub.auto_unlock_failures = 0;
                    self.hub.auto_unlock_spoof_tried = None;
                    if self.is_live_auto_unlock_ready(&scope) {
                        let _ = self.maybe_start_auto_spoof(u, &game_id);
                        self.reminders_tick(u, now);
                        msg = "Auto unlock started.".into();
                    }
                }
            }
            "halt" if locked => {
                r.stop();
                r.retry = None;
                self.stop_auto_unlock_jobs(u, false);
                msg = "Auto unlock stopped. The saved queue is unchanged.".into();
            }
            "save-delays" => {
                s.plan.save(&self.db, &store)?;
                msg = "Queue order, delays and speed saved for this game.".into();
            }
            "edit" => {
                let t = s
                    .plan
                    .items
                    .iter()
                    .find(|t| t.key == key)
                    .ok_or("Select an item again.")?;
                r.reset_edit();
                r.edit = key.into();
                u.set_delay_text(hms(t.secs() as u64).into());
            }
            "cancel-edit" => r.reset_edit(),
            "select" => {
                r.reset_edit();
                r.selecting = true;
                u.set_building(false);
            }
            "pick" if r.selecting => {
                if !r.selected.remove(key) {
                    r.selected.insert(key.into());
                }
            }
            "select-shown" if r.selecting => {
                let list = u.get_plan_rows();
                for i in 0..list.row_count() {
                    if let Some(row) = list.row_data(i) {
                        r.selected.insert(row.key.to_string());
                    }
                }
            }
            "apply" | "bulk" | "drop" | "import-ref" | "slower" | "faster" => {
                let mut p = s.plan.clone();
                match op {
                    "drop" => {
                        if !r.selecting || r.selected.is_empty() {
                            return Err("Select one or more targets first.".into());
                        }
                        p.items.retain(|t| !r.selected.contains(&t.key));
                    }
                    "import-ref" => {
                        let Some(path) = rfd::FileDialog::new()
                            .set_title("Choose a same-game achievement or queue JSON file")
                            .add_filter("JSON", &["json"])
                            .pick_file()
                        else {
                            return Ok(Some(msg));
                        };
                        let f = fs::File::open(path).map_err(|_| "Could not open this file.")?;
                        use std::io::Read;
                        let mut b = vec![];
                        f.take(16 * 1024 * 1024 + 1)
                            .read_to_end(&mut b)
                            .map_err(|_| "File read failed.")?;
                        if b.len() > 16 * 1024 * 1024 {
                            return Err("Choose a single-game export up to 16 MiB.".into());
                        }
                        let doc: V =
                            serde_json::from_slice(b.strip_prefix(&[239, 187, 191]).unwrap_or(&b))
                                .map_err(|_| "Invalid JSON. No changes were saved.")?;
                        let (reference, skipped) = if doc.get("ownerXuid").is_some()
                            || matches!(doc["kind"].as_str(),Some("AchievementLabsQueueTransfer"|"AchievementLabsLocalQueue")) {
                            let owner=if u.get_page()==6 {
                                Some(self.hub.queue_owner_id().ok_or("Connect the matching Xbox account first.")?)
                            }else{None};
                            queue_transfer::from_json(b.strip_prefix(&[239,187,191]).unwrap_or(&b),owner,&s.id,&s.available)?
                        } else {
                            import_reference(&doc, &s.id, &s.available)?
                        };
                        let n = queue_transfer::append(&mut p,reference)?;
                        msg=format!("Imported {n} new targets. {skipped} entries skipped. Existing items kept.");
                        u.set_building(false);
                        u.set_queue_search("".into());
                    }
                    "slower" => p.speed = p.speed().saturating_sub(1).max(1),
                    "faster" => p.speed = (p.speed() + 1).min(16),
                    _ => {
                        let span = parse_span(&u.get_delay_text())?;
                        if op == "apply" {
                            p.items
                                .iter_mut()
                                .find(|t| t.key == r.edit)
                                .ok_or("Select a target first.")?
                                .change(span);
                        } else {
                            for t in &mut p.items {
                                t.change(span);
                            }
                        }
                    }
                }
                p.save(&self.db, &store)?;
                r.reset_edit();
                s.plan = p;
                self.saved_games(u);
            }
            _ => return Ok(None),
        }
        self.render_plan(u);
        Ok(Some(msg))
    }

    pub(crate) fn queue_from_list(&mut self, u: &Labs, key: &str) -> R<String> {
        if u.get_tab() != 0 || !u.get_detail() {
            return Err("Open achievements first.".into());
        }
        let id = u.get_game().id.to_string();
        let scope = self.scope(u);
        let all = key == "*";
        if self.sessions.schedule.active() && self.sessions.schedule.same(&id, &scope) {
            return Err("Stop auto unlock before changing the queue.".into());
        }
        let rows = self.game_awards(&id, u.get_page() == 6);
        let store = queue_key(&scope, &id);
        let mut p = Plan::load(&self.db, &store)?;
        let before = p.items.len();
        for row in &rows {
            if (all && row.locked()) || (!all && !key.is_empty() && row.key == key) {
                p.add(row)
            }
        }
        if p.items.len() != before {
            p.save(&self.db, &store)?;
        }
        self.session_view(u);
        if p.items.len() == before {
            Ok("Queue opened. No new targets to add.".into())
        } else {
            Ok(String::new())
        }
    }
}
fn retry_delay(err: &str, attempt: u8) -> Option<u64> {
    if attempt >= 2
        || !(err.contains(xbox::NETWORK)
            || ["(500)", "(502)", "(503)", "(504)"]
                .iter()
                .any(|e| err.contains(e)))
    {
        None
    } else {
        Some(if attempt == 0 { 20 } else { 60 })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn row(k: &str) -> Award {
        Award {
            key: k.into(),
            name: k.into(),
            state: "Locked".into(),
            ..Default::default()
        }
    }
    #[test]
    fn countdown_pause_grouping_and_completion() {
        let now = Instant::now();
        let a = [row("a"), row("b"), row("c"), row("d")];
        let mut p = Plan::default();
        for t in &a {
            p.add(t);
        }
        p.items[0].change(10);
        p.items[1].change(0);
        p.items[2].change(10);
        p.items[3].change(5);
        let at = |t| now + Duration::from_secs(t);
        let mut run = Schedule::default();
        run.start("1", "user", &p, &a, now).unwrap();
        run.pause(at(4));
        assert!(run.due(at(30)).0.is_empty());
        run.started = Some(at(30));
        assert!(run.due(at(35)).0.is_empty());
        assert_eq!(run.due(at(36)).0, ["a", "b"]);
        run.confirmed.insert("c".into());
        assert!(run.due(at(46)).0.is_empty());
        assert_eq!(run.due(at(51)), (vec!["d".to_string()], true));
        assert!(!run.due(at(60)).1);
        run.stop();
        assert!(!run.active());
    }
    #[test]
    fn auto_unlock_due_cues_preserve_keys_and_skip_confirmed() {
        let now = Instant::now();
        let a = [
            Award { key: "x/scid/1".into(), name: "First".into(), state: "Locked".into(), ..Default::default() },
            Award { key: "x/scid/2".into(), name: "Second".into(), state: "Locked".into(), ..Default::default() },
            Award { key: "x/scid/3".into(), name: "Third".into(), state: "Locked".into(), ..Default::default() },
        ];
        let mut p = Plan::default();
        for t in &a {
            p.add(t);
        }
        p.items[0].change(0);
        p.items[1].change(0);
        p.items[2].change(5);
        let mut run = Schedule::default();
        run.start("42", "xuid-1", &p, &a, now).unwrap();
        let (batch, done) = run.due_cues(now);
        assert!(!done);
        assert_eq!(batch.len(), 2);
        assert_eq!(batch[0].key, "x/scid/1");
        assert_eq!(batch[0].name, "First");
        assert_eq!(batch[1].key, "x/scid/2");
        assert_eq!(batch[1].name, "Second");
        run.mark_confirmed("x/scid/3");
        let (last, done) = run.due_cues(now + Duration::from_secs(5));
        assert!(done);
        assert!(last.is_empty());
    }
    #[test]
    fn reference_keeps_equal_timestamps_and_rejects_mismatches() {
        let doc = json!({"titleId":"2","achievements":[{"name":"b","timeUnlocked":"2020-03-01T10:00:00Z"},{"name":"a","timeUnlocked":"2020-03-01T10:00:00Z"}]});
        let rows = [row("a"), row("b")];
        assert!(import_reference(&doc, "1", &rows).is_err());
        let (p, _) = import_reference(&doc, "2", &rows).unwrap();
        assert_eq!(p.items[1].secs(), 0);
        assert!(parse_span("25:10:00").is_err());
        assert_eq!(parse_span("0:01:03"), Ok(63));
    }
    #[test]
    fn bulk_reports_are_scoped_and_ambiguous_titles_rejected() {
        let mut doc = json!({"games":[{"titleId":"9","achievements":[{"name":"b","progressState":"Earned"}]},{"titleId":"2","achievements":[{"name":"a","progressState":"Earned"}]}]});
        let rows = [row("a"), row("b")];
        let (p, _) = import_reference(&doc, "2", &rows).unwrap();
        assert_eq!(p.items.len(), 1);
        assert_eq!(p.items[0].key, "a");
        doc["games"][0]["titleId"] = json!("2");
        assert!(import_reference(&doc, "2", &rows).is_err());
    }
    #[test]
    fn bounded_reads_do_not_retry_auth_rate_limits_or_invalid_data() {
        assert_eq!(retry_delay(xbox::NETWORK, 0), Some(20));
        assert_eq!(retry_delay("(503)", 1), Some(60));
        for e in ["(401)", "(403)", "(429)", "(400)", "invalid data"] {
            assert_eq!(retry_delay(e, 0), None);
        }
        assert_eq!(retry_delay("(503)", 2), None);
    }
    #[test]
    fn reference_timing_variation_preserves_simultaneous_and_bounds_gaps() {
        assert_eq!(add_reference_timing_variation(0, 45), 0);
        assert_eq!(add_reference_timing_variation(120, 999), 180); // capped to +60 under 1h
        assert_eq!(add_reference_timing_variation(10, -60), 1); // never drops below 1s
        assert_eq!(add_reference_timing_variation(3600, 999), 3900); // capped to +300 at >= 1h
        let rows = [
            Award { key: "x/scid/1".into(), name: "First".into(), state: "Locked".into(), ..Default::default() },
            Award { key: "x/scid/2".into(), name: "Second".into(), state: "Locked".into(), ..Default::default() },
            Award { key: "x/scid/3".into(), name: "Already".into(), state: "Earned".into(), ..Default::default() },
        ];
        let unlocks = vec![
            xbox::ReferenceUnlock { id: "1".into(), name: "First".into(), timestamp: 1700000000 },
            xbox::ReferenceUnlock { id: "3".into(), name: "Already".into(), timestamp: 1700000050 },
            xbox::ReferenceUnlock { id: "2".into(), name: "Second".into(), timestamp: 1700000000 },
        ];
        let (plan, skipped) = build_plan_from_reference(&unlocks, &rows, false).unwrap();
        assert_eq!(skipped, 1);
        assert_eq!(plan.items.len(), 2);
        assert_eq!(plan.items[0].key, "x/scid/1");
        assert_eq!(plan.items[1].key, "x/scid/2");
        assert_eq!(plan.items[1].secs(), 0); // simultaneous stays 0s
    }
}
