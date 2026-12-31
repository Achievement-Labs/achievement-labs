//! Exercise the real Slint hit target without a native window, account or network.
use super::Labs;
use slint::{
    platform::{
        software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
        Platform, PointerEventButton, WindowAdapter, WindowEvent,
    },
    ComponentHandle, LogicalPosition, LogicalSize, PlatformError,
};
use std::{cell::RefCell, rc::Rc};

struct Headless;
impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }
}

#[test]
fn connect_xbox_click_uses_current_session_state() {
    // No application startup, database, or real tool handlers are installed here.
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    let ui = Labs::new().unwrap();
    let actions = Rc::new(RefCell::new(Vec::new()));
    let record = actions.clone();
    ui.on_tool(move |action| record.borrow_mut().push(action.to_string()));

    for width in [1080.0, 1440.0] {
        ui.window().set_size(LogicalSize::new(width, 800.0));
        // Centre of the Connect Xbox / Xbox account button in both layouts.
        let position = LogicalPosition::new(width - 236.0, 37.0);
        let button = PointerEventButton::Left;
        for (signed, saved, busy, expected) in [
            (false, false, false, Some("connect-windows")),
            (false, false, true, None),
            (false, true, true, None),
            (false, true, false, Some("retry-login")),
            (true, false, false, Some("account")),
            (true, true, false, Some("account")),
        ] {
            ui.set_signed(signed);
            ui.set_saved_login(saved);
            ui.set_job_busy(busy);
            actions.borrow_mut().clear();
            ui.window()
                .dispatch_event(WindowEvent::PointerPressed { position, button });
            ui.window()
                .dispatch_event(WindowEvent::PointerReleased { position, button });
            assert_eq!(
                actions.borrow().as_slice(),
                expected.into_iter().collect::<Vec<_>>().as_slice(),
                "width={width}, signed={signed}, saved={saved}, busy={busy}"
            );
        }
    }
}

// Smoke-test the actual Slint layout using synthetic data, an in-memory DB and no sign-in.
#[test]
fn game_session_controls_queue_and_dlc_are_navigable() {
    use super::*;
    use slint::platform::software_renderer::*;
    struct Capture(Rc<MinimalSoftwareWindow>);
    impl Platform for Capture {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
            Ok(self.0.clone())
        }
    }
    let win = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Capture(win.clone()))).unwrap();
    let ui = Labs::new().unwrap();
    let actions = Rc::new(RefCell::new(Vec::new()));
    let record = actions.clone();
    ui.on_session_cmd(move |op, key| {
        if op != "tick" {
            record.borrow_mut().push((op.to_string(), key.to_string()))
        }
    });
    let click = |x, y| {
        let position = LogicalPosition::new(x, y);
        let button = PointerEventButton::Left;
        ui.window()
            .dispatch_event(WindowEvent::PointerPressed { position, button });
        ui.window()
            .dispatch_event(WindowEvent::PointerReleased { position, button });
    };
    let id = String::from("1115757811");
    let g = Game {
        id: id.clone(),
        name: "Alien: Isolation".into(),
        devices: vec!["XboxOne".into(), "XboxSeries".into()],
        score: 525,
        completed: 24,
        total: 50,
        progress_known: true,
        platform: "Xbox One".into(),
        ..Game::default()
    };
    let mut a = App {
        controls: Default::default(),
        sessions: Default::default(),
        desk: Default::default(),
        hub: Default::default(),
        db: Db::open(None).unwrap(),
        root: Default::default(),
        lib: Default::default(),
        catalog: Default::default(),
        pairs: vec![],
        picker: Default::default(),
        stars: Default::default(),
        notes: Default::default(),
        path: None,
        covers: None,
        images: Default::default(),
        bench: None,
        last_start: 0,
        facts: vec![],
        order: vec![],
        mock: true,
        qa: true,
    };
    ui.set_brand_icons(model(vec![Image::default(); 6]));
    ui.set_page(6);
    ui.set_signed(true);
    ui.set_history_ready(true);
    ui.set_xbox_label("Xbox connected · Sample".into());
    ui.set_game(entry(&g, false, None));
    ui.set_detail(true);
    a.hub.titles = vec![g.clone()];
    ui.set_rows(model(vec![entry(&g, false, None)]));
    let names = [
        "Survivor",
        "The Taken",
        "Archivist",
        "Out of Reach",
        "Mercy or Prudence?",
        "Mind Your Step",
        "Voices of Sevastopol",
    ];
    let raw: Facts = names
        .iter()
        .map(|n| {
            (
                n.to_string(),
                "25 G   ·   Sample achievement description".into(),
                "Locked".into(),
            )
        })
        .collect();
    a.hub.reports.insert((id.clone(), 0), raw.clone());
    a.hub.awards.insert(
        id.clone(),
        [13, 16, 17, 19, 31, 32, 39]
            .iter()
            .map(|v| xbox::AwardInfo {
                id: v.to_string(),
                points: 25,
                reward: "25 G".into(),
                caption: "Rare · 2.45% of players".into(),
                ..Default::default()
            })
            .collect(),
    );
    a.init_controls(&ui).unwrap();
    assert_eq!(ui.get_switches().row_count(), 22);
    let download = ui.get_switches().row_data(21).unwrap();
    assert_eq!(download.key, "dlc-online");
    assert!(!download.checked);
    a.configure(&ui, "toggle", "privacy").unwrap();
    a.configure(&ui, "test", "").unwrap();
    assert!(!ui.get_notice().contains("ready"));
    a.configure(&ui, "toggle", "privacy").unwrap();
    assert!(ui.get_notice().is_empty());
    ui.set_glass_input("#132744".into());
    ui.set_blur_amount(23.);
    a.configure(&ui, "save", "").unwrap();
    a.init_controls(&ui).unwrap();
    assert_eq!(ui.get_blur_amount(), 23.);
    assert_eq!(ui.get_glass_input(), "#132744");
    ui.set_icon_input("bad".into());
    assert!(a.configure(&ui, "save", "").is_err());
    a.init_controls(&ui).unwrap();
    assert_ne!(ui.get_icon_input(), "bad");
    a.session_read(&ui, &id, true);
    a.session_view(&ui);
    a.session_minutes(
        &ui,
        &id,
        &vec![("MinutesPlayed".into(), "".into(), "244".into())],
    );
    assert_eq!(ui.get_recorded(), "4 h 04 min");
    assert_eq!(
        ui.get_score_text(),
        "525 G",
        "A partial response must not be used as a maximum."
    );
    for op in ["build", "all", "timer", "timer", "timer"] {
        a.session_cmd(&ui, op, "").unwrap();
    }
    assert_eq!(ui.get_plan_rows().row_count(), 7);
    assert_eq!(ui.get_saved_queues().row_count(), 2);
    assert!(ui.get_game_running());
    let first = ui.get_plan_rows().row_data(0).unwrap().key;
    a.session_cmd(&ui, "plus", &first).unwrap();
    a.session_cmd(&ui, "reload", "").unwrap();
    assert_eq!(ui.get_plan_rows().row_data(0).unwrap().delay, "20 min");
    ui.show().unwrap();
    let draw = |w: u32, h: u32, stage: &str| {
        let mut pixels = vec![slint::Rgb8Pixel::default(); (w * h) as usize];
        win.request_redraw();
        win.draw_if_needed(|r| {
            r.render(&mut pixels, w as usize);
        });
        if std::env::var("LABS_SESSION_RENDER").as_deref() == Ok("1") {
            let rgb: Vec<u8> = pixels.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
            image::save_buffer(
                format!("qa/session-{stage}-{w}.png"),
                &rgb,
                w,
                h,
                image::ColorType::Rgb8,
            )
            .unwrap();
        }
    };
    for (w, h, pad) in [(1080, 685, 214.), (1440, 900, 249.)] {
        ui.window().set_size(LogicalSize::new(w as f32, h as f32));
        draw(w, h, "page");
        ui.set_queue_options(true);
        draw(w, h, "options");
        ui.set_queue_options(false);
        actions.borrow_mut().clear();
        click(
            pad + 153.,
            124. + (h as f32 * 0.254).clamp(205., 247.) + 53.,
        );
        assert_eq!(
            actions.borrow().last().map(|x| x.0.as_str()),
            Some("build"),
            "queue tab {w}"
        );
        actions.borrow_mut().clear();
        click(pad + 51., 111. + (h as f32 * 0.254).clamp(205., 247.) - 65.);
        assert_eq!(
            actions.borrow().last().map(|x| x.0.as_str()),
            Some("timer"),
            "timer {w}"
        );
        a.show_live(&ui, 0);
        assert_eq!(ui.get_badges().row_data(0).unwrap().mapping, 1);
        assert!(!ui.get_pack_lines().row_data(0).unwrap().label.is_empty());
        draw(w, h, "list");
        actions.borrow_mut().clear();
        click(
            w as f32 - (pad - (if w == 1080 { 196. } else { 220. })) - 232.,
            410.,
        );
        assert_eq!(
            actions.borrow().last().map(|x| x.0.as_str()),
            Some("from-list"),
            "queue from row {w}"
        );
        ui.set_detail(false);
        draw(w, h, "library");
        ui.set_page(5);
        for i in 0..8 {
            ui.set_settings_tab(i);
            draw(w, h, &format!("settings{i}"));
        }
        ui.set_page(6);
        ui.set_detail(true);
        a.session_view(&ui);
    }
    a.session_read(&ui, &id, false);
    assert!(ui.get_read_failed());
    a.hub.reports.get_mut(&(id.clone(), 0)).unwrap()[0].2 = "Earned".into();
    a.session_read(&ui, &id, true);
    assert!(!ui.get_read_failed());
    assert!(ui.get_gained().contains("+25 G"));
    a.session_cmd(&ui, "completed", "").unwrap();
    assert_eq!(ui.get_plan_rows().row_count(), 6);
    a.session_cmd(&ui, "end", "").unwrap();
    assert!(!ui.get_game_active());
    ui.set_game(entry(
        &Game {
            id: "42".into(),
            ..Default::default()
        },
        false,
        None,
    ));
    a.session_view(&ui);
    assert_eq!(ui.get_plan_rows().row_count(), 0);
    ui.set_game(entry(&g, false, None));
    a.session_view(&ui);
    assert_eq!(ui.get_plan_rows().row_count(), 6);
    let key = ui.get_plan_rows().row_data(0).unwrap().key;
    a.session_cmd(&ui, "edit", &key).unwrap();
    assert!(ui.get_editing());
    ui.set_delay_text("30:00:00".into());
    assert!(a.session_cmd(&ui, "apply", "").is_err());
    ui.set_delay_text("00:02:13".into());
    a.session_cmd(&ui, "apply", "").unwrap();
    a.session_cmd(&ui, "reload", "").unwrap();
    assert_eq!(ui.get_plan_rows().row_data(0).unwrap().delay, "00:02:13");
    a.session_cmd(&ui, "faster", "").unwrap();
    a.session_cmd(&ui, "run", "").unwrap();
    assert!(ui.get_planning() && !ui.get_plan_paused());
    assert!(a.session_cmd(&ui, "remove", &key).is_err());
    a.read_issue(&ui, &id, "HTTP (503)");
    a.session_cmd(&ui, "tick", "").unwrap();
    assert!(ui.get_plan_paused());
    assert!(ui.get_retry_note().contains("Retry 1/2"));
    a.session_read(&ui, &id, true);
    assert!(ui.get_retry_note().is_empty());
    a.session_cmd(&ui, "run", "").unwrap();
    assert!(!ui.get_plan_paused());
    a.session_cmd(&ui, "halt", "").unwrap();
    a.session_cmd(&ui, "select", "").unwrap();
    a.session_cmd(&ui, "pick", &key).unwrap();
    assert_eq!(ui.get_remove_count(), 1);
    a.session_cmd(&ui, "drop", "").unwrap();
    assert_eq!(ui.get_plan_rows().row_count(), 5);
    a.show_live(&ui, 0);
    a.session_cmd(&ui, "from-list", &key).unwrap();
    assert_eq!(ui.get_plan_rows().row_count(), 6);
    // Bottom status toast auto-dismisses after its timeout without needing a click or navigation.
    let now = std::time::Instant::now();
    crate::button_msg(&ui, "Event token ready");
    assert_eq!(ui.get_status().as_str(), "Event token ready");
    crate::expire_status(&ui, now + std::time::Duration::from_secs(2));
    assert_eq!(ui.get_status().as_str(), "Event token ready");
    crate::expire_status(&ui, now + std::time::Duration::from_secs(6));
    assert!(ui.get_status().is_empty());

    // Longer messages stay slightly longer (8s) before auto-dismissing.
    let long = "X".repeat(100);
    crate::button_msg(&ui, long.as_str());
    crate::expire_status(&ui, std::time::Instant::now() + std::time::Duration::from_secs(6));
    assert_eq!(ui.get_status().as_str(), long.as_str());
    crate::expire_status(&ui, std::time::Instant::now() + std::time::Duration::from_secs(9));
    assert!(ui.get_status().is_empty());


    ui.hide().unwrap();
}

// Offline section checks. Appended to src/connect_ui_tests.rs.
#[test]
fn collapse_preserves_group_identity_counts_and_filtered_offsets() {
    use super::*;
    let row = |a: &str, b: &str, c: &str| (a.to_string(), b.to_string(), c.to_string());
    let defs = vec![
        row("First", "", "1"),
        row("Night", "Chapter 1", "2"),
        row("Morning", "Chapter 1", "3"),
        row("Last", "Chapter 10", "4"),
        row("Second", "Base game", "5"),
    ];
    let facts = vec![
        row("Last", "", "Locked"),
        row("Morning", "", "Earned"),
        row("First", "", "Earned"),
        row("Second", "", "Locked"),
        row("Night", "", "Locked"),
    ];
    let layout = sections::Layout::new(&facts, &defs, &[]);
    let collapsed = HashSet::from(["Chapter 1".to_string(), "Base game".to_string()]);
    for rich in [false, true] {
        let (slots, hdr) = layout.headers_collapsible(&facts, &layout.order, rich, &collapsed);
        assert_eq!(slots, [None, None, Some(0)]);
        assert_eq!(hdr.iter().map(|h| h.offset).collect::<Vec<_>>(), [0,34,68]);
        assert_eq!(hdr[0].label,"Base game");
        assert_eq!(hdr[1].label,"Chapter 1");
        assert_eq!(hdr[2].label,"Chapter 10");
        assert!(hdr[0].header_only && hdr[1].collapsed && !hdr[2].collapsed);
        let (locked, h) = layout.headers_collapsible(&facts, &[4,0], rich, &collapsed);
        assert_eq!(locked, [None, Some(0)]);
        assert_eq!(h[0].label,"Chapter 1");
        assert!(h[0].summary.contains("1 earned") && h[0].summary.contains("/   2"));
        assert!(h[0].summary.contains("1 shown"));
        assert_eq!(h[1].offset,34);
        let (empty, h) = layout.headers_collapsible(&facts, &[], rich, &collapsed);
        assert!(empty.is_empty() && h.is_empty());
        let (restored, h) = layout.headers_collapsible(&facts, &layout.order, rich, &HashSet::new());
        assert_eq!(restored, [Some(2), Some(3), Some(1), Some(4), Some(0)]);
        assert_eq!(h[1].label,"");
        assert_eq!(h[2].offset, if rich {210} else {162});
        assert!(h.iter().all(|line| !line.collapsed && !line.header_only));
    }
}

#[test]
fn real_section_header_clicks_collapse_and_reopen_independently() {
    use super::*;
    use slint::platform::software_renderer::*;
    struct Capture(Rc<MinimalSoftwareWindow>);
    impl Platform for Capture {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
            Ok(self.0.clone())
        }
    }
    let win = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Capture(win.clone()))).unwrap();
    let ui = Labs::new().unwrap();
    let g = Game { id:"2030093255".into(), name:"Sample".into(), ..Default::default() };
    let mut facts = packs(&g.id);
    for (_,_,id) in &mut facts { *id = format!("#{id}"); }
    let original = facts.len();
    assert!(original > 2);
    let mut app = App {
        controls: Default::default(), sessions: Default::default(), desk: Default::default(),
        hub: Default::default(), db: Db::open(None).unwrap(), root: Default::default(),
        lib: Rc::new(vec![g.clone()]), catalog: Default::default(), pairs: vec![],
        picker: Default::default(),
        stars: Default::default(), notes: Default::default(), path: None, covers: None,
        images: Default::default(), bench: None, last_start: 0, facts,
        order: vec![], mock: true, qa: true,
    };
    ui.set_brand_icons(model(vec![Image::default(); 6]));
    ui.set_page(0);
    ui.set_tab(0);
    ui.set_game(entry(&g,false,None));
    ui.set_detail(true);
    let pending = Rc::new(RefCell::new(Vec::new()));
    let record = pending.clone();
    ui.on_classic(move |cmd, arg| record.borrow_mut().push((cmd.to_string(),arg.to_string())));
    ui.show().unwrap();
    for (w,h) in [(1080u32,685u32),(1440,900)] {
        ui.window().set_size(LogicalSize::new(w as f32,h as f32));
        app.filter_facts(&ui);
        let line = |index| ui.get_pack_lines().row_data(index).unwrap();
        let click = |app:&mut App, index:usize| {
            let item = line(index);
            let mut px = vec![slint::Rgb8Pixel::default(); (w*h) as usize];
            win.request_redraw();
            win.draw_if_needed(|r| { r.render(&mut px,w as usize); });
            let position = LogicalPosition::new(w as f32*0.55, 352. + item.offset as f32 + 17.);
            let button = PointerEventButton::Left;
            ui.window().dispatch_event(WindowEvent::PointerPressed {position,button});
            ui.window().dispatch_event(WindowEvent::PointerReleased {position,button});
            let events=std::mem::take(&mut *pending.borrow_mut());
            assert_eq!(events, vec![("toggle-section".to_string(),item.label.to_string())], "width {w}");
            app.classic(&ui, &events[0].0, &events[0].1).unwrap();
        };
        assert_eq!(line(0).label,"Base game");
        let titles:Vec<_> = ui.get_facts().iter().map(|r| r.title).collect();
        assert_eq!(titles.len(),original);
        click(&mut app,0);
        assert!(line(0).header_only && line(0).collapsed);
        assert_eq!(line(1).offset,34);
        let expansion = line(1).label;
        assert!(!expansion.is_empty() && expansion!="Base game");
        let after_base = ui.get_facts().row_count();
        assert!(after_base < original);
        click(&mut app,1);
        assert!(line(0).collapsed && line(1).collapsed);
        assert_eq!(line(1).label,expansion);
        ui.set_fact_query(expansion.clone());
        app.filter_facts(&ui);
        assert!(ui.get_pack_lines().iter().any(|r| r.label==expansion && r.collapsed));
        ui.set_fact_query("".into());
        app.filter_facts(&ui);
        assert!(line(0).collapsed && line(1).collapsed);
        click(&mut app,1);
        assert_eq!(ui.get_facts().row_count(),after_base);
        assert!(line(0).collapsed && !line(1).collapsed);
        click(&mut app,0);
        assert_eq!(ui.get_facts().iter().map(|r| r.title).collect::<Vec<_>>(),titles);
        assert!(app.hub.collapsed_sections.is_empty());
    }
    ui.hide().unwrap();
}

pub(crate) fn stats_test_app() -> (super::App, Labs, Rc<MinimalSoftwareWindow>) {
    use super::*;
    struct Capture(Rc<MinimalSoftwareWindow>);
    impl Platform for Capture {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
            Ok(self.0.clone())
        }
    }
    let win = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Capture(win.clone()))).unwrap();
    let ui = Labs::new().unwrap();
    let g = Game { id:"1622132960".into(), name:"Dead Cells".into(), ..Default::default() };
    let mut app = App {
        controls: Default::default(), sessions: Default::default(), desk: Default::default(),
        hub: Default::default(), db: Db::open(None).unwrap(), root: Default::default(),
        lib: Rc::new(vec![g.clone()]), catalog: Default::default(), pairs: vec![],
        picker: Default::default(),
        stars: Default::default(), notes: Default::default(), path: None, covers: None,
        images: Default::default(), bench: None, last_start: 0, facts: vec![],
        order: vec![], mock: true, qa: true,
    };
    ui.set_brand_icons(model(vec![Image::default(); 6]));
    ui.set_page(0);
    ui.set_tab(0);
    ui.set_game(entry(&g,false,None));
    ui.set_choice(g.id.as_str().into());
    ui.set_detail(true);
    app.show(&ui,0);
    (app,ui,win)
}

#[test]
fn connected_stats_csv_never_exports_previous_tab_or_unsaved_drafts(){
    use super::*;
    let (_app,ui,_)=stats_test_app();
    ui.set_page(6);
    ui.set_tab(1);
    ui.set_facts(model(vec![Fact{ title:"previous achievement".into(),..Default::default()}]));
    ui.set_stat_rows(model(vec![StatEditRow{name:"Steps".into(),current_value:"41".into(),new_value:"71".into(),source:"Fixture".into(),..Default::default()}]));
    let (name,rows)=classic::detail_csv(&ui);
    assert_eq!(name,"Game statistics.csv");
    assert_eq!(rows.len(),1);
    assert_eq!(rows[0][1..],["Steps","Fixture","41"]);
    ui.set_stat_rows(model(vec![]));
    assert!(classic::detail_csv(&ui).1.is_empty());
}

#[test]
fn saved_stats_import_filter_and_batch_validation_are_isolated() {
    use super::*;
    let (mut app,ui,_)=stats_test_app();
    let id=ui.get_game().id.to_string();
    let facts:Facts=vec![("First".into(),"Player statistic".into(),"10".into()),
        ("Steps".into(),"Player statistic".into(),"7".into())];
    let report=serde_json::to_string(&facts).unwrap();
    app.db.set("report",&id,&report).unwrap();
    app.show(&ui,1);
    assert!(ui.get_stat_rows().iter().any(|r| r.name=="EnemyKilledCount"));
    app.local_stats_cmd(&ui,"edit",0,"22").unwrap();
    ui.set_fact_query("step".into());
    app.filter_facts(&ui);
    let steps=ui.get_stat_rows().row_data(0).unwrap();
    assert_eq!(steps.index,1);
    assert_eq!(steps.current_value,"7");
    app.local_stats_cmd(&ui,"edit",steps.index,"4.25").unwrap();
    assert_eq!(ui.get_local_dirty(),2);
    assert!(app.local_stats_cmd(&ui,"all",0,"").unwrap_err().contains("Steps"));
    assert!(app.db.get("local-stat-values-v1",&id).is_empty());
    app.local_stats_cmd(&ui,"edit",steps.index,"40").unwrap();
    app.local_stats_cmd(&ui,"all",0,"").unwrap();
    assert_eq!(ui.get_local_dirty(),0);
    app.hub.local_stats=Default::default();
    app.show(&ui,1);
    let rows=ui.get_stat_rows();
    assert_eq!(rows.row_data(0).unwrap().current_value,"22");
    assert_eq!(rows.row_data(1).unwrap().current_value,"40");
    assert_eq!(app.db.get("report",&id),report);
    assert!(app.db.get("local-stat-values-v1","other-game").is_empty());
    ui.set_page(6);
    assert!(app.local_stats_cmd(&ui,"save",0,"27").is_err());
}

#[test]
fn local_stats_handle_missing_definitions_duplicates_and_corrupt_overrides(){
    use super::*;
    let (mut app,ui,_)=stats_test_app();
    let g=Game{id:"999919199".into(), name:"Offline sample".into(),..Default::default()};
    app.lib=Rc::new(vec![g.clone()]);
    ui.set_game(entry(&g,false,None));
    app.show(&ui,1);
    assert_eq!(ui.get_local_stat_count(),0);
    ui.set_local_name("Wins".into());
    ui.set_local_value("12".into());
    app.local_stats_cmd(&ui,"add",0,"").unwrap();
    assert_eq!(ui.get_local_stat_count(),1);
    ui.set_local_name("wins".into());
    ui.set_local_value("22".into());
    assert!(app.local_stats_cmd(&ui,"add",0,"").is_err());
    app.db.set("local-stat-values-v1",&g.id,"bad data").unwrap();
    app.show(&ui,1);
    assert!(!ui.get_local_error().is_empty());
    assert!(app.local_stats_cmd(&ui,"add",0,"").is_err());
    assert_eq!(app.db.get("local-stat-values-v1",&g.id),"bad data");
}


#[test]
fn saved_stats_click_type_save_and_reopen_uses_local_callbacks_only() {
    use super::*;
    let (a, ui, win) = stats_test_app();
    let app = Rc::new(RefCell::new(a));
    let calls = Rc::new(RefCell::new(Vec::new()));
    let record = calls.clone();
    let shared = app.clone();
    let weak = ui.as_weak();
    ui.on_local_stat(move |op, index, value| {
        record.borrow_mut().push((op.to_string(), index, value.to_string()));
        shared.borrow_mut().local_stats_cmd(&weak.upgrade().unwrap(),op.as_str(),index,value.as_str()).unwrap();
    });
    let shared = app.clone();
    let weak = ui.as_weak();
    ui.on_show_tab(move |tab| shared.borrow_mut().show(&weak.upgrade().unwrap(), tab));
    ui.on_stat_cmd(|_,_,_| panic!("Local editing must not dispatch live commands"));
    ui.window().set_size(LogicalSize::new(1080.,685.));
    ui.show().unwrap();
    let draw = || {
        let mut pixels = vec![slint::Rgb8Pixel::default(); 1080*685];
        win.request_redraw();
        win.draw_if_needed(|r| { r.render(&mut pixels,1080); });
    };
    let click = |x,y| {
        draw();
        let position = LogicalPosition::new(x,y);
        let button = PointerEventButton::Left;
        ui.window().dispatch_event(WindowEvent::PointerPressed {position,button});
        ui.window().dispatch_event(WindowEvent::PointerReleased {position,button});
    };
    click(393.,249.); // Stats tab
    assert_eq!(ui.get_tab(),1);
    let name = "EnemyKilledCount";
    assert!(ui.get_stat_rows().iter().any(|r| r.name==name && r.editable));
    ui.set_fact_query(name.into());
    app.borrow_mut().filter_facts(&ui);
    let first = ui.get_stat_rows().row_data(0).unwrap();
    assert_eq!(first.name,name);
    assert!(first.new_value.is_empty());
    click(900.,406.); // First visible value field
    for ch in ["4","2"] {
        ui.window().dispatch_event(WindowEvent::KeyPressed { text: ch.into() });
        ui.window().dispatch_event(WindowEvent::KeyReleased { text: ch.into() });
    }
    assert_eq!(ui.get_local_dirty(),1);
    click(1007.,406.); // Save this row
    assert_eq!(*calls.borrow(),vec![
        ("edit".to_string(),first.index,"4".to_string()),
        ("edit".to_string(),first.index,"42".to_string()),
        ("save".to_string(),first.index,"42".to_string()),
    ]);
    assert_eq!(ui.get_local_dirty(),0);
    app.borrow_mut().hub.local_stats = Default::default();
    click(271.,249.); // Achievements
    assert_eq!(ui.get_tab(),0);
    click(393.,249.);
    assert!(ui.get_stat_rows().iter().any(|r| r.name==name && r.current_value=="42"));
    assert_eq!(calls.borrow().len(),3);
    click(834.,327.); // Add a new local stat
    assert!(ui.get_adding_local());
    ui.set_local_name("Session steps".into());
    ui.set_local_value("5".into());
    click(982.,370.);
    assert!(!ui.get_adding_local());
    assert!(ui.get_stat_rows().iter().any(|r|r.name=="Session steps" && r.current_value=="5"));
    assert_eq!(calls.borrow()[3].0,"add");
    ui.hide().unwrap();
}

