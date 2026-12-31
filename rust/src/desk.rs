use super::*;
use std::time::Instant;
#[derive(Clone)]
struct Place {
    page: i32,
    query: SharedString,
    sort: i32,
    filter: i32,
    scroll: f32,
}
impl Place {
    fn read(u: &Labs) -> Self {
        Self {
            page: u.get_page(),
            query: u.get_query(),
            sort: u.get_sort(),
            filter: u.get_filter(),
            scroll: u.get_scroll(),
        }
    }
}
#[derive(Default)]
pub struct Desktop {
    back: Vec<Place>,
    forward: Vec<Place>,
    pub key: Option<overlay::ToggleKey>,
    pub overlay: Option<Companion>,
    pub focus: String,
    session: Option<(Instant, Rc<Vec<Game>>)>,
    platform: Option<platform::PlatformGame>,
    pc_view: Option<(i32,i32,SharedString)>,
    platform_scan: Option<platform::Scan>,
    merge: Option<records::Merge>,
    last_minute: u64,
}
pub fn line(
    title: impl Into<SharedString>,
    subtitle: impl Into<SharedString>,
    key: impl Into<SharedString>,
    value: impl Into<SharedString>,
) -> DeskRow {
    DeskRow {
        title: title.into(),
        subtitle: subtitle.into(),
        key: key.into(),
        value: value.into(),
    }
}
fn as_rows(rows: &Facts) -> Vec<DeskRow> {
    rows.iter()
        .map(|(a, b, c)| line(a.as_str(), b.as_str(), "", c.as_str()))
        .collect()
}
pub fn goal_rows(db: &Db, id: &str) -> Vec<DeskRow> {
    records::goals(db, id)
        .iter()
        .enumerate()
        .map(|(i, (n, d, v))| line(n.as_str(), d.as_str(), i.to_string(), v.as_str()))
        .collect()
}
fn missing(g: &Game) -> bool {
    !g.progress_known || g.total == 0 || g.completed > g.total
}
impl Desktop {
    pub fn session_label(&self, lib: &[Game]) -> String {
        let Some((started, base)) = &self.session else {
            return "Start a session to compare library updates.".into();
        };
        let mut map: HashMap<_, _> = base.iter().map(|g| (&g.id, g)).collect();
        let (mut games, mut earned, mut points) = (0, 0i64, 0i64);
        for g in lib {
            let Some(old) = map.remove(&g.id) else {
                games += 1;
                continue;
            };
            if old.completed != g.completed
                || old.score != g.score
                || old.total != g.total
                || old.progress_known != g.progress_known
            {
                games += 1
            }
            if old.progress_known && g.progress_known {
                earned += g.completed as i64 - old.completed as i64;
                points += g.score as i64 - old.score as i64;
            }
        }
        games += map.len();
        let minutes = started.elapsed().as_secs() / 60;
        format!("{minutes} min   ·   {games} changed   ·   {earned:+} earned   ·   {points:+} G")
    }
}
impl App {
    pub fn tick_session(&mut self, u: &Labs) {
        let Some((started, _)) = &self.desk.session else {
            return;
        };
        let minute = started.elapsed().as_secs() / 60;
        if minute != self.desk.last_minute {
            self.desk.last_minute = minute;
            let text = self.desk.session_label(&self.lib);
            if u.get_desk_open() && u.get_desk_tab() == 0 {
                u.set_desk_summary(text.as_str().into());
            }
            if let Some(panel) = &self.desk.overlay {
                panel.set_banner(text.into());
            }
        }
    }
    pub fn setup_desk(&mut self, u: &Labs) -> R<()> {
        platform::setup(&self.db)?;
        if self.mock {
            let demo = platform::PlatformGame::parse(include_bytes!("../qa/platform-export.json"))?;
            let mut older=demo.clone();
            older.achievements[0].unlocked=Some(false);
            platform::put(&self.db,&older)?;
            platform::put(&self.db, &demo)?;
        }
        let key = self.db.get("pref", "overlay-hotkey") == "yes";
        if key && !self.qa {
            if let Err(e) = self.enable_key(u, true) {
                button_msg(u, e)
            }
        }
        u.set_mythics(self.db.get("pref", "base-flag") != "off");
        u.set_filled(self.db.get("pref", "fill-complete") == "yes");
        let colour = self.db.get("pref", "completion-hex");
        u.set_colour_input(if valid_colour(&colour) {
            colour.into()
        } else {
            "#F6CC78".into()
        });
        self.colour(u, false)?;
        Ok(())
    }
    fn colour(&self, u: &Labs, persist: bool) -> R<()> {
        let s = u.get_colour_input().trim().to_uppercase();
        if !valid_colour(&s) {
            return Err("Use a six-digit colour such as #F6CC78.".into());
        }
        let n = u32::from_str_radix(&s[1..], 16).map_err(err)?;
        if persist {
            self.db.set("pref", "completion-hex", &s)?;
        }
        u.set_colour_input(s.into());
        u.set_completion_colour(Color::from_argb_encoded(0xff000000 | n));
        u.set_completion_tint(Color::from_argb_encoded(0x19000000 | n));
        Ok(())
    }
    pub fn remember_view(&mut self, u: &Labs) {
        if u.get_page() == 6 {
            return;
        }
        self.desk.back.push(Place::read(u));
        if self.desk.back.len() > 48 {
            self.desk.back.remove(0);
        }
        self.desk.forward.clear();
        u.set_can_back(true);
        u.set_can_forward(false);
    }
    fn move_view(&mut self, u: &Labs, forward: bool) {
        let Some(place) = (if forward {
            self.desk.forward.pop()
        } else {
            self.desk.back.pop()
        }) else {
            return;
        };
        if u.get_page() != 6 {
            if forward {
                self.desk.back.push(Place::read(u))
            } else {
                self.desk.forward.push(Place::read(u))
            }
        }
        u.set_page(place.page);
        u.set_sort(place.sort);
        u.set_filter(place.filter);
        u.set_query(place.query);
        self.refresh(u, true);
        u.set_scroll(place.scroll);
        self.visible(u);
        u.set_can_back(!self.desk.back.is_empty());
        u.set_can_forward(!self.desk.forward.is_empty());
    }
    pub fn updated(&mut self, u: &Labs) {
        self.desk.merge = None;
        self.update_panel();
        if u.get_desk_open() && matches!(u.get_desk_tab(), 0 | 1 | 3) {
            let _ = self.populate(u);
        }
    }
    fn stage(&mut self, u: &Labs, tab: i32) -> R<()> {
        let previous=if tab==2 && u.get_desk_tab()==2 && u.get_platform_detail() {
            self.desk.pc_view.take()
        }else{None};
        self.desk.platform = None;
        u.set_desk_open(true);
        u.set_desk_tab(tab);
        u.set_desk_search("".into());
        u.set_desk_filter(0);
        u.set_platform_detail(false);
        u.set_platform_sort(0);
        u.set_platform_previous(false);
        if let Some((filter,sort,query))=previous {
            u.set_desk_filter(filter);
            u.set_platform_sort(sort);
            u.set_desk_search(query);
        }
        self.populate(u)
    }
    fn populate(&mut self, u: &Labs) -> R<()> {
        let q = u.get_desk_search().trim().to_lowercase();
        let f = u.get_desk_filter();
        let mut rows = vec![];
        let text = match u.get_desk_tab() {
            0 => {
                u.set_session_active(self.desk.session.is_some());
                if let Some((_, baseline)) = &self.desk.session {
                    rows = as_rows(&hub::diff(&self.lib, baseline));
                }
                self.desk.session_label(&self.lib)
            }
            1 => {
                let tracked = hub::tracker(&self.db);
                for (id, name) in &tracked {
                    let goals = records::goals(&self.db, id);
                    let done = goals.iter().filter(|g| g.2 == "Done").count();
                    let progress = self
                        .lib
                        .iter()
                        .find(|g| g.id == *id)
                        .filter(|g| !missing(g))
                        .map(|g| format!("{} / {} earned", g.completed, g.total))
                        .unwrap_or_else(|| "Unverified progress".into());
                    rows.push(line(
                        name.as_str(),
                        format!("{progress}    ·    {done} / {} goals done", goals.len()),
                        id.as_str(),
                        "Open",
                    ));
                }
                format!(
                    "{} tracked {}. Add goals from an achievement list or open a game here.",
                    tracked.len(),
                    if tracked.len() == 1 { "game" } else { "games" }
                )
            }
            2 => {
                if let Some(g) = self.desk.platform.as_ref() {
                    let plan = g.plan(&self.db);
                    u.set_platform_previous(platform::has_previous(&self.db,g));
                    rows = g.ordered_rows(f, &q, &plan,u.get_platform_sort());
                    format!("{}   ·   {}   ·   {}\n{} planned. Click an unearned achievement to add or remove it from your local plan.", g.platform, g.title, g.state(), plan.len())
                } else {
                    rows = platform::sorted_games(&self.db, &q, f, u.get_platform_sort())?
                        .into_iter()
                        .map(|(n, p, label, id)| line(n, p, id, label))
                        .collect();
                    if self.desk.platform_scan.is_some() {
                        "Reading installed game metadata from this PC…".into()
                    } else {
                        format!("{} {}. Refresh installed titles or import progress snapshots.", rows.len(),if rows.len()==1{"game"}else{"games"})
                    }
                }
            }
            3 => {
                u.set_merge_ready(
                    self.desk
                        .merge
                        .as_ref()
                        .is_some_and(|m| !m.changes.is_empty()),
                );
                if let Some(m) = &self.desk.merge {
                    rows = as_rows(&m.changes);
                    format!(
                        "{} matched   ·   {} added   ·   {} skipped   ·   {} in combined copy",
                        m.matched,
                        m.added,
                        m.skipped,
                        m.next.len()
                    )
                } else {
                    "Choose a history export from the same player. Preview changes before saving a separate library.".into()
                }
            }
            4 => {
                for (k, name, desc) in [
                    ("star", "Favourites", "Starred games"),
                    ("tracker", "Tracker", "Games on your watch list"),
                    ("goals-v4", "Checklists", "Games with personal goals"),
                    ("note", "Research notes", "Saved game notes"),
                    (
                        "report",
                        "Game reports",
                        "Latest achievements and statistics",
                    ),
                    ("previous", "Comparison history", "Earlier report values"),
                    ("local-stat-values-v1","Saved Stats","Games with local values"),
                    ("discovered-stats-v1","Stat definitions","Games with discovered names"),
                ] {
                    rows.push(line(name, desc, "", group(self.db.keys(k).len())));
                }
                rows.push(line("Platform snapshots","Current and previous progress, including local plans","",group(platform::snapshot_count(&self.db)?)));
                "Restore fills gaps and keeps existing records. Only restore data from the same player.".into()
            }
            5 => "Display options and keyboard shortcut".into(),
            _ => return Err("Unknown workspace.".into()),
        };
        if !q.is_empty() && u.get_desk_tab() != 2 {
            rows.retain(|r| {
                r.title.to_lowercase().contains(&q) || r.subtitle.to_lowercase().contains(&q)
            })
        }
        u.set_desk_summary(text.into());
        u.set_desk_rows(model(rows));
        Ok(())
    }
    pub fn set_checklist(&self, u: &Labs) {
        u.set_goal_items(model(goal_rows(&self.db, &u.get_game().id)));
    }
    fn edit_goals(&mut self, u: &Labs, k: &str, key: &str) -> R<String> {
        let id = if k == "overlay-goal" {
            self.desk.focus.clone()
        } else {
            u.get_game().id.to_string()
        };
        if id.is_empty() {
            return Err("Open a game first.".into());
        }
        let mut goals = records::goals(&self.db, &id);
        match k {
            "add" | "pin-goal" => {
                let (name, desc) = if k == "add" {
                    (
                        u.get_new_goal().trim().to_owned(),
                        "Personal goal".to_string(),
                    )
                } else {
                    let i = key.parse::<usize>().map_err(err)?;
                    let row = u.get_facts().row_data(i).ok_or("Select an achievement.")?;
                    (row.title.to_string(), row.subtitle.to_string())
                };
                if name.is_empty() || name.len() > 1000 {
                    return Err("Enter a goal of up to 1,000 bytes.".into());
                }
                if goals.iter().any(|g| g.0.eq_ignore_ascii_case(&name)) {
                    return Err("Already on this checklist.".into());
                }
                goals.push((name, desc, "To do".into()));
                if !u.get_tracking() {
                    self.db.set("tracker", &id, &u.get_game().title)?;
                    u.set_tracking(true)
                }
                u.set_new_goal("".into());
                self.desk.focus = id.clone();
            }
            _ => {
                let n = key.parse::<usize>().map_err(err)?;
                if n >= goals.len() {
                    return Err("This list has changed. Reopen it.".into());
                }
                if k == "remove-goal" {
                    goals.remove(n);
                } else if k == "up-goal" {
                    if n > 0 {
                        goals.swap(n - 1, n)
                    }
                } else {
                    goals[n].2 = if goals[n].2 == "Done" {
                        "To do"
                    } else {
                        "Done"
                    }
                    .into();
                }
            }
        }
        records::set_goals(&self.db, &id, &goals)?;
        self.set_checklist(u);
        self.update_panel();
        if u.get_desk_open() {
            self.populate(u)?;
        }
        Ok(if k == "pin-goal" {
            "Added to your local checklist.".into()
        } else {
            String::new()
        })
    }
    pub fn poll_platform(&mut self, u: &Labs) {
        let Some(scan) = &self.desk.platform_scan else { return };
        let Some(result) = scan.poll(&self.db) else { return };
        self.desk.platform_scan = None;
        if u.get_desk_open() && u.get_desk_tab() == 2 && !u.get_platform_detail() {
            if let Err(e) = self.populate(u) {
                button_msg(u, e);
                return;
            }
        }
        button_msg(u, result.unwrap_or_else(|e| e));
    }
    pub fn desk_action(&mut self, u: &Labs, k: &str, arg: &str) -> R<String> {
        match k {
            "page" => self.stage(u, arg.parse().map_err(err)?)?,
            "back" | "forward" => self.move_view(u, k == "forward"),
            "close" => {
                u.set_desk_open(false);
                self.desk.platform = None;
                u.set_desk_rows(model(vec![]));
            }
            "filter" => self.populate(u)?,
            "session" => {
                if self.desk.session.is_none() {
                    if self.lib.is_empty() {
                        return Err("Open a library first.".into());
                    }
                    self.desk.last_minute = 0;
                    self.desk.session = Some((Instant::now(), self.lib.clone()))
                } else {
                    self.desk.session = None
                }
                self.populate(u)?;
                self.update_panel();
            }
            "session-save" => {
                let Some((start, base)) = &self.desk.session else {
                    return Err("Start a session first.".into());
                };
                return export(
                    json!({"elapsedSeconds":start.elapsed().as_secs(),"changes":hub::diff(&self.lib,base)}),
                    "Play session.json",
                );
            }
            "session-read" => {
                let result = self.action(u, "refresh")?;
                self.updated(u);
                return Ok(result);
            }
            "overlay" => self.toggle_panel(u)?,
            "overlay-select" => {
                self.desk.focus = arg.into();
                self.update_panel()
            }
            "overlay-open" | "open-track" => {
                let id = if k == "overlay-open" {
                    self.desk.focus.clone()
                } else {
                    arg.to_owned()
                };
                if id.is_empty() {
                    self.stage(u, 1)?
                } else {
                    self.remember_view(u);
                    self.queue_action(u, &id, false)?;
                    u.set_desk_open(false);
                    self.show(u, 5);
                }
            }
            "remove-track" => {
                self.queue_action(u, arg, true)?;
                self.populate(u)?;
                self.update_panel();
            }
            "add" | "pin-goal" | "remove-goal" | "up-goal" | "check-goal" | "overlay-goal" => {
                return self.edit_goals(u, k, arg)
            }
            "scan-installations" | "scan-folder" => {
                if self.qa || self.mock {
                    return Err("Installation discovery is disabled in preview mode.".into());
                }
                if self.desk.platform_scan.is_some() {
                    return Ok("A library refresh is already running.".into());
                }
                let folder = if k == "scan-folder" {
                    let Some(path) = rfd::FileDialog::new()
                        .set_title("Choose Steam library, Epic manifests or GOG game folder")
                        .pick_folder() else { return Ok(String::new()) };
                    Some(path)
                } else { None };
                self.desk.platform_scan = Some(platform::Scan::start(folder)?);
                self.populate(u)?;
                return Ok("Refreshing local game libraries…".into());
            }
            "platform-csv" => {
                return platform::csv(&self.db, self.desk.platform.as_ref(),
                    u.get_desk_filter(), u.get_desk_search().as_str(),u.get_platform_sort());
            }
            "platform-reference" => {
                let g=self.desk.platform.as_ref().ok_or("Select a platform game.")?;
                let Some(msg)=g.reference_dialog(&self.db)? else{return Ok(String::new())};
                u.set_desk_filter(5);
                u.set_desk_search("".into());
                self.populate(u)?;
                return Ok(msg);
            }
            "platform-plan" => {
                let g = self.desk.platform.as_ref().ok_or("Select a platform game.")?;
                let msg = g.toggle_plan(&self.db, arg)?;
                self.populate(u)?;
                return Ok(msg);
            }
            "platform-import" | "steam" => {
                let selected=if u.get_desk_open() && u.get_desk_tab()==2 && !u.get_platform_detail(){u.get_desk_filter()}else{0};
                let Some((result, single)) = platform::import(&self.db, k == "steam",selected)? else {
                    return Ok(String::new());
                };
                if !u.get_desk_open() || u.get_desk_tab()!=2 || u.get_platform_detail(){
                    self.stage(u,2)?;
                }
                if let Some(key) = single {
                    self.desk_action(u, "platform-game", &key)?;
                } else {
                    self.populate(u)?;
                }
                return Ok(result);
            }
            "platform-game" => {
                self.desk.platform = Some(platform::get(&self.db, arg)?);
                self.desk.pc_view=Some((u.get_desk_filter(),u.get_platform_sort(),u.get_desk_search()));
                u.set_platform_detail(true);
                u.set_platform_sort(0);
                u.set_desk_filter(0);
                u.set_desk_search("".into());
                self.populate(u)?;
            }
            "platform-save" => {
                let g = self
                    .desk
                    .platform
                    .as_ref()
                    .ok_or("Select a platform game.")?;
                return export(
                    serde_json::to_value(g).map_err(err)?,
                    "Platform snapshot.json",
                );
            }
            "platform-undo" => {
                let g=self.desk.platform.as_ref().ok_or("Select a snapshot first.")?;
                let prior=platform::undo(&self.db,g)?;
                self.desk.platform=Some(prior);
                self.populate(u)?;
                return Ok("Restored the previous snapshot. Use Swap backup again to switch back.".into());
            }
            "platform-remove" => {
                let g = self
                    .desk
                    .platform
                    .as_ref()
                    .ok_or("Select a platform game.")?;
                let answer=rfd::MessageDialog::new().set_title("Remove local entry?")
                    .set_description("Remove this local entry, its previous snapshot and plan? Your source files and installed game stay on disk.")
                    .set_buttons(rfd::MessageButtons::YesNo).show();
                if answer == rfd::MessageDialogResult::Yes {
                    platform::remove(&self.db, g)?;
                    self.stage(u, 2)?;
                }
            }
            "merge-choose" => {
                let Some(path) = rfd::FileDialog::new()
                    .set_title("Select the same player's Xbox history or library export")
                    .add_filter("Library JSON", &["json"])
                    .pick_file()
                else {
                    return Ok(String::new());
                };
                let incoming = load_file(&path)?;
                let m = records::merge(&self.lib, &incoming);
                if !self.lib.is_empty() && m.matched == 0 {
                    return Err(
                        "No matching titles with progress. Open this file separately in Settings."
                            .into(),
                    );
                }
                self.desk.merge = Some(m);
                self.stage(u, 3)?;
            }
            "merge-save" => {
                let m = self
                    .desk
                    .merge
                    .as_ref()
                    .ok_or("Choose another library first.")?;
                let data = library_copy(&m.next)?;
                let Some(path) = rfd::FileDialog::new()
                    .set_file_name("Combined library.json")
                    .add_filter("JSON", &["json"])
                    .save_file()
                else {
                    return Ok(String::new());
                };
                use std::io::Write;
                let mut file = fs::OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .open(&path)
                    .map_err(|_| "Use a new name. Existing snapshots are protected.")?;
                file.write_all(&data).map_err(err)?;
                file.sync_all().map_err(err)?;
                drop(file);
                if load_file(&path)?.len() != m.next.len() {
                    return Err("Could not verify the combined library.".into());
                }
                return Ok(
                    "Saved and checked. Use Settings → Open snapshot to switch to it.".into(),
                );
            }
            "discard-merge" => {
                self.desk.merge = None;
                self.stage(u, 3)?
            }
            "totals" | "verified-totals" => return self.export_totals(u,k=="verified-totals"),
            "restore-progress" => {
                if !u.get_signed() || !u.get_history_ready() {
                    u.set_page(0);
                    u.set_detail(false);
                    u.set_filter(0);
                    u.set_query("".into());
                    self.refresh(u,true);
                    return Ok("Opened the local library. Connect and load history to recover account-specific badges.".into());
                }
                let owner=self.hub.queue_owner_id().ok_or("No connected profile.")?.to_owned();
                let n=sync::restore_badges(&self.db,&owner,&mut self.hub.titles)?;
                self.totals(u);
                self.refresh(u,false);
                return Ok(format!("Restored {n} cached base-game badges for this account. Counts and Xbox records are unchanged."));
            }
            "backup" | "tracked-bundle" => {
                let ids = (k == "tracked-bundle").then(|| self.db.keys("tracker"));
                if ids.as_ref().is_some_and(|s| s.is_empty()) {
                    return Err("Track some games first.".into());
                }
                return export(
                    records::bundle(&self.db, ids.as_ref())?,
                    if ids.is_some() {
                        "Tracked reports.json"
                    } else {
                        "Native records.json"
                    },
                );
            }
            "restore" => {
                let Some(path) = rfd::FileDialog::new()
                    .add_filter("Native backup", &["json"])
                    .pick_file()
                else {
                    return Ok(String::new());
                };
                if fs::metadata(&path).map_err(err)?.len() > 64 * 1024 * 1024 {
                    return Err("Backup exceeds 64 MiB.".into());
                }
                let v = serde_json::from_slice(&fs::read(path).map_err(err)?)
                    .map_err(|_| "That is not a valid JSON backup.")?;
                let (saved, kept) = records::restore(&self.db, v)?;
                self.stars = self.db.keys("star");
                self.notes = self.db.keys("note");
                self.totals(u);
                self.refresh(u, false);
                self.populate(u)?;
                self.update_panel();
                return Ok(format!(
                    "Restored {saved} records. Kept {kept} existing entries."
                ));
            }
            "fill" => {
                let v = !u.get_filled();
                self.db
                    .set("pref", "fill-complete", if v { "yes" } else { "off" })?;
                u.set_filled(v);
            }
            "mythic" => {
                let v = !u.get_mythics();
                self.db
                    .set("pref", "base-flag", if v { "yes" } else { "off" })?;
                u.set_mythics(v);
            }
            "color" => {
                if !arg.is_empty() {
                    u.set_colour_input(arg.into())
                }
                self.colour(u, true)?
            }
            "key" => {
                self.enable_key(u, !u.get_key_on())?;
                self.db.set(
                    "pref",
                    "overlay-hotkey",
                    if u.get_key_on() { "yes" } else { "off" },
                )?;
            }
            _ => return Err("Unavailable action.".into()),
        }
        Ok(String::new())
    }
    fn export_totals(&self,u:&Labs,verified:bool) -> R<String> {
        use std::io::Write;
        let live=u.get_signed() && u.get_history_ready();
        if verified && !live{return Err("Load Xbox history to export verified totals. Use Export library totals for a local snapshot.".into())}
        let rows=if live {
            export_entries(&self.hub.titles,verified.then_some(&self.hub.account_totals))
        }else{export_entries(&self.lib,None)};
        if rows.is_empty() {
            return Err(if verified{"No verified totals in this account's library."}else{"No recorded totals here."}.into());
        }
        let Some(path) = rfd::FileDialog::new()
            .add_filter("CSV", &["csv"])
            .set_file_name("Library totals.csv")
            .save_file()
        else {
            return Ok(String::new());
        };
        let file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(path)
            .map_err(|_| "Choose a new file name.")?;
        let mut f = std::io::BufWriter::new(file);
        write!(
            f,
            "\u{feff}Title ID,Title,Platform,Endpoint,Total,Result\r\n"
        )
        .map_err(err)?;
        let (endpoint,result)=if verified{("Cached definition total","Updated")}else if live{("Loaded library","Recorded")}else{("Local snapshot","Recorded")};
        for (g,count) in &rows {
            write!(
                f,
                "{},{},{},{endpoint},{count},{result}\r\n",
                g.id,
                insights::csv_text(&g.name),
                insights::csv_text(&g.platform)
            )
            .map_err(err)?;
        }
        f.flush().map_err(err)?;
        Ok(format!(
            "Saved {} recorded totals without personal progress.",
            rows.len()
        ))
    }
}
fn export_entries<'a>(games:&'a [Game],totals:Option<&HashMap<String,u32>>) -> Vec<(&'a Game,u32)> {
    let mut rows:Vec<_>=games.iter().filter_map(|g|{
        let n=if let Some(cache)=totals{cache.get(&g.id).copied().filter(|&n|n>0)?}
            else if !missing(g){g.total}else{return None};
        Some((g,n))
    }).collect();
    rows.sort_by_cached_key(|(g,_)|g.name.to_uppercase());
    rows
}
#[test]
fn verified_export_intersects_the_active_library_and_nonzero_definition_counts() {
    let games = ["1", "2", "3"].map(|id| Game {
        id: id.into(), total: 15, ..Game::default()
    });
    let cache = HashMap::from([("1".into(), 4), ("2".into(), 0), ("4".into(), 12)]);
    let result = export_entries(&games, Some(&cache));
    assert_eq!(result, vec![(&games[0], 4)]);
}

fn valid_colour(s: &str) -> bool {
    s.len() == 7 && s.starts_with('#') && s.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit)
}
