//! Manual cross-platform matches use stable IDs when the source supplies them.
//! Never guess an association between repeated names.
use super::*;
type Links = Vec<(String, String)>;
fn key(s: &str) -> String {
    crate::matcher::normalize(s)
}
const MARK: &str = "\u{1f}v2/";
const IGNORED: &str = "\u{1f}v2/ignored";
struct Choice {
    pos: usize,
    label: String,
    identity: String,
    name: String,
    state: &'static str,
    group: String,
}
struct Rendered {
    rows: Vec<DeskRow>,
    extras: Vec<DeskRow>,
    left: Vec<Choice>,
    right: Vec<Choice>,
    active: usize,
    undo: Option<usize>,
}
fn list(entries: impl Iterator<Item = (String, String, &'static str)>, scope: &str) -> Vec<Choice> {
    let mut all: Vec<_> = entries
        .enumerate()
        .map(|(pos, (name, id, state))| {
            let group = key(&name);
            let identity = if id.is_empty() {
                format!("{MARK}{scope}/name/{name}")
            } else {
                format!("{MARK}{scope}/id/{id}")
            };
            Choice {
                pos,
                label: name.clone(),
                identity,
                name,
                state,
                group,
            }
        })
        .collect();
    let mut counts = BTreeMap::new();
    for x in &all {
        *counts.entry(x.group.clone()).or_insert(0) += 1;
    }
    for x in &mut all {
        if counts[&x.group] > 1 {
            if let Some((_, id)) = x.identity.split_once("/id/") {
                x.label = format!("{}  ·  #{}", x.name, id);
            }
        }
    }
    all
}
fn indices(rows: &[Choice]) -> BTreeMap<String, Vec<usize>> {
    let mut out = BTreeMap::<String, Vec<usize>>::new();
    for (i, c) in rows.iter().enumerate() {
        out.entry(c.identity.clone()).or_default().push(i);
        if !c.group.is_empty() {
            out.entry(c.group.clone()).or_default().push(i)
        }
    }
    out
}
fn locate(map: &BTreeMap<String, Vec<usize>>, s: &str) -> Option<usize> {
    let k = if s.starts_with(MARK) {
        s.to_owned()
    } else {
        key(s)
    };
    let v = map.get(&k)?;
    (v.len() == 1).then_some(v[0])
}
fn render(
    base: &Facts,
    other: &platform::PlatformGame,
    pairs: &Links,
    scope: &str,
    ids: &[String],
) -> Rendered {
    render_mode(base,other,pairs,scope,ids,false,None)
}
fn render_mode(
    base: &Facts,
    other: &platform::PlatformGame,
    pairs: &Links,
    scope: &str,
    ids: &[String],
    all: bool,
    pc_scope: Option<&str>,
) -> Rendered {
    let a = list(
        base.iter().enumerate().map(|(i, (n, _, v))| {
            (
                n.clone(),
                ids.get(i).cloned().unwrap_or_default(),
                if records::earned(v) {
                    "Earned"
                } else if records::locked(v) {
                    "Locked"
                } else {
                    "Unknown"
                },
            )
        }),
        scope,
    );
    let b = list(
        other.achievements.iter().map(|v| {
            (
                v.name.clone(),
                v.id.clone(),
                match v.unlocked {
                    Some(true) => "Earned",
                    Some(false) => "Locked",
                    None => "Unknown",
                },
            )
        }),
        pc_scope.unwrap_or(""),
    );
    let (a,b,from,to) = if pc_scope.is_some() {
        (b,a,other.platform.as_str(),"Xbox")
    } else {
        (a,b,"Xbox",other.platform.as_str())
    };
    let l = indices(&a);
    let r = indices(&b);
    let mut used = std::collections::BTreeSet::new();
    let mut linked = BTreeMap::new();
    let mut undo = None;
    // Keep decision history in order. Undo restores the previous link or
    // ignore for the same source, and IDs never migrate between reports.
    for (at, (x, y)) in pairs.iter().enumerate() {
        // Legacy, name-only links have always been Xbox first.
        if pc_scope.is_some() && !x.starts_with(MARK) { continue; }
        let Some(i) = locate(&l, x) else { continue };
        let target = if y == IGNORED {
            None
        } else if let Some(j) = locate(&r,y) {
            Some(j)
        } else {continue};
        linked.insert(i,target);
        undo = Some(at);
    }
    let counts = |k: &str| (l.get(k).map_or(0, Vec::len), r.get(k).map_or(0, Vec::len));
    let mut out = Rendered {
        rows: vec![],
        extras: vec![],
        left: vec![],
        right: vec![],
        active: linked.len(),
        undo,
    };
    let line = |name: String, v: &str, w: &str, duplicate: bool| {
        let tag = if duplicate {
            "Duplicate"
        } else if v == "Missing" || w == "Missing" {
            "One list"
        } else if v == "Unknown" || w == "Unknown" {
            "Unverified"
        } else if v == w {
            "Same"
        } else {
            "Different"
        };
        desk::line(
            name,
            format!("{from}   {v}       ·       {to}   {w}"),
            "",
            tag,
        )
    };
    let mut competing = std::collections::BTreeSet::new();
    for (i, x) in a.into_iter().enumerate() {
        let (nl, nr) = counts(&x.group);
        let selectable = l[&x.identity].len() == 1;
        if linked.get(&i) == Some(&None) {
            out.rows.push(desk::line(
                x.label.clone(), format!("{from}   {}       ·       No equivalent", x.state), "", "Ignored",
            ));
            if all && selectable { out.left.push(x) }
            continue;
        }
        let manual = linked.get(&i).copied().flatten();
        let automatic = if (nl, nr) == (1, 1) {
            Some(r[&x.group][0])
        } else {
            None
        };
        if let Some(j) = manual.or(automatic) {
            used.insert(j);
            let name = if manual.is_some() {
                format!("{}  ↔  {}", x.label, b[j].label)
            } else {
                x.label.clone()
            };
            out.rows.push(line(name, x.state, b[j].state, false));
            if all && selectable { out.left.push(x) }
        } else {
            if nr > 0 {
                competing.insert(x.group.clone());
            }
            let candidate = r.get(&x.group).and_then(|v| v.first()).copied();
            if let Some(j) = candidate.filter(|j| selectable && r[&b[*j].identity].len() == 1) {
                // The first candidate in file order is for review only. Never
                // treat its progress as a confirmed comparison or saved link.
                out.rows.push(desk::line(
                    x.label.clone(),
                    format!("Review {to}   ·   {}", b[j].label),
                    j.to_string(),
                    "Suggested",
                ));
            } else {
                out.rows.push(line(
                    x.label.clone(),
                    x.state,
                    if nr > 0 { "Ambiguous" } else { "Missing" },
                    !selectable || nr > 0,
                ));
            }
            if selectable {
                out.left.push(x)
            }
        }
    }
    for (j, y) in b.into_iter().enumerate() {
        let offered = competing.contains(&y.group);
        // A matched target can still be the best candidate for a different
        // source. Hide it only when no remaining source could use it.
        if used.contains(&j) && !offered && out.left.is_empty() && !all {
            continue;
        }
        let (nl, nr) = counts(&y.group);
        if !used.contains(&j) && !offered {
            let mut item = line(y.label.clone(), "Missing", y.state, nr > 1 || nl > 1);
            item.key = j.to_string().into();
            out.extras.push(item);
        }
        if r[&y.identity].len() == 1 {
            out.right.push(y)
        }
    }
    // Keep source rows and the proposed targets in input order. Only the
    // dropdowns and optional target-only section use alphabetical order.
    out.extras
        .sort_by(|x, y| x.title.as_str().cmp(y.title.as_str()));
    out.left.sort_by(|x, y| x.label.cmp(&y.label));
    out.right.sort_by(|x, y| x.label.cmp(&y.label));
    out
}
#[cfg(test)]
fn unmatched(
    base: &Facts,
    other: &platform::PlatformGame,
) -> (BTreeMap<String, String>, BTreeMap<String, String>) {
    let out = render(base, other, &vec![], "", &[]);
    let choices = |v: Vec<Choice>| v.into_iter().map(|c| (c.identity, c.label)).collect();
    (choices(out.left), choices(out.right))
}
mod picker;
pub(crate) use picker::Picker;
fn labels(choices: &[Choice]) -> Vec<SharedString> {
    choices.iter().map(|c| c.label.as_str().into()).collect()
}
#[cfg(test)]
pub(super) fn apply(
    base: &Facts,
    other: &platform::PlatformGame,
    pairs: &Links,
) -> (Vec<DeskRow>, Vec<SharedString>, Vec<SharedString>) {
    let mut v = render(base, other, pairs, "", &[]);
    v.rows.extend(v.extras);
    (v.rows, labels(&v.left), labels(&v.right))
}
impl App {
    pub(super) fn review_pair(
        &mut self,
        u: &Labs,
        op: &str,
        base: &Facts,
        other: &platform::PlatformGame,
        other_id: &str,
    ) -> R<()> {
        let game = u.get_game().id;
        let k = format!("{}:{game}:{other_id}", game.len());
        let mut pinned = self.db.get("mirror-pair-v1", &game) == other_id;
        if op == "pin-pair" {
            self.db
                .set("mirror-pair-v1", &game, if pinned { "" } else { other_id })?;
            pinned = !pinned;
        }
        let raw = self.db.get("mirror-links-v1", &k);
        let mut pairs: Links = if raw.is_empty() {
            vec![]
        } else {
            serde_json::from_str(&raw)
                .map_err(|_| "Unreadable local comparison links. No changes made.")?
        };
        let (scope, ids) = self
            .hub
            .monitor
            .identity(&game, other_id)
            .unwrap_or_else(|| crate::data::saved_identity(&self.db, &game, base));
        let all = u.get_mirror_remap();
        // Directional decisions are independent. Keep both in the existing
        // per-game history and bind PC-first choices to the Xbox report too.
        let reverse = u.get_mirror_pc_first().then(|| {
            use sha2::{Digest,Sha256};
            format!("{:x}",Sha256::digest(format!("pc-first/{scope}/{other_id}")))
        });
        let picker_scope=format!("{}:{k}",reverse.as_deref().unwrap_or("xbox"));
        let draw=|links:&Links| render_mode(base,other,links,&scope,&ids,all,reverse.as_deref());
        if op == "map-save" || op == "map-ignore" {
            let current = draw(&pairs);
            let decision = self.picker.resolve(u, &picker_scope, &current, op == "map-ignore")?;
            if pairs.iter().rev().find(|p| p.0==decision.0)==Some(&decision) {
                return Err("This decision is already saved.".into());
            }
            pairs.push(decision);
        } else if op == "map-undo" {
            let current = draw(&pairs);
            let at = current.undo.ok_or("No active links to undo.")?;
            pairs.remove(at);
        }
        if matches!(op, "map-save" | "map-undo" | "map-ignore") {
            self.db.set(
                "mirror-links-v1",
                &k,
                &serde_json::to_string(&pairs).map_err(err)?,
            )?;
        }
        let mut view = draw(&pairs);
        self.pairs = std::mem::take(&mut view.rows);
        self.picker.set(u, picker_scope, base, other, view);
        u.set_mirror_pinned(pinned);
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pc_first_reuses_xbox_targets_without_changing_xbox_first_review() {
        let mut other=platform::PlatformGame::parse(include_bytes!("../../qa/platform-export.json")).unwrap();
        other.achievements.truncate(2);
        other.achievements[0].name="First Steps".into();
        other.achievements[1].name="First Step".into();
        other.achievements[1].unlocked=Some(true);
        let base=vec![("First Steps".into(),String::new(),"Locked".into())];
        let ids=vec![other.achievements[1].id.clone()];
        let pc=|pairs:&Links| render_mode(&base,&other,pairs,"A",&ids,false,Some("reverse-A"));
        let view=pc(&vec![]);
        assert_eq!(view.left.len(),1);
        assert_eq!(view.left[0].pos,1);
        assert_eq!(view.right[0].pos,0);
        assert_eq!(view.rows.len(),2);
        let x=view.left[0].identity.clone();
        let y=view.right[0].identity.clone();
        let mut decisions=vec![(x.clone(),y)];
        assert_eq!(pc(&decisions).rows[1].value,"Different");
        assert_eq!(render(&base,&other,&decisions,"A",&ids).active,0);
        decisions.push((x,IGNORED.into()));
        assert_eq!(pc(&decisions).rows[1].value,"Ignored");
        assert_eq!(render_mode(&base,&other,&decisions,"B",&ids,false,Some("reverse-B")).active,0);
        decisions.remove(pc(&decisions).undo.unwrap());
        assert_eq!(pc(&decisions).rows[1].value,"Different");
        let all=render_mode(&base,&other,&decisions,"A",&ids,true,Some("reverse-A"));
        assert_eq!(all.left.len(),2);
    }

    #[test]
    fn ignored_and_remapped_decisions_reload_without_migrating_between_achievements() {
        let other=platform::PlatformGame::parse(include_bytes!("../../qa/platform-export.json")).unwrap();
        let source=vec![(other.achievements[0].name.clone(), "Achievement".into(), "Locked".into())];
        let ids=vec!["77".to_string()];
        let view=render_mode(&source,&other,&vec![],"A",&ids,true,None);
        assert_eq!(view.left.len(),1);
        assert_eq!(view.right.len(),other.achievements.len());
        let id=view.left[0].identity.clone();
        let ignore=vec![(id.clone(),IGNORED.to_owned())];
        let db=Db::open(None).unwrap();
        db.set("mirror-links-v1","3:123:test",&serde_json::to_string(&ignore).unwrap()).unwrap();
        let mut stored:Links=serde_json::from_str(&db.get("mirror-links-v1","3:123:test")).unwrap();
        let ignored=render(&source,&other,&stored,"A",&ids);
        assert_eq!(ignored.rows[0].value,"Ignored");
        assert!(ignored.left.is_empty());
        assert_eq!(ignored.active,1);
        assert_eq!(render(&source,&other,&stored,"B",&ids).active,0);
        assert_eq!(render(&source,&other,&stored,"A",&["78".to_string()]).active,0);
        let replacement=view.right.iter().find(|r| r.pos==1).unwrap();
        stored.push((id,replacement.identity.clone()));
        let changed=render(&source,&other,&stored,"A",&ids);
        assert!(changed.rows[0].title.as_str().contains(&replacement.label));
        assert_eq!(changed.active,1);
        stored.remove(changed.undo.unwrap());
        assert_eq!(render(&source,&other,&stored,"A",&ids).rows[0].value,"Ignored");
        stored.remove(0);
        assert_ne!(render(&source,&other,&stored,"A",&ids).rows[0].value,"Ignored");
    }

    #[test]
    fn already_matched_target_remains_selectable_for_a_distinct_suggestion() {
        let mut other=platform::PlatformGame::parse(include_bytes!("../../qa/platform-export.json")).unwrap();
        other.achievements.truncate(1);
        other.achievements[0].name="First Steps".into();
        let source:Facts=["First Steps","First Step"].into_iter().map(|n|(n.into(),String::new(),"Locked".into())).collect();
        let view=render(&source,&other,&vec![],"",&[]);
        assert_eq!(view.left.len(),1);
        assert_eq!(view.right.len(),1);
        assert_eq!(view.left[0].pos,1);
        assert_eq!(view.right[0].pos,0);
        assert!(view.extras.is_empty());
        assert_eq!(crate::matcher::suggestions(&labels(&view.left),&labels(&view.right)),vec![(0,0)]);
    }

    #[test]
    fn manual_pairs_are_stable_across_order_changes_and_ignore_ambiguous_names() {
        let mut other =
            platform::PlatformGame::parse(include_bytes!("../../qa/platform-export.json")).unwrap();
        other.achievements[0].unlocked = Some(true);
        let links = vec![("new name".to_string(), key(&other.achievements[0].name))];
        let base = vec![("New  Name".into(), "Achievement".into(), "Locked".into())];
        let (a, l, r) = apply(&base, &other, &links);
        assert!(l.is_empty() && r.len() == 2);
        assert!(a
            .iter()
            .any(|row| row.value == "Different" && row.title.contains('↔')));
        other.achievements.reverse();
        assert_eq!(
            apply(&base, &other, &links)
                .0
                .iter()
                .filter(|row| row.value == "Different")
                .count(),
            1
        );
        let more = vec![base[0].clone(), base[0].clone()];
        assert!(!apply(&more, &other, &links)
            .0
            .iter()
            .any(|row| row.title.contains('↔')));
        assert!(!apply(&base, &other, &vec![]).1.is_empty());
    }
}
#[cfg(test)]
#[test]
fn parity_audit_mirror_ambiguous_names() {
    let xbox: Facts = ["Same!", "Same", "???"]
        .iter()
        .map(|n| (n.to_string(), "Achievement".into(), "Locked".into()))
        .collect();
    let g=platform::PlatformGame::parse(br#"{"schemaVersion":1,"platform":"GOG","accountId":"fixture","gameId":"x","title":"Test","achievements":[{"id":"1","name":"Same","description":"","unlocked":true}]}"#).unwrap();
    let d = super::mirror(&xbox, &g);
    let (a, b) = unmatched(&xbox, &g);
    println!(
        "OBS mirror: visible rows={} values={:?}, manual choices={}/{}",
        d.len(),
        d.iter().map(|r| r.value.to_string()).collect::<Vec<_>>(),
        a.len(),
        b.len()
    );
    assert_eq!(d.len(), 3);
}
#[test]
#[cfg(test)]
fn manual_links_on_duplicate_names_are_scoped_and_follow_id_not_order() {
    let mut other =
        platform::PlatformGame::parse(include_bytes!("../../qa/platform-export.json")).unwrap();
    let mut base: Facts = ["Repeated", "Repeated"]
        .iter()
        .map(|n| (n.to_string(), "Achievement".into(), "Locked".into()))
        .collect();
    let mut ids = vec!["7".to_string(), "8".to_string()];
    let choices = render(&base, &other, &vec![], "A", &ids);
    assert_ne!(choices.left[0].label, choices.left[1].label);
    let links = vec![(
        choices.left[1].identity.clone(),
        choices.right[0].identity.clone(),
    )];
    ids.reverse();
    base[0].0 = "New name".into();
    other.achievements.reverse();
    let view = render(&base, &other, &links, "A", &ids);
    assert_eq!(view.active, 1);
    assert!(view.rows.iter().any(|r| r.title.starts_with("New name  ↔")));
    assert_eq!(render(&base, &other, &links, "B", &ids).active, 0);
}
