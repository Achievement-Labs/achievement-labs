//! Display-only achievement readers. Keep the requested game identity separate
//! from the Windows 8 edition used to fetch and validate legacy records.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reader {
    Modern,
    Legacy,
    Windows8(u32),
    CatalogV3,
}
impl Reader {
    pub(crate) fn for_game(g: &Game) -> Self {
        if g.is_windows8() {
            Self::Windows8(g.windows8_record_id().parse().unwrap_or_default())
        } else if g.uses_legacy_reader() {
            Self::Legacy
        } else {
            Self::Modern
        }
    }
}
// Existing callers of the single-endpoint scan may request contract 3.
impl From<bool> for Reader {
    fn from(legacy: bool) -> Self {
        if legacy {
            Self::CatalogV3
        } else {
            Self::Modern
        }
    }
}
pub(crate) fn read_achievements(
    session: &Session,
    id: u32,
    reader: Reader,
    stop: &Stop,
) -> R<ResultRows> {
    read_with(&client()?, session, id, reader, stop)
}
pub(super) fn read_with(
    w: &impl Wire,
    s: &Session,
    id: u32,
    reader: Reader,
    stop: &Stop,
) -> R<ResultRows> {
    running(stop)?;
    if id == 0 {
        return Err(BAD.into());
    }
    let windows = matches!(reader, Reader::Windows8(_));
    let remote = match reader {
        Reader::Windows8(alias) if alias > 0 => alias,
        Reader::Windows8(_) => return Err(BAD.into()),
        _ => id,
    };
    let get = |path: &str, version: &str| {
        let response = pages_v(
            w,
            s,
            path,
            "achievements",
            Some(remote),
            version,
            "1000",
            stop,
        );
        running(stop)?;
        match response {
            Err(e) if windows && e.starts_with("Xbox read (404)") => Ok(Vec::new()),
            other => other,
        }
    };
    let rows = match reader {
        Reader::Modern => get("achievements", "4")?,
        Reader::CatalogV3 => get("titleachievements", "3")?,
        Reader::Windows8(_) | Reader::Legacy => {
            let definitions = get(
                if windows {
                    "progress/titleachievements"
                } else {
                    "titleachievements"
                },
                "1",
            )?;
            if !windows && definitions.is_empty() {
                return Err(EMPTY_TITLE.into());
            }
            let history = get("achievements", "1")?;
            merge(remote, definitions, history, windows)?
        }
    };
    running(stop)?;
    let mut result = parse_achievements(remote, rows)?;
    result.id = id.to_string();
    running(stop)?;
    Ok(result)
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, collections::VecDeque};
    struct Offline {
        replies: RefCell<VecDeque<R<V>>>,
        calls: RefCell<Vec<(String, String)>>,
    }
    impl Offline {
        fn new(data: Vec<R<V>>) -> Self {
            Self {
                replies: RefCell::new(data.into()),
                calls: Default::default(),
            }
        }
    }
    impl Wire for Offline {
        fn form(&self, _: &str, _: &[(&str, &str)]) -> R<V> {
            unreachable!()
        }
        fn post(&self, _: &str, _: V) -> R<V> {
            unreachable!()
        }
        fn get(&self, _: &str, url: &str, version: &str) -> R<V> {
            self.calls
                .borrow_mut()
                .push((url.to_owned(), version.to_owned()));
            self.replies
                .borrow_mut()
                .pop_front()
                .expect("unexpected GET")
        }
    }
    fn game(id: &str, d: &str) -> Game {
        Game {
            id: id.into(),
            devices: vec![d.into()],
            ..Default::default()
        }
    }
    #[test]
    fn routes_and_preserves_selected_windows_edition() {
        assert_eq!(Reader::for_game(&game("42", "XboxOne")), Reader::Modern);
        for d in ["GFWL", "Xbox360"] {
            assert_eq!(Reader::for_game(&game("42", d)), Reader::Legacy);
        }
        assert_eq!(Reader::for_game(&game("42", "Win8")), Reader::Windows8(42));
        let reader = Reader::for_game(&game("2024867567", "PC"));
        assert_eq!(reader, Reader::Windows8(1297292152));
        let w = Offline::new(vec![
            Ok(
                json!({"achievements":[{"id":"11","name":"Eleven","titleId":1297292152,"gamerscore":5},{"id":2,"name":"Two"}]}),
            ),
            Ok(json!({"achievements":[{"id":11,"progressState":"Achieved"}]})),
        ]);
        let data = read_with(
            &w,
            &super::super::tests::logged(),
            2024867567,
            reader,
            &Stop::default(),
        )
        .unwrap();
        assert_eq!(data.id, "2024867567");
        assert_eq!(data.totals, Some((1, 2, 5)));
        assert_eq!(data.facts[0].0, "Two");
        assert_eq!(data.facts[1].2, "Earned");
        let calls = w.calls.borrow();
        assert!(
            calls[0].0.starts_with("https://progress.xboxlive.com/")
                && calls[0].0.contains("/progress/titleachievements?")
        );
        assert!(calls[1].0.starts_with("https://achievements.xboxlive.com/"));
        assert!(calls
            .iter()
            .all(|(url, v)| url.contains("titleId=1297292152") && v == "1"));
    }
    #[test]
    fn legacy_definition_and_history_match_ids_without_guessing() {
        let defs = vec![
            json!({"id":"1","name":"First","gamerscore":5,"unlocked":false}),
            json!({"id":2,"name":"Second","timeUnlocked":"2024-01-02T03:04:05+01:00"}),
        ];
        let w = Offline::new(vec![
            Ok(json!({"achievements":defs})),
            Ok(json!({"achievements":[{"id":1}]})),
        ]);
        let data = read_with(
            &w,
            &super::super::tests::logged(),
            42,
            Reader::Legacy,
            &Stop::default(),
        )
        .unwrap();
        assert_eq!(data.totals, Some((2, 2, 5)));
        assert!(w.calls.borrow()[0].0.contains("/titleachievements?"));
        assert!(w.calls.borrow().iter().all(|(_, v)| v == "1"));
        for bad in [
            json!({"id":3}),
            json!({"id":1,"titleId":43}),
            json!({"id":1,"unlocked":false}),
        ] {
            assert!(merge(42, defs.clone(), vec![bad], false).is_err());
        }
        assert!(merge(
            42,
            defs.clone(),
            vec![json!({"id":1,"titleAssociations":[{"id":58}]})],
            true
        )
        .is_err());
    }
    #[test]
    fn missing_windows_catalog_keeps_history_and_cancel_never_starts() {
        let w = Offline::new(vec![
            Err("Xbox read (404)".into()),
            Ok(json!({"achievements":[{"id":"7","unlocked":true}]})),
        ]);
        let session = super::super::tests::logged();
        let stop = Stop::default();
        stop.store(true, Ordering::Release);
        assert!(read_with(&w, &session, 42, Reader::Windows8(42), &stop).is_err());
        assert_eq!(w.calls.borrow().len(), 0);
        let data = read_with(&w, &session, 42, Reader::Windows8(42), &Stop::default()).unwrap();
        assert_eq!(data.totals, Some((1, 1, 0)));
        assert_eq!(data.facts[0].0, "7");
    }
}
fn merge(remote: u32, definitions: Vec<V>, history: Vec<V>, windows: bool) -> R<Vec<V>> {
    let mut index = HashMap::<String, usize>::new();
    let mut result = Vec::<V>::new();
    for (earned_only, rows) in [(false, definitions), (true, history)] {
        for mut row in rows {
            if !row.is_object()
                || (!row["titleId"].is_null() && num(&row["titleId"]) != Some(remote))
                || row["titleAssociations"].as_array().is_some_and(|a| {
                    !a.is_empty() && !a.iter().any(|g| num(&g["id"]) == Some(remote))
                })
            {
                return Err("Achievement report belongs to a different game.".into());
            }
            let key = scalar(&row["id"]);
            if key.trim().is_empty() {
                return Err("Achievement report lacks an ID.".into());
            }
            let explicit = row["unlocked"].as_bool();
            let date = row["timeUnlocked"]
                .as_str()
                .and_then(crate::legacy::report_date);
            let achieved = if windows {
                explicit == Some(true) || row["progressState"] == "Achieved"
            } else if earned_only {
                if explicit == Some(false) {
                    return Err("Earned history contained a locked entry.".into());
                }
                true
            } else {
                explicit.unwrap_or_else(|| row["unlockedOnline"] == true || date.is_some())
            };
            row["unlocked"] = V::Bool(achieved);
            row["progressState"] =
                V::String(if achieved { "Achieved" } else { "NotStarted" }.into());
            if achieved {
                if let Some(value) = date {
                    if !row["progression"].is_object() {
                        row["progression"] = json!({});
                    }
                    row["progression"]["timeUnlocked"] = value.into();
                }
            }
            if let Some(&i) = index.get(&key) {
                let existing = &mut result[i];
                if !earned_only {
                    if existing != &row {
                        return Err("Conflicting achievement definitions.".into());
                    }
                    continue;
                }
                if achieved {
                    existing["unlocked"] = V::Bool(true);
                    existing["progressState"] = V::String("Achieved".into());
                    if let Some(t) = row
                        .pointer("/progression/timeUnlocked")
                        .filter(|v| v.is_string())
                    {
                        if !existing["progression"].is_object() {
                            existing["progression"] = json!({})
                        }
                        existing["progression"]["timeUnlocked"] = t.clone();
                    }
                    if !windows && !name(&row["description"]).is_empty() {
                        existing["description"] = row["description"].clone();
                    }
                }
            } else {
                if earned_only && !windows {
                    return Err("Earned history has no matching definition.".into());
                }
                if windows && name(&row["name"]).is_empty() {
                    row["name"] = key.clone().into();
                }
                if result.len() >= 20000 {
                    return Err("Too many merged achievements.".into());
                }
                index.insert(key, result.len());
                result.push(row);
            }
        }
    }
    if windows {
        result.sort_by_cached_key(|row| {
            let key = scalar(&row["id"]);
            (key.parse::<u32>().unwrap_or(u32::MAX), key)
        });
    }
    Ok(result)
}
