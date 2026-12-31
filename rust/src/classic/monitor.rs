//! Read-only, single-pair observation. Watches last until stopped or the app
//! closes. Neither imported reports nor live accounts are written by this module.
use super::*;
use std::sync::mpsc::{self, Receiver, TryRecvError};
mod files;
#[cfg(test)]
mod tests;
use files::{Batch, Feed};
const LOCAL: Duration = Duration::from_secs(5);
const REMOTE: Duration = Duration::from_secs(120);
const LOG_LIMIT: usize = 80;

#[derive(Default, Clone)]
struct Setup {
    title: String,
    other: String,
    label: String,
    xbox: Feed,
    platform: Feed,
}
#[derive(Default)]
pub(crate) struct Monitor {
    setup: Setup,
    running: Option<Watch>,
    log: Vec<DeskRow>,
    status: String,
    live_history: bool,
}
struct Watch {
    paused: bool,
    owner: Option<String>,
    live_due: Instant,
    local_due: Instant,
    live_pending: bool,
    job: Option<Receiver<R<Batch>>>,
    last_version: Option<(u64, u64)>,
    xbox: Facts,
    identity: (String, Vec<String>),
    platform: platform::PlatformGame,
    left: Option<States>,
    right: Option<States>,
    failure: Option<String>,
}
type States = BTreeMap<String, (Option<bool>, String)>;
#[derive(Debug, PartialEq)]
struct Change {
    side: &'static str,
    name: String,
    done: bool,
}
trait WatchRows {
    fn state(&self) -> States;
}
impl WatchRows for Facts {
    fn state(&self) -> States {
        scoped_state(self, "", &[])
    }
}
impl WatchRows for crate::data::ParsedReport {
    fn state(&self) -> States {
        scoped_state(&self.rows, &self.scope, &self.ids)
    }
}
fn xbox_state(rows: &impl WatchRows) -> States {
    rows.state()
}
fn scoped_state(rows: &Facts, scope: &str, ids: &[String]) -> States {
    let mut states = States::new();
    for (i, (n, t, s)) in rows.iter().enumerate() {
        if t != "Achievement" {
            continue;
        }
        let value = if records::earned(s) {
            Some(true)
        } else if records::locked(s) {
            Some(false)
        } else {
            None
        };
        let fallback = crate::matcher::normalize(n);
        let key = if let Some(id) = ids.get(i).filter(|s| !s.is_empty()) {
            format!("{scope}/id/{id}")
        } else if !fallback.is_empty() {
            format!("{scope}/name/{fallback}")
        } else {
            continue;
        };
        states
            .entry(key)
            .and_modify(|previous| previous.0 = None)
            .or_insert((value, n.to_string()));
    }
    states
}
fn platform_state(g: &platform::PlatformGame) -> States {
    g.achievements
        .iter()
        .map(|r| (r.id.clone(), (r.unlocked, r.name.clone())))
        .collect()
}
fn update(before: &mut Option<States>, now: States, side: &'static str) -> Vec<Change> {
    let mut out = vec![];
    if let Some(prev) = before.as_ref() {
        for (k, (current, name)) in &now {
            if let (Some((Some(old), _)), Some(done)) = (prev.get(k), current) {
                if old != done {
                    out.push(Change {
                        side,
                        name: name.clone(),
                        done: *done,
                    })
                }
            }
        }
    }
    *before = Some(now);
    out
}
fn matches_filter(direction: i32, c: &Change) -> bool {
    match direction {
        1 => c.side == "Xbox",
        2 => c.side == "Platform",
        _ => true,
    }
}
fn db_version(db: &Db) -> R<(u64, u64)> {
    let counter: u64 = db
        .conn
        .query_row("PRAGMA data_version", [], |row| row.get(0))
        .map_err(err)?;
    Ok((db.conn.total_changes(), counter))
}
fn saved_xbox(db: &Db, id: &str) -> Facts {
    let mut base: Facts = serde_json::from_str(&db.get("report", id)).unwrap_or_default();
    base.retain(|(_, t, _)| t == "Achievement");
    base
}
pub(super) fn saved_reports(db: &Db, id: &str, other: &str) -> R<(Facts, platform::PlatformGame)> {
    Ok((saved_xbox(db, id), platform::get(db, other)?))
}
impl Monitor {
    pub(crate) fn session_changed(&mut self, u: &Labs) {
        if !self.live_history {
            return;
        }
        self.log.clear();
        if let Some(w) = self.running.as_mut().filter(|w| w.owner.is_some()) {
            w.pause();
            w.left = None;
            w.xbox.clear();
            w.identity = Default::default();
            self.status = "Session changed. Resume with the same account or stop.".into();
            if self.visible(u) {
                u.set_mirror_rows(model(vec![]));
                u.set_mirror_left(model(vec![]));
                u.set_mirror_right(model(vec![]));
                u.set_mirror_mapping(false);
            }
        } else {
            self.live_history = false;
        }
        self.publish(u);
    }

    pub(super) fn identity(&self, id: &str, other: &str) -> Option<(String, Vec<String>)> {
        let watch = self.running.as_ref()?;
        (self.setup.title == id && self.setup.other == other).then(|| watch.identity.clone())
    }
    pub(super) fn view(&self, id: &str, other: &str) -> Option<(Facts, platform::PlatformGame)> {
        let watch = self.running.as_ref()?;
        (self.setup.title == id && self.setup.other == other)
            .then(|| (watch.xbox.clone(), watch.platform.clone()))
    }
    fn entry(&mut self, headline: &str, details: &str) {
        self.log
            .insert(0, desk::line(headline, details, "", controls::stamp(0)));
        self.log.truncate(LOG_LIMIT);
    }
    fn publish(&self, u: &Labs) {
        u.set_watch_active(self.running.is_some());
        u.set_watch_paused(self.running.as_ref().is_some_and(|w| w.paused));
        u.set_watch_target(self.setup.label.as_str().into());
        u.set_watch_status(self.status.as_str().into());
        u.set_watch_history(model(self.log.clone()));
        let label = |p: &Option<PathBuf>| {
            p.as_ref()
                .and_then(|path| path.file_name())
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_default()
        };
        u.set_watch_xbox_file(label(&self.setup.xbox.path).into());
        u.set_watch_other_file(label(&self.setup.platform.path).into());
    }
    fn visible(&self, u: &Labs) -> bool {
        u.get_mirror_open()
            && u.get_game().id.as_str() == self.setup.title
            && u.get_mirror_games()
                .row_data(u.get_mirror_index() as usize)
                .is_some_and(|row| row.key.as_str() == self.setup.other)
    }
    fn collect(&mut self, u: &Labs, mut events: Vec<Change>) -> Option<String> {
        events.retain(|event| matches_filter(u.get_watch_direction(), event));
        let n = events.len();
        if n == 0 {
            return None;
        }
        let first = &events[0];
        let head = if n == 1 {
            format!(
                "{} · {} · {}",
                first.side,
                first.name,
                if first.done { "Earned" } else { "Locked" }
            )
        } else {
            format!("{n} confirmed changes")
        };
        for event in events.into_iter().take(LOG_LIMIT) {
            self.entry(
                &event.name,
                &format!(
                    "{}   ·   {}",
                    event.side,
                    if event.done { "Earned" } else { "Locked" }
                ),
            );
        }
        Some(format!("{}   ·   {head}", self.setup.label))
    }
}
impl Watch {
    fn pause(&mut self) {
        self.paused = true;
        self.live_pending = false;
        self.job = None;
    }
    fn live_allowed(&self, now: Instant) -> bool {
        self.owner.is_some() && !self.paused && !self.live_pending && now >= self.live_due
    }
    fn poll(
        &mut self,
        db: &Db,
        setup: &mut Setup,
        now: Instant,
        force: bool,
    ) -> R<Option<Vec<Change>>> {
        if self.paused {
            return Ok(None);
        }
        let mut events = vec![];
        let mut redraw = false;
        if let Some(rx) = &self.job {
            let reply = match rx.try_recv() {
                Ok(v) => v,
                Err(TryRecvError::Disconnected) => {
                    Err("Mirror file worker stopped. Retrying.".into())
                }
                Err(TryRecvError::Empty) => return Ok(None),
            };
            self.job = None;
            let batch = reply?;
            if let Some((stamp, rows)) = batch.left {
                events.extend(update(&mut self.left, xbox_state(&rows), "Xbox"));
                self.identity = (rows.scope, rows.ids);
                self.xbox = rows.rows;
                setup.xbox.stamp = Some(stamp);
                redraw = true;
            }
            if let Some((stamp, g)) = batch.right {
                events.extend(update(&mut self.right, platform_state(&g), "Platform"));
                self.platform = g;
                setup.platform.stamp = Some(stamp);
                redraw = true;
            }
            if self.failure.is_some() {
                redraw = true;
            }
        }
        if force || now >= self.local_due {
            self.local_due = now + LOCAL;
            let version = db_version(db)?;
            if self.last_version != Some(version) || force {
                let next = if setup.platform.path.is_none() {
                    Some(platform::get(db, &setup.other)?)
                } else {
                    None
                };
                if let Some(g) = next {
                    let states = platform_state(&g);
                    redraw |= self.right.as_ref() != Some(&states);
                    events.extend(update(&mut self.right, states, "Platform"));
                    self.platform = g;
                }
                if setup.xbox.path.is_none() && self.owner.is_none() {
                    let rows = saved_xbox(db, &setup.title);
                    self.identity = crate::data::saved_identity(db, &setup.title, &rows);
                    let states = scoped_state(&rows, &self.identity.0, &self.identity.1);
                    redraw |= self.left.as_ref() != Some(&states);
                    events.extend(update(&mut self.left, states, "Xbox"));
                    self.xbox = rows;
                }
                self.last_version = Some(version);
            }
            if setup.xbox.path.is_some() || setup.platform.path.is_some() {
                let selected = setup.clone();
                let (send, recv) = mpsc::channel();
                std::thread::Builder::new()
                    .name("mirror-file-read".into())
                    .spawn(move || {
                        let _ = send.send(files::load(
                            &selected.xbox,
                            &selected.platform,
                            &selected.title,
                            &selected.other,
                            force,
                        ));
                    })
                    .map_err(|_| "Could not start the file reader.")?;
                self.job = Some(recv);
            } else if self.failure.is_some() {
                redraw = true
            }
        }
        Ok(redraw.then_some(events))
    }
}

impl App {
    fn watch_pause(&mut self, u: &Labs, reason: &str) {
        let Some(w) = self.hub.monitor.running.as_mut() else {
            return;
        };
        if w.owner.is_some() {
            self.cancel_watch_read(u);
        }
        let m = &mut self.hub.monitor;
        if let Some(w) = m.running.as_mut() {
            w.pause();
        }
        m.status = reason.to_owned();
        m.entry("Monitoring paused", reason);
        m.publish(u);
    }
    fn watch_render(&mut self, u: &Labs, events: Vec<Change>) {
        let m = &mut self.hub.monitor;
        let notice = m.collect(u, events);
        let pending = m.running.as_ref().is_some_and(|w| {
            w.left.as_ref().is_none_or(States::is_empty)
                || w.right.as_ref().is_none_or(States::is_empty)
        });
        let error = m.running.as_ref().and_then(|w| w.failure.as_deref());
        m.status = if let Some(e) = error {
            e.to_owned()
        } else if pending {
            "Waiting for the first valid report…".to_string()
        } else {
            format!("Monitoring   ·   Last update {}", controls::stamp(0))
        };
        m.publish(u);
        let visible = m.visible(u);
        if visible && !u.get_mirror_mapping() {
            if let Err(e) = self.classic(u, "pair", "") {
                button_msg(u, e);
            }
        }
        if let Some(summary) = notice {
            self.controls
                .alert(u, "Achievement Mirror", &summary, self.qa);
        }
    }
    fn tick_watch(&mut self, u: &Labs, force: bool) -> R<()> {
        let now = Instant::now();
        let m = &self.hub.monitor;
        let Some(w) = m.running.as_ref() else {
            return Ok(());
        };
        if w.paused {
            return Ok(());
        }
        if w.owner
            .as_ref()
            .is_some_and(|key| !u.get_signed() || *key != self.hub.profile_key())
        {
            self.watch_pause(u, "Xbox account changed. Stop and start a new monitor.");
            return Ok(());
        }
        if w.live_allowed(now) && !u.get_job_busy() {
            let id = m.setup.title.clone();
            if let Err(e) = self.start_watch_read(u, &id) {
                self.watch_pause(u, "Xbox read failed. Resume to try again.");
                return Err(e);
            };
            let w = self.hub.monitor.running.as_mut().unwrap();
            w.live_due = now + REMOTE;
            w.live_pending = true;
        }
        let m = &mut self.hub.monitor;
        let w = m.running.as_mut().unwrap();
        match w.poll(&self.db, &mut m.setup, now, force) {
            Ok(None) => {}
            Ok(Some(changes)) => {
                w.failure = None;
                self.watch_render(u, changes);
            }
            Err(e) => {
                if w.failure.as_ref() != Some(&e) {
                    w.failure = Some(e.clone());
                    m.status = e.clone();
                    m.entry("Update skipped", &e);
                    m.publish(u);
                }
            }
        }
        Ok(())
    }
    pub(crate) fn mirror_read_done(&mut self, u: &Labs, id: &str, reply: R<Facts>) {
        let owner = self.hub.profile_key();
        let m = &mut self.hub.monitor;
        if m.setup.title != id {
            return;
        }
        let Some(w) = m.running.as_mut() else { return };
        if w.paused || !w.live_pending {
            return;
        }
        w.live_pending = false;
        if !u.get_signed() || w.owner.as_ref() != Some(&owner) {
            self.watch_pause(u, "Xbox account changed. Stop and start a new monitor.");
            return;
        }
        let Ok(mut rows) = reply else {
            self.watch_pause(u, "Xbox read failed. Check sign-in before resuming.");
            self.controls.alert(
                u,
                "Mirror paused",
                "Xbox did not return this title’s achievements.",
                self.qa,
            );
            return;
        };
        rows.retain(|r| r.1 == "Achievement");
        if rows.is_empty() {
            self.watch_pause(u, "Xbox sent an empty list. Previous comparison kept.");
            return;
        }
        let events = update(&mut w.left, xbox_state(&rows), "Xbox");
        w.identity = Default::default();
        w.xbox = rows;
        self.watch_render(u, events);
    }
    pub(super) fn watch_command(&mut self, u: &Labs, op: &str) -> R<String> {
        match op {
            "watch-options" => {
                let m = &mut self.hub.monitor;
                if m.running.is_none() {
                    let row = u
                        .get_mirror_games()
                        .row_data(u.get_mirror_index() as usize)
                        .filter(|r| !r.key.is_empty())
                        .ok_or("Select a platform game first.")?;
                    let game = u.get_game();
                    if m.setup.title != game.id.as_str() || m.setup.other != row.key.as_str() {
                        m.setup = Setup {
                            title: game.id.to_string(),
                            other: row.key.to_string(),
                            label: format!(
                                "{} ↔ {}  ·  {}",
                                game.title,
                                row.title,
                                row.subtitle.split('·').next().unwrap_or("").trim()
                            ),
                            ..Default::default()
                        };
                        m.log.clear();
                        m.live_history = false;
                        u.set_watch_source(0);
                        m.status = "Choose reports, then start monitoring.".to_owned();
                    }
                }
                m.publish(u);
                u.set_watch_options(true);
            }
            "watch-left" | "watch-right" | "watch-clear" => {
                let m = &mut self.hub.monitor;
                if m.running.is_some() {
                    return Err("Stop before changing report files.".into());
                }
                if op == "watch-clear" {
                    m.setup.platform = Feed::default()
                } else {
                    if self.qa || self.mock {
                        return Err("File access is off in preview mode.".into());
                    }
                    let Some(path) = rfd::FileDialog::new()
                        .set_title(if op == "watch-left" {
                            "Choose Xbox achievements JSON"
                        } else {
                            "Choose matching platform snapshot JSON"
                        })
                        .add_filter("JSON", &["json"])
                        .pick_file()
                    else {
                        return Ok(String::new());
                    };
                    let next = Feed {
                        path: Some(path),
                        stamp: None,
                    };
                    if op == "watch-left" {
                        m.setup.xbox = next;
                        u.set_watch_source(1)
                    } else {
                        m.setup.platform = next
                    }
                }
                m.publish(u);
            }
            "watch-start" => {
                if !u.get_watch_options()
                    || !self.hub.monitor.visible(u)
                    || self.hub.monitor.running.is_some()
                {
                    return Err("Select a Mirror pair first.".into());
                }
                let mode = u.get_watch_source();
                let owner = if mode == 2 {
                    if self.qa || self.mock || !u.get_signed() {
                        return Err("Sign in to Xbox to enable live reads.".into());
                    }
                    Some(self.hub.profile_key())
                } else {
                    None
                };
                let m = &mut self.hub.monitor;
                if mode == 1 && m.setup.xbox.path.is_none() {
                    return Err("Select the Xbox JSON file first.".into());
                }
                if mode != 1 {
                    m.setup.xbox = Feed::default()
                }
                m.setup.xbox.stamp = None;
                m.setup.platform.stamp = None;
                let (xbox, platform) = saved_reports(&self.db, &m.setup.title, &m.setup.other)?;
                let saved_left = mode == 0;
                let saved_right = m.setup.platform.path.is_none();
                let now = Instant::now();
                m.live_history |= mode == 2;
                let identity = crate::data::saved_identity(&self.db, &m.setup.title, &xbox);
                m.running = Some(Watch {
                    paused: false,
                    owner,
                    live_due: now,
                    local_due: now,
                    live_pending: false,
                    job: None,
                    last_version: Some(db_version(&self.db)?),
                    left: saved_left.then(|| scoped_state(&xbox, &identity.0, &identity.1)),
                    identity,
                    right: saved_right.then(|| platform_state(&platform)),
                    xbox,
                    platform,
                    failure: None,
                });
                m.entry(
                    "Monitoring started",
                    "Only confirmed changes trigger notifications.",
                );
                self.watch_render(u, vec![]);
                self.tick_watch(u, false)?;
            }
            "watch-tick" => self.tick_watch(u, false)?,
            "watch-scan" => {
                if self.hub.monitor.running.is_some() && self.hub.monitor.visible(u) {
                    self.tick_watch(u, true)?;
                }
                self.classic(u, "pair", "")?;
            }
            "watch-pause" => self.watch_pause(u, "Paused. Further checks are suspended."),
            "watch-resume" => {
                if let Some(w) = self.hub.monitor.running.as_mut() {
                    w.paused = false;
                    self.hub
                        .monitor
                        .entry("Monitoring resumed", "Checking for updates.");
                    self.watch_render(u, vec![]);
                    self.tick_watch(u, true)?;
                }
            }
            "watch-stop" => {
                self.cancel_watch_read(u);
                let m = &mut self.hub.monitor;
                m.running = None;
                m.status = "Stopped. Showing saved reports.".to_string();
                m.entry("Monitoring stopped", "No reports were changed.");
                m.publish(u);
                if m.visible(u) {
                    self.classic(u, "pair", "")?;
                } else {
                    u.set_watch_options(false);
                }
            }
            "watch-export" => {
                return save_csv(
                    "Mirror history.csv",
                    "Time,Game pair,Change,Details",
                    self.hub
                        .monitor
                        .log
                        .iter()
                        .map(|r| {
                            vec![
                                r.value.to_string(),
                                self.hub.monitor.setup.label.clone(),
                                r.title.to_string(),
                                r.subtitle.to_string(),
                            ]
                        })
                        .collect(),
                )
            }
            _ => return Err("Unknown monitor command.".into()),
        }
        Ok(String::new())
    }
}
