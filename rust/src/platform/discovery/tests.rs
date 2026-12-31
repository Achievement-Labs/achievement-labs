//! Tests use only in-memory databases and disposable manifests.
use super::*;

fn db() -> Db {
    let db = Db::open(None).unwrap();
    setup(&db).unwrap();
    db
}
fn game(account: &str) -> PlatformGame {
    PlatformGame::parse(&serde_json::to_vec(&json!({
        "schemaVersion":1,"platform":"Steam","gameId":"44",
        "title":"First game","accountId":account,"catalogComplete":true,
        "achievements":[
            {"id":"a","name":"Early","description":"Start","globalPercent":5.0,"unlocked":false},
            {"id":"b","name":"Late","description":"Finish","unlocked":false},
            {"id":"c","name":"Complete","description":"Earned","unlocked":true}
        ]
    })).unwrap()).unwrap()
}
#[test]
fn discovery_preserves_snapshots_and_accountless_definitions() {
    let db = db();
    let user = game("private");
    let mut catalog = user.clone();
    catalog.account_id = None;
    for badge in &mut catalog.achievements {
        badge.unlocked = None;
    }
    put(&db, &catalog).unwrap();
    put(&db, &user).unwrap();
    let mut scan = Candidates::default();
    scan.add(listing("Steam", "44", "Wrong name"));
    scan.add(listing("Epic", "g-58", "An installed game"));
    scan.add(listing("Epic", "g-58", "Duplicate"));
    scan.save(&db).unwrap();
    assert_eq!(get(&db, &catalog.key()).unwrap().achievements.len(), 3);
    assert_eq!(get(&db, &user.key()).unwrap().state(), "1 / 3");
    assert_eq!(games(&db, "", 0).unwrap().len(), 3);
    assert_eq!(games(&db, "g-58", 3).unwrap()[0].0, "An installed game");
    assert_eq!(games(&db, "44", 1).unwrap().len(), 2);
    assert_eq!(snapshots(&db).unwrap().len(), 2);
    let mut refresh = Candidates::default();
    refresh.add(listing("Epic", "g-58", "Updated game"));
    refresh.save(&db).unwrap();
    assert_eq!(games(&db, "g-58", 3).unwrap()[0].0, "Updated game");
    assert!(Candidates::default().save(&db).is_err());
    assert_eq!(games(&db, "g-58", 3).unwrap()[0].2, "Detected");
}
#[test]
fn platform_plan_and_csv_filters_preserve_accounts_order_and_privacy() {
    let db = db();
    let g = game("private");
    put(&db, &g).unwrap();
    assert!(g.toggle_plan(&db, "c").is_err());
    assert!(g.toggle_plan(&db, "missing").is_err());
    g.toggle_plan(&db, "b").unwrap();
    g.toggle_plan(&db, "a").unwrap();
    let copy = get(&db, &g.key()).unwrap();
    let plan = copy.plan(&db);
    assert_eq!(plan, ["b", "a"]);
    assert!(game("other").plan(&db).is_empty());
    let rows = copy.desk_rows(5, "", &plan);
    assert_eq!(rows[0].key.as_str(), "b");
    assert_eq!(rows[1].key.as_str(), "a");
    assert!(copy.desk_rows(1, "", &plan)[0].key.is_empty());
    let csv = csv_rows(&copy, 3, "start", &plan);
    assert_eq!(csv.len(), 1);
    assert_eq!(csv[0][3], "a");
    assert_eq!(csv[0][9], "2");
    assert!(csv[0].iter().all(|v| !v.contains("private")));
    let mut refreshed = copy.clone();
    refreshed.achievements[1].unlocked = Some(true);
    put(&db, &refreshed).unwrap();
    assert_eq!(refreshed.plan(&db), ["a"]);
    remove(&db, &refreshed).unwrap();
    assert!(g.plan(&db).is_empty());
    assert!(get(&db, &g.key()).is_err());
}
#[test]
fn steam_reference_uses_only_same_game_locked_ids_in_date_order() {
    let db = db();
    let mut local = game("private");
    local.achievements.push(Badge {
        id: "unknown".into(),
        name: "Other".into(),
        ..Default::default()
    });
    let mut other = game("source");
    for a in &mut other.achievements {
        a.unlocked = Some(true);
    }
    other.achievements[0].unlock_time = Some("2024-08-03T01:00:00Z".into());
    other.achievements[1].unlock_time = Some("2024-07-03T01:00:00Z".into());
    other.achievements.push(Badge {
        id: "unknown".into(),
        name: "Other".into(),
        unlocked: Some(true),
        ..Default::default()
    });
    assert_eq!(local.append_reference(&db, &other).unwrap(), 2);
    assert_eq!(local.plan(&db), ["b", "a"]);
    assert!(local.append_reference(&db, &other).is_err());
    assert_eq!(db.get(PLAN, &local.key()), r#"["b","a"]"#);
    local.toggle_plan(&db, "b").unwrap();
    other.game_id = "99".into();
    assert!(local.append_reference(&db, &other).is_err());
    assert_eq!(local.plan(&db), ["a"]);
    other.game_id = "44".into();
    other.platform = "Epic".into();
    assert!(local.append_reference(&db, &other).is_err());
    assert_eq!(local.plan(&db), ["a"]);
    other.platform = "Steam".into();
    assert_eq!(local.append_reference(&db, &other).unwrap(), 1);
    assert_eq!(local.plan(&db), ["a", "b"]);
}
#[test]
fn public_installation_fields_only() {
    let item = json!({"DisplayName":"Sample","AppName":"app","CatalogItemId":"catalog","LaunchExecutable":"never","InstallLocation":"never","Other":"never"});
    let game = epic(&item).unwrap();
    assert_eq!(game.game_id, "catalog");
    assert_eq!(game.platform, "Epic");
    assert!(!serde_json::to_string(&game).unwrap().contains("never"));
    assert!(
        epic(&json!({"DisplayName":"Partial","AppName":"app","bIsIncompleteInstall":true}))
            .is_none()
    );
    assert!(gog(&json!({"gameId":"bad","name":"GOG"})).is_none());
    assert_eq!(
        gog(&json!({"gameId":"12345","name":"GOG"}))
            .unwrap()
            .game_id,
        "12345"
    );
    assert!(listing("EA", "44", "Multi\nline").is_none());
}
#[test]
fn registry_mapping_uses_installer_metadata() {
    let read = |kind: &str, key: &str, pairs: &[(&str, &str)]| {
        reg_game(kind, key, |field| {
            pairs
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(field))
                .map(|(_, v)| v.to_string())
        })
    };
    assert_eq!(
        read("Ubisoft", "Uplay Install 321", &[("Name", "Test")])
            .unwrap()
            .game_id,
        "321"
    );
    assert_eq!(
        read("GOG", "42", &[("gameName", "GOG sample")])
            .unwrap()
            .title,
        "GOG sample"
    );
    assert_eq!(
        read(
            "EA-uninstall",
            "entry",
            &[
                ("Publisher", "Electronic Arts"),
                ("DisplayName", "EA sample"),
                ("OfferId", "O-17")
            ]
        )
        .unwrap()
        .game_id,
        "O-17"
    );
    assert!(read(
        "EA-uninstall",
        "entry",
        &[("Publisher", "Other"), ("DisplayName", "Not a game")]
    )
    .is_none());
    assert!(read("EA", "entry", &[("DisplayName", "EA app")]).is_none());
}
#[test]
#[cfg(windows)]
fn steam_paths_reject_shares_device_paths_and_traversal() {
    let vdf = br#"
        "path" "D:\\Library"
        "2" "C:\\Games"
        "path" "\\\\server\\share"
        "path" "\\\\?\\C:\\device"
        "9" "99998877"
        "path" "C:\\Games\\..\\Windows"
        "path" "C:\\Games:secret"
    "#;
    assert_eq!(
        valve_paths(vdf),
        [PathBuf::from(r"D:\Library"), PathBuf::from(r"C:\Games")]
    );
}
#[test]
fn portable_folder_scan_uses_only_supported_manifests() {
    let tmp = std::env::temp_dir().join(format!(
        "labs-platform-test-{}-{}",
        std::process::id(),
        rand::random::<u64>()
    ));
    fs::create_dir(&tmp).unwrap();
    let files = [
        (
            "appmanifest_4.acf",
            "\"appid\" \"4\"\n\"name\" \"Steam Game\"",
        ),
        (
            "test.item",
            r#"{"AppName":"epic-key","DisplayName":"Epic game"}"#,
        ),
        ("goggame-9.info", r#"{"gameId":"9","name":"GOG game"}"#),
        ("bad.item", "truncated"),
        ("ignore.txt", "ignore"),
    ];
    for (name, data) in files {
        fs::write(tmp.join(name), data).unwrap();
    }
    let db = db();
    let scan = Scan::start(Some(tmp.clone())).unwrap();
    let result = scan.0.recv_timeout(Duration::from_secs(8)).unwrap();
    for (name, _) in files {
        fs::remove_file(tmp.join(name)).unwrap();
    }
    fs::remove_dir(&tmp).unwrap();
    assert_eq!(result.skipped, 1);
    assert_eq!(result.games.len(), 3);
    result.save(&db).unwrap();
    assert_eq!(games(&db, "", 0).unwrap().len(), 3);
}
