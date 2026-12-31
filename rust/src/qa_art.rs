//! Exercise the real disk cache, worker, view models and renderer on a private mock profile.
use super::screen;
use crate::*;
use std::time::Instant;

pub(super) fn start(ui: &Labs, app: &mut App) {
    assert!(app.mock && app.qa && app.covers.is_none());
    let base = app.root.join("mock-art");
    std::fs::create_dir(&base).unwrap();
    let dir = base.join("covers");
    std::fs::create_dir(&dir).unwrap();
    let fixture = |id: &str, rgb| {
        let image = image::RgbImage::from_pixel(100, 100, image::Rgb(rgb));
        image.save(dir.join(format!("{id}.jpg"))).unwrap();
    };
    let game = Game {
        id: "2030093255".into(),
        name: "Artwork check".into(),
        ..Default::default()
    };
    let second = Game {
        id: "2043073184".into(),
        name: "Second game".into(),
        ..Default::default()
    };
    fixture(&game.id, [24, 157, 225]);
    fixture(&second.id, [145, 88, 205]);
    // A wide, two-colour local fixture cannot be mistaken for either cover.
    let wide = image::RgbImage::from_fn(1600, 900, |x, y| {
        image::Rgb([(24 + x / 8) as u8, (48 + y / 6) as u8, (215 - x / 10) as u8])
    });
    wide.save(dir.join(format!("wide-{}.jpg", game.id)))
        .unwrap();
    let defs = packs(&game.id);
    let list = [
        &defs[0],
        defs.iter()
            .find(|row| row.1.contains("Hot Wheels"))
            .unwrap(),
    ];
    let mut keys = vec![];
    let mut awards = vec![];
    app.facts.clear();
    for (i, (name, _, id)) in list.into_iter().enumerate() {
        let url = format!("https://store-images.s-microsoft.com/image/offline-test-{i}");
        let key = art::icon_key(&art::cover_url(&url).unwrap());
        fixture(
            &key,
            if i == 0 {
                [225, 142, 36]
            } else {
                [58, 191, 148]
            },
        );
        keys.push(key);
        awards.push(xbox::AwardInfo {
            id: id.clone(),
            image: Some(url),
            ..Default::default()
        });
        app.facts.push((
            name.clone(),
            "Offline artwork check".into(),
            "Locked".into(),
        ));
    }
    app.hub.awards.insert(game.id.clone(), awards);
    app.hub.collapsed_sections.clear();
    app.images.clear();
    app.lib = Rc::new(vec![game.clone(), second.clone()]);
    app.hub.titles = app.lib.as_ref().clone();
    app.order = vec![0, 1];
    app.last_start = 0;
    ui.set_rows(model(vec![
        entry(&game, false, None),
        entry(&second, false, None),
    ]));
    ui.set_hero(Entry::default());
    ui.set_game(entry(&game, false, None));
    ui.set_signed(false);
    ui.set_page(6);
    ui.set_scroll(0.);
    ui.set_detail(true);
    ui.set_tab(0);
    ui.set_fact_query("".into());
    ui.set_progress_filter(0);
    ui.set_explanation("Synthetic images loaded through the offline artwork cache.".into());
    app.filter_facts(ui);
    assert_eq!(ui.get_pack_lines().row_data(0).unwrap().label, "Base game");
    assert_eq!(ui.get_badges().row_count(), 2);
    assert!(ui.get_badges().iter().all(|b| !b.has_icon));
    // Exercise the real preference change without ever enabling the worker's HTTP client.
    app.covers = Some(art::Covers::start(ui, &base, false));
    ui.set_remote(true);
    app.action(ui, "covers").unwrap();
    assert!(!ui.get_remote());
    wait(ui, keys, 0, Instant::now());
}

fn wait(ui: &Labs, keys: Vec<String>, stage: u8, begin: Instant) {
    let weak = ui.as_weak();
    slint::Timer::single_shot(Duration::from_millis(32), move || {
        let ui = weak.upgrade().unwrap();
        let hidden = stage == 1;
        let badges = ui.get_badges();
        let ready = ui.get_game().has_art
            && ui.get_hero().has_art
            && ui.get_rows().row_count() == 2
            && ui.get_rows().iter().all(|r| r.has_art)
            && badges.row_count() == 2
            && badges.iter().enumerate().all(|(i, b)| {
                if hidden && i == 0 {
                    b.key.is_empty() && !b.has_icon
                } else {
                    b.key.as_str() == keys[i] && b.has_icon && b.icon.size().width > 0
                }
            });
        if !ready {
            assert!(
                begin.elapsed() < Duration::from_secs(8),
                "No cached images at stage {stage}"
            );
            return wait(&ui, keys, stage, begin);
        }
        let line = ui.get_pack_lines().row_data(0).unwrap();
        assert_eq!(line.header_only, hidden);
        screen(
            &ui,
            ["Art ready.png", "Art collapsed.png", "Art reopened.png"][stage as usize],
        );
        if stage < 2 {
            ui.invoke_classic("toggle-section".into(), line.label);
            wait(&ui, keys, stage + 1, Instant::now());
        } else {
            ui.set_detail(false);
            ui.set_page(0);
            screen(&ui, "Art library.png");
            ui.set_oled(false);
            ui.set_wall_mode(0);
            ui.set_page(6);
            ui.set_detail(true);
            ui.invoke_show_tab(6);
            assert_eq!(ui.get_tab(), 6);
            wait_for_banner(&ui, Instant::now());
        }
    });
}

fn wait_for_banner(ui: &Labs, begin: Instant) {
    let weak = ui.as_weak();
    slint::Timer::single_shot(Duration::from_millis(32), move || {
        let ui = weak.upgrade().unwrap();
        assert!(!ui.get_remote() && !ui.get_signed());
        if ui.get_session_art_id().is_empty() {
            assert!(
                begin.elapsed() < Duration::from_secs(8),
                "Session banner missing from offline cache"
            );
            return wait_for_banner(&ui, begin);
        }
        assert_eq!(ui.get_session_art_id(), ui.get_game().id);
        let size = ui.get_session_art().size();
        assert_eq!((size.width, size.height), (1600, 900));
        assert!(ui.get_game().has_art);
        screen(&ui, "Art session.png");
        ui.set_saved_queues_open(true);
        screen(&ui, "Multi-game.png");
        ui.set_saved_queues_open(false);
        // OLED must release the large image. Switching games while the first
        // banner is being re-read must not put that art on the second game.
        ui.set_oled(true);
        ui.invoke_session_cmd("tick".into(), "".into());
        assert!(ui.get_session_art_id().is_empty());
        ui.set_oled(false);
        ui.invoke_session_cmd("tick".into(), "".into());
        ui.set_game(ui.get_rows().row_data(1).unwrap());
        ui.invoke_show_tab(6);
        assert_eq!(ui.get_game().id, "2043073184");
        let weak = ui.as_weak();
        slint::Timer::single_shot(Duration::from_millis(350), move || {
            let ui = weak.upgrade().unwrap();
            assert!(
                ui.get_session_art_id().is_empty(),
                "Old banner leaked into another title"
            );
            assert!(ui.get_game().has_art && !ui.get_remote());
            std::fs::write("done.txt", "ok").unwrap();
            let _ = slint::quit_event_loop();
        });
    });
}
