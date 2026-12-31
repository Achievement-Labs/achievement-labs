use super::*;
fn rows(value: &str) -> Facts {
    vec![(
        "In the foothills".into(),
        "Achievement".into(),
        value.into(),
    )]
}
fn fixture() -> (Db, Setup, Watch, Instant) {
    let db = Db::open(None).unwrap();
    platform::setup(&db).unwrap();
    let g =
        platform::PlatformGame::parse(include_bytes!("../../../qa/platform-export.json")).unwrap();
    platform::put(&db, &g).unwrap();
    let setup = Setup {
        title: "77".to_string(),
        other: g.key(),
        ..Default::default()
    };
    let xbox = rows("Locked");
    db.set(
        "report",
        &setup.title,
        &serde_json::to_string(&xbox).unwrap(),
    )
    .unwrap();
    let now = Instant::now();
    let watch = Watch {
        identity: Default::default(),
        paused: false,
        owner: None,
        live_due: now,
        local_due: now,
        live_pending: false,
        job: None,
        last_version: None,
        left: Some(xbox_state(&xbox)),
        right: Some(platform_state(&g)),
        xbox,
        platform: g,
        failure: None,
    };
    (db, setup, watch, now)
}
#[test]
fn refresh_is_pair_specific_and_detects_both_sources_without_writes() {
    let (db, mut setup, mut w, now) = fixture();
    assert!(w.poll(&db, &mut setup, now, false).unwrap().is_none());
    db.set(
        "report",
        "other",
        &serde_json::to_string(&rows("Unlocked")).unwrap(),
    )
    .unwrap();
    assert!(w
        .poll(&db, &mut setup, now + LOCAL, false)
        .unwrap()
        .is_none());
    let mut new_game = w.platform.clone();
    new_game.achievements[1].unlocked = Some(true);
    platform::put(&db, &new_game).unwrap();
    db.set(
        "report",
        &setup.title,
        &serde_json::to_string(&rows("Achieved")).unwrap(),
    )
    .unwrap();
    let before = db.conn.total_changes();
    assert!(w
        .poll(&db, &mut setup, now + LOCAL + Duration::from_secs(2), false)
        .unwrap()
        .is_none());
    let changes = w
        .poll(&db, &mut setup, now + 2 * LOCAL, false)
        .unwrap()
        .unwrap();
    assert_eq!(changes.len(), 2);
    assert_eq!(changes.iter().filter(|e| matches_filter(0, e)).count(), 2);
    assert_eq!(
        changes.iter().find(|e| matches_filter(1, e)).unwrap().name,
        "In the foothills"
    );
    assert_eq!(
        changes.iter().find(|e| matches_filter(2, e)).unwrap().name,
        "After dusk"
    );
    assert!(changes.iter().all(|e| e.done));
    assert!(w
        .poll(&db, &mut setup, now + 3 * LOCAL, true)
        .unwrap()
        .is_none());
    assert_eq!(before, db.conn.total_changes());
    let monitor = Monitor {
        setup: setup.clone(),
        running: Some(w),
        ..Default::default()
    };
    assert!(monitor.view("other", &setup.other).is_none());
    assert!(monitor.view(&setup.title, "unpaired").is_none());
    assert!(monitor.view(&setup.title, &setup.other).is_some());
}
#[test]
fn background_refresh_recovers_from_a_partial_write_and_emits_only_one_change() {
    let (db, mut setup, mut w, now) = fixture();
    let folder = std::env::temp_dir().join(format!(
        "lab-worker-{}-{}",
        std::process::id(),
        rand::random::<u64>()
    ));
    fs::create_dir(&folder).unwrap();
    let p = folder.join("platform.json");
    setup.platform.path = Some(p.clone());
    w.right = None;
    let scan = |w: &mut Watch, s: &mut Setup, at: Instant| -> R<Vec<Change>> {
        assert!(w.poll(&db, s, at, false)?.is_none());
        assert!(w.job.is_some());
        let deadline = Instant::now() + Duration::from_secs(3);
        while w.job.is_some() {
            std::thread::sleep(Duration::from_millis(2));
            assert!(Instant::now() < deadline, "file reader stalled");
            if let Some(changes) = w.poll(&db, s, at, false)? {
                return Ok(changes);
            }
        }
        Ok(Vec::new())
    };
    let baseline = include_bytes!("../../../qa/platform-export.json");
    fs::write(&p, baseline).unwrap();
    assert!(scan(&mut w, &mut setup, now).unwrap().is_empty());
    let last = setup.platform.stamp.clone();
    assert!(last.is_some());
    fs::write(&p, b"{").unwrap();
    assert!(scan(&mut w, &mut setup, now + LOCAL).is_err());
    assert_eq!(setup.platform.stamp, last);
    assert_eq!(w.platform.achievements[1].unlocked, Some(false));
    let mut next = w.platform.clone();
    next.achievements[1].unlocked = Some(true);
    fs::write(&p, serde_json::to_vec(&next).unwrap()).unwrap();
    let events = scan(&mut w, &mut setup, now + 2 * LOCAL).unwrap();
    assert_eq!(events.len(), 1);
    assert!(events[0].done && events[0].name == "After dusk");
    assert!(scan(&mut w, &mut setup, now + 3 * LOCAL)
        .unwrap()
        .is_empty());
    assert_eq!(
        platform::get(&db, &setup.other).unwrap().achievements[1].unlocked,
        Some(false)
    );
    fs::remove_file(p).unwrap();
    fs::remove_dir(folder).unwrap();
}
#[test]
fn pauses_suppress_even_forced_reads_and_resume_from_last_good_state() {
    let (db, mut setup, mut w, now) = fixture();
    w.pause();
    db.set(
        "report",
        &setup.title,
        &serde_json::to_string(&rows("Earned")).unwrap(),
    )
    .unwrap();
    assert!(w
        .poll(&db, &mut setup, now + LOCAL, true)
        .unwrap()
        .is_none());
    assert_eq!(w.xbox, rows("Locked"));
    w.paused = false;
    let events = w.poll(&db, &mut setup, now + LOCAL, true).unwrap().unwrap();
    assert_eq!(events.len(), 1);
    assert!(events[0].done);
    assert!(w
        .poll(&db, &mut setup, now + 2 * LOCAL, true)
        .unwrap()
        .is_none());
}
#[test]
fn no_false_positive_on_first_read_missing_rows_unknown_states_or_ambiguous_names() {
    let mut state = None;
    let mut duplicate = rows("Locked");
    duplicate.extend(rows("Earned"));
    for input in [
        rows("Earned"),
        duplicate,
        rows("Locked"),
        rows("Unverified"),
        rows("Earned"),
        vec![],
        rows("Locked"),
    ] {
        assert!(update(&mut state, xbox_state(&input), "Xbox").is_empty());
    }
    let changes = update(&mut state, xbox_state(&rows("Earned")), "Xbox");
    assert_eq!(
        changes,
        vec![Change {
            side: "Xbox",
            name: "In the foothills".into(),
            done: true
        }]
    );
    assert!(matches_filter(1, &changes[0]) && !matches_filter(2, &changes[0]));
}
#[test]
fn remote_reads_require_opt_in_and_respect_cooldowns_and_pause() {
    let (_, _, mut w, now) = fixture();
    assert!(!w.live_allowed(now));
    w.owner = Some("preview".into());
    assert!(w.live_allowed(now));
    w.live_pending = true;
    assert!(!w.live_allowed(now + 2 * REMOTE));
    w.live_pending = false;
    w.live_due = now + REMOTE;
    assert!(!w.live_allowed(now + Duration::from_secs(119)));
    assert!(w.live_allowed(now + Duration::from_secs(120)));
    w.pause();
    assert!(!w.live_allowed(now + 3 * REMOTE));
}
#[test]
fn history_is_bounded_and_newest_first() {
    let mut state = Monitor::default();
    for i in 0..100 {
        state.entry(&format!("row {i}"), "mock")
    }
    assert_eq!(state.log.len(), LOG_LIMIT);
    assert_eq!(state.log[0].title.as_str(), "row 99");
}
