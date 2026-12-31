use super::*;
use std::cmp::Ordering;

// 0.9.4 compared the display names, including punctuation, for every sort.
// Keep a direct oracle here rather than testing against another cached key.
fn reference(games: &[Game], mode: i32) -> Vec<usize> {
    let mut order: Vec<_> = (0..games.len()).collect();
    order.sort_unstable_by(|&left, &right| {
        let a = &games[left];
        let b = &games[right];
        let primary = match mode {
            0 => b.last_played.cmp(&a.last_played),
            3 => b.percent().cmp(&a.percent()),
            4 => b.score.cmp(&a.score),
            5 => b.completed.cmp(&a.completed),
            6 => b
                .total
                .saturating_sub(b.completed)
                .cmp(&a.total.saturating_sub(a.completed)),
            _ => Ordering::Equal,
        };
        primary
            .then_with(|| {
                let ord = a
                    .name
                    .chars()
                    .flat_map(char::to_uppercase)
                    .cmp(b.name.chars().flat_map(char::to_uppercase));
                if mode == 2 {
                    ord.reverse()
                } else {
                    ord
                }
            })
            .then_with(|| a.id.cmp(&b.id))
    });
    order
}

fn sorted(games: &[Game], q: &str, mode: i32) -> Vec<usize> {
    filtered(games, &HashSet::new(), &HashSet::new(), 0, q, "", mode)
}

#[test]
fn catalogue_order_matches_every_previous_position() {
    let games = catalogue();
    assert_eq!(games.len(), 14596);
    for mode in [1, 2] {
        assert_eq!(sorted(&games, "", mode), reference(&games, mode));
    }
}

#[test]
fn all_sort_modes_preserve_unicode_punctuation_and_id_ties() {
    let names = [
        "Cobalt V",
        "Cobalt IV",
        "Cobalt 2",
        "Cobalt II",
        "Cobalt III",
        "cobAlt ii",
        "Cobalt!",
        "Cobalt?",
        "Cobalt·",
        "ﬁrst",
        "FIRST",
        "straße",
        "STRASSE",
        "Élan",
        "e\u{301}lan",
        "i",
        "İ",
        "ı",
        "Ω",
        "ω",
        "Ⱥ",
        "ⱥ",
        "Σ",
        "ς",
        "σ",
        "ß",
        "雪",
        "⭐️",
        "🎲",
        "0012",
        "-",
        "123",
        "same",
        "same",
        "",
        "Beta",
        "Beta",
    ];
    let games: Vec<_> = (0..4)
        .flat_map(|t| {
            names.iter().enumerate().map(move |(i, n)| {
                let mut g = Game {
                    id: format!("{}", 5000 - t * 100 - i),
                    name: n.to_string(),
                    completed: (i % 4) as u32,
                    total: 8,
                    score: (t % 2) as u32,
                    progress_known: true,
                    last_played: (t > 1).then(|| "2026-01-01".to_string()),
                    ..Default::default()
                };
                g.finish();
                g
            })
        })
        .collect();
    for mode in 0..=6 {
        assert_eq!(sorted(&games, "", mode), reference(&games, mode));
    }
    let ids = sorted(&games, "Cobalt 2", 1);
    assert_eq!(ids.len(), 12);
    assert_eq!(sorted(&games, "!", 1).len(), 4);
    assert_ne!(games[2].sort_name, games[3].sort_name);
    assert_eq!(games[2].key, games[3].key);
    assert_eq!(games[3].sort_name, games[5].sort_name);
}

#[test]
fn renamed_titles_and_restored_snapshots_rebuild_both_keys() {
    let mut g = Game {
        id: "41".into(),
        name: "Before".into(),
        ..Default::default()
    };
    g.finish();
    g.name = "After II".into();
    g.finish();
    assert_eq!(g.key, "after 2");
    assert_eq!(&*g.sort_name, "AFTER II");
    let mut saved = g.export();
    assert!(saved.get("SortName").is_none());
    saved["SortName"] = json!("untrusted stale data");
    let mut restored: Game = serde_json::from_value(saved).unwrap();
    assert!(restored.sort_name.is_empty());
    restored.finish();
    assert_eq!(restored.sort_name, g.sort_name);
    assert_eq!(restored.key, g.key);
}
