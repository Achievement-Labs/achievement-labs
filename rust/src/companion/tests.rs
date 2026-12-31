use super::*;
#[test]
fn offline_pairing_requires_review_then_consumes_one_reply() {
    let (mut app, ui, _) = crate::connect_ui_tests::stats_test_app();
    assert!(app.qa && app.mock);
    let id = ui.get_game().id.to_string();
    let facts: Facts = vec![
        ("First".into(), "Achievement".into(), "Locked".into()),
        ("Second".into(), "Achievement".into(), "Earned".into()),
    ];
    let original = serde_json::to_string(&facts).unwrap();
    app.db.set("report", &id, &original).unwrap();
    app.device_command(&ui, "open").unwrap();
    assert_eq!(ui.get_device_index(), 0);
    app.device_command(&ui, "save").unwrap();
    let code = reply(app.hub.companion.invitation.as_ref().unwrap(), &[0]);
    ui.set_device_reply(code.as_str().into());
    assert!(app.device_command(&ui, "paste").is_err());
    app.device_command(&ui, "reveal").unwrap();
    assert!(ui.get_device_code().size().width > 100);
    assert_eq!(ui.get_device_key().as_str().replace(' ', "").len(), 32);
    app.device_command(&ui, "hide").unwrap();
    assert!(ui.get_device_key().is_empty());
    app.device_command(&ui, "paste").unwrap();
    assert_eq!(ui.get_device_step(), 4);
    assert_eq!(
        ui.get_device_preview().row_data(0).unwrap().as_str(),
        "First"
    );
    assert!(records::goals(&app.db, &id).is_empty());
    app.device_command(&ui, "accept").unwrap();
    assert_eq!(records::goals(&app.db, &id)[0].0, "First");
    assert_eq!(app.db.get("report", &id), original);
    assert_eq!(ui.get_device_step(), 0);
    assert!(app.hub.companion.invitation.is_none());
    ui.set_device_reply(code.into());
    assert!(app.device_command(&ui, "paste").is_err());
    app.device_command(&ui, "save").unwrap();
    app.device_command(&ui, "reveal").unwrap();
    app.device_command(&ui, "close").unwrap();
    assert!(app.hub.companion.invitation.is_none() && !ui.get_device_open());
    assert!(ui.get_device_key().is_empty() && ui.get_device_reply().is_empty());
    assert_eq!(ui.get_device_code().size().width, 0);
}
fn sample() -> Invitation {
    let rows = vec![
        ("First".into(), "Achievement".into(), "Earned".into()),
        ("Second".into(), "Achievement".into(), "Locked".into()),
        ("Second".into(), "Achievement".into(), "Locked".into()),
        (
            "Third".into(),
            "Achievement".into(),
            "MYSTERY-ACCOUNT-STRING".into(),
        ),
        ("secret".into(), "Player statistic".into(), "private".into()),
    ];
    let report = Report::build("Sample <title>", &rows, Vec::new).unwrap();
    let mut i = Invitation::create("101".into(), report).unwrap();
    i.id = "00ABC12345".into();
    i.key = Zeroizing::new([0x3c; 16]);
    i
}
fn reply(i: &Invitation, picks: &[usize]) -> String {
    let mut p = serde_json::to_vec(&json!({"id":i.id,"picks":picks})).unwrap();
    let nonce = random().unwrap();
    i.cipher()
        .unwrap()
        .seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(format!("AL-goals-1/{}", i.id).as_bytes()),
            &mut p,
        )
        .unwrap();
    format!(
        "ALG1.{}.{}.{}",
        i.id,
        STANDARD.encode(nonce),
        STANDARD.encode(p)
    )
}
#[test]
fn page_contains_only_nonce_ciphertext_and_invitation_id() {
    let i = sample();
    assert_eq!(i.report.items.len(), 3);
    assert_eq!(i.report.items[2].1, None);
    let html = i.html().unwrap();
    assert!(
        !html.contains("<title>Sample")
            && !html.contains("Sample <title>")
            && !html.contains(&hex(&i.key[..]))
    );
    assert!(!html.contains("@@ID@@") && !html.contains("@@DATA@@"));
    let data = serde_json::to_string(&i.report).unwrap();
    assert!(
        !data.contains("MYSTERY-ACCOUNT-STRING")
            && !data.contains("secret")
            && !data.contains("private")
    );
    assert!(html.contains("connect-src 'none'") && html.contains("00ABC12345"));
    let code = i.html().unwrap();
    assert_ne!(code, html);
}
#[test]
fn accepts_a_real_browser_selection_for_the_synthetic_invitation() {
    let mut i = sample();
    i.revealed = true;
    let response = include_str!("../../qa/browser-reply.txt").trim();
    let picks = i.parse(response).unwrap();
    assert_eq!(picks, [1]);
    assert_eq!(i.report.items[picks[0]].0, "Second");
}
#[test]
fn paired_reply_is_one_way_and_device_scoped() {
    let mut i = sample();
    let text = reply(&i, &[1]);
    assert!(i.parse(&text).is_err());
    i.revealed = true;
    assert_eq!(i.parse(&text).unwrap(), [1]);
    assert!(i.parse(&text.replace("00ABC12345", "11ABC12345")).is_err());
    assert!(i.parse(&text[..text.len() - 4]).is_err());
    assert!(i.parse(&reply(&i, &[0])).is_err());
    assert!(i.parse(&reply(&i, &[1, 1])).is_err());
    assert!(i.parse(&reply(&i, &[10])).is_err());
    assert!(i.parse(&"x".repeat(100_000)).is_err());
    i.created -= WINDOW;
    assert!(i.parse(&text).is_err());
}
#[test]
fn independent_aes_gcm_response_adds_only_new_local_goals() {
    let mut i = sample();
    i.revealed = true;
    // A cross-runtime fixture generated using the Node AES-128-GCM library.
    let picks=i.parse("ALG1.00ABC12345.cXFxcXFxcXFxcXFx.T63KpexBqBkkRm+XlaoiaVWBROs31HaKOT7PoJos5UR0G2nYw8//Mj3v8D+OXyE=").unwrap();
    let db = Db::open(None).unwrap();
    records::set_goals(
        &db,
        "101",
        &vec![("Existing".into(), "private".into(), "Done".into())],
    )
    .unwrap();
    assert_eq!(i.add(&db, &picks).unwrap(), 1);
    assert_eq!(i.add(&db, &picks).unwrap(), 0);
    assert_eq!(records::goals(&db, "101")[0].2, "Done");
    assert_eq!(records::goals(&db, "101")[1].0, "Second");
    assert!(records::goals(&db, "102").is_empty());
    assert!(db.get("report", "101").is_empty());
    db.set("goals-v4", "101", "invalid").unwrap();
    assert!(i.add(&db, &picks).is_err());
    assert_eq!(db.get("goals-v4", "101"), "invalid");
}
#[test]
fn no_saved_achievements_falls_back_to_public_catalog_only() {
    let report = Report::build("Game", &vec![], || {
        vec![("Achievement".into(), "DLC 1".into(), "41".into())]
    })
    .unwrap();
    assert_eq!(report.items, [("Achievement".to_string(), None)]);
    assert!(Report::build("Empty", &vec![], Vec::new).is_err());
    assert!(Report::build("Too many", &vec![], || (0..5001)
        .map(|k| (k.to_string(), "".into(), "".into()))
        .collect())
    .is_err());
}
