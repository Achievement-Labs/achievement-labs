//! Edits for saved-library games. Original imports and connected reports stay separate.
use super::*;
use std::collections::BTreeMap;

const STORE: &str = "local-stat-values-v1";

// Keep unsaved input across an automatic refresh, only when its identity is unique
// in both snapshots. The refreshed report remains the source of the current value.
pub(crate) fn preserve_drafts(
    old: &stats_editor::LoadedStats,
    new: &mut stats_editor::LoadedStats,
) {
    if old.title_id != new.title_id || old.scid != new.scid {
        return;
    }
    let identity = |r: &stats_editor::StatItem| {
        (
            r.name.clone(),
            r.stat_type.clone(),
            r.scid.clone(),
            r.is_title_based,
            r.is_event_based,
        )
    };
    let mut previous = HashMap::new();
    for r in &old.items {
        previous
            .entry(identity(r))
            .and_modify(|v| *v = None)
            .or_insert(Some(r));
    }
    let mut counts = HashMap::new();
    for r in &new.items {
        *counts.entry(identity(r)).or_insert(0) += 1;
    }
    for r in &mut new.items {
        let key = identity(r);
        if counts[&key] != 1 || !r.is_editable {
            continue;
        }
        if let Some(Some(prior)) = previous.get(&key) {
            if prior.dirty && prior.is_editable && prior.new_value != r.current_value {
                r.new_value.clone_from(&prior.new_value);
                r.dirty = true;
                r.edit_status = "Unsaved edit".into();
            }
        }
    }
}

#[derive(Default)]
pub(crate) struct LocalStats {
    id: String,
    items: Vec<Row>,
    saved: BTreeMap<String, String>,
    error: Option<String>,
}
struct Row {
    key: String,
    label: String,
    kind: String,
    value: String,
    draft: String,
    source: &'static str,
}

fn validated(value: &str, kind: &str) -> R<String> {
    let v = value.trim();
    if v.is_empty() || v.len() > 512 || v.chars().any(char::is_control) {
        return Err("Enter a non-empty, single-line value up to 512 bytes.".into());
    }
    let kind = kind.to_ascii_lowercase();
    let valid = if kind.contains("bool") {
        matches!(v.to_ascii_lowercase().as_str(), "true" | "false")
    } else if kind.contains("uint") || kind.contains("unsigned") {
        v.parse::<u64>().is_ok()
    } else if kind.contains("int") || kind.contains("long") {
        v.parse::<i64>().is_ok()
    } else if ["double", "float", "decimal", "single", "number"]
        .iter()
        .any(|k| kind.contains(k))
    {
        v.parse::<f64>().is_ok_and(f64::is_finite)
    } else {
        true
    };
    if !valid {
        return Err(format!("Enter a valid {kind} value."));
    }
    Ok(v.to_owned())
}

#[cfg(test)]
#[test]
fn parity_audit_saved_case_change() {
    let db=Db::open(None).unwrap();
    db.set(STORE,"123",r#"{"Wins":"12"}"#).unwrap();
    let facts=vec![("wins".into(),"Player statistic".into(),"2".into())];
    let mut x=LocalStats::open(&db,"123","Fixture",&facts);
    let r=x.items.iter_mut().find(|r|r.key.eq_ignore_ascii_case("Wins")).unwrap();
    assert_eq!(r.value,"12");
    assert_eq!(r.draft,"12");
    r.draft="19".into();
    assert_eq!(x.commit(&db,None).unwrap(),1);
    assert_eq!(db.get(STORE,"123"),r#"{"Wins":"19"}"#);
    db.set(STORE,"123",r#"{"Wins":"12","wins":"19"}"#).unwrap();
    let mut view=LocalStats::open(&db,"123","Fixture",&facts);
    assert!(view.error.is_some() && view.commit(&db,None).is_err());
    assert_eq!(db.get(STORE,"123"),r#"{"Wins":"12","wins":"19"}"#);
}

impl LocalStats {
    fn open(db: &Db, id: &str, game: &str, facts: &Facts) -> Self {
        let data = db.get(STORE, id);
        let mut view = Self {
            id: id.into(),
            ..Default::default()
        };
        if !data.is_empty() {
            match serde_json::from_str::<BTreeMap<String, String>>(&data) {
                Ok(values) => view.saved = values,
                Err(_) => {
                    view.error = Some(
                        "Saved local edits could not be read. They have been left intact.".into(),
                    )
                }
            }
        }
        // Use the same identity for deduplication, lookup, display and saves.
        // Keep the original key on disk even when an import changes case.
        let mut saved_keys = HashMap::new();
        for key in view.saved.keys() {
            if saved_keys.insert(key.trim().to_lowercase(), key.as_str()).is_some() {
                view.error = Some("Two saved names differ only by case. Edits are disabled to preserve both values.".into());
            }
        }
        let mut seen = HashSet::new();
        let mut add = |name: &str, label: &str, kind: &str, original: &str, source| {
            let name = name.trim();
            let folded = name.to_lowercase();
            if name.is_empty() || !seen.insert(folded.clone()) {
                return;
            }
            let name = saved_keys.get(&folded).copied().unwrap_or(name);
            let current = view.saved.get(name).map(String::as_str).unwrap_or(original);
            let draft = match current {
                "" | "--" | "Not Set" | "Not loaded" => String::new(),
                _ => current.to_owned(),
            };
            view.items.push(Row {
                key: name.to_owned(),
                label: label.to_owned(),
                kind: kind.to_owned(),
                value: current.into(),
                draft,
                source,
            });
        };
        for (key, _, value) in facts.iter().filter(|r| r.1 == "Player statistic") {
            add(
                key,
                "",
                stats_editor::infer_stat_type(value),
                value,
                "Imported",
            );
        }
        let preview = stats_editor::build_catalog_preview(id, game, "", None);
        for stat in &preview.items {
            add(
                &stat.name,
                &stat.display_name,
                &stat.stat_type,
                "--",
                "Definition",
            );
        }
        for (key, value) in &view.saved {
            add(
                key,
                "",
                stats_editor::infer_stat_type(value),
                value,
                "Local",
            );
        }
        view
    }

    pub(crate) fn render(&self, u: &Labs) {
        let q = u.get_fact_query().trim().to_lowercase();
        let mut rows = Vec::new();
        let mut dirty = 0;
        for (index, r) in self.items.iter().enumerate() {
            let edited = r.changed();
            if edited {
                dirty += 1;
            }
            if !q.is_empty()
                && ![&r.key, &r.label, &r.value, &r.kind]
                    .iter()
                    .any(|s| s.to_lowercase().contains(&q))
            {
                continue;
            }
            let source = if self.saved.contains_key(&r.key) {
                "Local edit"
            } else {
                r.source
            };
            rows.push(StatEditRow {
                index: index as i32,
                name: r.key.as_str().into(),
                display_name: if r.label.eq_ignore_ascii_case(&r.key) {
                    "".into()
                } else {
                    r.label.as_str().into()
                },
                current_value: r.value.as_str().into(),
                new_value: r.draft.as_str().into(),
                source: format!("{source}   ·   {}", r.kind).into(),
                edit_status: if edited { "Unsaved".into() } else { "".into() },
                editable: self.error.is_none(),
                is_title: false,
            });
        }
        for fact in u.get_facts().iter() {
            rows.push(StatEditRow {
                index: -1,
                name: fact.title,
                current_value: fact.value,
                source: fact.subtitle,
                ..Default::default()
            });
        }
        u.set_stat_rows(model(rows));
        u.set_local_dirty(dirty);
        u.set_local_stat_count(self.items.len() as i32);
        u.set_local_error(self.error.clone().unwrap_or_default().into());
    }

    fn commit(&mut self, db: &Db, only: Option<usize>) -> R<usize> {
        if let Some(msg) = &self.error {
            return Err(msg.clone());
        }
        let mut next = self.saved.clone();
        let mut changes = vec![];
        for (i, r) in self.items.iter().enumerate() {
            if only.is_some_and(|wanted| wanted != i) || !r.changed() {
                continue;
            }
            let v = validated(&r.draft, &r.kind).map_err(|e| format!("{} · {e}", r.key))?;
            next.insert(r.key.clone(), v.clone());
            changes.push((i, v));
        }
        if changes.is_empty() {
            return Ok(0);
        }
        db.set(STORE, &self.id, &serde_json::to_string(&next).map_err(err)?)?;
        let n = changes.len();
        self.saved = next;
        for (i, v) in changes {
            self.items[i].draft = v.clone();
            self.items[i].value = v;
        }
        Ok(n)
    }
}
impl Row {
    fn changed(&self) -> bool {
        if self.draft.is_empty()
            && matches!(self.value.as_str(), "" | "--" | "Not loaded" | "Not Set")
        {
            return false;
        }
        self.draft != self.value
    }
}
impl App {
    pub(crate) fn local_stats_view(&mut self, u: &Labs, facts: &Facts) {
        let game = u.get_game();
        let id = game.id.to_string();
        let mut view = LocalStats::open(&self.db, &id, game.title.as_str(), facts);
        let prior = &self.hub.local_stats;
        if prior.id == id {
            for item in &mut view.items {
                if let Some(draft) = prior
                    .items
                    .iter()
                    .find(|r| r.key == item.key && r.changed())
                {
                    item.draft = draft.draft.clone();
                }
            }
        }
        self.hub.local_stats = view;
        u.set_local_message("".into());
        u.set_local_name("".into());
        u.set_local_value("".into());
    }

    pub(crate) fn local_stats_cmd(&mut self, u: &Labs, op: &str, i: i32, val: &str) -> R<()> {
        let view = &mut self.hub.local_stats;
        if !u.get_detail()
            || u.get_tab() != 1
            || u.get_page() == 6
            || view.id.is_empty()
            || u.get_game().id.as_str() != view.id
        {
            return Err("Reopen Stats for the selected game.".into());
        }
        if let Some(e) = &view.error {
            return Err(e.clone());
        }
        let message = match op {
            "edit" => {
                let r = view
                    .items
                    .get_mut(i as usize)
                    .ok_or("Select a current stat.")?;
                r.draft = val.into();
                u.set_local_dirty(view.items.iter().filter(|r| r.changed()).count() as i32);
                u.set_local_message("".into());
                return Ok(());
            }
            "save" | "all" => {
                let single = if op == "save" {
                    view.items
                        .get_mut(i as usize)
                        .ok_or("Select a current stat.")?
                        .draft = val.into();
                    Some(i as usize)
                } else {
                    None
                };
                match view.commit(&self.db, single)? {
                    0 => "No values changed.".into(),
                    1 => "Saved 1 value locally.".into(),
                    n => format!("Saved {n} values locally."),
                }
            }
            "add" => {
                let key = u.get_local_name().trim().to_owned();
                if key.is_empty() || key.len() > 120 || key.chars().any(char::is_control) {
                    return Err("Enter a stat name up to 120 bytes.".into());
                }
                if view
                    .items
                    .iter()
                    .any(|r| r.key.to_lowercase() == key.to_lowercase())
                {
                    return Err("This stat is already in the list. Edit its value there.".into());
                }
                let value = validated(&u.get_local_value(), "String")?;
                let kind = stats_editor::infer_stat_type(&value).to_owned();
                let mut next = view.saved.clone();
                next.insert(key.clone(), value.clone());
                self.db
                    .set(STORE, &view.id, &serde_json::to_string(&next).map_err(err)?)?;
                view.saved = next;
                view.items.push(Row {
                    key,
                    label: String::new(),
                    kind,
                    value: value.clone(),
                    draft: value,
                    source: "Local",
                });
                u.set_fact_query("".into());
                u.set_local_name("".into());
                u.set_local_value("".into());
                u.set_adding_local(false);
                "Added a local stat.".into()
            }
            _ => return Err("Unknown local edit.".into()),
        };
        self.filter_facts(u);
        u.set_local_message(message.into());
        Ok(())
    }
}
