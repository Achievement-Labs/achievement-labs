//! A snapshot for the current review. Decorated labels never enter name matching.
use super::*;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver, TryRecvError},
    Arc,
};
type Picks = Vec<(usize, usize)>;

#[derive(Default)]
pub(crate) struct Picker {
    scope: String,
    left: Vec<Choice>,
    right: Vec<Choice>,
    source: Vec<String>,
    target: Vec<String>,
    pub(crate) extras: Vec<DeskRow>,
    picks: Option<Picks>,
    annotated: bool,
    worker: Option<Receiver<Picks>>,
    cancelled: Arc<AtomicBool>,
}
impl Drop for Picker {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}
fn names(values: &[String]) -> Vec<SharedString> {
    values.iter().map(|name| name.as_str().into()).collect()
}
fn translate(pairs: Picks, left: &[Choice], right: &[Choice]) -> Picks {
    let slots = |v: &[Choice]| {
        v.iter()
            .enumerate()
            .map(|(i, c)| (c.pos, i))
            .collect::<HashMap<_, _>>()
    };
    let (a, b) = (slots(left), slots(right));
    pairs
        .into_iter()
        .filter_map(|(i, j)| Some((*a.get(&i)?, *b.get(&j)?)))
        .collect()
}
fn selected(old: &[Choice], now: &[Choice], i: i32, label: &str) -> R<String> {
    let message = "The reports changed. Reselect both achievements.";
    let original = old.get(i as usize).ok_or(message)?;
    let choice = now.get(i as usize).ok_or(message)?;
    if original.identity != choice.identity
        || original.name != choice.name
        || original.label != label
        || choice.label != label
    {
        return Err(message.into());
    }
    Ok(choice.identity.clone())
}
impl Picker {
    pub(crate) fn reset(&mut self, u: &Labs) {
        *self = Self::default();
        u.set_mirror_scanning(false);
        u.set_mirror_hint("".into());
        u.set_mirror_left(model(vec![]));
        u.set_mirror_right(model(vec![]));
        u.set_left_index(-1);
        u.set_right_index(-1);
        u.set_mirror_maps(0);
        u.set_mirror_extra_count(0);
    }
    pub(super) fn set(
        &mut self,
        u: &Labs,
        scope: String,
        base: &Facts,
        other: &platform::PlatformGame,
        view: Rendered,
    ) {
        self.reset(u);
        self.scope = scope;
        self.source = base.iter().map(|x| x.0.clone()).collect();
        self.target = other.achievements.iter().map(|x| x.name.clone()).collect();
        if u.get_mirror_pc_first() {
            std::mem::swap(&mut self.source, &mut self.target);
        }
        self.left = view.left;
        self.right = view.right;
        self.extras = view.extras;
        u.set_mirror_extra_count(self.extras.len() as i32);
        u.set_mirror_left(model(labels(&self.left)));
        u.set_mirror_right(model(labels(&self.right)));
        u.set_mirror_maps(view.active as i32);
    }
    pub(super) fn resolve(&self, u: &Labs, scope: &str, current: &Rendered, ignore:bool) -> R<(String, String)> {
        if self.scope != scope {
            return Err("The comparison changed. Select the pair again.".into());
        }
        let (i, j) = (u.get_left_index(), u.get_right_index());
        let a = u
            .get_mirror_left()
            .row_data(i as usize)
            .ok_or("Choose a source achievement on the left.")?;
        let source = selected(&self.left, &current.left, i, &a)?;
        if ignore { return Ok((source, IGNORED.to_owned())); }
        let b = u
            .get_mirror_right()
            .row_data(j as usize)
            .ok_or("Choose a target achievement on the right.")?;
        Ok((
            source,
            selected(&self.right, &current.right, j, &b)?,
        ))
    }
    // Keep filters and CSV consistent with the candidates visible in the picker.
    // Never mark an unconfirmed suggestion as an earned or locked comparison.
    pub(crate) fn annotate(&mut self, rows: &mut [DeskRow]) -> bool {
        if self.annotated {
            return false;
        }
        let Some(picks) = &self.picks else {
            return false;
        };
        self.annotated = true;
        let mut changed = false;
        let mut proposed = HashSet::new();
        for &(i, j) in picks {
            proposed.insert(self.right[j].pos);
            let Some(row) = rows.get_mut(self.left[i].pos) else {
                continue;
            };
            if row.value == "One list" {
                row.value = "Suggested".into();
                row.subtitle = format!("Review match   ·   {}", self.right[j].label).into();
                changed = true;
            }
        }
        self.extras.retain(|row| {
            row.key
                .as_str()
                .parse::<usize>()
                .map_or(true, |j| !proposed.contains(&j))
        });
        changed
    }
    fn show(&self, u: &Labs) {
        let Some(picks) = &self.picks else { return };
        if picks.is_empty() {
            u.set_mirror_hint("No suggestions. Select two names manually.".into());
            return;
        }
        let current = (u.get_left_index() as usize, u.get_right_index() as usize);
        let next = picks
            .iter()
            .position(|p| *p == current)
            .map_or(0, |i| (i + 1) % picks.len());
        let (i, j) = picks[next];
        u.set_left_index(i as i32);
        u.set_right_index(j as i32);
        u.set_mirror_hint(
            format!(
                "Suggestion {} of {}   ·   Review before linking",
                next + 1,
                picks.len()
            )
            .into(),
        );
    }
    pub(crate) fn suggest(&mut self, u: &Labs) -> R<()> {
        if self.worker.is_some() || !u.get_mirror_open() || !u.get_mirror_mapping() {
            return Ok(());
        }
        if u.get_mirror_left().row_count() != self.left.len()
            || u.get_mirror_right().row_count() != self.right.len()
        {
            self.reset(u);
            return Err("Comparison changed. Reopen Mirror.".into());
        }
        if self.picks.is_none() {
            if self.left.is_empty() || self.right.is_empty() {
                self.picks = Some(vec![]);
            } else {
                let work = self
                    .source
                    .iter()
                    .map(String::len)
                    .sum::<usize>()
                    .saturating_mul(self.target.iter().map(String::len).sum::<usize>());
                if work > 4_000_000 {
                    let a = self.source.clone();
                    let b = self.target.clone();
                    let cancel = self.cancelled.clone();
                    let (tx, rx) = mpsc::channel();
                    std::thread::Builder::new()
                        .name("mirror-suggestions".into())
                        .spawn(move || {
                            let hits =
                                crate::matcher::suggestions_until(&names(&a), &names(&b), || {
                                    cancel.load(Ordering::Relaxed)
                                });
                            let _ = tx.send(hits);
                        })
                        .map_err(err)?;
                    self.worker = Some(rx);
                    u.set_left_index(-1);
                    u.set_right_index(-1);
                    u.set_mirror_hint("Comparing names…".into());
                    u.set_mirror_scanning(true);
                    return Ok(());
                }
                let hits = crate::matcher::suggestions(&names(&self.source), &names(&self.target));
                self.picks = Some(translate(hits, &self.left, &self.right));
            }
        }
        self.show(u);
        Ok(())
    }
    pub(crate) fn poll(&mut self, u: &Labs) {
        if !u.get_mirror_open() || !u.get_mirror_mapping() {
            self.reset(u);
            return;
        }
        let Some(rx) = &self.worker else {
            u.set_mirror_scanning(false);
            return;
        };
        match rx.try_recv() {
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                u.set_mirror_hint("Search interrupted. Try again.".into())
            }
            Ok(picks) => {
                self.picks = Some(translate(picks, &self.left, &self.right));
                self.show(u)
            }
        }
        self.worker = None;
        u.set_mirror_scanning(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn report_replaced_with_identical_labels_cannot_retarget_selection() {
        let make = |scope: &str, id: &str| {
            list(std::iter::once(("Hero".into(), id.into(), "Locked")), scope)
        };
        let previous = make("A", "10");
        assert!(selected(&previous, &make("B", "10"), 0, "Hero").is_err());
        assert!(selected(&previous, &make("A", "20"), 0, "Hero").is_err());
        assert_eq!(
            selected(&previous, &make("A", "10"), 0, "Hero").unwrap(),
            previous[0].identity
        );
    }
    #[test]
    fn original_order_is_independent_of_sorted_id_labels() {
        let make = |ids: [&str; 2]| {
            list(
                ids.into_iter()
                    .map(|id| ("Hero".into(), id.into(), "Locked")),
                "",
            )
        };
        let (mut l, mut r) = (make(["8", "2"]), make(["z", "a"]));
        l.reverse();
        r.reverse();
        assert_eq!(translate(vec![(0, 0), (1, 0)], &l, &r), [(1, 1), (0, 1)]);
    }
}
