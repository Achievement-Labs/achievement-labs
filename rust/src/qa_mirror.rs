//! Run actual Mirror callbacks with disposable fixtures in --mock.
use super::screen;
use crate::*;
pub(super) fn check(ui: &Labs, app: &Rc<RefCell<App>>) {
    assert!(app.borrow().mock && app.borrow().qa && !ui.get_signed());
    let saved = ui.get_game();
    let mut game = saved.clone();
    game.id = "39393939".into();
    game.title = "Summit trail".into();
    let id = game.id.clone();
    ui.set_game(game);
    let load = |a: Vec<String>, b: Vec<String>, scope: &str| {
        let target:Vec<_>=b.iter().enumerate().map(|(i,name)|
            json!({"id":(900-i).to_string(),"name":name,"description":"","unlocked":i%2==0})
        ).collect();
        let data = json!({"schemaVersion":1,"platform":"GOG","accountId":"fixture","gameId":"trail","title":"Summit trail","achievements":target});
        let other = platform::PlatformGame::parse(&serde_json::to_vec(&data).unwrap()).unwrap();
        let source = data::ParsedReport {
            ids: (0..a.len()).map(|i| (700 - i).to_string()).collect(),
            rows: a
                .into_iter()
                .map(|s| (s, "Achievement".to_string(), "Locked".to_string()))
                .collect(),
            scope: scope.repeat(64),
        };
        let state = app.borrow();
        state.db.import_report(&id, &source).unwrap();
        platform::put(&state.db, &other).unwrap();
        other.key()
    };
    let command = |op: &str| ui.invoke_classic(op.into(), "".into());
    let duplicates = |scope: &str| {
        load(
            vec!["First light".into(), "First light!".into(), "???".into()],
            vec![
                "First light".into(),
                "First light".into(),
                "A new morning".into(),
            ],
            scope,
        )
    };
    let key = duplicates("a");
    ui.set_mirror_names(model(vec!["GOG   ·   Summit trail".into()]));
    ui.set_mirror_games(model(vec![desk::line(
        "Summit trail",
        "GOG",
        key.as_str(),
        "",
    )]));
    ui.set_mirror_index(0);
    ui.set_mirror_query("".into());
    ui.set_mirror_diff(false);
    ui.set_mirror_extras(false);
    ui.set_mirror_open(true);
    ui.set_mirror_mapping(true);
    command("pair");
    assert_eq!(ui.get_mirror_rows().row_count(), 3);
    assert_eq!(
        ui.get_mirror_rows()
            .iter()
            .filter(|r| r.value == "Suggested")
            .count(),
        2
    );
    assert_eq!(ui.get_mirror_extra_count(), 1);
    ui.set_mirror_extras(true);
    command("diff");
    assert_eq!(ui.get_mirror_rows().row_count(), 4);
    ui.set_mirror_extras(false);
    command("diff");
    command("suggest-pair");
    let choice = || {
        let l = ui
            .get_mirror_left()
            .row_data(ui.get_left_index() as usize)
            .unwrap();
        let r = ui
            .get_mirror_right()
            .row_data(ui.get_right_index() as usize)
            .unwrap();
        (l.to_string(), r.to_string())
    };
    assert!(choice().0.ends_with("#700") && choice().1.ends_with("#900"));
    screen(ui, "Duplicate suggestions.png");
    command("suggest-pair");
    assert!(choice().0.ends_with("#699") && choice().1.ends_with("#900"));
    assert_eq!(ui.get_mirror_maps(), 0);
    // A replacement may look identical. Stale choices must never be saved.
    assert_eq!(duplicates("b"), key);
    command("map-save");
    assert_eq!(ui.get_mirror_maps(), 0);
    assert_eq!(ui.get_left_index(), -1);
    command("suggest-pair");
    command("map-save");
    assert_eq!(ui.get_mirror_maps(), 1);
    command("suggest-pair");
    assert!(choice().0.ends_with("#699") && choice().1.ends_with("#900"));
    command("map-save");
    assert_eq!(ui.get_mirror_maps(), 2);
    command("map-undo");
    command("map-undo");
    assert_eq!(ui.get_mirror_maps(), 0);
    assert_eq!(
        load(
            (0..64).map(|i| format!("Summit {i:02}")).collect(),
            (0..64).rev().map(|i| format!("Summits {i:02}")).collect(),
            "c"
        ),
        key
    );
    command("pair");
    for i in 0..64 {
        command("suggest-pair");
        assert_eq!(
            choice(),
            (format!("Summit {i:02}"), format!("Summits {i:02}"))
        );
    }
    assert!(ui.get_mirror_hint().contains("64 of 64"));
    assert_eq!(
        ui.get_mirror_rows()
            .iter()
            .filter(|r| r.value == "Suggested")
            .count(),
        64
    );
    ui.set_mirror_diff(true);
    command("diff");
    assert_eq!(ui.get_mirror_rows().row_count(), 0);
    ui.set_mirror_diff(false);
    command("diff");
    screen(ui, "All suggestions.png");
    command("suggest-pair");
    assert!(ui.get_mirror_hint().contains("1 of 64"));
    assert_eq!(ui.get_mirror_maps(), 0);
    assert_eq!(ui.get_mirror_extra_count(), 0);
    // Exercise the real asynchronous path, including a comparison change
    // while a previous search is still pending.
    assert_eq!(
        load(
            (0..256).map(|i| format!("Ascent {i:03}")).collect(),
            (0..256).rev().map(|i| format!("Ascents {i:03}")).collect(),
            "d"
        ),
        key
    );
    command("pair");
    command("suggest-pair");
    assert!(ui.get_mirror_scanning());
    command("pair");
    assert!(!ui.get_mirror_scanning());
    assert_eq!(ui.get_left_index(), -1);
    command("suggest-pair");
    let start = Instant::now();
    while ui.get_mirror_scanning() {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "Background matcher stalled"
        );
        std::thread::sleep(Duration::from_millis(5));
        command("poll-pairs");
    }
    assert_eq!(choice(), ("Ascent 000".into(), "Ascents 000".into()));
    assert!(ui.get_mirror_hint().contains("1 of 256"));
    assert_eq!(
        ui.get_mirror_rows()
            .iter()
            .filter(|r| r.value == "Suggested")
            .count(),
        256
    );
    assert_eq!(ui.get_mirror_maps(), 0);
    command("clear-pairs");
    ui.set_game(saved);
    std::fs::write(
        "review-ok.txt",
        "64/64 plus wrap, duplicate IDs, scope change, Link and Undo passed. Background scan returned 256/256 after cancellation.",
    )
    .unwrap();
}
