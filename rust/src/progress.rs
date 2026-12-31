//! Interpret game progress without inferring an unlock count from a missing field.
use crate::title::Game;
use serde_json::Value;

#[derive(Default, Debug, PartialEq, Eq)]
pub(crate) struct Counts {
    pub earned: Option<u32>,
    pub total: u32,
    pub score: u32,
}

fn number(row: &Value, key: &str) -> Option<u32> {
    let v = row.get(key)?;
    match v {
        Value::Number(n) => n.as_u64()?.try_into().ok(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn earned(row: &Value) -> Option<u32> {
    number(row, "currentAchievements").or_else(|| number(row, "earnedAchievements"))
}

pub(crate) fn summary(row: &Value) -> Option<&Value> {
    ["achievement", "achievements"]
        .iter()
        .filter_map(|k| row.get(*k).filter(|s| s.is_object()))
        .max_by_key(|s| {
            (
                number(s, "totalAchievements").unwrap_or(0) > 0,
                earned(s).is_some(),
            )
        })
}

pub(crate) fn counts(row: &Value) -> Counts {
    let nested = summary(row).unwrap_or(&Value::Null);
    let nested_total = number(nested, "totalAchievements").filter(|&n| n > 0);
    let flat_total = number(row, "totalAchievements").filter(|&n| n > 0);
    let total = nested_total.or(flat_total).unwrap_or_default();
    let mut done = earned(nested);
    // A placeholder 0/0 in a decoration must not hide a populated legacy summary.
    if nested_total.is_none() && done == Some(0) {
        done = None;
    }
    if done.is_none() && (flat_total.is_none() || flat_total == Some(total)) {
        done = earned(row);
    }
    if done.is_some_and(|n| (total == 0 && n == 0) || (total > 0 && n > total)) {
        done = None;
    }
    let score = if nested_total.is_none() && earned(row).is_some() {
        number(row, "currentGamerscore").or_else(|| number(nested, "currentGamerscore"))
    } else {
        number(nested, "currentGamerscore").or_else(|| number(row, "currentGamerscore"))
    };
    Counts {
        earned: done,
        total,
        score: score.unwrap_or_default(),
    }
}

pub(crate) fn missing(game: &Game) -> bool {
    !game.progress_known || game.total == 0 || game.completed > game.total
}

pub(crate) fn improve(game: &mut Game, newer: Counts) {
    // Keep the first reliable result. A duplicate with a fuller summary may
    // complete a placeholder. Never join conflicting denominators.
    if !missing(game) {
        return;
    }
    if let Some(done) = newer.earned {
        if newer.total > 0 || (game.total == 0 && !game.progress_known) {
            game.total = newer.total;
            game.completed = done;
            game.score = newer.score;
            game.progress_known = true;
        }
    } else if game.total == 0 && !game.progress_known {
        game.total = newer.total;
    }
}

pub(crate) fn count_text(game: &Game) -> String {
    match (game.progress_known, game.total) {
        (true, n) if n > 0 && game.completed <= n => format!("{} / {}", game.completed, n),
        (true, 0) if game.completed > 0 => format!("{} / —", game.completed),
        (_, n) if n > 0 => format!("— / {n}"),
        _ => "—".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn missing_counts_are_never_zero_progress() {
        for row in [
            json!({}),
            json!({"achievement":{}}),
            json!({"achievement":{
            "currentAchievements":0,"totalAchievements":0}}),
            json!({"earnedAchievements":0}),
        ] {
            assert_eq!(counts(&row).earned, None);
        }
        let partial = counts(&json!({"achievement":{"totalAchievements":45}}));
        assert_eq!((partial.earned, partial.total), (None, 45));
    }

    #[test]
    fn legitimate_zero_and_signed_off_progress() {
        let c =
            counts(&json!({"achievement":{"currentAchievements":"0","totalAchievements":"45"}}));
        assert_eq!(c.earned, Some(0));
        let g = Game {
            total: 45,
            progress_known: true,
            ..Default::default()
        };
        assert_eq!(count_text(&g), "0 / 45");
        assert!(!missing(&g));
        assert_eq!(
            count_text(&Game {
                progress_known: false,
                ..g
            }),
            "— / 45"
        );
    }

    #[test]
    fn old_format_survives_partial_or_empty_decoration() {
        for decoration in [
            json!({}),
            json!({"currentAchievements":0,"totalAchievements":0}),
            json!({"totalAchievements":50}),
        ] {
            let c = counts(&json!({"achievement":decoration,"earnedAchievements":"7",
                                  "totalAchievements":50,"currentGamerscore":135}));
            assert_eq!(
                c,
                Counts {
                    earned: Some(7),
                    total: 50,
                    score: 135
                }
            );
        }
        let c = counts(&json!({"achievements":{"currentAchievements":2,"totalAchievements":7}}));
        assert_eq!(c.earned, Some(2));
        let c = counts(
            &json!({"achievement":{"currentAchievements":4,"totalAchievements":10},
                            "earnedAchievements":7,"totalAchievements":50}),
        );
        assert_eq!((c.earned, c.total), (Some(4), 10));
    }

    #[test]
    fn bad_or_conflicting_totals_stay_unverified() {
        for n in [
            json!(-1),
            json!(false),
            json!("invalid"),
            json!(13),
            json!(null),
        ] {
            let c =
                counts(&json!({"achievement":{"currentAchievements":n,"totalAchievements":12}}));
            assert_eq!(c.earned, None);
        }
        assert_eq!(
            counts(&json!({"achievement":{"totalAchievements":12},
            "totalAchievements":15,"earnedAchievements":4}))
            .earned,
            None
        );
    }

    #[test]
    fn duplicate_can_fill_missing_without_erasing_known_counts() {
        let mut game = Game::default();
        improve(
            &mut game,
            Counts {
                earned: Some(12),
                total: 36,
                score: 105,
            },
        );
        improve(&mut game, Counts::default());
        assert_eq!(count_text(&game), "12 / 36");
        assert_eq!(game.score, 105);
        assert!(game.progress_known);
    }
}
