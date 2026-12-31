use super::*;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::sync::{atomic::Ordering, mpsc, Arc};
use std::time::Instant;
enum Reply {
    WindowsReady,
    Signed(xbox::Login),
    Renewed(xbox::Login),
    Profile((String, String, String)),
    PlayerGames(String,Vec<Game>),
    Presence(xbox::Presence),
    EventToken(xbox::Xbl3Credential),
    Spoofed(xbox::SpoofResult),
    SpoofStopped,
    Unlocked(xbox::UnlockOutcome),
    CatalogUpdated(catalogue::CatalogUpdateOutcome),
    ReferenceQueue(xbox::ReferenceQueueResult),
    StatsLoaded(stats_editor::LoadedStats),
    StatWritten(stats_editor::StatWriteOutcome),
    Scan(xbox::Scan),
    Titles(xbox::History),
    Read(xbox::ResultRows),
    Playtime(String,Facts),
    Store(xbox::Product),
}
// An explicit user request, scoped to this hub and this sign-in only.
// Freeze the candidate list once so an unavailable title cannot loop.
struct WatchRead {
    stop:xbox::Stop,
    identity:std::sync::Weak<xbox::Session>,
    recv:mpsc::Receiver<R<Facts>>,
    id:String,
}
impl Drop for WatchRead{
    fn drop(&mut self){self.stop.store(true,Ordering::Release)}
}
mod report_export;
struct LibraryScan {
    active: u32,
    pending:std::collections::VecDeque<(u32,bool)>,
    total:usize,
    unavailable:usize,
    export_after:bool,
}
// A batch lives only as long as its current request. Never share a tail
// between requests, sessions or selected titles.
#[derive(Default)]
struct StatAttempt {
    epoch: u64,
    title: String,
    name: String,
    submitted: String,
    revised: bool,
    remaining: std::collections::VecDeque<(String, String)>,
}
impl StatAttempt {
    fn edited(&mut self, title: &str, name: &str) {
        if self.title == title {
            self.revised |= self.name.eq_ignore_ascii_case(name);
            self.remaining.retain(|(n, _)| !n.eq_ignore_ascii_case(name));
        }
    }
}
#[derive(Clone, Debug)]
struct SpoofInFlight {
    title_name: String,
    is_heartbeat: bool,
}
#[derive(Clone, Debug)]
pub(crate) struct PendingAutoUnlock {
    pub title_id: String,
    pub key: String,
    pub name: String,
    pub from_lineup: bool,
}
#[derive(Default)]
pub(crate) struct Hub {
    pub(crate) picture: crate::gamerpic::Picture,
    pub(crate) monitor: crate::classic::monitor::Monitor,
    pub(crate) companion: companion::Pairing,
    pub(crate) updates: updater::Updates,
    watch_read: Option<WatchRead>,
    pub(crate) legacy: legacy::Backups,
    pub(crate) player_games: Vec<Game>,
    pub(crate) next_catalog_check: Option<std::time::Instant>,
    library_scan:Option<LibraryScan>,
    export_reset: Option<(String,Instant)>,
    session: Option<Arc<xbox::Session>>,
    // Bind renewal to the exact sign-in this window established.
    resume_binding: Option<String>,
    // In-memory renewal handle (never persisted unless user opted into Remember sign-in).
    session_renewal: Option<remember::Saved>,
    last_session_refresh: Option<Instant>,
    next_session_refresh_retry: Option<Instant>,
    session_refresh_in_flight: bool,
    pending_session_refresh: bool,
    job: Option<(xbox::Stop, mpsc::Receiver<R<Reply>>)>,
    pub titles: Vec<Game>,
    pub awards: HashMap<String, Vec<xbox::AwardInfo>>,
    // The automatic read must not steal focus or reset a list the user is browsing.
    auto_history: bool,
    pub saved_rows: HashSet<String>,
    configs: HashMap<String, String>,
    pub(crate) reports: HashMap<(String, i32), Facts>,
    previous: HashMap<(String, i32), Facts>,
    pending_read: Option<String>,
    empty_titles: HashSet<String>,
    // Set on a new history response only. Once a game has been checked,
    // a verified 0/N must not trigger the next batch to read it again.
    verify_zero_history: bool,
    product: Option<xbox::Product>,
    pub compared: Facts,
    active_title: Option<String>,
    event_token: Option<Arc<xbox::Xbl3Credential>>,
    event_token_xuid: Option<String>,
    event_token_meta: Option<xbox::EventTokenExpiryMeta>,
    pc_presence: Option<xbox::PcPresenceAuthorization>,
    spoofing: Option<(String, String)>,
    last_spoof_heartbeat: Option<Instant>,
    last_spoof_auth: Option<zeroize::Zeroizing<String>>,
    last_spoof_heartbeat_label: String,
    spoof_in_flight: Option<SpoofInFlight>,
    pending_spoof: Option<(String, String, bool)>,
    pending_spoof_stop: bool,
    spoof_retry_after: Option<Instant>,
    pub(crate) unlock_methods: xbox::SharedUnlockMethods,
    pub(crate) unlock_states: HashMap<String, (i32, String)>,
    pub(crate) failed_unlocks: HashMap<String, xbox::UnlockRequest>,
    pending_unlock: Option<String>,
    pub(crate) pending_unlock_auto: Option<PendingAutoUnlock>,
    pub(crate) auto_unlock_queue: std::collections::VecDeque<PendingAutoUnlock>,
    pub(crate) auto_unlock_spoofed_title: Option<String>,
    pub(crate) auto_unlock_spoof_tried: Option<String>,
    pub(crate) auto_unlock_finish_pending: bool,
    pub(crate) auto_unlock_finish_lineup: bool,
    pub(crate) auto_unlock_failures: usize,
    pub account_mythics: Option<u32>,
    pub account_totals: HashMap<String, u32>,
    auto_event_token_done: bool,
    pub(crate) loaded_stats: HashMap<String, stats_editor::LoadedStats>,
    pub(crate) local_stats: local_stats::LocalStats,
    pending_stats_load: Option<String>,
    reading_stats: Option<String>,
    stat_attempt: Option<StatAttempt>,
    stats_title: Option<String>,
    stat_epoch: u64,
    pub(crate) collapsed_sections: HashSet<String>,
}
impl Drop for Hub {
    fn drop(&mut self) {
        self.cancel()
    }
}
impl Hub {
    pub(crate) fn queue_owner_id(&self) -> Option<&str> {
        self.session.as_ref().map(|session| session.xuid())
    }
    pub(crate) fn profile_key(&self)->String{
        self.session.as_ref().map(|s|format!("xbox/{}",s.gamertag.to_lowercase())).unwrap_or_else(||"preview".to_string())
    }
    fn needs_read(&self, id: &str) -> bool {
        self.job.is_none()
            && self.pending_read.is_none()
            && !self.reports.contains_key(&(id.to_owned(), 0))
            && !self.empty_titles.contains(id)
    }

    fn candidates(&self, g: &Game) -> bool {
        (progress::missing(g) || (self.verify_zero_history && g.completed == 0))
            && !self.empty_titles.contains(&g.id)
            && !self.reports.contains_key(&(g.id.clone(), 0))
    }

    fn library_candidates(&self,all:bool)->std::collections::VecDeque<(u32,bool)> {
        let mut seen=HashSet::new();
        self.titles.iter()
            .filter(|g|if all{!self.empty_titles.contains(&g.id) && !self.reports.contains_key(&(g.id.clone(),0))}else{self.candidates(g)})
            .filter_map(|g|{
                let id=valid_id(&g.id).ok()?;
                if id==0 || !seen.insert(id){return None;}
                Some((id,g.uses_legacy_reader()))
            }).collect()
    }
    fn missing_batch(&self) -> Vec<(u32, bool)> {
        self.titles
            .iter()
            .filter(|g| self.candidates(g))
            .filter_map(|g| {
                let id = valid_id(&g.id).ok()?;
                let legacy = g.uses_legacy_reader();
                Some((id, legacy))
            })
            .take(5)
            .collect()
    }

    fn replace_history(&mut self, mut history: xbox::History) -> usize {
        self.verify_zero_history = !history.titles.is_empty()
            && history
                .titles
                .iter()
                .all(|g| !g.progress_known || g.completed == 0);
        // A refresh may return metadata only. Retain details established by
        // an actual title read for this session, never from a saved snapshot.
        let previous: HashMap<_, _> = self.titles.iter().map(|g| (g.id.as_str(), g)).collect();
        for g in &mut history.titles {
            if self.reports.contains_key(&(g.id.clone(), 0)) {
                if let Some(old) = previous.get(g.id.as_str()) {
                    if (progress::missing(g) || self.verify_zero_history) && !progress::missing(old)
                    {
                        g.completed = old.completed;
                        g.total = old.total;
                        g.progress_known = true;
                        g.score = old.score;
                    }
                    if let Some(cfg) = self.configs.get(&g.id) {
                        history
                            .configs
                            .entry(g.id.clone())
                            .or_insert_with(|| cfg.clone());
                    }
                }
            }
        }
        self.titles = history.titles;
        self.configs = history.configs;
        self.account_mythics = history.account_mythics;
        self.empty_titles.clear();
        self.titles.iter().filter(|g| progress::missing(g)).count()
    }

    pub(crate) fn discard_pending_stats(&mut self) {
        self.pending_stats_load=None;
        self.stats_title=None;
        if let Some(active) = &mut self.stat_attempt {
            active.remaining.clear();
        }
    }

    fn clear_stat_session(&mut self, u:&Labs) {
        // Both sign-out and session replacement invalidate every older edit.
        self.stat_epoch = self.stat_epoch.wrapping_add(1);
        self.watch_read=None;
        u.set_mirror_read_active(false);
        self.monitor.session_changed(u);
        self.player_games.clear();
        u.set_player_rows(model(vec![]));
        u.set_player_tag("".into());
        u.set_player_label("".into());
        u.set_stat_inspector(false);
        u.set_stat_report("".into());
        self.loaded_stats.clear();
        self.stat_attempt=None;
        self.stats_title=None;
        self.pending_stats_load=None;
        self.reading_stats=None;
        u.set_stats_loading(false);
        u.set_stats_live_loaded(false);
        u.set_stats_status("".into());
        u.set_stats_scid("".into());
        u.set_stats_manual_name("".into());
        u.set_stats_manual_value("0".into());
        if u.get_page()==6 { u.set_stat_rows(model(vec![])); }
    }
    fn cancel(&mut self) {
        self.pending_stats_load=None;
        self.reading_stats=None;
        self.stop_stat_attempt("Request cancelled. Refresh to check before resubmitting.");
        self.library_scan=None;
        self.pending_read = None;
        self.session_refresh_in_flight = false;
        self.spoof_in_flight = None;
        if let Some((flag, _)) = self.job.take() {
            flag.store(true, Ordering::Release)
        }
    }
    fn stop_stat_attempt(&mut self, message: &str) -> Option<String> {
        let attempt = self.stat_attempt.take()?;
        if attempt.epoch != self.stat_epoch {
            return None;
        }
        if let Some(loaded) = self.loaded_stats.get_mut(&attempt.title) {
            loaded.status_text = message.into();
            if let Some(item) = loaded.items.iter_mut()
                .find(|i| i.name.eq_ignore_ascii_case(&attempt.name)) {
                item.edit_status = "Check before retrying".into();
            }
        }
        Some(attempt.title)
    }
    fn start(
        &mut self,
        u: &Labs,
        label: &str,
        work: impl FnOnce(&xbox::Stop) -> R<Reply> + Send + 'static,
    ) -> R<String> {
        if self.job.is_some() {
            return Err("A request is in progress. Wait or choose Cancel.".into());
        }
        let flag = xbox::Stop::default();
        let stop = flag.clone();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let result = work(&stop);
            if !stop.load(Ordering::Acquire) {
                let _ = tx.send(result);
            }
        });
        self.job = Some((flag, rx));
        u.set_job_text(label.into());
        u.set_job_busy(true);
        Ok(String::new())
    }
    fn account(&self) -> R<Arc<xbox::Session>> {
        self.session
            .as_ref()
            .filter(|s| !s.expired())
            .cloned()
            .ok_or("Sign in with an Xbox-enabled registration first.".into())
    }
    pub(crate) fn cached_event_token(
        &self,
        s: &xbox::Session,
    ) -> Option<Arc<xbox::Xbl3Credential>> {
        let verified_xuid = self
            .event_token_xuid
            .as_deref()
            .filter(|x| !x.is_empty());
        if let Some(xuid) = verified_xuid {
            if xuid != s.xuid() {
                return None;
            }
        }
        let tok = self.event_token.as_ref()?;
        if !tok.is_usable(Duration::from_secs(60)) {
            return None;
        }
        // Only fall back to user-hash (uhs) comparison when the token has no verified XUID
        // (e.g., saved manually while signed out). Device-bound WAM event tokens verified
        // against profile.xboxlive.com legitimately carry a different uhs than session_auth.
        if verified_xuid.is_none()
            && xbox::event_token_is_different_user(&tok.event_header_value(), &s.auth_header())
        {
            return None;
        }
        Some(tok.clone())
    }
    pub(crate) fn store_event_token(
        &mut self,
        s: &xbox::Session,
        cred: xbox::Xbl3Credential,
    ) -> R<Arc<xbox::Xbl3Credential>> {
        if !cred.is_usable(Duration::from_secs(60)) {
            return Err("Event token is expired or expiring too soon.".into());
        }
        self.event_token_meta = xbox::EventTokenExpiryMeta::from_credential(&cred);
        let shared = Arc::new(cred);
        self.event_token = Some(shared.clone());
        self.event_token_xuid = Some(s.xuid().to_owned());
        Ok(shared)
    }
    pub(crate) fn clear_event_token(&mut self) {
        self.event_token = None;
        self.event_token_xuid = None;
        self.event_token_meta = None;
    }
    pub(crate) fn event_token_status_text(&self) -> String {
        if let Some(s) = self.session.as_ref() {
            if let Some(tok) = self.cached_event_token(s) {
                let mins = tok
                    .not_after
                    .duration_since(std::time::SystemTime::now())
                    .map(|d| d.as_secs() / 60)
                    .unwrap_or(0);
                if mins > 0 && mins <= 1800 {
                    return format!("Event token ready · ~{mins} min left");
                }
                return "Event token ready · expiration will be verified by Xbox when it is used.".into();
            } else if self.event_token.is_some() {
                return "Event token expired · refresh required".into();
            } else {
                return "Event token not retrieved yet".into();
            }
        }
        if let Some(tok) = self.event_token.as_ref() {
            if tok.is_usable(Duration::from_secs(60)) {
                return "Event token ready · expiration will be verified by Xbox when it is used.".into();
            }
            return "Saved event token expired · refresh when connected".into();
        }
        "Sign in to retrieve an event token.".into()
    }
    pub(crate) fn pc_presence_override(&self, xuid: &str) -> Option<String> {
        self.pc_presence
            .as_ref()
            .filter(|p| p.is_valid_for(xuid))
            .map(|p| p.authorization.to_string())
    }
    pub(crate) fn is_spoofing_title(&self, id: &str) -> bool {
        self.spoofing
            .as_ref()
            .is_some_and(|(tid, _)| tid == id)
    }
    pub(crate) fn spoof_status_text(&self) -> String {
        if self.spoofing.is_some() && !self.last_spoof_heartbeat_label.is_empty() {
            return self.last_spoof_heartbeat_label.clone();
        }
        match &self.spoofing {
            Some((id, name)) if !name.is_empty() => format!("Spoofing {name} ({id})"),
            Some((id, _)) => format!("Spoofing title {id}"),
            None => String::new(),
        }
    }
    pub(crate) fn clear_spoof(&mut self) {
        self.spoofing = None;
        self.last_spoof_heartbeat = None;
        self.last_spoof_auth = None;
        self.last_spoof_heartbeat_label.clear();
        self.spoof_in_flight = None;
        self.pending_spoof = None;
        self.pending_spoof_stop = false;
        self.spoof_retry_after = None;
    }
    pub(crate) fn unlock_method_info(&self, title_id: &str) -> (xbox::UnlockMethod, bool) {
        match self.unlock_methods.find(title_id) {
            Some(true) => (xbox::UnlockMethod::EventBased, true),
            Some(false) => (xbox::UnlockMethod::TitleManaged, true),
            None => (xbox::UnlockMethod::TitleManaged, false),
        }
    }
    pub(crate) fn unlock_method_for(&self, title_id: &str) -> xbox::UnlockMethod {
        self.unlock_method_info(title_id).0
    }
    pub(crate) fn failed_unlock_count(&self) -> usize {
        self.unlock_states.values().filter(|(s, _)| *s == 3).count()
    }
    pub(crate) fn clear_auto_unlock(&mut self) {
        self.pending_unlock_auto = None;
        self.auto_unlock_queue.clear();
        self.auto_unlock_spoofed_title = None;
        self.auto_unlock_spoof_tried = None;
        self.auto_unlock_finish_pending = false;
        self.auto_unlock_finish_lineup = false;
        self.auto_unlock_failures = 0;
    }
    pub(crate) fn active_auto_unlock_name(&self, title_id: &str) -> Option<&str> {
        if let Some(ref cur) = self.pending_unlock_auto {
            if !cur.from_lineup && cur.title_id == title_id {
                return Some(cur.name.as_str());
            }
        }
        self.auto_unlock_queue
            .iter()
            .find(|item| !item.from_lineup && item.title_id == title_id)
            .map(|item| item.name.as_str())
    }
    pub(crate) fn has_auto_unlock_for(&self, title_id: &str) -> bool {
        self.active_auto_unlock_name(title_id).is_some()
    }
}
fn valid_id(id: &str) -> R<u32> {
    id.parse::<u32>()
        .ok()
        .filter(|i| *i > 0)
        .ok_or("Choose a valid game.".into())
}
fn as_model(rows: &Facts) -> ModelRc<Fact> {
    model(
        rows.iter()
            .map(|(a, b, c)| Fact {
                title: a.as_str().into(),
                subtitle: b.as_str().into(),
                value: c.as_str().into(),
            })
            .collect(),
    )
}
// A file loaded on this PC can be from a different player.
fn metadata_only(mut g: Game) -> Game {
    g.score = 0;
    g.completed = 0;
    g.progress_known = false;
    g.last_played = None;
    g.mythic = None;
    g.cached_base = false;
    g
}
pub fn diff(current: &[Game], before: &[Game]) -> Facts {
    let mut old: HashMap<_, _> = before.iter().map(|g| (g.id.as_str(), g)).collect();
    let mut out = vec![];
    for g in current {
        match old.remove(g.id.as_str()) {
            None => out.push((g.name.clone(), "Added to this library".into(), "New".into())),
            Some(prev)
                if prev.completed != g.completed
                    || prev.score != g.score
                    || prev.total != g.total
                    || prev.progress_known != g.progress_known =>
            {
                let counts = |r: &Game| {
                    if r.progress_known {
                        format!("{} / {}", r.completed, r.total)
                    } else {
                        "Unknown".into()
                    }
                };
                let score = if prev.progress_known && g.progress_known {
                    format!("{:+} G", g.score as i64 - prev.score as i64)
                } else {
                    "Changed".to_string()
                };
                out.push((
                    g.name.clone(),
                    format!("{}   →   {} earned", counts(prev), counts(g)),
                    score,
                ));
            }
            _ => (),
        }
    }
    for g in old.values() {
        out.push((
            g.name.clone(),
            "Only in the other snapshot".into(),
            "Absent".into(),
        ))
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}
fn inferred(v: &V) -> Option<String> {
    for ptr in [
        "/titleId",
        "/Game/Id",
        "/achievements/0/titleId",
        "/achievements/0/titleAssociations/0/id",
        "/pages/0/achievements/0/titleId",
        "/pages/0/achievements/0/titleAssociations/0/id",
        "/responses/titleHub/titles/0/titleId",
    ] {
        if let Some(val) = v.pointer(ptr) {
            if let Ok(id) = valid_id(val.as_str().unwrap_or(&val.to_string())) {
                return Some(id.to_string());
            }
        }
    }
    None
}
fn parse_collection(doc:&V)->R<Vec<(String,ParsedReport)>>{
    let parent=checked_scope(doc)?;
    let games=match doc.get("games"){
        None=>std::slice::from_ref(doc),
        Some(arr)=>arr.as_array().filter(|a|!a.is_empty() && a.len()<=50000)
            .ok_or("Expected 1 to 50,000 reports.")?.as_slice(),
    };
    let mut titles=HashSet::new();
    let mut incoming=Vec::new();
    for game in games{
        let id=inferred(game).ok_or("No game ID.")?;
        if game.get("games").is_some() || !titles.insert(id.clone()){
            return Err("Duplicate or nested title in collection.".into())
        }
        let mut report=parse_report(game,&id)?;
        report.inherit_scope(&parent)?;
        incoming.push((id,report));
    }
    Ok(incoming)
}
fn load_batch(db: &Db, files: Vec<PathBuf>) -> R<(usize, usize)> {
    if files.len() > 100 {
        return Err("Choose up to 100 JSON files.".into());
    }
    let mut skipped = 0;
    let mut added = 0;
    let mut bytes = 0;
    for file in files {
        let Ok(meta) = file.metadata() else {
            skipped += 1;
            continue;
        };
        if !meta.is_file() || bytes + meta.len() > 64 * 1024 * 1024 {
            skipped += 1;
            continue;
        }
        bytes += meta.len();
        let mut b=Vec::new();
        use std::io::Read;
        if fs::File::open(file).and_then(|f| f.take(meta.len()+1).read_to_end(&mut b)).is_err()
            || b.len() as u64!=meta.len() {
            skipped += 1;
            continue;
        };
        let Ok(v) = serde_json::from_slice::<V>(b.strip_prefix(&[239, 187, 191]).unwrap_or(&b))
        else {
            skipped += 1;
            continue;
        };
        let Ok(entries) = parse_collection(&v) else {
            skipped += 1;
            continue;
        };
        // A bulk operation is not an explicit choice to remove any existing
        // identity. Require individual review before replacing another scope.
        let conflicts=entries.iter().any(|(id,parsed)|{
            if parsed.ids.is_empty(){return false}
            let old:Facts=serde_json::from_str(&db.get("report",id)).unwrap_or_default();
            let (scope,ids)=saved_identity(db,id,&old);
            (!scope.is_empty() && scope!=parsed.scope)
                || (ids.iter().any(|s| !s.is_empty()) && parsed.ids.iter().all(String::is_empty))
        });
        if conflicts {
            skipped += 1;
            continue;
        }
        db.import_collection(&entries)?;
        added += entries.len();
    }
    Ok((added, skipped))
}
pub fn tracker(db: &Db) -> Vec<(String, String)> {
    let mut query = db
        .conn
        .prepare("SELECT id,v FROM items WHERE k='tracker' ORDER BY v")
        .unwrap();
    let list = query
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .flatten()
        .collect();
    list
}
impl App {
    pub fn init_tools(&mut self, u: &Labs) {
        u.set_client_id(self.db.get("pref", "xbox-client").into());
        u.set_saved_login(!remember::current(&self.db).is_empty());
        u.set_legacy_redirect(self.db.get("pref", "xbox-redirect") == "legacy");
        u.set_presence_text("Read your Xbox activity on demand.".into());
        u.set_spoofing(false);
        u.set_spoof_title_id("".into());
        u.set_spoof_status("".into());
        if let Some((xuid, cred)) = remember::load_event_token(&self.db) {
            let text = cred.event_header_value();
            let usable = cred.is_usable(Duration::from_secs(60));
            self.hub.event_token_meta = xbox::EventTokenExpiryMeta::from_credential(&cred);
            self.hub.event_token = Some(Arc::new(cred));
            self.hub.event_token_xuid = Some(xuid);
            u.set_event_token_input(text.into());
            u.set_event_token_ready(usable);
        } else {
            u.set_event_token_input("".into());
            u.set_event_token_ready(false);
        }
        u.set_event_token_status(self.hub.event_token_status_text().into());
        if let Some(outcome) = catalogue::load_cached_official_catalog(&self.root) {
            u.set_catalogue_count(outcome.meta.status_line.into());
            u.set_catalog_skipped_summary(outcome.skipped_summary.into());
        } else {
            u.set_catalogue_count(support::summary().into());
            u.set_catalog_skipped_summary("Catalog revision 31 · 0 skipped entries.".into());
        }
        catalogue::restore_imports(&self.root, u);
        u.set_totals_status(catalogue::shared_totals_status_text().into());
        u.set_unlock_rows(model(vec![]));
        u.set_queue_unlock_rows(model(vec![]));
        u.set_failed_unlock_count(0);
        u.set_xbox_label("Signed out".into());
        u.set_profile_name("Not connected".into());
        u.set_store_name("Find a Microsoft Store game".into());
        u.set_research_text(
            "Compare your library with an earlier export or import player reports.".into(),
        );
        self.tracker_ui(u);
    }
    pub fn reconnect(&mut self, u: &Labs) -> R<String> {
        if self.qa || self.hub.session.is_some() || self.hub.job.is_some() {
            return Ok(String::new());
        }
        let previous = remember::current(&self.db);
        u.set_saved_login(!previous.is_empty());
        if previous.is_empty() {
            return Ok(String::new());
        }
        let app = self.db.get("pref", "xbox-client");
        self.hub
            .start(u, "Reconnecting to your saved Xbox profile", move |stop| {
                xbox::reconnect(&app, previous, stop).map(Reply::Signed)
            })
    }
    fn tracker_ui(&self, u: &Labs) {
        let items = tracker(&self.db);
        u.set_queue_rows(model(
            items
                .iter()
                .map(|(id, label)| {
                    let g = self.lib.iter().find(|g| g.id == *id);
                    let status = match g {
                        Some(g) if g.percent() >= 0 => format!(
                            "{} / {} earned   ·   {}%",
                            g.completed,
                            g.total,
                            g.percent()
                        ),
                        Some(_) => "Progress unverified".into(),
                        None => "Catalogue title".into(),
                    };
                    Fact {
                        title: label.as_str().into(),
                        subtitle: status.into(),
                        value: id.as_str().into(),
                    }
                })
                .collect(),
        ));
        u.set_tracking(items.iter().any(|(id, _)| id == u.get_game().id.as_str()));
    }
    pub fn view_tools(&mut self, u: &Labs, index: i32) {
        self.tracker_ui(u);
        if index == 0 {
            u.set_login_options(false);
            u.set_cache_summary(if self.mock {
                "Sample library. Choose a file if you use multiple accounts.".into()
            } else {
                crate::library_link::summary(&crate::data::snapshots()).into()
            });
        }
        u.set_tools_tab(index);
        u.set_tools_open(true);
        u.set_status("".into());
    }
    fn offline_again(&mut self, u: &Labs) {
        self.sessions=Default::default();
        u.set_planning(false);u.set_plan_away(false);u.set_saved_queues(model(vec![]));
        u.set_plan_rows(model(vec![]));
        u.set_lookup_id("".into());
        u.set_read_failed(false);
        self.hub.cancel();
        self.hub.titles.clear();
        self.hub.auto_history=false;
        self.hub.awards.clear();
        self.hub.saved_rows.clear();
        u.set_saved_count(0);
        u.set_badges(model(vec![]));
        u.set_profile_points("".into());
        u.set_progress_only(false);
        self.hub.configs.clear();
        self.hub.clear_stat_session(u);
        self.hub.session = None;
        self.hub.picture.clear(u);
        u.set_profile_name("".into());
        self.hub.resume_binding = None;
        self.hub.session_renewal = None;
        self.hub.last_session_refresh = None;
        self.hub.next_session_refresh_retry = None;
        self.hub.session_refresh_in_flight = false;
        self.hub.pending_session_refresh = false;
        self.hub.active_title = None;
        self.hub.clear_event_token();
        self.hub.pc_presence = None;
        self.hub.clear_spoof();
        self.hub.unlock_states.clear();
        self.hub.failed_unlocks.clear();
        self.hub.pending_unlock = None;
        self.hub.clear_auto_unlock();
        self.hub.account_mythics = None;
        self.hub.account_totals.clear();
        self.hub.auto_event_token_done = false;
        u.set_presence_text("Read your Xbox activity on demand.".into());
        u.set_presence_ready(false);
        u.set_spoofing(false);
        u.set_spoof_title_id("".into());
        u.set_spoof_status("".into());
        u.set_event_token_ready(false);
        u.set_event_token_status("Sign in to retrieve an event token.".into());
        u.set_profile_name("Not connected".into());
        u.set_unlock_rows(model(vec![]));
        u.set_queue_unlock_rows(model(vec![]));
        u.set_failed_unlock_count(0);
        self.hub.reports.clear();
        self.hub.previous.clear();
        self.hub.empty_titles.clear();
        self.hub.verify_zero_history=false;
        u.set_job_busy(false);
        u.set_job_text("".into());
        u.set_xbox_label("Signed out".into());
        u.set_signed(false);
        u.set_history_ready(false);
        self.totals(u);
        if u.get_page() == 6 {
            u.set_detail(false);
            u.set_game(Entry::default());
            u.set_facts(model(vec![]));
            self.facts.clear();
            u.set_page(0);
            u.set_filter(0);
            u.set_query("".into());
            u.set_fact_query("".into());
            u.set_report_names("".into());
            self.refresh(u, true)
        }
    }
    fn can_silently_renew(&self) -> bool {
        let Some(s) = self.hub.session.as_ref() else {
            return false;
        };
        let current = remember::current(&self.db);
        let same_saved = !current.is_empty() && self.hub.resume_binding.as_ref() == Some(&current);
        same_saved
            || self
                .hub
                .session_renewal
                .as_ref()
                .is_some_and(|r| r.user == s.xuid())
    }
    fn start_silent_session_refresh(&mut self, u: &Labs) -> R<()> {
        if self.qa || self.mock || self.hub.session_refresh_in_flight {
            return Ok(());
        }
        let Some(s) = self.hub.session.as_ref() else {
            return Ok(());
        };
        if self.hub.job.is_some() || u.get_job_busy() {
            self.hub.pending_session_refresh = true;
            return Ok(());
        }
        let current = remember::current(&self.db);
        let same_saved = !current.is_empty() && self.hub.resume_binding.as_ref() == Some(&current);
        let app = self.db.get("pref", "xbox-client");
        let saved_cred = if same_saved {
            remember::open(&current, &app)
                .ok()
                .filter(|saved| saved.user == s.xuid())
                .or_else(|| {
                    self.hub
                        .session_renewal
                        .clone()
                        .filter(|saved| saved.user == s.xuid())
                })
        } else {
            self.hub
                .session_renewal
                .clone()
                .filter(|saved| saved.user == s.xuid())
        };
        let Some(saved_cred) = saved_cred else {
            return Err("No renewal credential is available for this session.".into());
        };
        let previous_blob = same_saved.then_some(current);
        self.hub.pending_session_refresh = false;
        self.hub.session_refresh_in_flight = true;
        if let Err(e) = self
            .hub
            .start(u, "Refreshing Xbox session", move |stop| {
                xbox::renew_session(saved_cred, previous_blob, stop).map(Reply::Renewed)
            })
        {
            self.hub.session_refresh_in_flight = false;
            return Err(e);
        }
        Ok(())
    }
    fn pump_pending_session_refresh(&mut self, u: &Labs) {
        if !self.hub.pending_session_refresh
            || self.qa
            || self.mock
            || self.hub.job.is_some()
            || u.get_job_busy()
            || self.hub.session_refresh_in_flight
        {
            return;
        }
        let _ = self.start_silent_session_refresh(u);
    }
    pub fn check_expiry(&mut self, u: &Labs) {
        if self.qa || self.mock {
            return;
        }
        let Some(s) = self.hub.session.clone() else {
            return;
        };
        let expired = s.expired();
        let last_refresh = self.hub.last_session_refresh.unwrap_or_else(Instant::now);
        let needs_refresh = expired || s.needs_refresh(last_refresh);
        if !needs_refresh {
            return;
        }
        if self.can_silently_renew() {
            if self.hub.session_refresh_in_flight {
                return;
            }
            if !expired
                && self
                    .hub
                    .next_session_refresh_retry
                    .is_some_and(|t| t > Instant::now())
            {
                return;
            }
            if self.hub.job.is_some() || u.get_job_busy() {
                self.hub.pending_session_refresh = true;
                return;
            }
            if let Err(e) = self.start_silent_session_refresh(u) {
                xbox::debug_log(&format!("stage=session-refresh-start err={e}"));
                if expired {
                    let current = remember::current(&self.db);
                    self.controls.clear_log(u);
                    self.session_lost(u);
                    self.offline_again(u);
                    u.set_saved_login(!current.is_empty());
                    button_msg(u, e);
                } else {
                    self.hub.next_session_refresh_retry =
                        Some(Instant::now() + Duration::from_secs(60));
                }
            }
            return;
        }
        if expired {
            let current = remember::current(&self.db);
            self.controls.clear_log(u);
            self.session_lost(u);
            self.offline_again(u);
            u.set_saved_login(!current.is_empty());
            button_msg(u, "Session expired. Your local library is still available.");
        }
    }
    // Keep detail, history, Mirror and library scans on the same display reader.
    fn achievement_reader(&self, id: u32) -> xbox::Reader {
        let key = id.to_string();
        let game = self.hub.titles.iter().chain(self.lib.iter()).chain(self.catalog.iter())
            .find(|g| g.id==key);
        match game {
            Some(g) => xbox::Reader::for_game(g),
            None => xbox::Reader::for_game(&Game {id:key,..Default::default()}),
        }
    }
    fn advance_library_scan(&mut self,u:&Labs,mut scan:LibraryScan)->R<String>{
        let Some(item)=scan.pending.pop_front()else{
            let report=format!("Checked {} games. {} had no achievement list.",scan.total,scan.unavailable);
            if scan.export_after{
                let saved=self.save_loaded_reports(true)?;
                return Ok(format!("{report} {saved}"));
            }
            return Ok(report);
        };
        let session=self.hub.account()?;
        let i=scan.total-scan.pending.len();
        let kind=if scan.export_after{"Preparing export"}else{"Reading missing progress"};
        scan.active=item.0;
        let item=(item.0,self.achievement_reader(item.0));
        let label=format!("{kind}  ·  {i} of {}  ·  {} unavailable",scan.total,scan.unavailable);
        self.hub.start(u,&label,move |stop|{
            if i>1{
                for _ in 0..15{
                    if stop.load(Ordering::Acquire){return Err("Scan cancelled.".into());}
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
            xbox::fill_missing(&session,&[item],stop).map(Reply::Scan)
        })?;
        self.hub.library_scan=Some(scan);
        Ok(String::new())
    }
    pub fn tools(&mut self, u: &Labs, k: &str) -> R<String> {
        if self.mock && k.starts_with("qa-") {
            return self.preview_operation(u, k);
        }
        if matches!(k, "open-xbox" | "open-classic") {
            if self.qa { return Err("Launching is disabled in preview mode.".into()); }
            return crate::library_link::launch(k);
        }
        if k == "forget-id" {
            if self.hub.job.is_some() || self.hub.session.is_some() {
                return Err("Cancel the sign-in or sign out first.".into());
            }
            remember::clear(&self.db)?;
            u.set_saved_login(false);
            self.db.set("pref", "xbox-client", "")?;
            u.set_client_id("".into());
            return Ok("Saved client ID removed.".into());
        }
        match k {
            "setup" => {
                u.set_setup_open(true);
            }
            "portal" => {
                if !self.qa {
                    webbrowser::open("https://entra.microsoft.com/#view/Microsoft_AAD_RegisteredApps/ApplicationsListBlade").map_err(|_|"Could not open Microsoft Entra.")?;
                }
            }
            "check-windows" => {
                return self
                    .hub
                    .start(u, "Checking Windows sign-in support", move |stop| {
                        wam::available(stop)?;
                        Ok(Reply::WindowsReady)
                    });
            }
            "retry-login" => return self.reconnect(u),
            "check-registration" => {
                if self.hub.job.is_some()
                    || self.hub.session.is_some()
                    || !remember::current(&self.db).is_empty()
                {
                    return Err(
                        "Sign out or forget the saved sign-in before changing registrations."
                            .into(),
                    );
                }
                let id = u.get_client_id().trim().to_owned();
                let message = xbox::check_local(&id, u.get_legacy_redirect())?;
                self.db.set("pref", "xbox-client", &id)?;
                self.db.set(
                    "pref",
                    "xbox-redirect",
                    if u.get_legacy_redirect() {
                        "legacy"
                    } else {
                        "localhost"
                    },
                )?;
                return Ok(message);
            }
            "presence" => {
                let s = self.hub.account()?;
                return self
                    .hub
                    .start(u, "Reading your Xbox activity", move |stop| {
                        xbox::presence(&s, stop).map(Reply::Presence)
                    });
            }
            "event-token" => {
                return self.acquire_event_token_cmd(u, true);
            }
            "spoof-start" => {
                let g = u.get_game();
                let id = if !g.id.is_empty() {
                    g.id.to_string()
                } else if !u.get_lookup_id().trim().is_empty() {
                    u.get_lookup_id().trim().to_owned()
                } else if let Some(active) = self.hub.active_title.clone() {
                    active
                } else {
                    return Err("Select a game first to spoof its Xbox presence.".into());
                };
                let title = if g.id.as_str() == id && !g.title.is_empty() {
                    g.title.to_string()
                } else {
                    self.hub
                        .titles
                        .iter()
                        .find(|t| t.id == id)
                        .map(|t| t.name.clone())
                        .unwrap_or_else(|| format!("Title {id}"))
                };
                return self.start_spoof_for(u, &id, &title);
            }
            "spoof-stop" => {
                return self.stop_spoof(u);
            }
            "profile" => {
                let s = self.hub.account()?;
                return self
                    .hub
                    .start(u, "Refreshing your Xbox profile", move |stop| {
                        xbox::refresh_profile(&s, stop).map(Reply::Profile)
                    });
            }
            "active-game" => {
                let id = self
                    .hub
                    .active_title
                    .clone()
                    .ok_or("Read your activity first.")?;
                return self.open_session_game(u, &id);
            }
            "scan-progress" | "scan-export" | "scan-export-fresh" => {
                if self.qa || self.mock || !u.get_signed() || !u.get_history_ready(){return Err("Connect Xbox and load your history before scanning.".into());}
                if self.hub.job.is_some(){return Err("Finish the current request or choose Cancel first.".into());}
                let export_after=k!="scan-progress";
                let mut pending=self.hub.library_candidates(export_after);
                if export_after && !self.prepare_export(&mut pending,k=="scan-export-fresh")? {
                    return Ok("Choose Start fresh again within 8 seconds to discard this profile’s unfinished export.".into())
                }
                let total=pending.len();
                if total==0 && !export_after{return Ok("No unchecked games remain in the current history.".into());}
                return self.advance_library_scan(u,LibraryScan{active:0,pending,total,unavailable:0,export_after});
            }
            "fill-totals" => {
                if self.hub.library_scan.is_some() {
                    self.hub.cancel();
                    u.set_job_busy(false);
                    u.set_job_text("".into());
                    return Ok("Stopped filling missing totals.".into());
                }
                if self.qa || self.mock || !u.get_signed() || !u.get_history_ready() {
                    return Err("Connect Xbox and load your library before filling missing totals.".into());
                }
                if self.hub.job.is_some() {
                    return Err("Finish the current request or choose Cancel first.".into());
                }
                catalogue::load_local_shared_totals(&self.root);
                let applied = catalogue::apply_known_and_shared_totals(
                    &mut self.hub.titles,
                    &self.hub.account_totals,
                );
                if applied > 0 {
                    self.totals(u);
                    self.refresh(u, false);
                }
                let pending = self.hub.library_candidates(false);
                let total = pending.len();
                if total == 0 {
                    return Ok(if applied > 0 {
                        format!("Filled {applied} titles from shared totals. No remaining titles need totals.")
                    } else {
                        "No remaining titles need achievement totals.".into()
                    });
                }
                return self.advance_library_scan(
                    u,
                    LibraryScan {
                        active:0,
                        pending,
                        total,
                        unavailable: 0,
                        export_after: false,
                    },
                );
            }
            "missing" => {
                let s = self.hub.account()?;
                let items:Vec<_> = self.hub.missing_batch().into_iter()
                    .map(|(id,_)| (id,self.achievement_reader(id))).collect();
                if items.is_empty() {
                    if self.hub.titles.iter().any(progress::missing) {
                        return Ok("No more unchecked games. Open a game to retry unavailable progress.".into());
                    }
                    return Ok("No missing totals in the loaded Xbox history.".into());
                }
                return self.hub.start(
                    u,
                    "Reading missing totals for up to five games",
                    move |stop| xbox::fill_missing(&s, &items, stop).map(Reply::Scan),
                );
            }

            "history-game" => {
                if self.qa || !u.get_signed() || !u.get_detail() || u.get_tab()!=0 || u.get_page()==6 {
                    return Err("Choose a game while connected to Xbox.".into());
                }
                let id=u.get_game().id.to_string();
                return self.open_session_game(u, &id);
            }
            "account" => self.view_tools(u, 0),
            "platforms" => self.insights(u, 0),
            "remaining" => self.insights(u, 1),
            "audit" => self.insights(u, 2),
            "audit-csv" => return self.csv(u, true),
            "tools" => self.view_tools(u, 2),
            "cancel" => {
                self.session_cancel(u);
                let stat_title = self.hub.stat_attempt.as_ref().map(|w| w.title.clone());
                if self.hub.reading_stats.is_some() || self.hub.pending_stats_load.is_some(){
                    u.set_stats_loading(false);
                    u.set_stats_status("Refresh cancelled. Select Refresh to try again.".into());
                }
                if let Some(key) = self.hub.pending_unlock.take() {
                    self.hub
                        .unlock_states
                        .insert(key, (3, "Cancelled · Retry".into()));
                }
                self.hub.cancel();
                if let Some(id) = stat_title {
                    if u.get_detail() && u.get_page()==6 && u.get_tab()==1 && u.get_game().id.as_str()==id {
                        self.sync_stats_ui(u, &id);
                    }
                }
                self.hub.auto_history=false;
                self.sync_unlock_rows(u);
                if u.get_detail() && u.get_page()==6 && u.get_tab()==0 {
                    self.show_live(u,0);
                }
                if self.hub.product.is_none() {
                    u.set_store_name("Find a Microsoft Store game".into())
                }
                u.set_job_text("".into());
                u.set_job_busy(false);
                return Ok("Request cancelled.".into());
            }
            "disconnect" => {self.controls.clear_log(u);self.offline_again(u);return Ok("Disconnected. Saved sign-in kept.".into());}
            "signout" => {
                self.controls.clear_log(u);self.offline_again(u);
                remember::clear(&self.db)?;
                u.set_saved_login(false);
                return Ok("Signed out of Native. Saved automatic sign-in removed.".into());
            }
            "connect" | "connect-windows" => {
                if self.qa || self.hub.session.is_some() || self.hub.job.is_some() {
                    return Err("Sign-in is unavailable in this state.".into());
                }
                if !remember::current(&self.db).is_empty() {
                    u.set_saved_login(true);
                    return Err("Retry the saved sign-in or forget it first.".into());
                }
                let raw_id = u.get_client_id().trim().to_owned();
                let id = if k == "connect-windows" && raw_id.is_empty() {
                    xbox::XBOX_APP_CLIENT_ID.to_owned()
                } else {
                    raw_id
                };
                let valid_id = xbox::guid(&id)
                    || (k == "connect-windows" && xbox::is_xbox_app_client(&id));
                if !valid_id {
                    u.set_setup_open(true);
                    return Err(
                        "Enter the Application (client) ID from your Entra registration.".into(),
                    );
                }
                let keep = u.get_remember_login();
                let hwnd = if k == "connect-windows" {
                    let handle = u.window().window_handle();
                    match handle.window_handle().map(|h| h.as_raw()) {
                        Ok(RawWindowHandle::Win32(win)) => Some(win.hwnd.get()),
                        _ => {
                            return Err(
                                "The Windows sign-in window is unavailable. Try the browser."
                                    .into(),
                            )
                        }
                    }
                } else {
                    None
                };
                self.db.set("pref", "xbox-client", &id)?;
                let legacy = u.get_legacy_redirect();
                self.db.set(
                    "pref",
                    "xbox-redirect",
                    if legacy { "legacy" } else { "localhost" },
                )?;
                return self.hub.start(
                    u,
                    if hwnd.is_some() {
                        "Finish sign-in with Windows"
                    } else {
                        "Finish sign-in in your browser"
                    },
                    move |stop| xbox::sign_in(&id, legacy, hwnd, keep, stop).map(Reply::Signed),
                );
            }
            "show-history" => {
                self.hub.account()?;
                if self.hub.titles.is_empty() {
                    return Err("Load your history first.".into());
                }
                u.set_tools_open(false);
                u.set_detail(false);
                u.set_page(6);
                u.set_query("".into());
                u.set_filter(0);
                u.set_sort(1);
                self.refresh(u, true);
            }
            "history" => {
                let session = self.hub.account()?;
                return self
                    .hub
                    .start(u, "Reading Xbox achievement history", move |stop| {
                        xbox::history(&session, stop).map(Reply::Titles)
                    });
            }
            "live-game" => {
                let session = self.hub.account()?;
                let id = valid_id(&u.get_game().id)?;
                if u.get_page() != 6 {
                    return Err("Choose a game in Xbox history.".into());
                }
                if u.get_tab() == 1 {
                    return self.start_stats_load(u);
                }
                let reader = self.achievement_reader(id);
                self.hub.start(u, "Reading your achievements", move |stop| {
                    xbox::read_achievements(&session, id, reader, stop).map(Reply::Read)
                })?;
                self.hub.pending_read=Some(id.to_string());
                if u.get_tab()==0 {
                    u.set_explanation("Loading achievements for this game from Xbox…".into());
                }
                return Ok(String::new());
            }
            "store-clear" => {
                self.hub.product=None;
                u.set_store_name("Find a Microsoft Store game".into());
                u.set_store_title_id("".into());
                u.set_store_rows(model(vec![]));
                return Ok(String::new());
            }
            "store-open" => {
                let p=self.hub.product.as_ref().filter(|p|p.matches_input(&u.get_product())).ok_or("Look up this product again.")?;
                let id=p.title_id.clone().ok_or("No unique Xbox title ID.")?;
                if !u.get_signed() {
                    if let Some(row)=self.lib.iter().find(|g|g.id==id).cloned() {
                        u.set_tools_open(false);u.set_page(0);u.set_detail(true);
                        sync::set_game(u,&row,self.stars.contains(&id));self.show(u,0);
                        return Ok("Opened the saved game.".into());
                    }
                    return Err("Connect Xbox or load a library containing this game.".into());
                }
                return self.open_connected_tab(u,&id,0)
            }
            "store" => {
                if self.qa {
                    return Err("Real Store calls are disabled in preview.".into());
                }
                let id=u.get_product().to_string();
                xbox::product_id(&id)?;
                u.set_store_title_id("".into());
                self.hub.product = None;
                u.set_store_name("Looking up product…".into());
                u.set_store_rows(model(vec![]));
                return self
                    .hub
                    .start(u, "Looking up a public Store product", move |stop| {
                        xbox::store(&id, stop).map(Reply::Store)
                    });
            }
            "store-page" => {
                let product = self
                    .hub
                    .product
                    .as_ref()
                    .filter(|p|p.matches_input(&u.get_product()))
                    .ok_or("Look up a product first.")?;
                if !self.qa {
                    webbrowser::open(&format!(
                        "https://www.microsoft.com/store/productId/{}",
                        product.id
                    ))
                    .map_err(|_| "Could not open the Store page.")?;
                }
            }
            "compare" => {
                let Some(file) = rfd::FileDialog::new()
                    .add_filter("Library JSON", &["json"])
                    .pick_file()
                else {
                    return Ok(String::new());
                };
                let older = load_file(&file)?;
                self.hub.compared = diff(&self.lib, &older);
                u.set_research_text(
                    format!(
                        "{} changed games across your local library and the selected file.",
                        group(self.hub.compared.len())
                    )
                    .into(),
                );
                u.set_comparison_rows(as_model(&self.hub.compared));
            }
            "compare-export" => {
                if self.hub.compared.is_empty() {
                    return Err("No changes to export.".into());
                }
                return export(json!({"changes":self.hub.compared}), "Library changes.json");
            }
            "many" => {
                let Some(paths) = rfd::FileDialog::new()
                    .add_filter("Reports", &["json"])
                    .pick_files()
                else {
                    return Ok(String::new());
                };
                let (n, s) = load_batch(&self.db, paths)?;
                if u.get_detail() && u.get_page() != 6 {
                    self.show(u, u.get_tab())
                }
                return Ok(format!(
                    "Imported {n} reports. Skipped {s} files with invalid data, size limits or conflicting identities."
                ));
            }
            "track" => {
                let g = u.get_game();
                valid_id(&g.id)?;
                self.db.set(
                    "tracker",
                    &g.id,
                    if u.get_tracking() {
                        ""
                    } else {
                        g.title.as_str()
                    },
                )?;
                self.tracker_ui(u)
            }
            "tracking-export" => {
                let items = tracker(&self.db);
                if items.is_empty() {
                    return Err("Your tracker is empty.".into());
                }
                let rows: Vec<_> = items
                    .into_iter()
                    .map(|(k, n)| json!({"titleId":k,"name":n,"note":self.db.get("note",&k)}))
                    .collect();
                return export(json!({"tracked":rows}), "Tracked games.json");
            }
            "gamerpic-tick" => { self.hub.picture.poll(u); return Ok(String::new()); }
            "dispatch" => return self.dispatch(u),
            _ => return Err("Unrecognised action.".into()),
        }
        Ok(String::new())
    }
    pub fn queue_action(&mut self, u: &Labs, id: &str, remove: bool) -> R<()> {
        valid_id(id)?;
        if remove {
            self.db.set("tracker", id, "")?;
            self.tracker_ui(u);
            return Ok(());
        }
        let page = if self.lib.iter().any(|g| g.id == id) {
            0
        } else {
            3
        };
        u.set_tools_open(false);
        u.set_detail(false);
        u.set_page(page);
        u.set_query(id.into());
        u.set_filter(0);
        self.hub.collapsed_sections.clear();
        self.refresh(u, true);
        let Some(g) = self.games(u).iter().find(|g| g.id == id) else {
            return Err("This game is missing from the current library and catalogue.".into());
        };
        u.set_game(entry(g, self.stars.contains(id), self.images.get(id)));
        u.set_tracking(!self.db.get("tracker", id).is_empty());
        u.set_notes(self.db.get("note", id).into());
        u.set_detail(true);
        self.show(u, 0);
        Ok(())
    }
    // Called only on an explicit game selection. Timer ticks, filters,
    // renders and tab changes must never generate another Xbox request.
    pub(crate) fn watch_minutes(&mut self,u:&Labs,game:&str)->R<String>{
        let id=valid_id(game)?;
        let s=self.hub.account()?;
        let cfg=self.hub.configs.get(game).cloned().ok_or("Read achievements first.")?;
        // A missing optional stat leaves the timer and the achievement report intact.
        self.hub.start(u,"Checking Xbox playtime",move |stop|{
            let rows=match xbox::stats(&s,id,&cfg,"MinutesPlayed",stop){
                Ok(result)=>result.facts,
                Err(e) if e.contains("(401)")=>return Err(e),
                Err(_)=>Vec::new(),
            };
            Ok(Reply::Playtime(id.to_string(),rows))
        })
    }
    pub(crate) fn start_watch_read(&mut self,u:&Labs,game:&str)->R<()>{
        if self.qa || self.mock || !u.get_signed() {return Err("Mirror needs a connected Xbox profile.".into())}
        if self.hub.watch_read.is_some(){return Err("A Mirror read is already running.".into())}
        let id=valid_id(game)?;
        let account=self.hub.account()?;
        let reader=self.achievement_reader(id);
        let stop=xbox::Stop::default();
        let worker=stop.clone();
        let identity=Arc::downgrade(&account);
        let (send,recv)=mpsc::channel();
        std::thread::Builder::new().name("mirror-read".into()).spawn(move||{
            let result=xbox::read_achievements(&account,id,reader,&worker).and_then(|r|{
                if r.id!=id.to_string(){return Err("The returned title changed. Mirror paused.".into())}
                Ok(r.facts)
            });
            if !worker.load(Ordering::Acquire){let _=send.send(result);}
        }).map_err(err)?;
        self.hub.watch_read=Some(WatchRead{stop,identity,recv,id:game.to_owned()});
        u.set_mirror_read_active(true);
        Ok(())
    }
    pub(crate) fn cancel_watch_read(&mut self,u:&Labs){
        self.hub.watch_read=None;
        u.set_mirror_read_active(false);
    }
    pub(crate) fn poll_watch_read(&mut self,u:&Labs){
        let Some(read)=&self.hub.watch_read else{u.set_mirror_read_active(false);return};
        let result=if !u.get_signed() || self.hub.session.as_ref().is_none_or(|s|!read.identity.ptr_eq(&Arc::downgrade(s))){
            Err("Account changed. Mirror paused.".into())
        }else{match read.recv.try_recv(){
            Ok(data)=>data,
            Err(mpsc::TryRecvError::Empty)=>return,
            Err(_)=>Err("Mirror read interrupted.".into())
        }};
        let game=read.id.clone();
        self.cancel_watch_read(u);
        self.mirror_read_done(u,&game,result);
    }
    pub(crate) fn watch_title(&mut self,u:&Labs,game:&str)->R<String>{
        let id=valid_id(game)?;
        let session=self.hub.account()?;
        let reader=self.achievement_reader(id);
        self.hub.start(u,"Reading your achievements",move|stop|{
            xbox::read_achievements(&session,id,reader,stop).map(Reply::Read)
        })?;
        self.hub.pending_read=Some(id.to_string());
        Ok(String::new())
    }
    pub fn load_selected_achievements(&mut self, u: &Labs) {
        if self.qa
            || self.mock
            || !u.get_signed()
            || !u.get_detail()
            || u.get_page() != 6
            || !matches!(u.get_tab(),0|6)
            || self.hub.session.is_none()
        {
            return;
        }
        self.auto_track(u);
        let id = u.get_game().id.to_string();
        if self.hub.pending_read.as_deref().is_some_and(|p| p!=id) {
            self.hub.cancel();
            u.set_job_busy(false);
        }
        if self.hub.auto_history {
            u.set_explanation("Finishing library sync, then reading this game…".into());
            return;
        }
        if !self.hub.needs_read(&id) {
            return;
        }
        if let Err(e) = self.tools(u, "live-game") {
            button_msg(u, e);
        }
    }
    pub fn live_packs(&self,id:&str) -> Facts {
        let rows:Facts = self.hub.reports.get(&(id.to_owned(),0)).into_iter().flatten()
            .map(|r|(r.0.clone(),"Achievement".to_string(),r.2.clone())).collect();
        records::breakdown(&packs(id),&rows)
    }
    pub(crate) fn sync_event_token_ui(&self, u: &Labs) {
        let ready = if let Some(s) = self.hub.session.as_ref() {
            self.hub.cached_event_token(s).is_some()
        } else {
            self.hub
                .event_token
                .as_ref()
                .is_some_and(|t| t.is_usable(Duration::from_secs(60)))
        };
        u.set_event_token_ready(ready);
        u.set_event_token_status(self.hub.event_token_status_text().into());
    }
    pub(crate) fn sync_spoof_ui(&self, u: &Labs) {
        let active = self.hub.spoofing.is_some();
        u.set_spoofing(active);
        u.set_spoof_title_id(
            self.hub
                .spoofing
                .as_ref()
                .map(|(id, _)| id.as_str())
                .unwrap_or("")
                .into(),
        );
        u.set_spoof_status(self.hub.spoof_status_text().into());
    }
    pub(crate) fn sync_unlock_rows(&self, u: &Labs) {
        let badges = u.get_badges();
        let count = badges.row_count();
        let mut rows = Vec::with_capacity(count);
        for i in 0..count {
            let key = badges
                .row_data(i)
                .map(|b| {
                    if !b.target_key.is_empty() {
                        b.target_key.to_string()
                    } else {
                        b.number.to_string()
                    }
                })
                .unwrap_or_default();
            let (state, note) = self
                .hub
                .unlock_states
                .get(&key)
                .cloned()
                .unwrap_or((0, String::new()));
            rows.push(UnlockRow {
                key: key.into(),
                state,
                note: note.into(),
            });
        }
        u.set_unlock_rows(model(rows));
        u.set_failed_unlock_count(self.hub.failed_unlock_count() as i32);
    }
    pub(crate) fn acquire_event_token_cmd(&mut self, u: &Labs, force: bool) -> R<String> {
        let s = self.hub.account()?;
        if !force && self.hub.cached_event_token(&s).is_some() {
            self.sync_event_token_ui(u);
            return Ok(self.hub.event_token_status_text());
        }
        let app = self.db.get("pref", "xbox-client");
        let saved = remember::current(&self.db);
        self.hub
            .start(u, "Retrieving Xbox event token", move |stop| {
                let saved_pair = (!saved.is_empty()).then_some((app.as_str(), saved.as_str()));
                xbox::acquire_event_token(&s, saved_pair, stop).map(Reply::EventToken)
            })
    }
    pub(crate) fn save_event_token_cmd(&mut self, u: &Labs) -> R<String> {
        let raw = u.get_event_token_input().to_string();
        let normalized = xbox::normalize_event_token(&raw)
            .ok_or("Paste a valid Xbox event token (XBL3.0 x=... or x:XBL3.0 x=...).")?;
        let uhs = xbox::event_token_user_hash(&normalized)
            .ok_or("Could not read user hash from event token.")?;
        let after_semi = normalized
            .split_once(';')
            .map(|(_, tok)| tok.trim().to_owned())
            .filter(|t| !t.is_empty())
            .ok_or("Event token is missing its token body after ';'.")?;
        let cred = xbox::Xbl3Credential {
            uhs,
            not_after: std::time::SystemTime::now() + Duration::from_secs(24 * 3600),
            token: after_semi,
        };
        if let Some(s) = self.hub.session.clone() {
            self.hub.store_event_token(&s, cred)?;
            if let Some(tok) = self.hub.event_token.as_ref() {
                let _ = remember::save_event_token(&self.db, s.xuid(), tok);
            }
        } else {
            let _ = remember::save_event_token(&self.db, "", &cred);
            self.hub.event_token_meta = xbox::EventTokenExpiryMeta::from_credential(&cred);
            self.hub.event_token = Some(Arc::new(cred));
            self.hub.event_token_xuid = Some(String::new());
        }
        u.set_event_token_input(normalized.into());
        self.sync_event_token_ui(u);
        Ok("Event token saved.".into())
    }
    pub(crate) fn clear_event_token_cmd(&mut self, u: &Labs) -> R<String> {
        self.hub.clear_event_token();
        remember::clear_event_token(&self.db)?;
        u.set_event_token_input("".into());
        self.sync_event_token_ui(u);
        Ok("Saved event token removed.".into())
    }
    pub(crate) fn lookup_player(&mut self,u:&Labs)->R<String>{
        if self.qa || self.mock {return Err("Profile lookup is off in preview mode.".into())}
        let account=self.hub.account()?;
        let name=u.get_player_tag().trim().to_owned();
        if name.is_empty(){return Err("Enter a gamertag first.".into())}
        if u.get_job_busy(){return Err("Wait for the current request to finish.".into())}
        self.hub.player_games.clear();
        u.set_player_label("".into());
        u.set_player_rows(model(vec![]));
        self.hub.start(u,"Looking up visible Xbox games",move|stop|{
            let games=xbox::visible_profile(&account,&name,stop)?;
            Ok(Reply::PlayerGames(name,games))
        })
    }
    pub(crate) fn check_catalog_updates(&mut self, u: &Labs) -> R<String> {
        if self.qa {
            return Err("Live catalog checks are disabled in preview mode.".into());
        }
        let root = self.root.clone();
        self.hub
            .start(u, "Checking for official catalog updates", move |stop| {
                catalogue::check_official_catalog_updates(&root, stop).map(Reply::CatalogUpdated)
            })
    }
    pub(crate) fn start_reference_queue_cmd(&mut self, u: &Labs, gamertag: &str) -> R<String> {
        if self.qa {
            return Err("External reference lookups are disabled in preview mode.".into());
        }
        let gt = gamertag.trim().to_owned();
        if gt.is_empty() {
            return Err("Enter an Xbox Gamertag first.".into());
        }
        let g = u.get_game();
        let title_id = valid_id(&g.id)?;
        let title_name = g.title.to_string();
        let legacy_360 = self
            .hub
            .titles
            .iter()
            .find(|t| t.id == g.id.as_str())
            .is_some_and(|t| t.devices.iter().any(|d| d.eq_ignore_ascii_case("Xbox360")));
        let session = self.hub.session.clone();
        let label = format!("Loading Exophase unlocks for {gt}");
        self.hub.start(u, &label, move |stop| {
            xbox::fetch_reference_queue(session, &gt, title_id, &title_name, legacy_360, stop)
                .map(Reply::ReferenceQueue)
        })
    }
    pub(crate) fn start_spoof_for(
        &mut self,
        u: &Labs,
        title_id: &str,
        title_name: &str,
    ) -> R<String> {
        self.start_spoof_internal(u, title_id, title_name, false)
    }
    pub(crate) fn request_spoof_for(
        &mut self,
        u: &Labs,
        title_id: &str,
        title_name: &str,
        is_heartbeat: bool,
    ) {
        if self.qa || self.mock || !u.get_signed() {
            return;
        }
        if self.hub.job.is_some() || u.get_job_busy() {
            self.hub.pending_spoof_stop = false;
            self.hub.pending_spoof =
                Some((title_id.to_owned(), title_name.to_owned(), is_heartbeat));
            return;
        }
        if let Err(e) = self.start_spoof_internal(u, title_id, title_name, is_heartbeat) {
            if !is_heartbeat {
                button_msg(u, e);
            } else {
                self.hub.spoof_retry_after = Some(Instant::now() + Duration::from_secs(30));
            }
        }
    }
    pub(crate) fn request_stop_spoof(&mut self, u: &Labs) {
        if self.hub.spoofing.is_none() && self.hub.pending_spoof.is_none() {
            return;
        }
        self.hub.pending_spoof = None;
        if self.hub.job.is_some() || u.get_job_busy() {
            self.hub.pending_spoof_stop = true;
            return;
        }
        let _ = self.stop_spoof(u);
    }
    fn pump_pending_spoof(&mut self, u: &Labs) {
        if self.qa || self.mock || self.hub.job.is_some() || u.get_job_busy() || !u.get_signed() {
            return;
        }
        if self.hub.pending_spoof_stop {
            self.hub.pending_spoof_stop = false;
            let _ = self.stop_spoof(u);
            return;
        }
        if let Some((id, name, is_heartbeat)) = self.hub.pending_spoof.take() {
            let _ = self.start_spoof_internal(u, &id, &name, is_heartbeat);
        }
    }
    fn start_spoof_internal(
        &mut self,
        u: &Labs,
        title_id: &str,
        title_name: &str,
        is_heartbeat: bool,
    ) -> R<String> {
        let id = valid_id(title_id)?;
        let s = self.hub.account()?;
        let override_auth = self.hub.pc_presence_override(s.xuid());
        let warm_event_token = !is_heartbeat && self.hub.cached_event_token(&s).is_none();
        let app = self.db.get("pref", "xbox-client");
        let saved = remember::current(&self.db);
        let name = title_name.to_owned();
        let label = if is_heartbeat {
            format!("Refreshing Xbox presence for {name}")
        } else {
            format!("Spoofing Xbox presence for {name}")
        };
        self.hub.pending_spoof = None;
        self.hub.pending_spoof_stop = false;
        self.hub.spoof_in_flight = Some(SpoofInFlight {
            title_name: name.clone(),
            is_heartbeat,
        });
        let res = self.hub.start(u, &label, move |stop| {
            let saved_pair = (!saved.is_empty()).then_some((app.as_str(), saved.as_str()));
            xbox::spoof_presence(
                &s,
                id,
                &name,
                override_auth.as_deref(),
                warm_event_token,
                saved_pair,
                stop,
            )
            .map(Reply::Spoofed)
        });
        if res.is_err() {
            self.hub.spoof_in_flight = None;
        }
        res
    }
    pub(crate) fn stop_spoof(&mut self, u: &Labs) -> R<String> {
        self.hub.pending_spoof = None;
        self.hub.pending_spoof_stop = false;
        if self.hub.spoofing.is_none() {
            self.sync_spoof_ui(u);
            return Ok("Presence spoofing is not active.".into());
        }
        let Ok(s) = self.hub.account() else {
            self.hub.clear_spoof();
            self.sync_spoof_ui(u);
            return Ok("Presence spoofing stopped.".into());
        };
        let override_auth = self
            .hub
            .last_spoof_auth
            .as_ref()
            .map(|a| a.to_string())
            .or_else(|| self.hub.pc_presence_override(s.xuid()));
        let app = self.db.get("pref", "xbox-client");
        let saved = remember::current(&self.db);
        self.hub
            .start(u, "Stopping Xbox presence spoofing", move |stop| {
                let saved_pair = (!saved.is_empty()).then_some((app.as_str(), saved.as_str()));
                xbox::stop_presence_spoof(&s, override_auth.as_deref(), saved_pair, stop)
                    .map(|_| Reply::SpoofStopped)
            })
    }
    pub(crate) fn spoof_heartbeat_tick(&mut self, u: &Labs) {
        if self.qa || !u.get_signed() || self.hub.spoof_in_flight.is_some() {
            return;
        }
        let Some((id, name)) = self.hub.spoofing.clone() else {
            return;
        };
        let now = Instant::now();
        let retry_due = self.hub.spoof_retry_after.is_some_and(|t| now >= t);
        let periodic_due = self.hub.spoof_retry_after.is_none()
            && self
                .hub
                .last_spoof_heartbeat
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(240));
        if !retry_due && !periodic_due {
            return;
        }
        if self.hub.job.is_some() || u.get_job_busy() {
            self.hub.pending_spoof = Some((id, name, true));
            return;
        }
        self.hub.spoof_retry_after = None;
        if self.start_spoof_internal(u, &id, &name, true).is_err() {
            self.hub.spoof_retry_after = Some(Instant::now() + Duration::from_secs(30));
        }
    }
    fn resolve_unlock_request_for_title(
        &self,
        game_id: &str,
        key: &str,
        fallback_name: Option<&str>,
    ) -> R<xbox::UnlockRequest> {
        let title_id = valid_id(game_id)?;
        let legacy_360 = self
            .hub
            .titles
            .iter()
            .find(|g| g.id == game_id)
            .is_some_and(|g| g.devices.iter().any(|d| d.eq_ignore_ascii_case("Xbox360")));
        let awards = self
            .hub
            .awards
            .get(game_id)
            .map(Vec::as_slice)
            .unwrap_or_default();
        let facts = self
            .hub
            .reports
            .get(&(game_id.to_owned(), 0))
            .map(Vec::as_slice)
            .unwrap_or_default();
        let mut scid = self.hub.configs.get(game_id).cloned().unwrap_or_default();
        let mut ach_id = String::new();
        let mut ach_name = fallback_name.unwrap_or_default().to_owned();
        if let Some(rest) = key.strip_prefix("x/") {
            if let Some((cfg, id)) = rest.split_once('/') {
                if !cfg.is_empty() {
                    scid = cfg.to_owned();
                }
                ach_id = id.to_owned();
            }
        }
        for (i, a) in awards.iter().enumerate() {
            let full_key = format!("x/{}/{}", a.config, a.id);
            if full_key == key || (!ach_id.is_empty() && a.id == ach_id) || a.id == key {
                ach_id = a.id.clone();
                if !a.config.is_empty() {
                    scid = a.config.clone();
                }
                if let Some(f) = facts.get(i) {
                    ach_name = f.0.clone();
                }
                break;
            }
        }
        if ach_id.is_empty() {
            return Err("Reload achievements for this game before unlocking.".into());
        }
        if ach_name.is_empty() {
            ach_name = format!("Achievement {ach_id}");
        }
        let (method, method_confirmed) = self.hub.unlock_method_info(game_id);
        Ok(xbox::UnlockRequest {
            title_id,
            scid,
            achievement_id: ach_id,
            achievement_name: ach_name,
            legacy_360,
            method,
            method_confirmed,
            event_payloads: vec![],
        })
    }
    pub(crate) fn start_unlock_for(&mut self, u: &Labs, key: &str, retry: bool) -> R<String> {
        let game_id = u.get_game().id.to_string();
        self.start_unlock_for_title(u, &game_id, key, None, retry, None)
    }
    pub(crate) fn start_unlock_for_title(
        &mut self,
        u: &Labs,
        game_id: &str,
        key: &str,
        fallback_name: Option<&str>,
        retry: bool,
        auto_item: Option<PendingAutoUnlock>,
    ) -> R<String> {
        if self.qa {
            return Err("Live unlocks are disabled in preview mode.".into());
        }
        let s = self.hub.account()?;
        let req = if retry {
            self.hub
                .failed_unlocks
                .get(key)
                .cloned()
                .map(Ok)
                .unwrap_or_else(|| self.resolve_unlock_request_for_title(game_id, key, fallback_name))?
        } else {
            self.resolve_unlock_request_for_title(game_id, key, fallback_name)?
        };
        let cached_event = self.hub.cached_event_token(&s);
        let app = self.db.get("pref", "xbox-client");
        let saved = remember::current(&self.db);
        let catalog_root = self.root.clone();
        let events_dir = u.get_events_dir().to_string();
        let key_owned = key.to_owned();
        let req_clone = req.clone();
        self.hub.failed_unlocks.insert(key_owned.clone(), req);
        self.hub
            .unlock_states
            .insert(key_owned.clone(), (1, "Unlocking…".into()));
        let label = if auto_item.is_some() {
            format!("Auto unlocking · {}", req_clone.achievement_name)
        } else if retry {
            format!("Retrying unlock · {}", req_clone.achievement_name)
        } else {
            format!("Unlocking · {}", req_clone.achievement_name)
        };
        let start_res = self.hub.start(u, &label, move |stop| {
            let saved_pair = (!saved.is_empty()).then_some((app.as_str(), saved.as_str()));
            let ev_dir = (!events_dir.trim().is_empty()).then_some(events_dir.as_str());
            xbox::unlock_achievement(
                &s,
                &req_clone,
                &key_owned,
                cached_event,
                saved_pair,
                &catalog_root,
                ev_dir,
                stop,
            )
            .map(Reply::Unlocked)
        });
        if let Err(e) = start_res {
            self.hub
                .unlock_states
                .insert(key.to_owned(), (3, e.clone()));
            self.sync_unlock_rows(u);
            return Err(e);
        }
        self.hub.pending_unlock = Some(key.to_owned());
        self.hub.pending_unlock_auto = auto_item;
        self.sync_unlock_rows(u);
        if u.get_detail() && u.get_tab() == 6 {
            self.session_refresh_plan(u);
        }
        Ok(String::new())
    }
    pub(crate) fn is_live_auto_unlock_ready(&self, scope: &str) -> bool {
        !self.qa && !self.mock && scope != "local" && self.hub.session.is_some()
    }
    pub(crate) fn maybe_start_auto_spoof(&mut self, u: &Labs, title_id: &str) -> bool {
        if self.qa || self.mock || u.get_job_busy() || self.hub.session.is_none() {
            return false;
        }
        if self.hub.spoofing.is_some()
            || self.hub.auto_unlock_spoof_tried.as_deref() == Some(title_id)
        {
            return false;
        }
        let is_360 = self
            .hub
            .titles
            .iter()
            .find(|g| g.id == title_id)
            .is_some_and(|g| g.devices.iter().any(|d| d.eq_ignore_ascii_case("Xbox360")));
        if is_360 {
            self.hub.auto_unlock_spoof_tried = Some(title_id.to_owned());
            return false;
        }
        self.hub.auto_unlock_spoof_tried = Some(title_id.to_owned());
        let name = self.lineup_title(title_id);
        if self.start_spoof_for(u, title_id, &name).is_ok() {
            self.hub.auto_unlock_spoofed_title = Some(title_id.to_owned());
            true
        } else {
            false
        }
    }
    pub(crate) fn stop_auto_unlock_jobs(&mut self, u: &Labs, from_lineup: bool) {
        self.hub
            .auto_unlock_queue
            .retain(|item| item.from_lineup != from_lineup);
        if from_lineup {
            self.hub.auto_unlock_finish_lineup = false;
        } else {
            self.hub.auto_unlock_finish_pending = false;
        }
        if self
            .hub
            .pending_unlock_auto
            .as_ref()
            .is_some_and(|p| p.from_lineup == from_lineup)
        {
            self.hub.cancel();
            self.hub.pending_unlock = None;
            self.hub.pending_unlock_auto = None;
            u.set_job_busy(false);
            u.set_job_text("".into());
        }
        if self.hub.auto_unlock_queue.is_empty() && self.hub.pending_unlock_auto.is_none() {
            self.hub.auto_unlock_spoof_tried = None;
            if self.hub.auto_unlock_spoofed_title.take().is_some() {
                self.request_stop_spoof(u);
            }
        }
    }
    fn is_key_already_earned(&self, title_id: &str, key: &str) -> bool {
        if self.sessions.schedule.id == title_id && self.sessions.schedule.is_confirmed(key) {
            return true;
        }
        let ach_id = key
            .strip_prefix("x/")
            .and_then(|rest| rest.split_once('/').map(|(_, id)| id))
            .unwrap_or(key);
        if let (Some(awards), Some(facts)) = (
            self.hub.awards.get(title_id),
            self.hub.reports.get(&(title_id.to_owned(), 0)),
        ) {
            if let Some(idx) = awards.iter().position(|a| a.id == ach_id) {
                if let Some(row) = facts.get(idx) {
                    return records::earned(&row.2);
                }
            }
        }
        false
    }
    pub(crate) fn on_auto_unlock_failure(
        &mut self,
        u: &Labs,
        item: &PendingAutoUnlock,
        error: &str,
    ) {
        self.hub.auto_unlock_failures = self.hub.auto_unlock_failures.saturating_add(1);
        let msg = format!("{}: {error}", item.name);
        if self.controls.on("fail") {
            self.controls.alert(u, "Auto unlock failed", &msg, self.qa);
        }
        if self.controls.on("stop-read") {
            let now = Instant::now();
            if item.from_lineup {
                self.sessions.lineup.pause_active(now);
                self.lineup_display_now(u, now);
            } else if self.sessions.schedule.active() {
                self.sessions.schedule.pause(now);
                if u.get_detail() && u.get_tab() == 6 {
                    self.schedule_display_now(u, now);
                }
            }
        }
    }
    pub(crate) fn pump_auto_unlock(&mut self, u: &Labs) {
        if self.qa || self.mock || self.hub.job.is_some() || u.get_job_busy() || !u.get_signed() {
            return;
        }
        if self.hub.session.is_none() {
            return;
        }
        while let Some(front) = self.hub.auto_unlock_queue.front() {
            if !front.from_lineup && self.sessions.schedule.is_paused() {
                return;
            }
            if front.from_lineup && self.sessions.lineup.is_paused() {
                return;
            }
            let item = self.hub.auto_unlock_queue.pop_front().unwrap();
            if self.is_key_already_earned(&item.title_id, &item.key) {
                continue;
            }
            if self.hub.spoofing.is_none()
                && self.hub.auto_unlock_spoof_tried.as_deref() != Some(item.title_id.as_str())
            {
                self.hub.auto_unlock_queue.push_front(item.clone());
                if self.maybe_start_auto_spoof(u, &item.title_id) {
                    return;
                }
                let _ = self.hub.auto_unlock_queue.pop_front();
            }
            let res = self.start_unlock_for_title(
                u,
                &item.title_id,
                &item.key,
                Some(&item.name),
                false,
                Some(item.clone()),
            );
            match res {
                Ok(_) => {
                    if u.get_detail() && u.get_tab() == 6 {
                        self.schedule_display_now(u, Instant::now());
                    }
                    return;
                }
                Err(e) => {
                    self.on_auto_unlock_failure(u, &item, &e);
                    if self.controls.on("stop-read") {
                        return;
                    }
                }
            }
        }
        if self.hub.auto_unlock_queue.is_empty() && self.hub.pending_unlock_auto.is_none() {
            if self.hub.auto_unlock_finish_pending {
                self.hub.auto_unlock_finish_pending = false;
                let failures = self.hub.auto_unlock_failures;
                self.hub.auto_unlock_failures = 0;
                self.hub.auto_unlock_spoof_tried = None;
                if self.hub.auto_unlock_spoofed_title.take().is_some() {
                    self.request_stop_spoof(u);
                }
                if u.get_detail() && u.get_tab() == 6 {
                    self.schedule_display_now(u, Instant::now());
                }
                let summary = if failures == 0 {
                    "All queued achievements have been unlocked.".to_owned()
                } else {
                    format!("Auto unlock finished with {failures} failed achievement(s).")
                };
                if self.controls.on("complete") {
                    self.controls
                        .alert(u, "Auto unlock complete", &summary, self.qa);
                }
                button_msg(u, summary);
            } else if self.hub.auto_unlock_finish_lineup {
                self.hub.auto_unlock_finish_lineup = false;
                let failures = self.hub.auto_unlock_failures;
                self.hub.auto_unlock_failures = 0;
                self.hub.auto_unlock_spoof_tried = None;
                if self.hub.auto_unlock_spoofed_title.take().is_some() {
                    self.request_stop_spoof(u);
                }
                let summary = if failures == 0 {
                    "All queued lineup achievements have been unlocked.".to_owned()
                } else {
                    format!("Lineup auto unlock finished with {failures} failed achievement(s).")
                };
                if self.controls.on("complete") {
                    self.controls
                        .alert(u, "Lineup auto unlock complete", &summary, self.qa);
                }
                button_msg(u, summary);
            }
        }
    }
    pub(crate) fn sync_stats_ui(&self, u: &Labs, title_id: &str) {
        u.set_stats_loading(self.hub.reading_stats.as_deref()==Some(title_id)
            || self.hub.pending_stats_load.as_deref()==Some(title_id));
        let q = u.get_fact_query().trim().to_lowercase();
        if let Some(loaded) = self.hub.loaded_stats.get(title_id) {
            u.set_stats_scid(loaded.scid.as_str().into());
            u.set_stats_mode_label(loaded.mode_label.as_str().into());
            u.set_stats_support_label(loaded.support_label.as_str().into());
            u.set_stats_status(loaded.status_text.as_str().into());
            u.set_stats_live_loaded(loaded.live_loaded);
            let rows: Vec<StatEditRow> = loaded
                .items
                .iter()
                .enumerate()
                .filter(|(_, item)| {
                    q.is_empty()
                        || item.name.to_lowercase().contains(&q)
                        || item.display_name.to_lowercase().contains(&q)
                        || item.source.to_lowercase().contains(&q)
                        || item.current_value.to_lowercase().contains(&q)
                })
                .map(|(idx, item)| StatEditRow {
                    index: idx as i32,
                    name: item.name.as_str().into(),
                    display_name: item.display_name.as_str().into(),
                    source: item.source.as_str().into(),
                    edit_status: item.edit_status.as_str().into(),
                    current_value: item.current_value.as_str().into(),
                    new_value: item.new_value.as_str().into(),
                    editable: item.is_editable,
                    is_title: item.is_title_based,
                })
                .collect();
            u.set_stat_rows(model(rows));
        } else {
            u.set_stats_scid(
                self.hub
                    .configs
                    .get(title_id)
                    .map(String::as_str)
                    .unwrap_or("")
                    .into(),
            );
            u.set_stats_mode_label("Stats type: Unknown".into());
            u.set_stats_support_label("Loading statistics…".into());
            u.set_stats_status("".into());
            u.set_stats_live_loaded(false);
            u.set_stat_rows(model(vec![]));
        }
    }

    pub(crate) fn start_stats_load(&mut self, u: &Labs) -> R<String> {
        if !u.get_detail() || u.get_page()!=6 || u.get_tab()!=1 {
            return Err("Open the Stats tab for the selected game.".into());
        }
        if self.qa || self.mock {return Err("Offline preview. Live refresh is unavailable.".into())}
        let session = self.hub.account()?;
        let game = u.get_game();
        let id = valid_id(&game.id)?;
        let id_str = id.to_string();
        let game_name = game.title.to_string();
        let scid_input = u.get_stats_scid().to_string();
        let scid_hint = if !scid_input.trim().is_empty() {
            scid_input
        } else {
            self.hub.configs.get(&id_str).cloned().unwrap_or_default()
        };
        let events_dir_raw = u.get_events_dir().to_string();
        let events_dir = (!events_dir_raw.trim().is_empty()).then_some(events_dir_raw);
        if !self.hub.loaded_stats.contains_key(&id_str) {
            let preview = stats_editor::build_catalog_preview(
                &id_str,
                &game_name,
                &scid_hint,
                events_dir.as_deref(),
            );
            self.hub.loaded_stats.insert(id_str.clone(), preview);
            self.sync_stats_ui(u, &id_str);
        }
        let mut saved_names=workspace::saved(&self.db,&id_str);
        let catalog_root=u.get_catalog_auto().then(||self.root.clone());
        let started=self.hub
            .start(u, "Loading Xbox statistics", move |stop| {
                let mut summary=String::new();
                if let Some(root)=catalog_root{
                    match catalogue::read_stat_names(&root,&id.to_string(),stop){
                        Ok(keys) if !keys.is_empty()=>{
                            summary=format!(" · {} verified catalog names",keys.len());
                            saved_names=workspace::prioritize(saved_names,keys);
                        }
                        Err(_)=>summary=" · Catalog unavailable, using local names".into(),
                        _=>{}
                    }
                }
                let mut stats=xbox::load_title_stats(
                    &session,
                    id,
                    &game_name,
                    &scid_hint,
                    events_dir.as_deref(),
                    saved_names,
                    stop,
                )?;
                stats.raw_summary.push_str(&summary);
                Ok(Reply::StatsLoaded(stats))
            })?;
        self.hub.pending_stats_load=None;
        self.hub.reading_stats=Some(id_str);
        u.set_stats_loading(true);
        u.set_stats_status("Refreshing statistics…".into());
        Ok(started)
    }

    fn refresh_stats_when_ready(&mut self,u:&Labs) {
        if self.hub.job.is_some() || u.get_job_busy() {return}
        let Some(id)=self.hub.pending_stats_load.take() else{return};
        u.set_stats_loading(false);
        if !u.get_detail() || u.get_page()!=6 || u.get_tab()!=1 || u.get_game().id.as_str()!=id {return}
        if let Err(message)=self.start_stats_load(u){
            self.stats_read_error(u,&id,&message);
        }
    }

    fn stats_read_error(&mut self,u:&Labs,id:&str,message:&str){
        let text=format!("Refresh failed · {}",message.lines().next().unwrap_or("Try again."));
        if let Some(stats)=self.hub.loaded_stats.get_mut(id){stats.status_text=text.clone()}
        if u.get_page()==6 && u.get_tab()==1 && u.get_game().id.as_str()==id {
            u.set_stats_loading(false);
            u.set_stats_status(text.into());
        }
    }

    fn start_single_stat_write(
        &mut self,
        u: &Labs,
        stat_name: &str,
        new_value: &str,
        force_manual: bool,
    ) -> R<String> {
        if self.hub.job.is_some() {
            return Err("Wait for the current request or choose Cancel.".into());
        }
        if self.qa || self.mock || !u.get_signed() || !u.get_detail()
            || u.get_page() != 6 || u.get_tab() != 1 {
            return Err("Open Stats for a connected game first.".into());
        }
        let session = self.hub.account()?;
        let game = u.get_game();
        let title_id = game.id.to_string();
        if self.hub.stats_title.as_deref() != Some(title_id.as_str()) {
            return Err("The title changed. Reopen Stats before submitting.".into());
        }
        valid_id(&title_id)?;
        let stat_name = stat_name.trim().to_owned();
        let new_value = new_value.trim().to_owned();
        if stat_name.is_empty() {
            return Err("Enter a stat name.".into());
        }
        if new_value.is_empty() {
            return Err("Enter a new value for the stat.".into());
        }
        let events_dir_raw = u.get_events_dir().to_string();
        let events_dir = (!events_dir_raw.trim().is_empty()).then_some(events_dir_raw);
        let ui_scid = u.get_stats_scid().trim().to_owned();

        let loaded = self.hub.loaded_stats.get(&title_id).filter(|s| s.title_id == title_id)
            .ok_or("Refresh statistics for this game first.")?;
        let mut candidates = loaded.items.iter().filter(|i| i.name.eq_ignore_ascii_case(&stat_name));
        let row = candidates.next();
        if candidates.next().is_some() || row.is_some_and(|r| r.title_id != title_id)
            || (!force_manual && !row.is_some_and(|r| r.is_editable)) {
            return Err("The selected stat is unavailable or ambiguous. Refresh Stats.".into());
        }
        let keep_draft = force_manual && row.is_some_and(|i| i.dirty && i.new_value != new_value);

        let item_info = self
            .hub
            .loaded_stats
            .get_mut(&title_id)
            .and_then(|loaded| {
                let mode = loaded.mode.clone();
                let fallback_scid = loaded.scid.clone();
                loaded
                    .items
                    .iter_mut()
                    .find(|i| i.name.eq_ignore_ascii_case(&stat_name))
                    .map(|item| {
                        if !keep_draft {
                            item.new_value = new_value.clone();
                        }
                        item.edit_status = "Sending…".into();
                        (
                            item.name.clone(),
                            item.stat_type.clone(),
                            item.current_value.clone(),
                            if !ui_scid.is_empty() {
                                ui_scid.clone()
                            } else if !item.scid.is_empty() {
                                item.scid.clone()
                            } else {
                                fallback_scid
                            },
                            item.is_event_based && !item.is_title_based && mode == "Event",
                        )
                    })
            });

        let (resolved_name, stat_type, current_val, scid, use_event) = match item_info {
            Some(info) => info,
            None => {
                let fallback_scid = if !ui_scid.is_empty() {
                    ui_scid
                } else {
                    self.hub.configs.get(&title_id).cloned().unwrap_or_default()
                };
                let is_event = !force_manual
                    && self
                        .hub
                        .loaded_stats
                        .get(&title_id)
                        .is_some_and(|l| l.mode == "Event");
                (
                    stat_name.clone(),
                    stats_editor::infer_stat_type(&new_value).to_owned(),
                    String::new(),
                    fallback_scid,
                    is_event,
                )
            }
        };

        self.sync_stats_ui(u, &title_id);

        self.hub.stat_attempt = Some(StatAttempt {
            epoch: self.hub.stat_epoch,
            title: title_id.clone(),
            name: resolved_name.clone(),
            submitted: new_value.clone(),
            revised: keep_draft,
            remaining: Default::default(),
        });
        if use_event {
            let cached_event = self.hub.cached_event_token(&session);
            let app_id = self.db.get("pref", "xbox-client");
            let saved_token = self.hub.resume_binding.clone();
            let tid = title_id.clone();
            return self
                .hub
                .start(u, &format!("Updating stat {resolved_name}"), move |stop| {
                    let saved_pair = saved_token.as_deref().map(|p| (app_id.as_str(), p));
                    xbox::write_event_stat(
                        &session,
                        &tid,
                        &resolved_name,
                        &new_value,
                        &stat_type,
                        &current_val,
                        events_dir.as_deref(),
                        cached_event,
                        saved_pair,
                        stop,
                    )
                    .map(Reply::StatWritten)
                });
        }

        let tid = title_id.clone();
        self.hub
            .start(u, &format!("Writing stat {resolved_name}"), move |stop| {
                xbox::write_title_stat(
                    &session,
                    &tid,
                    &scid,
                    &resolved_name,
                    &new_value,
                    &stat_type,
                    &current_val,
                    stop,
                )
                .map(Reply::StatWritten)
            })
    }

    pub(crate) fn stat_cmd(&mut self, u: &Labs, op: &str, idx: i32, val: &str) -> R<String> {
        let title_id = u.get_game().id.to_string();
        match op {
            "load" => self.start_stats_load(u),
            "edit" => {
                if let Some(loaded) = self.hub.loaded_stats.get_mut(&title_id) {
                    if let Some(item) = loaded.items.get_mut(idx as usize) {
                        if let Some(active) = &mut self.hub.stat_attempt {
                            active.edited(&title_id, &item.name);
                        }
                        item.new_value = val.to_owned();
                        item.dirty = true;
                        item.edit_status = "Unsaved edit".into();
                    }
                }
                Ok(String::new())
            }
            "set" => {
                let name = self
                    .hub
                    .loaded_stats
                    .get(&title_id)
                    .and_then(|l| l.items.get(idx as usize))
                    .map(|i| i.name.clone())
                    .ok_or("Select a stat row to update.")?;
                self.start_single_stat_write(u, &name, val, false)
            }
            "write-manual" => {
                let name = u.get_stats_manual_name().to_string();
                let value = u.get_stats_manual_value().to_string();
                self.start_single_stat_write(u, &name, &value, true)
            }
            "update-changed" => {
                let mut queued = Vec::new();
                if let Some(loaded) = self.hub.loaded_stats.get(&title_id) {
                    for item in &loaded.items {
                        if item.is_editable
                            && item.dirty
                            && !item.new_value.trim().is_empty()
                        {
                            queued.push((item.name.clone(), item.new_value.clone()));
                        }
                    }
                }
                if queued.is_empty() {
                    return Err("Edit one or more stat values before clicking Update changed stats.".into());
                }
                let mut iter = queued.into_iter();
                let Some((first_name, first_val)) = iter.next() else {
                    return Ok(String::new());
                };
                let result = self.start_single_stat_write(u, &first_name, &first_val, false)?;
                if let Some(active) = &mut self.hub.stat_attempt {
                    active.remaining = iter.collect();
                }
                Ok(result)
            }
            _ => Ok(String::new()),
        }
    }

    pub fn show_live(&mut self, u: &Labs, tab: i32) {
        let entering=tab==1 && (u.get_tab()!=1
            || self.hub.stats_title.as_deref()!=Some(u.get_game().id.as_str()));
        if entering || tab!=1 {
            self.hub.discard_pending_stats();
        }
        u.set_progress_filter(0);
        u.set_tab(tab);
        u.set_fact_query("".into());
        let key = (u.get_game().id.to_string(), tab);
        u.set_read_failed(self.retry_visible(&key.0));
        if tab == 1 {
            if entering {
                self.hub.stats_title = Some(key.0.clone());
                u.set_stats_manual_name("".into());
                u.set_stats_manual_value("0".into());
            }
            let game = u.get_game();
            let events_dir_raw = u.get_events_dir().to_string();
            let events_dir = (!events_dir_raw.trim().is_empty()).then_some(events_dir_raw);
            let scid_hint = self.hub.configs.get(&key.0).cloned().unwrap_or_default();
            if !self.hub.loaded_stats.contains_key(&key.0) {
                let preview = stats_editor::build_catalog_preview(
                    &key.0,
                    game.title.as_str(),
                    &scid_hint,
                    events_dir.as_deref(),
                );
                self.hub.loaded_stats.insert(key.0.clone(), preview);
            }
            self.sync_stats_ui(u, &key.0);
            u.set_explanation("Stats refresh automatically when you open this tab. The last result stays visible while you wait.".into());
            let already_live = self
                .hub
                .loaded_stats
                .get(&key.0)
                .is_some_and(|l| l.live_loaded);
            if self.qa || self.mock {
                u.set_stats_status("Offline preview · Showing definitions only.".into());
            } else if !u.get_signed() {
                u.set_stats_status("Sign in to refresh your current values.".into());
            } else if (entering || !already_live) && self.hub.reading_stats.as_deref()!=Some(&key.0) {
                self.hub.pending_stats_load=Some(key.0.clone());
                u.set_stats_loading(true);
                u.set_stats_status("Waiting for the current request…".into());
                self.refresh_stats_when_ready(u);
            }
            return;
        }
        self.facts = if tab == 2 {
            let mut changes = vec![];
            for i in [0, 1] {
                let k = (key.0.clone(), i);
                if let (Some(a), Some(b)) = (self.hub.reports.get(&k), self.hub.previous.get(&k)) {
                    let old: HashMap<_, _> = b.iter().map(|r| (&r.0, &r.2)).collect();
                    for (n, _, v) in a {
                        if let Some(prev) = old.get(n) {
                            if *prev != v {
                                changes.push((n.clone(), format!("Previously {prev}"), v.clone()))
                            }
                        }
                    }
                }
            }
            changes
        } else {
            self.hub.reports.get(&key).cloned().unwrap_or_default()
        };
        u.set_explanation(match tab{
    0 if self.hub.pending_read.as_deref()==Some(key.0.as_str())=>"Loading achievements for this game from Xbox…",
    0 if u.get_read_failed()=>"Xbox could not refresh this list. Retry sync to check again. Any previous results are still shown.",
            0 if self.facts.is_empty() && self.hub.empty_titles.contains(&key.0)=>"Xbox returned no available achievements. Use Read achievements to retry.",
    0 if self.facts.is_empty()=>"No list loaded yet. Choose Read achievements to check this game.",
    0=>"Xbox achievements · Progress for the connected profile",
    1=>"Enter comma-separated statistic names exposed by this game. Access depends on title permissions.",
    _=>"Values that changed between the last two reads in this session."
   }.into());
        self.filter_facts(u);
        self.sync_unlock_rows(u);
    }
    pub fn live_export(&self, u: &Labs) -> R<String> {
        let id = u.get_game().id.to_string();
        valid_id(&id)?;
        let a = self.hub.reports.get(&(id.clone(), 0));
        let b = self.hub.reports.get(&(id.clone(), 1));
        if a.is_none() && b.is_none() {
            return Err("Read achievements or statistics first.".into());
        }
        let achievements = a.map(|rows|self.hub.export_achievements(&id,rows)).unwrap_or_default();
        let scope=self.hub.export_scope();
        let stats: Vec<_> = b
            .into_iter()
            .flatten()
            .map(|(n, t, v)| json!({"statname":n,"type":t,"value":v}))
            .collect();
        export(
            json!({"titleId":id,"identityScope":scope,"achievements":achievements,"user":{"stats":stats}}),
            &format!("Xbox-{id}.json"),
        )
    }
    // Exercise the same UI receiver with public sample games. Never supplies a session.
    fn preview_operation(&mut self, u: &Labs, k: &str) -> R<String> {
        if !self.mock || self.hub.job.is_some() {
            return Err("Preview unavailable.".into());
        }
        let reply = match k {
            "qa-presence" => Reply::Presence(xbox::Presence {
                description: "Online · Forza Horizon 5 · PC".into(),
                current: Some("2030093255".into()),
            }),
            "qa-scan" => Reply::Scan(xbox::Scan {
                empty_title: None,
                rows: vec![xbox::ResultRows {
                awards: vec![],
                    id: "2030093255".into(),
                    facts: vec![("Test".into(), "Example".into(), "Earned".into())],
                    totals: Some((1, 1, 5)),
                    scid: None,
                    uses_events: false,
                }],
                issue: None,
            }),
            "qa-history" => Reply::Titles(xbox::History {
            progress_only: false,
                titles: demo(),
                configs: HashMap::new(),
                account_mythics: None,
            }),
            "qa-read" => Reply::Read(xbox::ResultRows {
                awards: vec![],
                id: "2030093255".into(),
                facts: vec![
                    ("Sample one".into(), "Example".into(), "Earned".into()),
                    ("Sample two".into(), "Example".into(), "3 / 5".into()),
                ],
                totals: Some((1, 2, 20)),
                scid: None,
                uses_events: false,
            }),
            "qa-store" => Reply::Store(xbox::Product {
                market:"US".into(),title_id:Some("2030093255".into()),
                id: "9NKX70BBCDRN".into(),
                title: "Forza Horizon 5 Standard Edition".into(),
                details: vec![
                    ("Product ID".into(), "9NKX70BBCDRN".into(), "Game".into()),
                    ("Publisher".into(), "Xbox Game Studios".into(), "".into()),
                ],
            }),
            _ => return Err("Unknown sample.".into()),
        };
        let (tx, rx) = mpsc::channel();
        tx.send(Ok(reply)).map_err(|_| "Preview disconnected.")?;
        self.hub.job = Some((Default::default(), rx));
        self.dispatch(u)
    }
    fn apply_read(&mut self, u: &Labs, r: xbox::ResultRows) -> R<String> {
        let tab = if let Some((done, total, score)) = r.totals {
            let base = sync::earned_base(&packs(&r.id), &r.facts,
                &r.awards.iter().map(|a| a.id.clone()).collect::<Vec<_>>());
            let _ = self.hub.unlock_methods.insert(r.id.clone(), r.uses_events);
            self.hub.awards.insert(r.id.clone(),r.awards);
            if self.hub.saved_rows.remove(&r.id) {
                u.set_saved_count(self.hub.saved_rows.len() as i32);
            }
            self.hub.empty_titles.remove(&r.id);
            let verified = r.facts.iter().all(|row| row.2 != "Unverified");
            if let Some(g) = self.hub.titles.iter_mut().find(|g| g.id == r.id) {
                if base && g.mythic.is_none() {
                    g.cached_base=true;
                    if let Some(session)=self.hub.session.as_ref(){
                        let _ = sync::remember_base(&self.db,session.xuid(),&g.id);
                    }
                }
                if verified {
                    g.completed = done;
                    g.total = total;
                    g.score = score;
                    g.progress_known = true;
                } else if g.total == 0 {
                    g.total = total;
                }
                if u.get_game().id.as_str() == r.id && u.get_page() == 6 {
                    sync::set_game(u,g,self.stars.contains(&r.id))
                }
                if total > 0 {
                    let prev = self.hub.account_totals.insert(g.id.clone(), total);
                    if prev != Some(total) {
                        if let Some(s) = self.hub.session.as_ref() {
                            catalogue::save_account_totals(
                                &self.root,
                                s.xuid(),
                                &self.hub.account_totals,
                            );
                        }
                    }
                }
            }
            self.totals(u);
            if matches!(u.get_page(),1|2|6) { self.refresh(u,false); }
            0
        } else {
            1
        };
        if let Some(c) = r.scid {
            self.hub.configs.insert(r.id.clone(), c);
        }
        let key = (r.id.clone(), tab);
        let count = r.facts.len();
        if let Some(old) = self.hub.reports.insert(key.clone(), r.facts) {
            self.hub.previous.insert(key, old);
        }
        if u.get_detail() && u.get_page() == 6 && u.get_game().id.as_str() == r.id && u.get_tab()==tab {
            let saved = (u.get_progress_filter(),u.get_fact_query(),u.get_badge_scroll());
            self.show_live(u, tab);
            if tab==0 {
                if saved.0!=0 || !saved.1.is_empty(){
                    u.set_progress_filter(saved.0);u.set_fact_query(saved.1);self.filter_facts(u);
                }
                u.set_badge_scroll(saved.2.min(0.));
                self.queue_badges(u);
                self.sync_unlock_rows(u);
            }
        }
        if tab==0 {self.session_read(u,&r.id,count>0);}
        if tab==0 && count>0 {Ok(String::new())}else{Ok(format!("Received {} Xbox results.", group(count)))}
    }
    pub(crate) fn open_session_game(&mut self, u: &Labs, id: &str) -> R<String> {
        self.open_connected_tab(u,id,0)
    }
    pub(crate) fn open_connected_tab(&mut self, u:&Labs,id:&str,tab:i32)->R<String>{
        valid_id(id)?;
        let game = self
            .hub
            .titles
            .iter()
            .find(|g| g.id == id)
            .cloned()
            .or_else(|| {
                self.lib
                    .iter()
                    .find(|g| g.id == id)
                    .cloned()
                    .or_else(|| catalogue().into_iter().find(|g| g.id == id))
                    .map(metadata_only)
            })
            .ok_or("This activity is not a game in your library or catalogue.")?;
        if !self.hub.titles.iter().any(|g| g.id == id) {
            self.hub.titles.push(game.clone());
        }
        u.set_tools_open(false);
        u.set_page(6);
        u.set_query("".into());
        u.set_filter(0);
        self.hub.collapsed_sections.clear();
        self.refresh(u, true);
        sync::set_game(u,&game,self.stars.contains(id));self.frost(u);
        self.ask_selected_cover(u);
        u.set_notes(self.db.get("note", id).into());
        u.set_tracking(!self.db.get("tracker",id).is_empty());
        u.set_detail(true);
        self.show_live(u, tab);
        if tab==0{self.load_selected_achievements(u);}
        Ok(String::new())
    }
    fn dispatch(&mut self, u: &Labs) -> R<String> {
        // A rejected request must also release any read queued by opening Stats.
        let result=self.dispatch_one(u);
        self.pump_pending_session_refresh(u);
        self.pump_pending_spoof(u);
        self.refresh_stats_when_ready(u);
        self.pump_auto_unlock(u);
        result
    }
    fn dispatch_one(&mut self, u: &Labs) -> R<String> {
        let Some((_, rx)) = &self.hub.job else {
            u.set_job_busy(false);
            return Ok(String::new());
        };
        let msg = match rx.try_recv() {
            Ok(v) => v,
            Err(mpsc::TryRecvError::Empty) => return Ok(String::new()),
            Err(_) => Err("The background task ended unexpectedly.".into()),
        };
        self.hub.job = None;
        let was_session_refresh = std::mem::take(&mut self.hub.session_refresh_in_flight);
        let was_spoof = self.hub.spoof_in_flight.take();
        if !matches!(&msg, Ok(Reply::StatWritten(_))) {
            if let Some(id) = self.hub.stop_stat_attempt("Update stopped. Refresh to check before resubmitting.") {
                if u.get_detail() && u.get_page()==6 && u.get_tab()==1 && u.get_game().id.as_str()==id {
                    self.sync_stats_ui(u, &id);
                }
            }
        }
        if let Some(id)=self.hub.reading_stats.take() {
            u.set_stats_loading(false);
            if let Err(ref cause)=msg {self.stats_read_error(u,&id,cause)}
        }
        let pending=self.hub.pending_read.take();
        let pending_unlock=self.hub.pending_unlock.take();
        let pending_unlock_auto=self.hub.pending_unlock_auto.take();
        let automatic=std::mem::take(&mut self.hub.auto_history);
        u.set_job_busy(false);
        u.set_job_text("".into());
        let result = match msg {
            Ok(r) => r,
            Err(e) => {
                xbox::debug_log(&format!("dispatch error={e}"));
                if was_session_refresh {
                    if self.hub.session.as_ref().is_some_and(|s| !s.expired()) {
                        self.hub.next_session_refresh_retry =
                            Some(Instant::now() + Duration::from_secs(60));
                        xbox::debug_log(&format!(
                            "stage=session-refresh-failed-still-valid retry=60s err={e}"
                        ));
                        return Ok(String::new());
                    }
                    self.controls.clear_log(u);
                    self.session_lost(u);
                    self.offline_again(u);
                    return Err(format!("Xbox session expired and could not be renewed. {e}"));
                }
                if let Some(sp) = was_spoof {
                    let is_auth_refusal = e.contains("HTTP 403")
                        || e.contains("(401)")
                        || e == xbox::EXPIRED;
                    if sp.is_heartbeat {
                        if is_auth_refusal {
                            let is_401 = e.contains("(401)") || e == xbox::EXPIRED;
                            if is_401 && self.can_silently_renew() {
                                self.hub.pending_session_refresh = true;
                                self.hub.spoof_retry_after =
                                    Some(Instant::now() + Duration::from_secs(15));
                                self.hub.last_spoof_heartbeat_label =
                                    "Refreshing Xbox session for presence…".into();
                                self.sync_spoof_ui(u);
                                return Ok(String::new());
                            }
                            self.hub.clear_spoof();
                            self.sync_spoof_ui(u);
                            u.set_spoof_status(e.clone().into());
                            if self.controls.on("fail") {
                                self.controls.alert(
                                    u,
                                    "Spoofer stopped",
                                    &format!("{}: {e}", sp.title_name),
                                    self.qa,
                                );
                            }
                            return Err(e);
                        }
                        self.hub.spoof_retry_after =
                            Some(Instant::now() + Duration::from_secs(30));
                        self.hub.last_spoof_heartbeat_label =
                            "Heartbeat interrupted · retrying in 30s".into();
                        self.sync_spoof_ui(u);
                        return Ok(String::new());
                    }
                    u.set_spoof_status(e.clone().into());
                }
                if let Some(unlock_key) = pending_unlock {
                    let short: String = e.chars().take(68).collect();
                    self.hub.unlock_states.insert(unlock_key, (3, short));
                    self.sync_unlock_rows(u);
                    if u.get_detail() && u.get_tab() == 6 {
                        self.session_refresh_plan(u);
                    }
                }
                if let Some(auto_item) = pending_unlock_auto {
                    self.on_auto_unlock_failure(u, &auto_item, &e);
                }
                let stopped=self.hub.library_scan.take();
                if let Some(scan)=stopped.as_ref().filter(|s|s.export_after) {
                    let category=if e.contains("(401)") || e==xbox::EXPIRED {"auth"}
                        else if e=="Operation cancelled." || e=="Scan cancelled." {"cancel"} else {"read"};
                    // Preserve the original sign-in/scan error if the local disk is full.
                    let _=self.note_export_failure(scan.active,category);
                }
                let stopped_scan=stopped.is_some();
                if stopped_scan && !e.contains("(401)") && e!=xbox::EXPIRED{
                    return Err(format!("Scan stopped. Loaded reports are available to export. {e}"));
                }
                if let Some(id) = pending {
                    self.read_issue(u,&id,&e);
                    if e == xbox::EMPTY_TITLE {
                        self.hub.empty_titles.insert(id.clone());
                    }
                    if u.get_detail() && u.get_page()==6 && u.get_tab()==0 && u.get_game().id.as_str()==id {
                        u.set_explanation("Xbox could not refresh this list. Retry sync to check again. Previous results are still shown.".into());
                    }
                }
                if e.contains("(401)") || e == xbox::EXPIRED {
                    if self.can_silently_renew() {
                        self.hub.pending_session_refresh = true;
                        xbox::debug_log("stage=401-trigger-silent-renewal");
                        return Ok(String::new());
                    }
                    self.controls.clear_log(u);self.session_lost(u);
                    self.offline_again(u)
                } else if automatic {
                    // Title reads are separate. A failed library query should not
                    // strand a selection made while it was loading.
                    self.load_selected_achievements(u);
                    return Err(format!("Library sync failed. {e}"));
                }
                if self.hub.product.is_none() {
                    u.set_store_name("Find a Microsoft Store game".into())
                }
                return Err(e);
            }
        };
        let out = match result {
            Reply::WindowsReady => Ok("Windows sign-in is available. App registration and Xbox access still need a live check.".into()),
            Reply::Renewed(login) => {
                let s = login.session;
                if self
                    .hub
                    .session
                    .as_ref()
                    .is_some_and(|cur| cur.xuid() != s.xuid())
                {
                    self.controls.clear_log(u);
                    self.session_lost(u);
                    self.offline_again(u);
                    return Err(
                        "Xbox account changed during session renewal. Sign in again.".into(),
                    );
                }
                if let Some(protected) = login.protected {
                    if !login.previous.is_empty() {
                        let _ = remember::replace(&self.db, &login.previous, &protected);
                        self.hub.resume_binding = Some(protected);
                    }
                }
                if login.renewal.is_some() {
                    self.hub.session_renewal = login.renewal;
                }
                sync::set_profile(u, &s.gamertag, &s.score);
                self.hub.session = Some(Arc::new(s));
                self.hub.last_session_refresh = Some(Instant::now());
                self.hub.next_session_refresh_retry = None;
                xbox::debug_log("stage=session-renewed-in-place ok=true");
                Ok(String::new())
            }
            Reply::Signed(login) => {
                let s = login.session;
                let saved = login.protected.is_some();
                if let Some(protected) = login.protected {
                    remember::replace(&self.db, &login.previous, &protected)?;
                    self.hub.resume_binding = Some(protected);
                }
                self.hub.session_renewal = login.renewal;
                self.hub.last_session_refresh = Some(Instant::now());
                self.hub.next_session_refresh_retry = None;
                u.set_saved_login(saved);
                u.set_client_id(self.db.get("pref", "xbox-client").into());
                sync::set_profile(u, &s.gamertag, &s.score);
                self.hub.clear_stat_session(u);
                let picture = s.picture.clone();
                self.hub.session = Some(Arc::new(s));
                u.set_signed(true);
                self.hub.picture.replace(u, &picture, self.qa || self.mock);
                self.sync_event_token_ui(u);
                self.sync_spoof_ui(u);
                // One collection read per verified session. Rerenders and timers do not retry.
                if !self.qa {
                    u.set_tools_open(false);
                    self.hub.auto_history=true;
                    if let Err(e)=self.tools(u,"history") {
                        self.hub.auto_history=false;
                        return Err(e);
                    }
                }
                if !login.previous.is_empty() { return Ok(String::new()); }
                Ok(if login.requested && !saved {
                    "Xbox profile verified for this session. Microsoft did not grant automatic sign-in."
                } else if saved {
                    "Xbox profile verified. Native will try to reconnect automatically."
                } else { "Xbox profile verified for this session." }.into())
            }
            Reply::Titles(h) => {
                xbox::debug_log(&format!(
                    "Reply::Titles titles={} configs={}",
                    h.titles.len(),
                    h.configs.len()
                ));
                if h.titles.is_empty() {
                    return Err("Xbox returned no achievement history for this account.".into());
                }
                let mut h=h;
                let partial=h.progress_only;
                sync::attach_metadata(&mut h.titles, &self.lib);
                self.hub.saved_rows.clear();
                if let Some(session)=self.hub.session.as_ref(){
                    let cache=sync::matching_cache(&session.gamertag);
                    self.hub.saved_rows=sync::include_saved(&mut h.titles,cache,partial);
                    self.hub.account_totals =
                        catalogue::load_account_totals(&self.root, session.xuid());
                    sync::apply_badges(&self.db,session.xuid(),&mut h.titles);
                }
                catalogue::load_local_shared_totals(&self.root);
                catalogue::apply_known_and_shared_totals(&mut h.titles, &self.hub.account_totals);
                u.set_totals_status(catalogue::shared_totals_status_text().into());
                u.set_saved_count(self.hub.saved_rows.len() as i32);
                if automatic && u.get_page()==6 && u.get_detail() {
                    let chosen=u.get_game().id;
                    if !h.titles.iter().any(|g|g.id==chosen.as_str()) {
                        if let Some(g)=self.hub.titles.iter().find(|g|g.id==chosen.as_str()) {
                            h.titles.push(g.clone());
                        }
                    }
                }
                let missing=self.hub.replace_history(h);
                u.set_progress_only(partial);
                u.set_history_ready(true);
                if !automatic {
                    let preserve=matches!(u.get_page(),1|2|6);
                    u.set_tools_open(false);
                    u.set_detail(false);
                    if !preserve {
                        u.set_page(6);
                        u.set_query("".into());
                        u.set_filter(0);
                        u.set_sort(self.db.get("pref","sort").parse::<i32>().unwrap_or(0).clamp(0,6));
                    }
                } else if u.get_page()==0 && !u.get_detail() && !u.get_tools_open() {
                    u.set_page(6);
                }
                self.totals(u);
                self.refresh(u, !automatic);
                if automatic && !u.get_detail() && !u.get_tools_open() {
                    if let Some(id)=self.sessions.initial_game.take(){
                        return self.session_cmd(u,"lookup",&id);
                    }
                }
                if automatic && u.get_detail() && u.get_page()==6 {
                    self.update_live_entry(u);
                    self.load_selected_achievements(u);
                }
                // Auto-retrieve an Xbox event token on startup if signed in and none is cached.
                if !self.qa && !self.mock && !self.hub.auto_event_token_done && !u.get_job_busy() {
                    self.hub.auto_event_token_done = true;
                    let needs_token = self
                        .hub
                        .session
                        .as_ref()
                        .is_some_and(|s| self.hub.cached_event_token(s).is_none());
                    if needs_token {
                        let _ = self.acquire_event_token_cmd(u, false);
                    }
                }
                if partial && !automatic {
                    return Ok("Xbox progress refreshed. Open any game for its current achievement list.".into());
                }
                if automatic { return Ok("".into()); }
                if self.hub.verify_zero_history && self.hub.titles.iter().any(|g| self.hub.candidates(g)) {
                    Ok("No earned progress in the history summary. Open a game or use Check 5 games to verify the counts.".into())
                } else if missing>0 {
                    Ok(format!("{missing} games need progress data. Open a game or choose Check 5 games."))
                } else {
                    Ok("Xbox history loaded. Open a game to load its achievements.".into())
                }
            }
            Reply::Read(r) => self.apply_read(u, r),
            Reply::Playtime(id,rows)=>{self.session_minutes(u,&id,&rows);Ok(String::new())},
            Reply::Scan(scan) => {
                let sequence=self.hub.library_scan.take();
                let unavailable=scan.empty_title.is_some();
                if let Some(id)=scan.empty_title {
                    if let Some(seq)=sequence.as_ref().filter(|s|s.export_after) {
                        self.note_export_failure(seq.active,"empty")?;
                    }
                    self.hub.empty_titles.insert(id);
                }
                let count = scan.rows.len();
                for r in scan.rows {
                    let id=r.id.clone();
                    self.apply_read(u, r)?;
                    if sequence.as_ref().is_some_and(|seq|seq.export_after) {
                        self.checkpoint_export(&id)?;
                    }
                }
                if let Some(mut seq)=sequence{
                    if unavailable{seq.unavailable+=1;}
                    else if let Some(reason)=scan.issue {return Err(format!("Scan stopped. Completed reports are available to export. {reason}"));}
                    else if count==0{return Err("Scan stopped because no result was returned.".into());}
                    return self.advance_library_scan(u,seq);
                }
                let left=self.hub.titles.iter().filter(|g| self.hub.candidates(g)).count();
                let note=scan.issue.unwrap_or_else(|| {
                    if left==0 { "No unchecked games remain.".into() }
                    else { format!("{left} left. Choose Check 5 games for the next group.") }
                });
                Ok(format!("Received {count} achievement lists. {note}"))
            }
            Reply::PlayerGames(name,games)=>{
                u.set_player_label(name.into());
                self.hub.player_games=games;
                self.workspace(u,"player-filter",0)?;
                Ok(format!("{} games visible to this account.",self.hub.player_games.len()))
            }
            Reply::Profile((name,score,picture)) => {
                sync::set_profile(u,&name,&score);
                self.hub.picture.refresh(u, &picture, self.qa || self.mock);
                Ok("Xbox profile refreshed.".into())
            }
            Reply::Presence(p) => {
                u.set_presence_text(p.description.into());
                u.set_presence_ready(p.current.is_some());
                self.hub.active_title = p.current;
                Ok("Xbox activity checked. It can lag behind what is on screen.".into())
            }
            Reply::EventToken(cred) => {
                let s = self.hub.account()?;
                let text = cred.event_header_value();
                self.hub.store_event_token(&s, cred)?;
                if let Some(tok) = self.hub.event_token.as_ref() {
                    let _ = remember::save_event_token(&self.db, s.xuid(), tok);
                }
                u.set_event_token_input(text.into());
                self.sync_event_token_ui(u);
                Ok(self.hub.event_token_status_text())
            }
            Reply::CatalogUpdated(outcome) => {
                support::apply_live_manifest(outcome.flags.clone(), outcome.meta.clone());
                catalogue::restore_imports(&self.root,u);
                self.hub.next_catalog_check=Some(std::time::Instant::now()+Duration::from_secs(3600));
                u.set_catalogue_count(outcome.meta.status_line.as_str().into());
                u.set_catalog_skipped_summary(outcome.skipped_summary.as_str().into());
                u.set_totals_status(catalogue::shared_totals_status_text().into());
                self.refresh(u, false);
                Ok(outcome.message)
            }
            Reply::ReferenceQueue(res) => self.apply_reference_queue(u, res),
            Reply::StatsLoaded(mut loaded) => {
                let tid = loaded.title_id.clone();
                if let Some(previous)=self.hub.loaded_stats.get(&tid){
                    local_stats::preserve_drafts(previous,&mut loaded);
                }
                if !loaded.scid.is_empty() {
                    self.hub.configs.insert(tid.clone(), loaded.scid.clone());
                }
                let fact_rows: Facts = loaded
                    .items
                    .iter()
                    .map(|i| (i.name.clone(), i.stat_type.clone(), i.current_value.clone()))
                    .collect();
                let key = (tid.clone(), 1);
                if let Some(old) = self.hub.reports.insert(key.clone(), fact_rows) {
                    self.hub.previous.insert(key, old);
                }
                let msg = loaded.status_text.clone();
                self.hub.loaded_stats.insert(tid.clone(), loaded);
                if u.get_detail()
                    && u.get_page() == 6
                    && u.get_tab() == 1
                    && u.get_game().id.as_str() == tid
                {
                    self.sync_stats_ui(u, &tid);
                }
                Ok(msg)
            }
            Reply::StatWritten(outcome) => {
                let Some(mut attempt) = self.hub.stat_attempt.take().filter(|w| {
                    w.epoch == self.hub.stat_epoch
                        && w.title == outcome.title_id
                        && w.name.eq_ignore_ascii_case(&outcome.stat_name)
                }) else {
                    return Err("Update context changed. Refresh Stats for the current game.".into());
                };
                let failed = outcome.unsupported || outcome.status_label.starts_with("HTTP ");
                if let Some(tok) = outcome.event_token {
                    if let Ok(s) = self.hub.account() {
                        let _ = remember::save_event_token(&self.db, s.xuid(), &tok);
                        let _ = self.hub.store_event_token(&s, tok);
                        self.sync_event_token_ui(u);
                    }
                }
                if let Some(loaded) = self.hub.loaded_stats.get_mut(&outcome.title_id) {
                    if let Some(item) = loaded
                        .items
                        .iter_mut()
                        .find(|i| i.name.eq_ignore_ascii_case(&outcome.stat_name))
                    {
                        let revised = attempt.revised || item.new_value != attempt.submitted;
                        if revised {
                            item.edit_status = "Unsaved edit".into();
                            item.dirty = true;
                        } else {
                            item.edit_status = outcome.status_label.clone();
                            if !failed { item.dirty = false; }
                        }
                        if let Some(obs) = &outcome.observed_value {
                            item.current_value = obs.clone();
                        }
                        if outcome.unsupported {
                            item.is_editable = false;
                        }
                    }
                    loaded.status_text = outcome.message.clone();
                }
                let same_view = u.get_detail()
                    && u.get_page() == 6
                    && u.get_tab() == 1
                    && u.get_game().id.as_str() == outcome.title_id
                    && self.hub.stats_title.as_deref()==Some(outcome.title_id.as_str());
                if same_view {
                    self.sync_stats_ui(u, &outcome.title_id);
                }
                if failed {
                    return Err(outcome.message);
                }
                if same_view && !attempt.remaining.is_empty() {
                    if let Some((next_name, next_val)) = attempt.remaining.pop_front() {
                        let valid = self.hub.loaded_stats.get(&attempt.title).is_some_and(|s| {
                            s.title_id == attempt.title && s.items.iter().any(|r| {
                                r.title_id == attempt.title && r.name == next_name && r.is_editable
                                    && r.dirty && r.new_value == next_val
                            })
                        });
                        if !valid {
                            return Err("The remaining edits changed. Review the current drafts.".into());
                        }
                        self.start_single_stat_write(u, &next_name, &next_val, false)?;
                        if let Some(next) = &mut self.hub.stat_attempt {
                            next.remaining = attempt.remaining;
                        }
                    }
                }
                Ok(outcome.message)
            }
            Reply::Spoofed(res) => {
                if let Some(tok) = res.event_token {
                    if let Ok(s) = self.hub.account() {
                        let _ = self.hub.store_event_token(&s, tok);
                        self.sync_event_token_ui(u);
                    }
                }
                let src_label = match res.auth_source {
                    "xbox-pc-app" => "Xbox PC App",
                    "pc-paired" => "PC-paired",
                    "device-xsts" | "device+title-xsts" | "sisu" => "Device XSTS",
                    _ => "Session auth",
                };
                self.hub.spoofing = Some((res.title_id.clone(), res.title_name.clone()));
                self.hub.last_spoof_heartbeat = Some(Instant::now());
                self.hub.spoof_retry_after = None;
                self.hub.last_spoof_auth = res.used_auth;
                self.hub.last_spoof_heartbeat_label = format!(
                    "Active · Heartbeat HTTP {} · {src_label}",
                    res.status_code
                );
                self.sync_spoof_ui(u);
                u.set_presence_text(
                    format!(
                        "Spoofing   ·   {}   ·   Title {}   ·   HTTP {} ({src_label})",
                        res.title_name, res.title_id, res.status_code
                    )
                    .into(),
                );
                u.set_presence_ready(true);
                self.hub.active_title = Some(res.title_id.clone());
                if was_spoof.is_some_and(|sp| sp.is_heartbeat) {
                    Ok(String::new())
                } else {
                    Ok(format!(
                        "Spoofing active presence for {} (HTTP {} · {src_label}).",
                        res.title_name, res.status_code
                    ))
                }
            }
            Reply::SpoofStopped => {
                self.hub.clear_spoof();
                self.sync_spoof_ui(u);
                u.set_presence_text("Presence spoofing stopped.".into());
                Ok("Presence spoofing stopped.".into())
            }
            Reply::Unlocked(outcome) => {
                if outcome.event_fallback_used {
                    let _ = self
                        .hub
                        .unlock_methods
                        .insert(outcome.title_id.clone(), true);
                }
                if let Some(tok) = outcome.event_token {
                    if let Ok(s) = self.hub.account() {
                        let _ = self.hub.store_event_token(&s, tok);
                        self.sync_event_token_ui(u);
                    }
                }
                if outcome.confirmed {
                    self.hub
                        .unlock_states
                        .insert(outcome.key.clone(), (2, "Verified".into()));
                    self.hub.failed_unlocks.remove(&outcome.key);
                    // Reflect the confirmed unlock in the in-memory report and game totals.
                    if let (Some(awards), Some(facts)) = (
                        self.hub.awards.get(&outcome.title_id),
                        self.hub.reports.get_mut(&(outcome.title_id.clone(), 0)),
                    ) {
                        if let Some(idx) = awards.iter().position(|a| a.id == outcome.achievement_id)
                        {
                            if let Some(row) = facts.get_mut(idx) {
                                let was_earned = row.2 == "Earned";
                                row.2 = "Earned".into();
                                if !was_earned {
                                    let pts = awards[idx].points;
                                    if let Some(g) = self
                                        .hub
                                        .titles
                                        .iter_mut()
                                        .find(|g| g.id == outcome.title_id)
                                    {
                                        g.completed = g.completed.saturating_add(1);
                                        g.score = g.score.saturating_add(pts);
                                        g.progress_known = true;
                                        if u.get_game().id.as_str() == outcome.title_id
                                            && u.get_page() == 6
                                        {
                                            sync::set_game(
                                                u,
                                                g,
                                                self.stars.contains(&outcome.title_id),
                                            );
                                        }
                                    }
                                }
                            }
                        }
                    }
                    self.totals(u);
                    if u.get_detail() && u.get_page() == 6 && u.get_game().id.as_str() == outcome.title_id {
                        if u.get_tab() == 0 {
                            self.show_live(u, 0);
                            self.queue_badges(u);
                        }
                    }
                    self.session_read(u, &outcome.title_id, true);
                    if self.sessions.schedule.id == outcome.title_id {
                        self.sessions.schedule.mark_confirmed(&outcome.key);
                    }
                    if pending_unlock_auto.is_some()
                        && (self.controls.on("due") || self.controls.on("earned"))
                    {
                        self.controls.alert(
                            u,
                            "Achievement unlocked",
                            &format!("{} unlocked.", outcome.achievement_name),
                            self.qa,
                        );
                    }
                } else {
                    self.hub.unlock_states.insert(
                        outcome.key.clone(),
                        (3, format!("Unconfirmed ({}) · Retry", outcome.progress)),
                    );
                    if let Some(auto_item) = pending_unlock_auto {
                        self.on_auto_unlock_failure(u, &auto_item, &outcome.message);
                    }
                }
                self.sync_unlock_rows(u);
                if u.get_detail() && u.get_tab() == 6 {
                    self.session_refresh_plan(u);
                    self.schedule_display_now(u, Instant::now());
                }
                Ok(outcome.message)
            }
            Reply::Store(p) => {
                if !p.matches_input(&u.get_product()){return Ok("Ignored a result for the previous Store link.".into());}
                u.set_store_title_id(p.title_id.as_deref().unwrap_or_default().into());
                u.set_store_name(p.title.as_str().into());
                u.set_store_rows(as_model(&p.details));
                self.hub.product = Some(p);
                Ok(String::new())
            }
        };
        out
    }
}
#[cfg(test)]
mod parity_audit {
    use super::*;
    fn pending(title: &str) -> StatAttempt {
        StatAttempt {
            title:title.into(),name:"Distance".into(),submitted:"6".into(),
            remaining: [("PendingA".into(),"17".into())].into(),
            ..Default::default()
        }
    }

    fn completion(title: &str, status: &str) -> Reply {
        Reply::StatWritten(stats_editor::StatWriteOutcome {
            title_id:title.into(),stat_name:"Distance".into(),status_label:status.into(),
            observed_value:(status=="Verified").then(||"6".into()),confirmed:status=="Verified",
            unsupported:false,message:"synthetic result".into(),event_token:None,
        })
    }

    fn deliver(app:&mut App,u:&Labs,result:R<Reply>)->R<String> {
        assert!(app.hub.session.is_none() && app.hub.job.is_none());
        let (tx,rx)=mpsc::channel();
        app.hub.job=Some((xbox::Stop::default(),rx));
        u.set_job_busy(true);
        tx.send(result).ok().unwrap();
        let response=app.dispatch(u);
        assert!(app.hub.job.is_none() && app.hub.session.is_none());
        response
    }

    #[test]
    fn new_draft_during_simulated_request() {
        let (mut app,u,_)=crate::connect_ui_tests::stats_test_app();
        assert!(app.qa && app.mock && app.hub.session.is_none());
        let id=u.get_game().id.to_string();
        let mut stats=stats_editor::LoadedStats{title_id:id.clone(),..Default::default()};
        stats.items.push(stats_editor::StatItem{title_id:id.clone(),name:"Distance".into(),new_value:"6".into(),current_value:"3".into(),dirty:true,is_editable:true,..Default::default()});
        app.hub.loaded_stats.insert(id.clone(),stats);
        app.hub.stat_attempt=Some(pending(&id));
        u.set_job_busy(true);
        app.stat_cmd(&u,"edit",0,"12").unwrap();
        deliver(&mut app,&u,Ok(completion(&id,"Verified"))).unwrap();
        let item=&app.hub.loaded_stats[&id].items[0];
        assert_eq!(item.current_value,"6");
        assert!(item.dirty && item.new_value=="12");
        assert_eq!(item.edit_status,"Unsaved edit");
        app.hub.stat_attempt=Some(pending(&id));
        app.hub.stat_attempt.as_mut().unwrap().submitted="12".into();
        assert!(deliver(&mut app,&u,Ok(completion(&id,"HTTP 500"))).is_err());
        assert!(app.hub.stat_attempt.is_none() && app.hub.loaded_stats[&id].items[0].dirty);
    }

    #[test]
    fn failed_batch_should_clear_remainder() {
        let (mut app,u,_)=crate::connect_ui_tests::stats_test_app();
        assert!(app.qa && app.mock && app.hub.session.is_none());
        let id=u.get_game().id.to_string();
        let other="2030093255";
        app.hub.stat_attempt=Some(pending(&id));
        assert_eq!(deliver(&mut app,&u,Err("offline fixture".into())).unwrap_err(),"offline fixture");
        assert!(app.hub.stat_attempt.is_none());
        app.hub.titles.push(crate::Game{id:other.into(),name:"Other test game".into(),..Default::default()});
        app.open_connected_tab(&u,other,1).unwrap();
        assert_ne!(id,other); assert_eq!(u.get_game().id.as_str(),other);
        assert!(deliver(&mut app,&u,Ok(completion(other,"Verified"))).is_err());
        assert!(app.hub.stat_attempt.is_none());
        let old=pending(other);
        app.hub.clear_stat_session(&u);
        app.hub.stat_attempt=Some(old);
        assert!(deliver(&mut app,&u,Ok(completion(other,"Verified"))).is_err());
        assert!(app.hub.stat_attempt.is_none());
    }

    #[test]
    fn changing_title_should_clear_manual_stats() {
        let (mut app,u,_)=crate::connect_ui_tests::stats_test_app();
        assert!(app.qa && app.mock && app.hub.session.is_none());
        let current=u.get_game().id.to_string();
        let other="2030093255";
        app.hub.titles.push(crate::Game{id:other.into(),name:"Other test game".into(),..Default::default()});
        u.set_page(6);
        app.show_live(&u,1);
        u.set_stats_manual_name("First title only".into());u.set_stats_manual_value("77".into());
        app.hub.stat_attempt=Some(pending(&current));
        app.open_connected_tab(&u,other,1).unwrap();
        assert_eq!(u.get_game().id.as_str(),other);
        assert!(u.get_stats_manual_name().is_empty() && u.get_stats_manual_value()=="0");
        assert!(app.hub.stat_attempt.as_ref().unwrap().remaining.is_empty());
        deliver(&mut app,&u,Ok(completion(&current,"Verified"))).unwrap();
        // Keep the worker blocked locally to observe the refresh request.
        app.hub.loaded_stats.get_mut(&current).unwrap().live_loaded=true;
        app.qa=false;
        app.mock=false;
        u.set_signed(true);
        let (_tx,rx)=mpsc::channel();
        app.hub.job=Some((xbox::Stop::default(),rx));
        u.set_job_busy(true);
        app.open_connected_tab(&u,&current,1).unwrap();
        assert_eq!(app.hub.pending_stats_load.as_ref(),Some(&current));
        assert!(app.hub.session.is_none());
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn opening_stats_waits_for_a_busy_request_and_recovers_from_failure(){
        let (mut app,u,_)=crate::connect_ui_tests::stats_test_app();
        u.set_page(6);
        u.set_signed(true);
        app.qa=false;
        app.mock=false;
        assert!(app.hub.session.is_none());
        let (tx,rx)=mpsc::channel();
        app.hub.job=Some((xbox::Stop::default(),rx));
        u.set_job_busy(true);
        let id=u.get_game().id.to_string();
        app.show(&u,1);
        assert!(u.get_stat_rows().iter().any(|r| r.name=="EnemyKilledCount"));
        assert_eq!(app.hub.pending_stats_load.as_deref(),Some(id.as_str()));
        assert!(u.get_stats_loading());
        // A failed unrelated job must still release the deferred refresh.
        // With no session it will fail locally, without starting a network worker.
        assert!(tx.send(Err("offline fixture".into())).is_ok());
        assert_eq!(app.dispatch(&u).unwrap_err(),"offline fixture");
        assert!(app.hub.pending_stats_load.is_none() && app.hub.job.is_none());
        assert!(!u.get_stats_loading());
        assert!(u.get_stats_status().starts_with("Refresh failed"));
        assert!(u.get_stat_rows().row_count()>0);
    }

    #[test]
    fn cached_stats_reopen_once_and_dont_follow_navigation(){
        let (mut app,u,_)=crate::connect_ui_tests::stats_test_app();
        u.set_page(6);
        u.set_signed(true);
        app.qa=false;
        app.mock=false;
        let id=u.get_game().id.to_string();
        app.hub.loaded_stats.insert(id.clone(),stats_editor::LoadedStats{
            title_id:id.clone(),live_loaded:true,..Default::default()
        });
        let (_tx,rx)=mpsc::channel();
        app.hub.job=Some((xbox::Stop::default(),rx));
        u.set_job_busy(true);
        app.show(&u,1);
        assert_eq!(app.hub.pending_stats_load.as_ref(),Some(&id));
        app.filter_facts(&u);
        assert_eq!(app.hub.pending_stats_load.as_ref(),Some(&id));
        app.show(&u,2);
        assert!(app.hub.pending_stats_load.is_none());
        app.hub.reading_stats=Some(id.clone());
        app.show(&u,1);
        assert!(app.hub.pending_stats_load.is_none());
        assert!(u.get_stats_loading());
        app.hub.clear_stat_session(&u);
        assert!(app.hub.loaded_stats.is_empty() && !u.get_stats_loading());
        assert_eq!(u.get_stat_rows().row_count(),0);
    }

    #[test]
    fn stats_refresh_keeps_only_matching_and_unambiguous_drafts(){
        use stats_editor::{LoadedStats,StatItem};
        let (mut app,u,_)=crate::connect_ui_tests::stats_test_app();
        let id=u.get_game().id.to_string();
        let mut old=LoadedStats{title_id:id.clone(),scid:"demo".into(),live_loaded:true,..Default::default()};
        old.items.push(StatItem{name:"Distance".into(),stat_type:"Integer".into(),current_value:"3".into(),
            new_value:"27".into(),is_editable:true,dirty:true,..Default::default()});
        let mut incoming=old.clone();
        incoming.items[0].current_value="8".into();
        incoming.items[0].new_value="8".into();
        incoming.items[0].dirty=false;
        let mut duplicate=incoming.clone();
        duplicate.items.push(duplicate.items[0].clone());
        local_stats::preserve_drafts(&old,&mut duplicate);
        assert!(duplicate.items.iter().all(|r|!r.dirty));
        let mut different=incoming.clone();
        different.scid="another".into();
        local_stats::preserve_drafts(&old,&mut different);
        assert!(!different.items[0].dirty);
        u.set_page(6);
        u.set_tab(1);
        app.hub.loaded_stats.insert(id.clone(),old);
        let (tx,rx)=mpsc::channel();
        app.hub.job=Some((xbox::Stop::default(),rx));
        app.hub.reading_stats=Some(id);
        u.set_job_busy(true);
        assert!(tx.send(Ok(Reply::StatsLoaded(incoming))).is_ok());
        app.dispatch(&u).unwrap();
        let r=u.get_stat_rows().row_data(0).unwrap();
        assert_eq!(r.current_value,"8");
        assert_eq!(r.new_value,"27");
        assert!(!u.get_stats_loading());
    }
    #[test]
    fn all_zero_history_can_be_checked_five_at_a_time() {
        let mut h = Hub::default();
        let zero_history = || xbox::History {
            progress_only: false,
            titles: (1..=8)
                .map(|id| Game {
                    id: id.to_string(),
                    total: 35,
                    progress_known: true,
                    ..Default::default()
                })
                .collect(),
            configs: HashMap::new(),
            account_mythics: None,
        };
        assert_eq!(h.replace_history(zero_history()), 0);
        assert!(h.verify_zero_history);
        assert_eq!(h.missing_batch().len(), 5);
        for id in 1..=5 {
            h.reports.insert(
                (id.to_string(), 0),
                vec![("A".into(), "B".into(), "Locked".into())],
            );
        }
        h.titles[1].completed = 8;
        h.replace_history(zero_history());
        assert_eq!(progress::count_text(&h.titles[0]), "0 / 35");
        assert_eq!(progress::count_text(&h.titles[1]), "8 / 35");
        assert_eq!(h.missing_batch(), vec![(6, false), (7, false), (8, false)]);
        let mut normal = zero_history();
        normal.titles[5].completed = 3;
        h.replace_history(normal);
        assert!(!h.verify_zero_history);
        assert!(h.missing_batch().is_empty());
    }

    #[test]
    fn skip_cached_empty_and_in_flight_titles() {
        let mut h = Hub::default();
        h.titles = (1..=12)
            .map(|id| Game {
                id: id.to_string(),
                ..Default::default()
            })
            .collect();
        assert!(h.needs_read("1"));
        h.pending_read = Some("1".into());
        assert!(!h.needs_read("1"));
        assert!(!h.needs_read("2"));
        h.cancel();
        h.reports.insert(
            ("1".into(), 0),
            vec![("A".into(), "B".into(), "Earned".into())],
        );
        h.empty_titles.insert("2".into());
        h.titles[2].total = 10;
        h.titles[2].progress_known = true;
        h.titles[3].devices = vec!["Xbox360".into()];
        assert!(!h.needs_read("1"));
        assert!(!h.needs_read("2"));
        assert!(h.needs_read("3"));
        assert_eq!(
            h.missing_batch(),
            vec![(4, true), (5, false), (6, false), (7, false), (8, false)]
        );
    }

    #[test]
    fn refresh_retains_progress_only_for_a_title_already_read_this_session() {
        let mut h = Hub::default();
        h.titles = vec![Game {
            id: "32".into(),
            completed: 3,
            total: 7,
            score: 80,
            progress_known: true,
            ..Default::default()
        }];
        h.reports.insert(
            ("32".into(), 0),
            vec![("A".into(), "B".into(), "Earned".into())],
        );
        h.empty_titles.insert("28".into());
        let history = || xbox::History {
            progress_only: false,
            titles: vec![Game {
                id: "32".into(),
                ..Default::default()
            }],
            configs: HashMap::new(),
            account_mythics: None,
        };
        assert_eq!(h.replace_history(history()), 0);
        assert_eq!(progress::count_text(&h.titles[0]), "3 / 7");
        assert!(h.empty_titles.is_empty());
        h.reports.clear();
        assert_eq!(h.replace_history(history()), 1);
        assert_eq!(progress::count_text(&h.titles[0]), "—");
    }
    #[test]
    fn active_game_fallback_does_not_assume_local_progress() {
        let local = demo().remove(0);
        let fresh = metadata_only(local.clone());
        assert_eq!(fresh.name, local.name);
        assert_eq!(fresh.total, local.total);
        assert!(
            !fresh.progress_known
                && fresh.completed == 0
                && fresh.score == 0
                && fresh.last_played.is_none()
                && fresh.mythic.is_none()
        );
    }
    #[test]
    fn changes_and_tracking() {
        let a = demo();
        let mut b = a.clone();
        b[0].completed += 1;
        b.remove(1);
        assert_eq!(diff(&b, &a).len(), 2);
        let db = Db::open(None).unwrap();
        db.set("tracker", "1", "Example").unwrap();
        assert_eq!(tracker(&db).len(), 1);
        db.set("tracker", "1", "").unwrap();
        assert!(tracker(&db).is_empty())
    }
    #[test]
    fn grouped_report_preserves_scope_and_rolls_back_mixed_titles() {
        let db=Db::open(None).unwrap();
        assert_eq!(load_batch(&db,vec!["qa/bulk-example.json".into()]).unwrap(),(1,0));
        let saved:Facts=serde_json::from_str(&db.get("report","123")).unwrap();
        let (scope,ids)=saved_identity(&db,"123",&saved);
        assert_eq!(ids,["1"]);
        assert!(!scope.is_empty());
        let mut doc=json!({"identityScope":scope,"games":[
            {"titleId":"123","achievements":[{"id":"5","name":"New","progressState":"Locked"}]},
            {"titleId":"789","achievements":[{"id":"7","name":"Earned","progressState":"Unlocked"}]}
        ]});
        let parsed=parse_collection(&doc).unwrap();
        db.import_collection(&parsed).unwrap();
        assert_eq!(saved_identity(&db,"789",&parsed[1].1.rows),(scope,vec!["7".into()]));
        let old=db.get("report","123");
        doc["games"][0]["achievements"][0]["name"]=json!("Changed");
        doc["games"][1]["account"]=json!("other");
        assert!(parse_collection(&doc).is_err());
        doc["games"][1].as_object_mut().unwrap().remove("account");
        doc["games"][1]["titleId"]=json!("123");
        assert!(parse_collection(&doc).is_err());
        doc["games"][1]["titleId"]=json!("789");
        let mut broken=parse_collection(&doc).unwrap();
        broken[1].1.ids.clear();
        assert!(db.import_collection(&broken).is_err());
        assert_eq!(db.get("report","123"),old);
    }
    #[test]
    fn bulk() {
        let db = Db::open(None).unwrap();
        let (count, skipped) = load_batch(
            &db,
            vec![
                "qa/modern-export.json".into(),
                "qa/player-statistics-export.json".into(),
            ],
        )
        .unwrap();
        assert_eq!((count, skipped), (2, 0));
    }
    #[test]
    fn hub_spoof_unlock_methods_and_retry_state() {
        let mut h = Hub::default();
        assert!(!h.is_spoofing_title("2030093255"));
        assert_eq!(h.spoof_status_text(), "");
        h.spoofing = Some(("2030093255".into(), "Forza Horizon 5".into()));
        assert!(h.is_spoofing_title("2030093255"));
        assert!(h.spoof_status_text().contains("Forza Horizon 5"));
        h.clear_spoof();
        assert!(!h.is_spoofing_title("2030093255"));

        h.unlock_methods.insert("2030093255", true).unwrap();
        h.unlock_methods.insert("42", false).unwrap();
        assert_eq!(
            h.unlock_method_for("2030093255"),
            xbox::UnlockMethod::EventBased
        );
        assert_eq!(h.unlock_method_for("42"), xbox::UnlockMethod::TitleManaged);
        assert_eq!(h.unlock_method_for("999"), xbox::UnlockMethod::TitleManaged);

        assert_eq!(h.failed_unlock_count(), 0);
        h.unlock_states
            .insert("x/scid/1".into(), (3, "Failed · Retry".into()));
        h.unlock_states
            .insert("x/scid/2".into(), (2, "Verified".into()));
        assert_eq!(h.failed_unlock_count(), 1);
    }

    #[test]
    fn silent_session_renewal_preserves_game_session_and_spoofing() {
        let (mut app, u, _) = crate::connect_ui_tests::stats_test_app();
        u.set_page(6);
        u.set_tab(6);
        u.set_detail(true);
        u.set_signed(true);
        app.qa = false;
        app.mock = false;
        app.hub.spoofing = Some(("2030093255".into(), "Forza Horizon 5".into()));
        app.hub.last_spoof_heartbeat_label = "Active · Heartbeat HTTP 200 · Xbox PC App".into();
        app.hub.auto_unlock_queue.push_back(PendingAutoUnlock {
            title_id: "2030093255".into(),
            key: "x/scid/1".into(),
            name: "First Achievement".into(),
            from_lineup: false,
        });
        app.hub.session_refresh_in_flight = true;
        let (tx, rx) = mpsc::channel();
        app.hub.job = Some((xbox::Stop::default(), rx));
        u.set_job_busy(true);
        // Simulate a transient renewal failure when session is absent vs still active:
        // first verify a transient spoof heartbeat error keeps spoofing active and queues retry.
        app.hub.session_refresh_in_flight = false;
        app.hub.spoof_in_flight = Some(SpoofInFlight {
            title_name: "Forza Horizon 5".into(),
            is_heartbeat: true,
        });
        tx.send(Err("Presence spoofing. Connection failed.".into()))
            .unwrap();
        assert_eq!(app.dispatch(&u).unwrap(), "");
        assert!(app.hub.is_spoofing_title("2030093255"));
        assert!(app.hub.spoof_retry_after.is_some());
        assert!(u.get_signed());
        assert!(u.get_detail() && u.get_tab() == 6);
        assert_eq!(app.hub.auto_unlock_queue.len(), 1);
    }
}

#[test]
fn continuous_scan_is_finite_skips_loaded_and_cancels(){
    let mut hub=Hub::default();
    for i in [3,0,1,1,2,4,5,6,7,8]{
        hub.titles.push(Game{id:i.to_string(),devices:vec![if i==3{"Xbox360"}else{"XboxOne"}.into()],..Default::default()});
    }
    hub.reports.insert(("1".into(),0),vec![]);
    hub.empty_titles.insert("2".into());
    let pending=hub.library_candidates(true);
    assert_eq!(pending.len(),6);
    assert_eq!(pending.front(),Some(&(3,true)));
    assert!(pending.iter().all(|(id,_)|*id>2));
    hub.library_scan=Some(LibraryScan{active:0,total:pending.len(),pending,unavailable:0,export_after:true});
    hub.cancel();
    assert!(hub.library_scan.is_none());
}
