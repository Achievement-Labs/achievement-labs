use crate::Labs;
use slint::{ComponentHandle, Model};
use std::{
    fs::File,
    io::Write,
    time::{Duration, Instant},
};
fn memory() -> (f64, f64) {
    unsafe {
        use windows_sys::Win32::System::{
            ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX},
            Threading::GetCurrentProcess,
        };
        let mut m: PROCESS_MEMORY_COUNTERS_EX = std::mem::zeroed();
        let size = std::mem::size_of_val(&m) as u32;
        m.cb = size;
        assert_ne!(
            GetProcessMemoryInfo(
                GetCurrentProcess(),
                (&mut m as *mut PROCESS_MEMORY_COUNTERS_EX).cast(),
                size
            ),
            0
        );
        (
            m.PrivateUsage as f64 / 1048576.,
            m.WorkingSetSize as f64 / 1048576.,
        )
    }
}
fn screen(ui: &Labs, name: &str) {
    let frame = ui.window().take_snapshot().unwrap();
    image::save_buffer(
        name,
        frame.as_bytes(),
        frame.width(),
        frame.height(),
        image::ColorType::Rgba8,
    )
    .unwrap()
}
include!("../qa/extra.rs");
fn run(ui: &Labs, mode: &str, app: &std::cell::RefCell<crate::App>) {
    if mode == "--long" {
        return extended(ui);
    }
    assert!(ui.get_has_backdrop());
    if mode == "--mock" {
        assert_eq!(ui.get_rows().row_count(), 8);
        screen(ui, "Library.png");
        assert_eq!(ui.get_brand_icons().row_count(), 6);
        for logo in ui.get_brand_icons().iter() {
            assert!(logo.size().width > 0)
        }
        ui.invoke_select_game("2043073184".into());
        ui.set_detail(false);
        ui.invoke_classic("reopen".into(), "".into());
        assert_eq!(ui.get_choice().as_str(), "2043073184");
        ui.invoke_navigate(7);
        screen(ui, "Home.png");
        if std::env::var("LABS_OFFLINE_CHECK").as_deref()==Ok("1") {
            crate::gamerpic::mock_views(ui,screen,app);
        }
        ui.invoke_navigate(8);
        screen(ui, "Tools.png");
        ui.invoke_navigate(9);
        screen(ui, "About.png");
        ui.invoke_classic("platform".into(), "4".into());
        assert_eq!(ui.get_desk_filter(), 4);
        assert_eq!(ui.get_desk_rows().row_count(), 1);
        ui.invoke_desk("close".into(), "".into());
        ui.invoke_navigate(0);
        ui.invoke_select_game("2030093255".into());
        assert!(ui.get_detail());
        assert_eq!(ui.get_facts().row_count(), 164);
        screen(ui, "Achievements.png");
        ui.invoke_classic("mirror".into(),"".into());
        assert!(ui.get_mirror_open());
        let pair=ui.get_mirror_games().iter().position(|g|!g.key.is_empty()).unwrap();
        ui.set_mirror_index(pair as i32);
        ui.invoke_classic("pair".into(),"".into());
        ui.invoke_classic("pin-pair".into(),"".into());
        assert!(ui.get_mirror_pinned());
        ui.invoke_classic("watch-options".into(),"".into());
        assert!(ui.get_watch_options());
        ui.set_watch_source(0);
        ui.invoke_classic("watch-start".into(),"".into());
        assert!(ui.get_watch_active() && !ui.get_watch_paused());
        ui.invoke_classic("watch-pause".into(),"".into());
        assert!(ui.get_watch_paused());
        ui.invoke_classic("watch-resume".into(),"".into());
        assert!(!ui.get_watch_paused() && ui.get_watch_history().row_count()>=3);
        screen(ui,"Mirror monitor.png");
        ui.invoke_classic("watch-stop".into(),"".into());
        assert!(!ui.get_watch_active());
        ui.set_watch_options(false);
        ui.set_mirror_mapping(true);
        assert!(ui.get_mirror_left().row_count()>0&&ui.get_mirror_right().row_count()>0);
        ui.set_left_index(0);ui.set_right_index(0);
        screen(ui,"Match names.png");
        ui.invoke_classic("map-save".into(),"".into());
        assert_eq!(ui.get_mirror_maps(),1);
        ui.invoke_classic("clear-pairs".into(),"".into());
        ui.invoke_classic("mirror".into(),"".into());
        assert!(ui.get_mirror_pinned());
        assert_eq!(ui.get_mirror_maps(),1);
        ui.invoke_classic("map-undo".into(),"".into());
        assert_eq!(ui.get_mirror_maps(),0);
        ui.invoke_classic("pin-pair".into(),"".into());
        assert!(!ui.get_mirror_pinned());
        ui.invoke_classic("clear-pairs".into(),"".into());
        let group = ui.get_pack_lines().row_data(0).unwrap().label;
        ui.invoke_classic("toggle-section".into(),group.clone());
        assert!(ui.get_pack_lines().row_data(0).unwrap().collapsed);
        let (_,csv)=crate::classic::detail_csv(ui);
        assert_eq!(csv.len()+1,ui.get_facts().row_count());
        assert!(csv.iter().all(|row|!row[1].is_empty()));
        assert!(ui.get_facts().row_count()<164);
        screen(ui,"Collapsed.png");
        ui.invoke_classic("toggle-section".into(),group);
        assert_eq!(ui.get_facts().row_count(),164);
        // Visual fixtures only. Do not invoke any account or achievement actions.
        let (page, facts, badges, states)=(ui.get_page(),ui.get_facts(),ui.get_badges(),ui.get_unlock_rows());
        ui.set_page(6);
        ui.set_facts(crate::model(facts.iter().enumerate().map(|(i,mut f)|{
            f.value=if i==2 {"Earned".into()}else{"Locked".into()};
            f.subtitle="Synthetic achievement for layout checks".into();
            f
        }).collect()));
        ui.set_badges(crate::model((0..164).map(|i|crate::Badge{
            target_key:format!("demo-{i}").into(),reward:"10 G".into(),number:(i+1).to_string().into(),
            ..Default::default()
        }).collect()));
        ui.set_unlock_rows(crate::model((0..164).map(|i|crate::UnlockRow{
            state:match i{1=>3,3=>1,_=>0},note:if i==1{"Try again".into()}else{"".into()},
            ..Default::default()
        }).collect()));
        screen(ui,"Actions.png");
        ui.set_page(page);
        ui.set_facts(facts);
        ui.set_badges(badges);
        ui.set_unlock_rows(states);
        ui.invoke_classic("mirror".into(), "".into());
        assert!(ui.get_mirror_open());
        assert_eq!(ui.get_mirror_rows().row_count(), 0);
        ui.set_mirror_index(1);
        ui.invoke_classic("pair".into(), "".into());
        assert!(ui.get_mirror_rows().row_count() >= 164);
        screen(ui, "Mirror.png");
        ui.set_mirror_diff(true);
        ui.invoke_classic("diff".into(), "".into());
        assert_eq!(ui.get_mirror_rows().row_count(), 0);
        ui.invoke_classic("clear-pairs".into(), "".into());
        assert!(!ui.get_mirror_open());
        let desk = |op: &str, arg: &str| ui.invoke_desk(op.into(), arg.into());
        ui.invoke_show_tab(4);
        assert!(ui.get_facts().row_count() >= 1);
        screen(ui, "Expansions.png");
        ui.invoke_show_tab(0);
        ui.invoke_tool("track".into());
        assert_eq!(ui.get_queue_rows().row_count(), 1);
        ui.invoke_tool("account".into());
        assert!(!ui.get_signed());
        assert!(ui.get_remember_login() && !ui.get_saved_login());
        screen(ui, "Account.png");
        ui.set_saved_login(true);
        screen(ui, "Reconnect.png");
        ui.invoke_tool("signout".into());
        assert!(!ui.get_saved_login() && !ui.get_signed());
        ui.set_status("".into());
        ui.invoke_tool("setup".into());
        assert!(ui.get_setup_open());
        screen(ui, "Registration.png");
        ui.set_setup_open(false);
        ui.set_tools_tab(3);
        screen(ui, "Tracker.png");
        ui.set_tools_tab(4);
        ui.invoke_tool("platforms".into());
        assert!(ui.get_insight_rows().row_count() > 1);
        screen(ui, "Progress.png");
        ui.invoke_tool("remaining".into());
        assert!(ui.get_insight_rows().row_count() > 0);
        ui.invoke_tool("audit".into());
        assert_eq!(ui.get_insight_mode(), 2);
        ui.set_tools_open(false);
        desk("pin-goal", "0");
        ui.invoke_show_tab(5);
        assert_eq!(ui.get_goal_items().row_count(), 1);
        ui.set_new_goal("Finish a race in the rain".into());
        desk("add", "");
        desk("up-goal", "1");
        desk("check-goal", "0");
        assert_eq!(
            ui.get_goal_items().row_data(0).unwrap().value.as_str(),
            "Done"
        );
        screen(ui, "Goals.png");
        desk("overlay", "");
        desk("overlay-goal", "1");
        assert_eq!(
            ui.get_goal_items().row_data(1).unwrap().value.as_str(),
            "Done"
        );
        desk("overlay", "");
        desk("page", "1");
        screen(ui, "Workspace.png");
        desk("page", "4");
        assert_eq!(ui.get_desk_rows().row_count(), 9);
        for expected in ["Favourites","Tracker","Checklists","Research notes","Game reports","Comparison history","Saved Stats","Stat definitions","Platform snapshots"] {
            assert!(ui.get_desk_rows().iter().any(|r| r.title==expected));
        }
        screen(ui, "Backup.png");
        desk("page", "3");
        screen(ui, "Combine.png");
        desk("page", "5");
        desk("color", "#88ACFF");
        desk("fill", "");
        assert!(ui.get_filled());
        screen(ui, "Appearance.png");
        desk("page", "0");
        desk("session", "");
        assert!(ui.get_session_active());
        screen(ui, "Session.png");
        desk("session", "");
        desk("page", "2");
        screen(ui, "Platforms.png");
        let game = ui
            .get_desk_rows()
            .row_data(0)
            .expect("sample platform game");
        desk("platform-game", &game.key);
        assert!(ui.get_platform_detail());
        assert_eq!(ui.get_desk_rows().row_count(), 3);
        screen(ui, "Platform details.png");
        assert!(ui.get_platform_previous());
        ui.set_platform_sort(2);
        desk("filter","");
        assert_eq!(ui.get_desk_rows().row_data(0).unwrap().title.as_str(),"After dusk");
        screen(ui,"Platform order.png");
        for (sort, first) in [(1,"A long way home"),(4,"In the foothills"),(6,"In the foothills"),(7,"In the foothills"),(8,"After dusk")] {
            ui.set_platform_sort(sort);
            desk("filter","");
            assert_eq!(ui.get_desk_rows().row_data(0).unwrap().title.as_str(),first);
        }
        ui.set_platform_sort(0);
        desk("platform-undo","");
        assert_eq!(ui.get_desk_rows().row_data(0).unwrap().key.as_str(),"1");
        desk("platform-undo","");
        assert!(ui.get_desk_rows().row_data(0).unwrap().key.is_empty());
        ui.set_desk_filter(3);
        desk("filter", "");
        assert_eq!(ui.get_desk_rows().row_count(), 1);
        assert_eq!(
            ui.get_desk_rows().row_data(0).unwrap().title.as_str(),
            "After dusk"
        );
        desk("close", "");
        ui.invoke_show_tab(0);
        ui.set_tools_tab(3);
        ui.invoke_queue("2030093255".into(), true);
        assert_eq!(ui.get_queue_rows().row_count(), 0);
        ui.set_tools_open(false);
        ui.set_fact_query("zzzzzzzzz".into());
        ui.invoke_search_facts();
        assert_eq!(ui.get_facts().row_count(), 0);
        ui.invoke_show_tab(1);
        screen(ui, "Game.png");
        ui.set_local_name("Session distance".into());
        ui.set_local_value("12".into());
        ui.set_adding_local(true);
        screen(ui,"Add stat.png");
        ui.invoke_local_stat("add".into(),0,"".into());
        let row=ui.get_stat_rows().iter().find(|r|r.name=="Session distance").unwrap();
        ui.invoke_local_stat("edit".into(),row.index,"13".into());
        assert_eq!(ui.get_local_dirty(),1);
        ui.invoke_local_stat("all".into(),0,"".into());
        ui.invoke_show_tab(0);
        ui.invoke_show_tab(1);
        assert!(ui.get_stat_rows().iter().any(|r|r.name=="Session distance" && r.current_value=="13"));
        screen(ui,"Saved stats.png");
        let page=ui.get_page();
        ui.set_page(6);
        ui.invoke_show_tab(1);
        assert!(ui.get_stats_status().starts_with("Offline preview"));
        screen(ui,"Stats preview.png");
        ui.invoke_workspace("stat-data".into(),0);
        assert!(ui.get_stat_inspector()&&ui.get_stat_report().contains("readSummary"));
        screen(ui,"Stat results.png");
        ui.invoke_workspace("stat-sources".into(),0);
        assert!(ui.get_stat_inspector() && ui.get_stat_report().contains("beforeMerge"));
        ui.invoke_workspace("stat-data".into(),0);
        ui.set_stat_inspector(false);
        let original=ui.get_game();
        let sample=crate::Game{id:"1622132960".into(),name:"Dead Cells".into(),..Default::default()};
        ui.set_game(crate::entry(&sample,false,None));
        ui.invoke_show_tab(1);
        assert!(ui.get_stat_rows().iter().any(|r|r.name=="EnemyKilledCount"));
        screen(ui,"Stat definitions.png");
        ui.invoke_workspace("stat-defs".into(),0);
        assert!(ui.get_definition_view() && ui.get_stat_report().contains("EnemyKilledCount"));
        screen(ui,"Definition details.png");
        ui.invoke_workspace("stat-data".into(),0);
        assert!(!ui.get_definition_view() && ui.get_stat_report().contains("readSummary"));
        ui.set_stat_inspector(false);
        ui.set_game(original);
        ui.set_page(page);
        ui.invoke_show_tab(3);
        ui.set_notes("QA note".into());
        ui.invoke_action("save".into());
        ui.set_detail(false);
        ui.invoke_navigate(4);
        assert_eq!(ui.get_rows().row_count(), 1);
        ui.invoke_navigate(1);
        assert_eq!(ui.get_rows().row_count(), 2);
        ui.invoke_mark("2030093255".into());
        assert_eq!(ui.get_rows().row_count(), 1);
        ui.invoke_navigate(2);
        desk("back", "");
        assert_eq!(ui.get_page(), 1);
        desk("forward", "");
        assert_eq!(ui.get_page(), 2);
        assert_eq!(ui.get_rows().row_count(), 1);
        ui.invoke_navigate(3);
        assert!(ui.get_rows().row_count() > 14000);
        let all=ui.get_rows().row_count();
        ui.invoke_workspace("platforms".into(),-2);
        assert_eq!(ui.get_rows().row_count(),0);
        ui.invoke_workspace("platforms".into(),0);
        ui.invoke_workspace("platforms".into(),1);
        ui.set_only_totals(true);ui.set_only_defined(true);ui.invoke_change();
        assert!(ui.get_rows().row_count()>0&&ui.get_rows().row_count()<all);
        ui.set_choose_platforms(true);
        screen(ui,"Title filters.png");
        ui.set_choose_platforms(false);
        ui.set_only_totals(false);ui.set_only_defined(false);
        ui.invoke_workspace("platforms".into(),-1);
        assert_eq!(ui.get_rows().row_count(),all);
        ui.set_filter(24);
        ui.invoke_change();
        assert_eq!(
            ui.get_filters().row_data(24).unwrap().as_str(),
            "With definitions"
        );
        assert!(ui.get_rows().row_count() > 0);
        ui.set_filter(0);
        ui.set_query("Forza".into());
        ui.invoke_change();
        assert!(ui.get_rows().row_count() > 5);
        ui.invoke_navigate(5);
        screen(ui, "Settings.png");
        ui.set_settings_tab(3);
        screen(ui,"Updates.png");
        ui.set_settings_tab(1);
        screen(ui, "Catalog updates.png");
        ui.invoke_companion("open".into());
        ui.set_device_query("2030093255".into());
        ui.invoke_companion("search".into());
        ui.invoke_companion("save".into());
        assert_eq!(ui.get_device_step(),1);
        screen(ui,"Pairing.png");
        ui.invoke_companion("close".into());
        assert_eq!(ui.get_device_step(),0);
        ui.set_settings_tab(3);
        screen(ui, "Data.png");
        ui.set_settings_tab(0);
        ui.invoke_action("compact".into());
        assert!(ui.get_compact());
        ui.invoke_action("compact".into());
        ui.invoke_tool("qa-history".into());
        assert_eq!(ui.get_page(), 6);
        ui.invoke_select_game("2030093255".into());
        ui.invoke_tool("qa-read".into());
        assert_eq!(ui.get_facts().row_count(), 2);
        ui.set_progress_filter(1);
        ui.invoke_search_facts();
        assert_eq!(ui.get_facts().row_count(), 1);
        ui.set_progress_filter(2);
        ui.invoke_search_facts();
        assert_eq!(ui.get_facts().row_count(), 1);
        ui.invoke_tool("qa-presence".into());
        assert!(ui.get_presence_ready());
        ui.invoke_tool("active-game".into());
        assert_eq!(ui.get_game().id.as_str(), "2030093255");
        ui.invoke_tool("qa-scan".into());
        assert_eq!(ui.get_game().percent, 100);
        ui.invoke_tool("signout".into());
        assert!(!ui.get_presence_ready());
        assert!(!ui.get_signed() && !ui.get_history_ready() && !ui.get_detail());
        assert_eq!(ui.get_facts().row_count(), 0);
        assert_eq!(ui.get_page(), 0);
        ui.set_status("".into());
        ui.invoke_tool("account".into());
        ui.set_tools_tab(1);
        ui.set_product("9NKX70BBCDRN".into());
        ui.invoke_tool("qa-store".into());
        assert!(!ui.get_store_rows().row_count().eq(&0));
        screen(ui, "Store.png");
        ui.set_tools_tab(5);
        ui.set_player_label("Example".into());
        ui.set_player_rows(crate::model(vec![crate::desk::line("Sample game","PC","1","2 / 4    ·    40 G")]));
        screen(ui,"Players.png");
        ui.set_player_rows(crate::model(vec![]));
        ui.set_tools_open(false);
        ui.invoke_navigate(0);
        ui.set_filter(4);ui.invoke_change();ui.set_backup_open(true);
        screen(ui,"Backups.png");
        ui.set_backup_open(false);ui.set_filter(0);ui.invoke_change();
        for (i,name) in [(3,"GFWL.png"),(6,"Windows 8.png"),(4,"Xbox 360.png")] {
            ui.invoke_legacy_cmd("open".into(),i);
            assert!(ui.get_legacy_open());
            screen(ui,name);
            ui.invoke_legacy_cmd("close".into(),0);
            assert!(!ui.get_legacy_open());
        }
        assert_eq!(ui.get_rows().row_count(), 8);
    } else {
        let mut csv = File::create("frames.csv").unwrap();
        writeln!(csv,"mode,scene,cycle,action,step,render_ms,private_MiB,ws_MiB,count,width,height,art,offset").unwrap();
        let f = ui.window().take_snapshot().unwrap();
        assert_eq!((f.width(), f.height()), (1610, 912));
        drop(f);
        assert_eq!(ui.get_rows().row_count(), 1476);
        for cycle in 0..4 {
            for (kind, values) in [
                (
                    "scroll",
                    vec![
                        84, 168, 252, 336, 420, 504, 588, 672, 756, 840, 756, 672, 588, 504, 420,
                        336, 252, 168, 84, 0,
                    ],
                ),
                ("jump", vec![2100, 6300, 12600, 25200, 50400, 0]),
                ("filter", vec![0; 8]),
            ] {
                for (i, pos) in values.iter().enumerate() {
                    let t = Instant::now();
                    if kind == "filter" {
                        ui.set_query(["q", "qu", "quantu", "", "forza", "", "halo", ""][i].into());
                        ui.invoke_change()
                    } else {
                        ui.set_scroll(-(*pos as f32))
                    }
                    let frame = ui.window().take_snapshot().unwrap();
                    let elapsed = t.elapsed().as_secs_f64() * 1000.;
                    let (private, ws) = memory();
                    let count = ui.get_rows().row_count();
                    assert_eq!(frame.width(), 1610);
                    if kind != "filter" {
                        assert!(
                            (ui.get_scroll() + *pos as f32).abs() < 2.,
                            "scroll mismatch {} vs {}",
                            ui.get_scroll(),
                            pos
                        )
                    }
                    writeln!(csv,"Native,game,{cycle},{kind},{},{elapsed:.3},{private:.3},{ws:.3},{count},1610,912,True,{}",i+1,-ui.get_scroll()).unwrap();
                    std::hint::black_box(frame);
                }
            }
        }
    }
}
#[path = "qa_art.rs"]
mod qa_art;
#[path = "qa_mirror.rs"]
mod qa_mirror;
pub fn schedule(ui: &Labs, mode: String, app: std::rc::Rc<std::cell::RefCell<crate::App>>) {
    let size = if mode == "--mock" {
        if std::env::var("LABS_NARROW").is_ok() {
            (1080, 685)
        } else {
            (1440u32, 900u32)
        }
    } else {
        (1610, 912)
    };
    ui.window()
        .set_size(slint::PhysicalSize::new(size.0, size.1));
    let weak = ui.as_weak();
    slint::Timer::single_shot(Duration::from_millis(920), move || {
        if let Some(ui) = weak.upgrade() {
            run(&ui, &mode, &app);
            if mode=="--mock" { qa_mirror::check(&ui,&app); }
            if mode=="--mock" && std::env::var("LABS_ART_CHECK").as_deref()==Ok("1") {
                qa_art::start(&ui,&mut app.borrow_mut());
                return;
            }
            if mode!="--long" {
                std::fs::write("done.txt", "ok").unwrap();
            }
        }
        let _ = slint::quit_event_loop();
    });
}
pub fn smoke(ui: &Labs) {
    let weak = ui.as_weak();
    slint::Timer::single_shot(Duration::from_secs(2), move || {
        let u = weak.upgrade().unwrap();
        let m = u.get_rows();
        assert_eq!(m.row_count(), 300);
        u.invoke_tool("account".into());
        assert!(u.get_cache_summary().contains("AchievementLabs-Rust-1310"));
        u.invoke_action("latest-library".into());
        assert!(!u.get_tools_open() && !u.get_signed());
        assert_eq!(u.get_rows().row_count(),300);
        assert!(m.row_data(0).unwrap().has_art, "missing cached cover");
        let id = m.row_data(0).unwrap().id;
        u.invoke_mark(id.clone());
        u.invoke_select_game(id);
        u.invoke_show_tab(3);
        u.set_notes("Synthetic note".into());
        u.invoke_action("save".into());
        u.set_detail(false);
        u.invoke_navigate(1);
        assert_eq!(u.get_rows().row_count(), 1);
        u.invoke_navigate(0);
        u.invoke_desk("session".into(), "".into());
        assert!(u.get_session_active());
        u.set_scroll(-9800.);
        std::fs::write("start.txt", "ok").unwrap();
    });
    let weak = ui.as_weak();
    slint::Timer::single_shot(Duration::from_secs(6), move || {
        let u = weak.upgrade().unwrap();
        let m = u.get_rows();
        let count = (0..m.row_count())
            .filter(|i| m.row_data(*i).unwrap().has_art)
            .count();
        assert!(
            count >= 5 && count <= 45,
            "unexpected cache {count} offset {} count {}",
            u.get_scroll(),
            m.row_count()
        );
        assert!(m.row_data(140).unwrap().has_art);
        std::fs::write("visible.txt", count.to_string()).unwrap();
    });
    let weak = ui.as_weak();
    slint::Timer::single_shot(Duration::from_secs(13), move || {
        let u = weak.upgrade().unwrap();
        assert_eq!(u.get_rows().row_count(), 301, "snapshot update");
        u.invoke_desk("page".into(), "0".into());
        assert_eq!(u.get_desk_rows().row_count(), 1);
        assert!(u.get_desk_summary().contains("1 changed"));
        u.invoke_desk("close".into(), "".into());
        u.invoke_action("pin".into());
        assert!(u.get_pinned());
        u.invoke_refresh();
        assert_eq!(u.get_rows().row_count(), 301);
        u.invoke_action("pin".into());
        assert!(!u.get_pinned());
        u.invoke_navigate(4);
        assert_eq!(u.get_rows().row_count(), 1);
        std::fs::write("done.txt", "ok").unwrap();
        let _ = slint::quit_event_loop();
    });
}
