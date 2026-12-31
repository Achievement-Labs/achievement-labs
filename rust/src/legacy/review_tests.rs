//! Synthetic public game/achievement records only. No account or real package.
use super::{
    gpd,
    review::{self, Award, GameView},
};
use serde_json::json;
use std::collections::HashSet;

#[test]
fn legacy_date_conversion_checks_day_changes_offsets_and_calendar() {
    for (input, expected) in [
        ("2024-01-01T00:15:00.123+01:30", "2023-12-31T22:45:00.123Z"),
        ("2024-02-29T23:59:59-05:00", "2024-03-01T04:59:59Z"),
        ("2024-01-02T03:04:05+01:00", "2024-01-02T02:04:05Z"),
    ] {
        assert_eq!(review::utc_date(input).as_deref(), Some(expected));
    }
    for invalid in [
        "2024-01-01T00:00:00+14:01",
        "2024-01-01T00:00:00+01:60",
        "2023-02-29T00:00:00Z",
        "2024-01-01T00:00:00",
        "0001-01-01T00:00:00Z",
    ] {
        assert_eq!(review::utc_date(invalid), None);
    }
    let doc = json!({"titleId":"124","achievements":[{"id":"11","name":"Date","timeUnlocked":"2024-01-01T00:00:00Z"}]});
    assert_eq!(
        review::report(&doc, "124").unwrap().awards[0].state,
        "Earned"
    );
}

#[test]
fn read_original_bulk_and_reject_wrong_game_or_duplicate_id() {
    let mut doc: serde_json::Value =
        serde_json::from_str(include_str!("../../qa/bulk-example.json")).unwrap();
    let game = review::report(&doc, "123").unwrap();
    assert_eq!(game.title, "Offline fixture");
    assert_eq!(game.awards[0].state, "Earned");
    assert_eq!(game.awards[0].name, "One");
    assert!(review::report(&doc, "456").is_err());
    let row = doc["Rows"][0].clone();
    doc["Rows"].as_array_mut().unwrap().push(row);
    assert!(review::report(&doc, "123").is_err());
}

#[test]
fn original_windows8_reference_dates_and_rejections() {
    let cases: Vec<serde_json::Value> =
        serde_json::from_str(include_str!("../../qa/csharp-dates.json")).unwrap();
    assert_eq!(cases.len(), 16);
    for (n, test) in cases.iter().enumerate() {
        let mut awards: Vec<_> = test["catalog"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| Award {
                id: a["id"].as_str().unwrap().into(),
                name: a["name"].as_str().unwrap().into(),
                points: a["points"].to_string(),
                reference: "retained".into(),
                ..Default::default()
            })
            .collect();
        let entries: Vec<_> = test["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| review::Reference {
                id: a["id"].as_str().unwrap().into(),
                name: a["name"].as_str().unwrap().into(),
                points: a["points"].as_u64().unwrap() as u32,
                date: review::date(a["seconds"].as_u64().unwrap_or_default(), 1700000000).unwrap(),
            })
            .collect();
        let response = review::compare(&mut awards, &entries, true);
        assert_eq!(response.is_ok(), test["accepted"], "Case {n}");
        if let Ok(count) = response {
            assert_eq!(count, test["result"].as_object().unwrap().len(), "Case {n}");
            for item in awards {
                let expected = test["result"][&item.id]
                    .as_u64()
                    .map(|t| review::stamp(t).unwrap())
                    .unwrap_or_default();
                assert_eq!(item.reference, expected, "Case {n} for {}", item.id);
            }
        } else {
            assert!(awards.iter().all(|a| a.reference == "retained"));
        }
    }
}

const PAGE: &str = r#"
    <script><li class="earned" data-award-id="5">ignored</li></script>
    <li class="locked" data-award-id="9">ignored</li>
    <li class="award earned" data-award-id="1" data-points="15" data-earned="1704067200">
    <div class="award-title"><a href="unused">Été &amp; <b>hiver</b> &#x2606;</a></div>
    </li>
    <li class='earned' data-award-id='2' data-points='5' data-earned=''>
    <p class='award-title'><a>Bonus</a></p>
    </li>"#;

#[test]
fn saved_page_requires_earned_rows_with_dates() {
    let rows = super::saved_page::parse(PAGE, 1704067200).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].name, "Été & hiver ☆");
    assert_eq!(rows[0].date, "2024-01-01T00:00:00Z");
    assert_eq!(rows[1].date, "Offline");
    for bad in [
        PAGE.replace("data-earned", "no-date"),
        PAGE.replace("award-title", "other"),
        PAGE.replace("1704067200", "-1"),
    ] {
        assert!(super::saved_page::parse(&bad, 1704067200).is_err());
    }
}

#[test]
fn translated_win8_fallback_requires_every_id_and_positive_points() {
    let mut refs = super::saved_page::parse(PAGE, 1704067200).unwrap();
    let mut rows = [
        Award {
            id: "1".into(),
            points: "15".into(),
            name: "Summer".into(),
            ..Default::default()
        },
        Award {
            id: "2".into(),
            points: "5".into(),
            name: "Reward".into(),
            ..Default::default()
        },
    ];
    assert!(review::compare(&mut rows, &refs, false).is_err());
    assert!(review::compare(&mut rows, &refs[..1], true).is_err());
    assert_eq!(review::compare(&mut rows, &refs, true).unwrap(), 1);
    assert_eq!(rows[0].reference, "2024-01-01T00:00:00Z");
    assert!(rows[1].reference.is_empty());
    refs[1].points = 6;
    assert!(review::compare(&mut rows, &refs, true).is_err());
    refs[1].points = 5;
    refs[1].id = "1".into();
    assert!(review::compare(&mut rows, &refs, true).is_err());
    assert_eq!(rows[0].reference, "2024-01-01T00:00:00Z");
}

fn set_u32(data: &mut [u8], at: usize, n: u32) {
    data[at..at + 4].copy_from_slice(&n.to_be_bytes());
}

fn entry(ns: u16, name: &str) -> Vec<u8> {
    let mut x = vec![0; 42];
    x[0..4].copy_from_slice(b"XDBF");
    for offset in [4, 8, 12] {
        set_u32(&mut x, offset, 1);
    }
    x[24..26].copy_from_slice(&ns.to_be_bytes());
    let mut record = vec![0; if ns == 1 { 28 } else { 40 }];
    let (words, ts) = if ns == 1 {
        ([28, 42, 1, 15, 0x30000], 20)
    } else {
        ([0x1234abcd, 10, 1, 100, 15], 32)
    };
    for (i, n) in words.into_iter().enumerate() {
        set_u32(&mut record, 4 * i, n);
    }
    let date = (1704067200u64 + 11644473600) * 10_000_000;
    record[ts..ts + 8].copy_from_slice(&date.to_be_bytes());
    record.extend(name.encode_utf16().chain([0]).flat_map(u16::to_be_bytes));
    set_u32(&mut x, 38, record.len() as u32);
    x.extend(record);
    x
}

#[test]
fn standalone_game_unicode_states_and_bounds() {
    let mut game = entry(1, "Étoile 始\0Completed\0Challenge");
    for (flags, status) in [
        (0x30000, "Unlocked Online"),
        (0x20000, "Unlocked Offline"),
        (0, "Locked"),
    ] {
        set_u32(&mut game, 42 + 16, flags);
        let rows = gpd::load(&game, "1234ABCD").unwrap();
        assert_eq!(rows[0].id, 0x1234abcdu32.to_string());
        let a = &rows[0].awards[0];
        assert_eq!(
            (&a.name[..], &a.id[..], &a.points[..], &a.state[..]),
            ("Étoile 始", "42", "15", status)
        );
        assert_eq!(a.date, "2024-01-01T00:00:00Z");
        assert_eq!(
            a.description,
            if flags == 0 { "Challenge" } else { "Completed" }
        );
    }
    for end in 0..game.len() {
        assert!(gpd::load(&game[..end], "").is_err());
    }
    for offset in [8, 12, 16, 34, 38] {
        let mut bad = game.clone();
        set_u32(&mut bad, offset, u32::MAX);
        assert!(gpd::load(&bad, "").is_err());
    }
}

#[test]
fn browse_synthetic_dashboard_reject_damage() {
    // Minimal in-memory test sections with page checksums. No real profile,
    // identifiers, keys, or signed material.
    const P: usize = 4096;
    let mut data = vec![0; 15 * P];
    data[..4].copy_from_slice(b"CON ");
    set_u32(&mut data, 0x340, 0x971a);
    set_u32(&mut data, 0x395, 3);
    data[0x37c] = 1;
    for (i, (name, record)) in [
        ("FFFE07D1.gpd", entry(4, "Test Game")),
        ("1234ABCD.GPD", entry(1, "Test Award")),
    ]
    .into_iter()
    .enumerate()
    {
        let start = 12 * P + i * 64;
        data[start..start + 12].copy_from_slice(name.as_bytes());
        data[start + 40] = 12;
        data[start + 47] = (i + 1) as u8;
        set_u32(&mut data, start + 52, record.len() as u32);
        let offset = (13 + i) * P;
        data[offset..offset + record.len()].copy_from_slice(&record);
    }
    let checksum =
        |page: &[u8]| ring::digest::digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY, page);
    for i in 0..3 {
        let digest = checksum(&data[(12 + i) * P..(13 + i) * P]);
        let at = 10 * P + i * 24;
        data[at..at + 20].copy_from_slice(digest.as_ref());
    }
    let digest = checksum(&data[10 * P..11 * P]);
    data[0x381..0x395].copy_from_slice(digest.as_ref());
    let before = data.clone();
    let rows = gpd::load(&data, "").unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].title, "Test Game");
    assert!(rows[0].desc.contains("1 / 10 achievements"));
    assert!(rows[0].desc.contains("15 / 100 G"));
    assert_eq!(rows[0].awards[0].name, "Test Award");
    assert_eq!(before, data);
    for i in [0x381, 10 * P, 12 * P, 13 * P, 14 * P] {
        data[i] ^= 1;
        assert!(gpd::load(&data, "").is_err());
        data[i] ^= 1;
    }
}

#[test]
fn pages_keep_definition_and_progress_for_expected_title() {
    let one = json!({"titleId":"123","achievements":[{"name":"Sample", "id":12,"rewards":[{"type":"Gamerscore","value":35}],"timeUnlocked":"2024-01-01T00:00:00Z","unlockedOnline":true}]});
    let sample = review::report(&one, "").unwrap();
    assert_eq!(sample.awards[0].date, "2024-01-01T00:00:00Z");
    assert_eq!(sample.awards[0].points, "35");
    assert_eq!(sample.awards[0].state, "Earned");
    let data = serde_json::from_slice(include_bytes!("../../qa/legacy-export.json")).unwrap();
    assert!(review::report(&data, "999").is_err());
    let game = review::report(&data, "123456789").unwrap();
    assert_eq!(game.awards.len(), 1);
    let award = &game.awards[0];
    assert_eq!(award.state, "Earned");
    assert_eq!(award.name, "Synthetic legacy");
    assert_eq!(award.points, "5");
    let wrong = json!({"titleId":"123","achievements":[{"name":"Sample","titleId":42}]});
    assert!(review::report(&wrong, "").is_err());
}

#[test]
fn win8_skips_offline_and_compare_is_atomic() {
    let data =
        json!({"list":[{"slug":"quest-ii","timestamp":1704067200},{"name":"Bonus","timestamp":0}]});
    let refs = review::reference(&data, 1704067200).unwrap();
    let mut rows = [
        Award {
            name: "Quest 2".into(),
            ..Default::default()
        },
        Award {
            name: "Bonus".into(),
            ..Default::default()
        },
    ];
    assert_eq!(review::compare(&mut rows, &refs, false).unwrap(), 2);
    assert_eq!(rows[1].reference, "Offline");
    assert_eq!(review::compare(&mut rows, &refs, true).unwrap(), 1);
    assert_eq!(rows[0].reference, "2024-01-01T00:00:00Z");
    assert_eq!(rows[1].reference, "");
    let bad=review::reference(&json!({"list":[{"name":"Quest II","timestamp":1704067199},{"name":"Quest 2","timestamp":1704067199}]}),1704067200).unwrap();
    assert!(review::compare(&mut rows, &bad, true).is_err());
    assert_eq!(rows[0].reference, "2024-01-01T00:00:00Z");
    rows[1].name = "QUEST II".into();
    assert!(review::compare(&mut rows, &refs, false).is_err());
    assert_eq!(rows[0].reference, "2024-01-01T00:00:00Z");
}

#[test]
fn utc_limits_and_invalid_references() {
    assert_eq!(
        review::stamp(1709164800).as_deref(),
        Some("2024-02-29T00:00:00Z")
    );
    assert_eq!(
        review::stamp(1132617600).as_deref(),
        Some("2005-11-22T00:00:00Z")
    );
    assert!(review::stamp(u64::MAX).is_none());
    for bad in [
        json!(-1),
        json!(1),
        json!(1704067201),
        json!("2024-02-29"),
        json!(null),
    ] {
        assert!(review::reference(
            &json!({"list":[{"name":"One","timestamp":bad}]}),
            1704067200
        )
        .is_err());
    }
}

#[test]
fn gfwl_window_title_exact_normalized_match_only() {
    let mut games = [
        GameView {
            title: "Game II".into(),
            ..Default::default()
        },
        GameView {
            title: "Game".into(),
            ..Default::default()
        },
    ];
    let windows = HashSet::from(["game 2".into(), "game faq".into()]);
    assert_eq!(review::detect(&mut games, &windows), 1);
    assert!(games[0].visible && !games[1].visible);
    assert_eq!(review::detect(&mut games, &HashSet::new()), 0);
    assert!(!games[0].visible);
    let library = [crate::Game {
        id: "1096288213".into(),
        name: "Sample".into(),
        ..Default::default()
    }];
    let catalog = review::games(3, &library);
    let shared = catalog
        .iter()
        .filter(|v| v.id == "1096288213")
        .collect::<Vec<_>>();
    assert_eq!(shared.len(), 1);
    assert_eq!(shared[0].title, "Sample");
    assert!(shared[0].desc.contains("shared"));
}

#[test]
fn parity_audit_legacy_view_is_control() {
    let doc = serde_json::from_str(include_str!("../../qa/legacy-export.json")).unwrap();
    let g = review::report(&doc, "123456789").unwrap();
    println!(
        "OBS legacy viewer: {} {}",
        g.awards[0].name, g.awards[0].state
    );
    assert_eq!(g.awards[0].state, "Earned");
}
#[test]
fn parity_audit_reference_case() {
    let mut doc: serde_json::Value =
        serde_json::from_str(include_str!("../../qa/Game.json")).unwrap();
    let dates = serde_json::from_str(include_str!("../../qa/Reference.json")).unwrap();
    let mut base = review::report(&doc, "").unwrap();
    let entries = review::reference(&dates, 1800000000).unwrap();
    let count = review::compare(&mut base.awards, &entries, true).unwrap();
    println!(
        "OBS supplied sample title={}, Windows 8 matched={count}, date={}, second={:?}",
        base.title, base.awards[0].reference, base.awards[1].reference
    );
    assert_eq!(count, 1);
    doc["achievements"][0]["timeUnlocked"] = json!("2024-01-02T03:04:05+01:00");
    let game = review::report(&doc, "").unwrap();
    println!("OBS date with UTC offset={:?}", game.awards[0].date);
    assert!(!game.awards[0].date.is_empty() && base.title == "Date review sample");
}
#[test]
fn parity_audit_html_entities() {
    let page = r#"<li class="earned" data-award-id="1" data-points="5" data-earned="1704067200"><div class="award-title"><a>Caf&eacute;</a></div></li>"#;
    let r = super::saved_page::parse(page, 1800000000).unwrap();
    println!("OBS saved page={:?}", r[0].name);
    assert_eq!(r[0].name, "Café");
}
#[test]
fn parity_audit_legacy_list() {
    let g = review::games(7, &[]);
    let ids: HashSet<_> = crate::catalogue()
        .into_iter()
        .filter(|x| x.devices.len() == 1 && x.devices[0].eq_ignore_ascii_case("Xbox360"))
        .map(|x| x.id)
        .collect();
    let mislabeled: Vec<_> = g
        .iter()
        .filter(|x| ids.contains(&x.id) && x.desc.starts_with("Legacy Windows"))
        .collect();
    println!(
        "OBS Windows legacy: {} console-only out of {}, sample={:?}",
        mislabeled.len(),
        g.len(),
        mislabeled.first().map(|x| &x.title)
    );
    assert!(!ids.is_empty());
    assert_eq!(mislabeled.len(), 0);
}
