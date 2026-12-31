#![windows_subsystem = "windows"]
mod art;
mod gamerpic;
mod delay_input;
mod classic;
#[cfg(test)]
mod connect_ui_tests;
mod data;
mod desk;
mod hub;
mod library_link;
mod insights;
mod overlay;
mod platform;
mod progress;
mod sync;
mod stats_editor;
mod local_stats;
mod sections;
mod game_session;
mod controls;
mod catalogue;
mod support;
mod qa;
mod records;
mod remember;
mod workspace;
mod matcher;
mod companion;
mod updater;
mod legacy;
mod rows;
mod title;
mod wam;
mod xbox;
slint::include_modules!();
use data::*;
use serde_json::{json, Value as V};
use slint::{Color, ComponentHandle, Image, Model, ModelRc, SharedString, VecModel};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    process::Command,
    rc::Rc,
    time::{Duration, Instant},
};
thread_local! {
    static STATUS_UNTIL: Cell<Option<Instant>> = const { Cell::new(None) };
}
fn model<T: 'static + Clone>(items: Vec<T>) -> ModelRc<T> {
    Rc::new(VecModel::from(items)).into()
}
fn button_msg(ui: &Labs, msg: impl Into<SharedString>) {
    let text: SharedString = msg.into();
    let deadline = if text.is_empty() {
        None
    } else {
        let secs = if text.len() > 90 { 8 } else { 5 };
        Some(Instant::now() + Duration::from_secs(secs))
    };
    STATUS_UNTIL.with(|slot| slot.set(deadline));
    ui.set_status(text);
}
pub(crate) fn expire_status(ui: &Labs, now: Instant) {
    if ui.get_status().is_empty() {
        STATUS_UNTIL.with(|slot| slot.set(None));
        return;
    }
    let expired = STATUS_UNTIL.with(|slot| {
        if slot.get().is_some_and(|t| t <= now) {
            slot.set(None);
            true
        } else {
            false
        }
    });
    if expired {
        ui.set_status("".into());
    }
}
struct App {
    controls: controls::Controls,
    sessions: game_session::Sessions,
    desk: desk::Desktop,
    hub: hub::Hub,
    db: Db,
    root: PathBuf,
    lib: Rc<Vec<Game>>,
    catalog: Rc<Vec<Game>>,
    pairs: Vec<DeskRow>,
    picker: classic::Picker,
    stars: HashSet<String>,
    notes: HashSet<String>,
    path: Option<PathBuf>,
    covers: Option<art::Covers>,
    images: HashMap<String, Image>,
    bench: Option<Image>,
    last_start: usize,
    facts: Facts,
    order: Vec<usize>,
    mock: bool,
    qa: bool,
}
fn entry(g: &Game, starred: bool, img: Option<&Image>) -> Entry {
    let shade = [
        0x304568, 0x394467, 0x3e3959, 0x75463d, 0x245757, 0x51426b, 0x29496c, 0x264f45,
    ][g.id.parse::<usize>().unwrap_or_default() % 8];
    let initials = g
        .name
        .split_whitespace()
        .filter_map(|s| s.chars().next())
        .filter(|c| c.is_alphanumeric())
        .take(2)
        .collect::<String>()
        .to_uppercase();
    let count = if g.progress_known && g.total==0 && g.completed>0 {
        format!("{} earned",g.completed)
    }else{progress::count_text(g)};
    Entry {
        id: g.id.as_str().into(),
        title: g.name.as_str().into(),
        platform: g.platform.as_str().into(),
        initials: initials.into(),
        shade: Color::from_argb_encoded(0xff000000 | shade),
        art: img.cloned().unwrap_or_default(),
        has_art: img.is_some(),
        count: count.into(),
        percent: g.percent(),
        score: if g.progress_known {
            group(g.score as usize).into()
        } else {
            "—".into()
        },
        played: g.played().into(),
        starred,
        base_done: g.base_complete(),
        support: support::status(g),
    }
}
fn export(doc: V, name: &str) -> R<String> {
    use std::io::Write;
    let Some(file) = rfd::FileDialog::new()
        .set_file_name(name)
        .add_filter("JSON", &["json"])
        .save_file()
    else {
        return Ok(String::new());
    };
    let mut f = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(file)
        .map_err(|_| "Choose a new file name. Existing files are kept intact.")?;
    let b = serde_json::to_vec_pretty(&doc).map_err(err)?;
    f.write_all(&b).map_err(err)?;
    f.sync_all().map_err(err)?;
    Ok("Saved JSON export.".into())
}
impl App {
    fn new(ui: &Labs, mode: &str) -> R<Self> {
        let empty = mode=="--bench-empty";
        let qa = matches!(mode, "--bench" | "--mock" | "--long") || empty;
        let mock = mode == "--mock";
        let root = if qa {
            std::env::current_dir().map_err(err)?
        } else {
            local().join("Achievement Labs Native")
        };
        let db = Db::open(if qa { None } else { Some(&root) })?;
        let path = if mock || empty {
            None
        } else if !qa && db.get("pref", "pin") == "yes" && root.join("local-library.json").is_file()
        {
            Some(root.join("local-library.json"))
        } else {
            snapshots().into_iter().next()
        };
        let mut lib = if mock {
            demo()
        } else {
            path.as_deref()
                .map(load_file)
                .transpose()
                .unwrap_or_default()
                .unwrap_or_default()
        };
        // Load once for both the library and the tools status. The benchmark
        // and mock roots remain isolated and never apply totals to their fixtures.
        catalogue::load_local_shared_totals(&root);
        if !qa {
            catalogue::apply_known_and_shared_totals(&mut lib, &HashMap::new());
        }
        let mut stars = db.keys("star");
        let notes = db.keys("note");
        let mut images = HashMap::new();
        if mock {
            for g in &lib {
                let id = art::example(&g.id);
                if !id.is_empty() {
                    let im = art::file(Path::new(&format!("../{id}-BoxArt.jpg")), 112, 112, true)
                        .ok_or("Sample cover missing")?;
                    images.insert(g.id.clone(), im);
                }
            }
            stars.insert(lib[0].id.clone());
            stars.insert(lib[2].id.clone());
        }
        let bench = if qa && !mock && !empty {
            Some(
                art::file(Path::new("../avalonia/tile.png"), 400, 400, false)
                    .ok_or("Missing benchmark tile")?,
            )
        } else {
            None
        };
        let remote = !qa && db.get("pref", "covers") == "on";
        ui.set_remote(remote);
        let covers = if qa {
            None
        } else {
            Some(art::Covers::start(ui, &root, remote))
        };
        let mut app = Self {
            desk: Default::default(),
            hub: hub::Hub::default(),
            controls: Default::default(),
            sessions: Default::default(),
            db,
            root,
            lib: Rc::new(lib),
            catalog: Default::default(),
            pairs: Vec::new(),
            picker: Default::default(),
            stars,
            notes,
            path,
            covers,
            images,
            bench,
            last_start: 0,
            facts: vec![],
            order: vec![],
            mock,
            qa,
        };
        ui.set_brand_icons(model(
            [include_bytes!(concat!(env!("OUT_DIR"), "/logos.rgba")).as_slice()]
                .into_iter()
                .flat_map(|b| b.chunks_exact(48 * 48 * 4))
                .map(|b| {
                    Image::from_rgba8(
                        slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(b, 48, 48),
                    )
                })
                .collect(),
        ));
        ui.set_filters(model(
            [
                "All platforms",
                "Xbox One/Series",
                "PC",
                "GFWL",
                "Xbox 360",
                "Win32",
                "Windows 8",
                "Windows 8/Legacy",
                "iOS",
                "Android",
                "Web",
                "WindowsPhone",
                "Mobile",
                "Apple TV",
                "Kindle Fire",
                "Gear VR",
                "Nintendo Switch",
                "Unknown",
                "Incomplete",
                "In progress",
                "Completed",
                "Mythics",
                "Unverified",
                "Unplayed",
                "With definitions",
                "Without definitions",
                "Known totals",
            ]
            .iter()
            .map(|x| SharedString::from(*x))
            .collect(),
        ));
        ui.set_sort(if qa && !mock {
            1
        } else {
            app.db
                .get("pref", "sort")
                .parse::<i32>()
                .unwrap_or(0)
                .clamp(0, 6)
        });
        ui.set_compact(app.db.get("pref", "compact") == "on");
        app.init_tools(ui);
        app.setup_desk(ui)?;
        if !qa || empty { ui.set_page(7); }
        app.wall(ui);
        app.totals(ui);
        app.refresh(ui, true);
        app.init_controls(ui)?;
        Ok(app)
    }
    fn wall(&self, ui: &Labs) {
        let custom = self.db.get("pref", "wall");
        let path = if self.mock {
            Some(PathBuf::from("../9NKX70BBCDRN-SuperHeroArt.jpg"))
        } else if self.qa {
            Some(PathBuf::from("../low/last-game-background.png"))
        } else if !custom.is_empty() {
            Some(PathBuf::from(&custom))
        } else {
            // A global background has no title ID. Never show another game here.
            None
        };
        let im = path.and_then(|ref p| art::file(p, 1480, 450, true));
        ui.set_has_backdrop(im.is_some());
        ui.set_backdrop(im.unwrap_or_default());
        ui.set_wall(
            if !ui.get_has_backdrop() {
                "Uses the selected game’s cover when available."
            } else if custom.is_empty() {
                "Using the game artwork saved by Achievement Labs."
            } else {
                "Custom artwork for the library banner."
            }
            .into(),
        );
    }
    fn totals(&mut self, ui: &Labs) {
        let live=ui.get_signed() && ui.get_history_ready();
        let games=if live {self.hub.titles.as_slice()} else {self.lib.as_slice()};
        ui.set_total(group(games.len()).into());
        let known=games.iter().filter(|g|g.percent()>=0).count();
        let finished=games.iter().filter(|g|g.percent()==100).count();
        let loaded_mythics = games.iter().filter(|g| g.base_complete()).count();
        let account_mythics = if live {
            self.hub.account_mythics.map(|m| m as usize)
        } else {
            None
        };
        let displayed_mythics = account_mythics.unwrap_or(loaded_mythics);
        let earned_with_total: usize = games
            .iter()
            .filter(|g| g.progress_known && g.total > 0)
            .map(|g| g.completed.min(g.total) as usize)
            .sum();
        let total_ach: usize = games
            .iter()
            .filter(|g| g.progress_known && g.total > 0)
            .map(|g| g.total as usize)
            .sum();
        let titles_with_progress = games
            .iter()
            .filter(|g| g.progress_known && g.total > 0)
            .count();
        let pct_str = if total_ach > 0 {
            format!("{:.1}%", (earned_with_total as f64 * 100.0) / (total_ach as f64))
        } else {
            "—".into()
        };
        ui.set_stat_library_value(group(games.len()).into());
        ui.set_stat_library_sub("loaded titles".into());
        ui.set_stat_mythics_value(group(displayed_mythics).into());
        ui.set_stat_mythics_sub(
            if account_mythics.is_some() {
                format!("Xbox account; {} in loaded titles", group(loaded_mythics))
            } else {
                "base-game completion; loaded titles".into()
            }
            .into(),
        );
        ui.set_stat_completed_value(if known == 0 { "—".into() } else { group(finished).into() });
        ui.set_stat_completed_sub("including add-ons".into());
        ui.set_stat_completion_value(pct_str.into());
        ui.set_stat_completion_sub(
            format!(
                "{} / {} · {}/{} titles with progress",
                group(earned_with_total),
                group(total_ach),
                group(titles_with_progress),
                group(games.len())
            )
            .into(),
        );
        ui.set_complete(if known==0 { "—".into() } else { group(finished).into() });
        ui.set_marked(
            group(
                games
                    .iter()
                    .filter(|g| self.stars.contains(&g.id))
                    .count(),
            )
            .into(),
        );
        ui.set_points(
            group(
                games
                    .iter()
                    .filter(|g| g.progress_known)
                    .map(|g| g.score as usize)
                    .sum(),
            )
            .into(),
        );
        ui.set_trophies(
            group(
                games
                    .iter()
                    .filter(|g| g.progress_known)
                    .map(|g| g.completed as usize)
                    .sum(),
            )
            .into(),
        );
        let own = self.path.as_ref() == Some(&self.root.join("local-library.json"));
        ui.set_pinned(own);
        ui.set_source_label(
            if self.mock {
                "Sample data"
            } else if self.lib.is_empty() {
                "No snapshot"
            } else if own {
                "Native library"
            } else if self.path.as_ref().and_then(|p| p.parent())
                == Some(
                    local()
                        .join("AchievementLabs-Rust-1310/LibraryCache")
                        .as_path(),
                )
            {
                "Cached Artwork"
            } else {
                "Library snapshot"
            }
            .into(),
        );
        if let Some(g)=games.iter().filter(|g|g.last_played.is_some()).max_by_key(|g|&g.last_played).or_else(||games.first()) {
            let prev=ui.get_hero();
            let img=self.images.get(&g.id).or_else(|| (prev.has_art && prev.id.as_str()==g.id).then_some(&prev.art));
            ui.set_hero(entry(g,self.stars.contains(&g.id),img));
            if img.is_none() {
                if let Some(c)=&mut self.covers {c.ask(g)}
            }
        } else { ui.set_hero(Entry::default()) }
    }
    fn history_list(ui: &Labs) -> bool {
        ui.get_page()==6 || (matches!(ui.get_page(),1|2|7) && ui.get_signed() && ui.get_history_ready())
    }
    fn games(&self, ui: &Labs) -> &[Game] {
        if Self::history_list(ui) {
            &self.hub.titles
        } else if ui.get_page() == 3 {
            &self.catalog
        } else {
            &self.lib
        }
    }
    fn visible(&mut self, ui: &Labs) {
        if ui.get_page() == 5 || ui.get_page() >= 7 {
            return;
        }
        let Some(ref mut c) = self.covers else { return };
        let start = ((-ui.get_scroll() / 70.0).max(0.0) as usize).saturating_sub(2);
        let rows = ui.get_rows();
        // Bound decoded images even when the user traverses a very large library.
        for i in self.last_start..(self.last_start + 22).min(self.order.len()) {
            if (start..start + 22).contains(&i) {
                continue;
            }
            if let Some(mut r) = rows.row_data(i) {
                c.release(&r.id);
                if r.has_art {
                    if self.images.len() >= 32 {
                        self.images.clear()
                    }
                    self.images.insert(r.id.to_string(), r.art.clone());
                    r.art = Image::default();
                    r.has_art = false;
                    rows.set_row_data(i, r);
                }
            }
        }
        self.last_start = start;
        for (i, k) in self.order.iter().enumerate().skip(start).take(22) {
            if let Some(g) = if Self::history_list(ui) {
                self.hub.titles.get(*k)
            } else if ui.get_page() == 3 {
                self.catalog.get(*k)
            } else {
                self.lib.get(*k)
            } {
                if let Some(mut r) = rows.row_data(i) {
                    if r.has_art {
                        continue;
                    }
                    if let Some(img) = self.images.get(&g.id) {
                        r.art = img.clone();
                        r.has_art = true;
                        rows.set_row_data(i, r);
                    } else {
                        c.ask(g)
                    }
                }
            }
        }
    }
    fn refresh(&mut self, ui: &Labs, top: bool) {
        let p = ui.get_page();
        ui.set_heading(
            [
                "Xbox library",
                "Favourites",
                "Completed games",
                "Xbox catalogue",
                "Research desk",
                "Settings",
                "Xbox history",
                "Home",
                "Tools",
                "About",
            ][p as usize]
                .into(),
        );
        if p != 3 {
            self.catalog = Default::default();
        }
        if p == 5 || p >= 7 {
            ui.set_rows(model(vec![]));
            self.order.clear();
            return;
        }
        if p == 3 && self.catalog.is_empty() {
            self.catalog = Rc::new(catalogue())
        }
        let filter = ui
            .get_filters()
            .row_data(ui.get_filter() as usize)
            .unwrap_or_default();
        let sort = ui.get_sort();
        self.order = filtered(
            self.games(ui),
            &self.stars,
            &self.notes,
            p,
            &ui.get_query(),
            &filter,
            sort,
        );
        if p==3 {self.restrict_catalog(ui);}
        ui.set_result_count(group(self.order.len()).into());
        if top {
            ui.set_scroll(0.)
        }
        if Self::history_list(ui) {
            ui.set_rows(model(
                self.order
                    .iter()
                    .map(|&i| {
                        let g = &self.hub.titles[i];
                        let mut row=entry(g,self.stars.contains(&g.id),self.images.get(&g.id));
                        if self.hub.saved_rows.contains(&g.id) {
                            row.platform=format!("{}   ·   Saved", row.platform).into();
                        }
                        row
                    })
                    .collect(),
            ));
        } else {
            ui.set_rows(Rc::new(rows::VisibleRows::new(self, p)).into());
        }
        self.last_start = 0;
        if let Some(c) = &mut self.covers {
            c.reset(ui.get_remote())
        }
        self.refresh_visible_art(ui);
    }
    fn refresh_visible_art(&mut self,ui:&Labs) {
        self.visible(ui);
        self.refresh_session_art(ui);
        if ui.get_detail() {
            self.ask_selected_cover(ui);
            self.queue_badges(ui);
        }
    }
    fn refresh_session_art(&mut self, ui: &Labs) {
        if let Some(loader) = &mut self.covers {
            loader.session(ui, !self.qa && !self.mock);
        }
    }
    fn selected(&self, ui: &Labs) -> Option<&Game> {
        let id = ui.get_game().id;
        self.games(ui).iter().find(|g| g.id == id.as_str())
    }
    fn show(&mut self, ui: &Labs, tab: i32) {
        if tab!=1 || ui.get_page()!=6 { self.hub.discard_pending_stats(); }
        if tab==6 && ui.get_detail() {self.session_view(ui);return;}
        ui.set_progress_filter(0);
        self.set_checklist(ui);
        ui.set_new_goal("".into());
        if ui.get_page() == 6 && tab<3 {
            self.show_live(ui, tab);
            return;
        }
        let Some(g) = self.selected(ui) else { return };
        ui.set_tab(tab);
        let now: Facts = serde_json::from_str(&self.db.get("report", &g.id)).unwrap_or_default();
        let old: Facts = serde_json::from_str(&self.db.get("previous", &g.id)).unwrap_or_default();
        let mut list = vec![];
        let text=match tab{
 0=>{
   list=now.iter().filter(|r|r.1=="Achievement").cloned().collect();
   if list.is_empty(){
    list=packs(&g.id);for row in &mut list{row.2=format!("#{}",row.2)}
    if list.is_empty(){"No achievement list for this title in the local catalogue. Import an achievements JSON export."}
    else{"Local catalogue entries. Import an achievements report for your individual progress."}
   }else{"Achievements from your imported report. No account changes are made."}
 }
 1=>{
   list.push(("Earned achievements".into(),"Saved library".into(),ui.get_game().count.to_string()));
   list.push(("Gamerscore".into(),"Saved library".into(),ui.get_game().score.to_string()));
   list.push(("Completion".into(),"Based on known totals".into(),if g.percent()<0{"Unknown".into()}else{format!("{}%",g.percent())}));
   if !g.stats.is_empty(){list.push(("Statistics type".into(),"Catalogue".into(),g.stats.clone()))}
   if g.definitions>0{list.push(("Named definitions".into(),"Base game and expansions".into(),g.definitions.to_string()))}
   if let Some(s)=&g.achievements_type{list.push(("Achievement type".into(),"Catalogue".into(),s.clone()))}
   if let Some(m)=g.mythic{list.push(("Base game completed".into(),"Library flag".into(),if m{"Yes".into()}else{"No".into()}))}
   "Saved library · Edits stay on this PC. The imported report and Xbox account are unchanged."
 }
 2=>{
   if !old.is_empty(){list=compare(&now,&old);if list.is_empty(){"No changes between the two latest imported reports."}else{"Differences between the last two reports for this game."}}else{"Import two reports for this game to compare their values here."}
 }
 4 if ui.get_page()==6=>{list=self.live_packs(&g.id);if list.is_empty(){"No local packs listed for this game."}else{"Base game and expansions. Only unambiguous achievement names are matched to your Xbox progress."}}
            4=>{list=records::breakdown(&packs(&g.id),&now);if list.is_empty(){"No local packs listed for this game."}else{"Base game and expansions. Only unique names in imported achievement reports contribute to earned counts."}}
 5=>"Personal goals stay local. Select + beside an achievement to pin it here. Checking off a goal does not change Xbox progress.",
 _=>"Notes stay in the local Native database. Save before closing the panel. Keep account information out of your notes."
 };
        let hint=if ui.get_signed() && tab==0 && now.iter().all(|r| r.1!="Achievement") {
            "Saved library. Use View on Xbox to read achievements for this game from your connected profile."
        } else { text };
        ui.set_explanation(hint.into());
        self.facts = list;
        ui.set_fact_query("".into());
        if tab==1 {
            ui.set_adding_local(false);
            self.local_stats_view(ui,&now);
        }
        self.filter_facts(ui);
    }
    fn filter_facts(&mut self, ui: &Labs) {
        if ui.get_page() == 6 && ui.get_tab() == 1 {
            let tid = ui.get_game().id.to_string();
            self.sync_stats_ui(ui, &tid);
            return;
        }
        let which = if ui.get_tab() == 0 {
            ui.get_progress_filter()
        } else {
            0
        };
        let q = ui.get_fact_query().trim().to_lowercase();
        let game=ui.get_game();
        let live=ui.get_page()==6;
        let info=if live {self.hub.awards.get(game.id.as_str()).map(Vec::as_slice).unwrap_or_default()}else{&[]};
        let layout=(ui.get_tab()==0).then(|| sections::Layout::new(&self.facts,&packs(&game.id),info));
        let mut indices: Vec<_>=self.facts.iter().enumerate().filter_map(|(i,(a,b,c))| {
            let earned=records::earned(c);
            let locked=records::locked(c);
            ((which==0 || which==1 && earned || which==2 && locked || which==3 && !earned && !locked)
                && (q.is_empty() || layout.as_ref().is_some_and(|l|l.name(i).to_lowercase().contains(&q)) || [a,b,c].iter().any(|s|s.to_lowercase().contains(&q)))).then_some(i)
        }).collect();
        ui.set_filtered_fact_count(indices.len() as i32);
        let (slots, lines) = if let Some(l) = layout {
            indices.sort_by_key(|i| l.groups[*i]);
            let (slots, mut lines) = l.headers_collapsible(
                &self.facts,
                &indices,
                live && !info.is_empty(),
                &self.hub.collapsed_sections,
            );
            if !live {
                for (line, &slot) in lines.iter_mut().zip(&slots) {
                    if let Some(i) = slot {
                        if let Some(id) = self.facts[i].2.strip_prefix('#') {
                            line.mapping = support::mapping(&game.id, id);
                        }
                    }
                }
            }
            (slots, lines)
        } else {
            (indices.into_iter().map(Some).collect(), vec![])
        };
        ui.set_pack_lines(model(lines));
        ui.set_badge_scroll(0.);
        ui.set_badges(model(self.visible_badges_slots(ui, &slots)));
        let rich_badges = ui.get_page() == 6 && ui.get_tab() == 0 && ui.get_badges().row_count() == slots.len();
        ui.set_facts(model(slots.iter().map(|&slot| {
            let Some(i) = slot else {
                return Fact::default();
            };
            let (a, b, c) = &self.facts[i];
            let sub = if rich_badges {
                b.split_once(" G   ·   ").map(|v| v.1).unwrap_or(b)
            } else {
                b
            };
            Fact {
                title: a.as_str().into(),
                subtitle: sub.into(),
                value: c.as_str().into(),
            }
        }).collect()));
        if ui.get_tab()==1 {self.hub.local_stats.render(ui);}
        self.queue_badges(ui);
    }
    fn action(&mut self, ui: &Labs, name: &str) -> R<String> {
        let id = ui.get_game().id.to_string();
        match name {
            "compact" => {
                let compact = !ui.get_compact();
                self.db
                    .set("pref", "compact", if compact { "on" } else { "" })?;
                ui.set_compact(compact);
            }
            "pin" => {
                if ui.get_pinned() {
                    let p = snapshots().into_iter().next().ok_or(
                        "No other snapshot is available. You can open a file from Settings.",
                    )?;
                    let list = load_file(&p)?;
                    self.db.set("pref", "pin", "")?;
                    self.lib = Rc::new(list);
                    self.path = Some(p);
                } else {
                    if self.lib.is_empty() {
                        return Err("Open a library snapshot first.".into());
                    }
                    let file = self.root.join("local-library.json");
                    let b = library_copy(&self.lib)?;
                    write_private_snapshot(&file, &b)?;
                    self.db.set("pref", "pin", "yes")?;
                    self.path = Some(file);
                }
                self.totals(ui);
                self.refresh(ui, true);
                return Ok(if ui.get_pinned() {
                    "Native now opens its own local copy. It no longer follows external changes."
                } else {
                    "Following the latest display snapshot. The saved Native copy remains on disk."
                }
                .into());
            }
            "save" => {
                let v = ui.get_notes();
                if v.len() > 131072 {
                    return Err("Keep notes below 128 KiB.".into());
                }
                self.db.set("note", &id, v.trim())?;
                self.notes = self.db.keys("note");
                self.refresh(ui, false);
                return Ok("Note saved locally.".into());
            }
            "snapshot" | "refresh" | "latest-library" => {
                let next = if name == "latest-library" {
                    Some(library_link::latest(&snapshots()).ok_or("No saved Xbox library found. Refresh the library in Cached Artwork first.")?)
                } else if name == "snapshot" {
                    rfd::FileDialog::new()
                        .set_directory(local().join("AchievementLabs-Rust-1310/LibraryCache"))
                        .add_filter("Library snapshot", &["json"])
                        .pick_file()
                } else {
                    self.path.clone().or_else(|| snapshots().into_iter().next())
                };
                let Some(p) = next else {
                    return Ok(if name == "refresh" {
                        "Open the original library first, then refresh.".into()
                    } else {
                        String::new()
                    });
                };
                let games = load_file(&p)?;
                self.lib = Rc::new(games);
                self.path = Some(p);
                self.totals(ui);
                self.wall(ui);
                if name != "refresh" {
                    ui.set_tools_open(false);
                    ui.set_group_open(0);
                    ui.set_page(0);
                    ui.set_query("".into());
                    ui.set_filter(0)
                }
                self.refresh(ui, true);
                return Ok(format!("Loaded {} games from disk.", group(self.lib.len())));
            }
            "csv" if ui.get_page() == 5 => return Err("Choose a game list to export first.".into()),
            "csv" => return self.csv(ui, false),
            "export" if ui.get_page() == 5 => {
                return Err("Choose a game list to export first.".into())
            }
            "export" => {
                let items: Vec<_> = self
                    .order
                    .iter()
                    .map(|i| self.games(ui)[*i].export())
                    .collect();
                return export(json!({"Version":1,"Titles":items}), "Library.json");
            }
            "details" => {
                if ui.get_page() == 6 {
                    return self.live_export(ui);
                }
                let Some(g) = self.selected(ui) else {
                    return Err("Select a game first.".into());
                };
                let now: Facts =
                    serde_json::from_str(&self.db.get("report", &id)).unwrap_or_default();
                let old: Facts =
                    serde_json::from_str(&self.db.get("previous", &id)).unwrap_or_default();
                return export(
                    {
                        let (scope, ids)=data::saved_identity(&self.db,&id,&now);
                        json!({"titleId":id,"game":g.export(),"report":now,"identityScope":scope,"achievementIds":ids,"previous":old,"note":self.db.get("note",&id),"definitions":packs(&id)})
                    },
                    &format!("Title-{id}.json"),
                );
            }
            "import" => {
                let Some(file) = rfd::FileDialog::new()
                    .add_filter("Achievement Labs JSON", &["json"])
                    .pick_file()
                else {
                    return Ok(String::new());
                };
                if file.metadata().map_err(err)?.len() > 16777216 {
                    return Err("Report too large".into());
                }
                let bytes = fs::read(file).map_err(err)?;
                let value: V =
                    serde_json::from_slice(bytes.strip_prefix(&[239, 187, 191]).unwrap_or(&bytes))
                        .map_err(|_| "Choose a valid JSON report.")?;
                let rows = data::parse_report(&value, &id)?;
                let tab = if rows[0].1 == "Player statistic" {
                    1
                } else {
                    0
                };
                let n = self.db.import_report(&id, &rows)?;
                self.show(ui, tab);
                return Ok(format!("Imported {n} entries."));
            }
            "wall" => {
                let (path, img) = art::choose_wall()?;
                self.db.set("pref", "wall", &path)?;
                ui.set_has_backdrop(true);
                ui.set_backdrop(img);
                ui.set_wall("Using a custom background.".into());
            }
            "remembered" => {
                self.db.set("pref", "wall", "")?;
                self.wall(ui)
            }
            "covers" => {
                let next = !ui.get_remote();
                self.db
                    .set("pref", "covers", if next { "on" } else { "" })?;
                ui.set_remote(next);
                if let Some(c) = &mut self.covers {
                    c.reset(next)
                }
                self.totals(ui);
                // Reset discards outstanding jobs. Refill every visible surface, including
                // cached art when sync is switched off, without waiting for a scroll.
                self.refresh_visible_art(ui);
                return Ok(if next {
                    "Artwork sync on. Loading game covers and achievement icons."
                } else {
                    "Artwork sync off. Saved images remain available."
                }.into());
            }
            "folder" => {
                Command::new("explorer.exe")
                    .arg(&self.root)
                    .spawn()
                    .map_err(err)?;
            }
            _ => {}
        }
        Ok(String::new())
    }
}
fn library_copy(list: &[Game]) -> R<Vec<u8>> {
    let rows: Vec<_> = list.iter().map(|g| g.export()).collect();
    let bytes = serde_json::to_vec(&json!({"Version":1,"Titles":rows})).map_err(err)?;
    if checked(&bytes)?.len() != list.len() {
        return Err("Local copy did not pass validation.".into());
    }
    Ok(bytes)
}
fn write_private_snapshot(dest: &Path, bytes: &[u8]) -> R<()> {
    use std::io::Write;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };
    let tmp = dest.with_extension(format!("{}.partial", rand::random::<u64>()));
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(err)?;
    f.write_all(bytes).map_err(err)?;
    f.sync_all().map_err(err)?;
    drop(f);
    let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    if unsafe {
        MoveFileExW(
            wide(&tmp).as_ptr(),
            wide(dest).as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    } == 0
    {
        return Err("Could not save your library. The previous copy was preserved.".into());
    }
    Ok(())
}
fn run() -> R<()> {
    let mode = std::env::args().nth(1).unwrap_or_default();
    if mode=="--bench-empty" {
        let cwd=std::env::current_dir().map_err(err)?;
        if std::env::var("LABS_OFFLINE_CHECK").as_deref()!=Ok("1")
            || std::env::var_os("LABS_BENCH_ROOT").map(PathBuf::from).as_ref()!=Some(&cwd)
            || std::fs::read_dir(cwd).map_err(err)?.next().is_some() {
            return Err("The offline benchmark requires its own empty directory.".into());
        }
    }
    let ui = Labs::new().map_err(err)?;
    let app = Rc::new(RefCell::new(App::new(&ui, &mode)?));
    macro_rules! callback{($f:ident,|$a:ident,$u:ident $(,$arg:ident)*|$body:block)=>{{
  let weak=ui.as_weak();let state=app.clone();ui.$f(move|$($arg),*|{if let Some($u)=weak.upgrade(){if let Ok(mut guard)=state.try_borrow_mut(){let $a=&mut *guard;$body}}});
 }}}
    callback!(on_configure, |a, u, op, arg| {
        let v=a.configure(&u,op.as_str(),arg.as_str()).unwrap_or_else(|e|e);
        if !v.is_empty(){button_msg(&u,v);}
    });
    delay_input::bind(&ui, &app);
    callback!(on_session_cmd, |a, u, op, arg| {
        if !matches!(op.as_str(),"tick"|"sync-unlock-rows") {
            if let Err(e) = delay_input::flush(a, &u) {
                button_msg(&u, e);
                return;
            }
        }
        let v=a.session_cmd(&u,op.as_str(),arg.as_str()).unwrap_or_else(|e|e);
        a.refresh_session_art(&u);
        if !v.is_empty(){button_msg(&u,v);}
    });
    app.borrow().setup_workspace(&ui);
    app.borrow().update_setup(&ui);
    callback!(on_release_command, |a,u,op| {
        if let Err(message)=a.update_command(&u,&op){u.set_release_status(message.into());}
    });
    if ui.get_release_auto(){ui.invoke_release_command("startup".into());}
    callback!(on_legacy_cmd, |a,u,op,idx| {
        if let Err(e)=a.legacy_cmd(&u,&op,idx){u.set_legacy_status(e.into());}
    });
    callback!(on_companion, |a,u,op| { a.device_action(&u,op.as_str()); });
    callback!(on_poll_mirror, |a,u| { a.poll_watch_read(&u); });
    callback!(on_workspace, |a,u,op,idx| {
        let message=a.workspace(&u,&op,idx).unwrap_or_else(|e|e);
        if !message.is_empty(){button_msg(&u,message);}
    });
    callback!(on_classic, |a, u, op, arg| {
        let msg = a
            .classic(&u, op.as_str(), arg.as_str())
            .unwrap_or_else(|e| e);
        if (op!="watch-tick" && op!="poll-pairs") || !msg.is_empty(){button_msg(&u, msg);}
    });
    callback!(on_desk, |a, u, k, arg| {
        let v = a
            .desk_action(&u, k.as_str(), arg.as_str())
            .unwrap_or_else(|e| e);
        button_msg(&u, v);
    });
    callback!(on_tool, |a, u, k| {
        let v = a.tools(&u, &k).unwrap_or_else(|e| e);
        if k.as_str() == "track" {
            a.update_panel();
        }
        if !v.is_empty() || !matches!(k.as_str(), "dispatch" | "gamerpic-tick") {
            button_msg(&u, v)
        }
    });
    callback!(on_queue, |a, u, id, remove| {
        if !remove {
            a.remember_view(&u);
        }
        if let Err(e) = a.queue_action(&u, id.as_str(), remove) {
            button_msg(&u, e)
        }
        a.update_panel();
    });
    callback!(on_navigate, |a, u, page| {
        a.remember_view(&u);
        a.hub.discard_pending_stats();
        u.set_detail(false);
        u.set_status("".into());
        let page=if page==0 && u.get_signed() && u.get_history_ready() {6}
                else if page==10 {0} else {page};
        u.set_page(page);
        u.set_query("".into());
        u.set_filter(0);
        if page == 3 {
            u.set_sort(1)
        } else if page == 0 || page==6 {
            u.set_sort(
                a.db.get("pref", "sort")
                    .parse::<i32>()
                    .unwrap_or(0)
                    .clamp(0, 6),
            )
        }
        a.refresh(&u, true);
        a.frost(&u);
    });
    callback!(on_refresh, |a, u| {
        let v = a.action(&u, "refresh").unwrap_or_else(|e| e);
        a.updated(&u);
        button_msg(&u, v)
    });
    callback!(on_change, |a, u| {
        let sort = u.get_sort().to_string();
        if matches!(u.get_page(),0|6) && a.db.get("pref", "sort") != sort {
            let _ = a.db.set("pref", "sort", &sort);
        }
        a.refresh(&u, true)
    });
    callback!(on_cover_scroll, |a, u| { a.visible(&u) });
    callback!(on_badge_move, |a, u| { a.queue_badges(&u) });
    callback!(on_mark, |a, u, id| {
        let on = !a.stars.contains(id.as_str());
        if a.db.set("star", &id, if on { "1" } else { "" }).is_ok() {
            if on {
                a.stars.insert(id.to_string());
            } else {
                a.stars.remove(id.as_str());
            }
            a.totals(&u);
            a.refresh(&u, false)
        } else {
            button_msg(&u, "Could not update favourites.")
        }
    });
    callback!(on_action, |a, u, k| {
        let v = a.action(&u, k.as_str()).unwrap_or_else(|e| e);
        if matches!(k.as_str(), "snapshot" | "pin" | "latest-library") {
            a.updated(&u);
        }
        button_msg(&u, v)
    });
    callback!(on_select_game, |a, u, id| {
        u.set_return_home(u.get_page()==7);
        if u.get_signed() && !a.qa && (matches!(u.get_page(),7|0)
            || (matches!(u.get_page(),1|2) && u.get_history_ready())) {
            if let Err(e)=a.open_session_game(&u,id.as_str()) { button_msg(&u,e); }
            return;
        }
        let rows = u.get_rows();
        let games = a.games(&u);
        let r = a
            .order
            .iter()
            .position(|&i| games.get(i).is_some_and(|g| g.id == id.as_str()))
            .and_then(|i| rows.row_data(i))
            .or_else(|| {
                games
                    .iter()
                    .find(|g| g.id == id.as_str())
                    .map(|g| entry(g, a.stars.contains(&g.id), a.images.get(&g.id)))
            });
        if let Some(r) = r {
            a.hub.collapsed_sections.clear();
            u.set_game(r);
            u.set_notes(a.db.get("note", &id).into());
            a.ask_selected_cover(&u);
            u.set_tracking(!a.db.get("tracker", &id).is_empty());
            u.set_report_names("".into());
            u.set_detail(true);
            u.set_status("".into());
            a.show(&u, if u.get_page() == 4 { 3 } else { 0 });a.frost(&u);
            if u.get_page() == 6 {
                a.load_selected_achievements(&u);
            }
        }
    });
    callback!(on_search_facts, |a, u| { a.filter_facts(&u) });
    callback!(on_show_tab, |a, u, t| { a.show(&u, t);a.frost(&u);a.refresh_session_art(&u); });
    callback!(on_local_stat, |a, u, op, idx, val| {
        if let Err(message)=a.local_stats_cmd(&u,op.as_str(),idx,val.as_str()){
            u.set_local_message(message.into());
        }
    });
    callback!(on_stat_cmd, |a, u, op, idx, val| {
        let msg = a
            .stat_cmd(&u, op.as_str(), idx, val.as_str())
            .unwrap_or_else(|e| e);
        if !msg.is_empty() {
            button_msg(&u, msg);
        }
    });
    let timer = slint::Timer::default();
    if mode=="--bench-empty" {
        ui.window().set_size(slint::LogicalSize::new(1440.,900.));
        ui.show().map_err(err)?;
        let weak=ui.as_weak();
        slint::invoke_from_event_loop(move||{
            let Some(u)=weak.upgrade() else{return};
            if u.get_signed() || u.get_rows().row_count()!=0 {let _=slint::quit_event_loop();return}
            let _=std::fs::File::create_new("ready.txt");
            slint::Timer::single_shot(Duration::from_secs(5),||{let _=slint::quit_event_loop();});
        }).map_err(err)?;
    } else if app.borrow().qa {
        qa::schedule(&ui, mode.clone(), app.clone())
    } else {
        if mode=="--game-session" {
            let id=std::env::args().nth(2).and_then(|v| v.parse::<u32>().ok()).filter(|v|*v!=0)
               .ok_or("Pass a positive numeric title ID to --game-session.")?;
            app.borrow_mut().sessions.initial_game=Some(id.to_string());
        }
        if mode.is_empty() || mode=="--game-session" {
            if let Err(e) = app.borrow_mut().reconnect(&ui) {
                button_msg(&ui, e);
            }
        }
        // Local display snapshots and the optional live history are separate.
        let weak = ui.as_weak();
        let state = app.clone();
        let stat =
            |p: &Option<PathBuf>| p.as_ref().and_then(|f| f.metadata().ok()?.modified().ok());
        let mut stamp = stat(&app.borrow().path);
        let mut watched = app.borrow().path.clone();
        timer.start(
            slint::TimerMode::Repeated,
            Duration::from_secs(10),
            move || {
                let Some(u) = weak.upgrade() else { return };
                if let Ok(mut a) = state.try_borrow_mut() {
                    a.check_expiry(&u);
                    a.tick_session(&u);
                    a.session_tick(&u);
                }
                if u.get_detail() || u.get_page() == 6 || u.get_mirror_open() {
                    return;
                }
                let Ok(mut a) = state.try_borrow_mut() else {
                    return;
                };
                if watched != a.path {
                    watched = a.path.clone();
                    stamp = stat(&watched);
                }
                if watched.is_none() {
                    watched = snapshots().into_iter().next()
                }
                if u.get_tools_open() && u.get_tools_tab()==0 && !u.get_signed() {
                    u.set_cache_summary(library_link::summary(&snapshots()).into());
                }
                let next = stat(&watched);
                if next.is_some() && next != stamp {
                    if let Some(Ok(list)) = watched.as_deref().map(load_file) {
                        a.lib = Rc::new(list);
                        a.path = watched.clone();
                        stamp = next;
                        a.totals(&u);
                        a.wall(&u);
                        a.refresh(&u, false);
                        a.updated(&u);
                    }
                }
            },
        );
    }
    if mode == "--check-local"
        && std::env::var("LABS_OFFLINE_CHECK").as_deref() == Ok("1")
        && local().ends_with("synthetic-profile")
    {
        qa::smoke(&ui)
    }
    let state = app.clone();
    let close_ui=ui.as_weak();
    ui.window().on_close_requested(move || {
        if let Ok(mut a) = state.try_borrow_mut() {
            if let Some(w)=close_ui.upgrade(){a.save_geometry(&w)}
            if let Some(panel) = a.desk.overlay.take() {
                let _ = panel.hide();
            }
            a.desk.key = None;
        }
        slint::CloseRequestResponse::HideWindow
    });
    ui.run().map_err(err)
}
#[test]
fn snapshot_roundtrip() {
    let mut sample = demo();
    sample[0].image = Some("omitted-url".into());
    let b = library_copy(&sample).unwrap();
    assert!(!String::from_utf8_lossy(&b).contains("omitted-url"));
    assert_eq!(checked(&b).unwrap().len(), sample.len());
}
fn main() {
    if let Err(e) = run() {
        if std::env::args().len() > 1 {
            eprintln!("{e}");
            std::process::exit(1)
        }
        rfd::MessageDialog::new()
            .set_title("Achievement Labs Native")
            .set_description(format!("Could not open the library. {e}"))
            .show();
    }
}
