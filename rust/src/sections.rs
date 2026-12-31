//! Stable sections for the main achievement list and the game session queue.
use super::*;

pub struct Layout {
    pub names: Vec<String>,
    pub groups: Vec<usize>,
    pub order: Vec<usize>,
}
fn norm(s: &str) -> String {
    s.trim().to_lowercase()
}
impl Layout {
    pub fn new(rows: &Facts, defs: &Facts, info: &[xbox::AwardInfo]) -> Self {
        let mut names = vec!["Base game".to_string()];
        let mut by_name: HashMap<String, Option<usize>> = HashMap::new();
        let mut by_id = HashMap::new();
        for (n, p, k) in defs {
            let p = p.trim();
            let g = if p.is_empty() || p.eq_ignore_ascii_case("Base game") || p.eq_ignore_ascii_case("Main game") {
                0
            } else if let Some(i) = names.iter().position(|v| v == p) {
                i
            } else {
                names.push(p.to_string());
                names.len() - 1
            };
            let key = norm(n);
            by_name
                .entry(key.clone())
                .and_modify(|v| *v = None)
                .or_insert(Some(g));
            by_id.insert((key, k.as_str()), g);
        }
        let other = names.len();
        names.push(
            if defs.is_empty() {
                "Achievements"
            } else {
                "Unassigned"
            }
            .to_owned(),
        );
        let mut freq = HashMap::new();
        for (n, _, _) in rows {
            *freq.entry(norm(n)).or_insert(0) += 1;
        }
        let groups: Vec<usize> = rows
            .iter()
            .enumerate()
            .map(|(i, (n, _, s))| {
                let key = norm(n);
                let id = info
                    .get(i)
                    .map(|a| a.id.as_str())
                    .or_else(|| s.strip_prefix('#'));
                // An ID without a matching name is insufficient across editions.
                id.and_then(|id| by_id.get(&(key.clone(), id)).copied())
                    .or_else(|| {
                        if freq[&key] == 1 {
                            by_name.get(&key).copied().flatten()
                        } else {
                            None
                        }
                    })
                    .unwrap_or(other)
            })
            .collect();
        let mut order: Vec<usize> = (0..rows.len()).collect();
        order.sort_by_key(|i| groups[*i]);
        Self {
            names,
            groups,
            order,
        }
    }
    pub fn name(&self, i: usize) -> &str {
        &self.names[self.groups[i]]
    }
    #[cfg(test)]
    pub fn headers(&self, rows: &Facts, indices: &[usize], rich: bool) -> Vec<PackLine> {
        self.headers_collapsible(rows, indices, rich, &HashSet::new()).1
    }
    pub fn headers_collapsible(
        &self,
        rows: &Facts,
        indices: &[usize],
        rich: bool,
        collapsed: &HashSet<String>,
    ) -> (Vec<Option<usize>>, Vec<PackLine>) {
        let mut counts = vec![(0usize, 0usize, 0usize); self.names.len()];
        for (i, (_, _, v)) in rows.iter().enumerate() {
            let g = self.groups[i];
            counts[g].1 += 1;
            if records::earned(v) {
                counts[g].0 += 1;
            }
        }
        for &i in indices {
            counts[self.groups[i]].2 += 1;
        }
        let mut last = None;
        let mut offset = 0;
        let mut slots = Vec::with_capacity(indices.len());
        let mut lines = Vec::with_capacity(indices.len());
        for &i in indices {
            let group = self.groups[i];
            let start = last != Some(group);
            last = Some(group);
            let name = &self.names[group];
            let is_collapsed = collapsed.contains(name);
            if is_collapsed && !start {
                continue;
            }
            let mut line = PackLine {
                offset,
                collapsed: is_collapsed,
                header_only: is_collapsed,
                ..Default::default()
            };
            if start {
                line.label = name.as_str().into();
                let (done, total, shown) = counts[group];
                let suffix = if shown != total {
                    format!("   ·   {shown} shown")
                } else {
                    String::new()
                };
                line.summary = if rows[i].2.starts_with('#') {
                    format!("{total} achievements{suffix}")
                } else {
                    format!("{done} earned   /   {total}{suffix}")
                }
                .into();
                offset += 34;
            }
            lines.push(line);
            if is_collapsed {
                slots.push(None);
            } else {
                offset += if rich { 88 } else { 64 };
                slots.push(Some(i));
            }
        }
        (slots, lines)
    }
}
// The Slint list adds 34px to section starts. Map scroll position to real
// indices without loading the complete model or misaligning the icon cache.
pub fn visible_start(ui: &Labs) -> usize {
    let rows = ui.get_pack_lines();
    let top = (-ui.get_badge_scroll()).max(0.) as i32;
    let (mut lo, mut hi) = (0, rows.row_count());
    while lo < hi {
        let mid = (lo + hi) / 2;
        if rows.row_data(mid).is_some_and(|r| r.offset <= top) {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo.saturating_sub(3)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn row(a: &str, b: &str, c: &str) -> (String, String, String) {
        (a.into(), b.into(), c.into())
    }
    #[test]
    fn dlc_sections_keep_order_icons_filters_and_unknowns() {
        let defs = vec![
            row("A", "", "1"),
            row("B", "Episode 1", "2"),
            row("C", "Update 2", "3"),
            row("D", "Episode 1", "4"),
        ];
        let facts = vec![
            row("C", "", "Locked"),
            row("B", "", "Earned"),
            row("extra", "", "Locked"),
            row("A", "", "Locked"),
            row("D", "", "Locked"),
        ];
        let l = Layout::new(&facts, &defs, &[]);
        assert_eq!(l.order, [3, 1, 4, 0, 2]);
        let h = l.headers(&facts, &l.order, true);
        assert_eq!(
            h.iter().map(|p| p.offset).collect::<Vec<_>>(),
            [0, 122, 244, 332, 454]
        );
        assert_eq!(h[0].label, "Base game");
        assert_eq!(h[2].label, "");
        assert_eq!(h[4].label, "Unassigned");
        let filtered = l.headers(&facts, &[4, 0], true);
        assert_eq!(filtered[0].label, "Episode 1");
        assert!(filtered[0].summary.contains("1 shown"));
        assert_eq!(filtered[1].label, "Update 2");
        assert_eq!(
            records::breakdown(&defs, &vec![row("C", "Achievement", "Earned")])
                .iter()
                .find(|r| r.0 == "Update 2")
                .unwrap()
                .2,
            "1 / 1 earned"
        );
    }
    #[test]
    fn duplicate_names_need_matching_id() {
        let defs = vec![row("Same", "", "1"), row("Same", "DLC", "2")];
        let rows = vec![row("Same", "", "Earned"), row("Same", "", "Locked")];
        let l = Layout::new(
            &rows,
            &defs,
            &[xbox::AwardInfo {
                id: "2".into(),
                ..Default::default()
            }],
        );
        assert_eq!(l.name(0), "DLC");
        assert_eq!(l.name(1), "Unassigned");
    }
    #[test]
    fn base_aliases_fold_together_and_catalogue_filters_keep_identity() {
        let defs = vec![
            row("A", " Main Game ", "1"),
            row("B", "Bonus 1", "2"),
            row("C", "base GAME", "3"),
            row("D", "Bonus 10", "4"),
        ];
        let rows = vec![
            row("A", "", "#1"),
            row("B", "", "#2"),
            row("C", "", "#3"),
            row("D", "", "#4"),
        ];
        let layout = Layout::new(&rows, &defs, &[]);
        let folded = HashSet::from(["Base game".to_owned(), "Bonus 1".to_owned()]);
        let (slots, hdr) = layout.headers_collapsible(&rows, &layout.order, false, &folded);
        assert_eq!(slots, [None, None, Some(3)]);
        assert_eq!(hdr[0].label, "Base game");
        assert_eq!(hdr[0].summary, "2 achievements");
        assert_eq!(hdr[2].label, "Bonus 10");
        assert_eq!(hdr[2].offset, 68);
        let (filtered, hdr) = layout.headers_collapsible(&rows, &[2, 3], false, &folded);
        assert_eq!(filtered, [None, Some(3)]);
        assert_eq!(hdr[0].label, "Base game");
        assert!(hdr[0].summary.contains("1 shown"));
        assert_eq!(hdr[1].offset, 34);
        assert!(!hdr[1].collapsed);
    }

    #[test]
    fn collapsible_sections_hide_items_and_preserve_headers() {
        let defs = vec![
            row("A", "", "1"),
            row("B", "Episode 1", "2"),
            row("C", "Episode 1", "3"),
            row("D", "Update 2", "4"),
        ];
        let facts = vec![
            row("A", "", "Earned"),
            row("B", "", "Locked"),
            row("C", "", "Earned"),
            row("D", "", "Locked"),
        ];
        let l = Layout::new(&facts, &defs, &[]);
        let mut collapsed = HashSet::new();
        collapsed.insert("Episode 1".to_owned());
        let (slots, lines) = l.headers_collapsible(&facts, &l.order, true, &collapsed);
        // Base game (1 item) + Episode 1 (1 collapsed header) + Update 2 (1 item) = 3 rows
        assert_eq!(slots, vec![Some(0), None, Some(3)]);
        assert_eq!(lines.len(), 3);
        assert!(!lines[0].collapsed && !lines[0].header_only && lines[0].label == "Base game");
        assert!(lines[1].collapsed && lines[1].header_only && lines[1].label == "Episode 1");
        assert_eq!(lines[1].offset, 122);
        assert_eq!(lines[2].offset, 156); // 122 + 34 (header-only)
        assert!(!lines[2].collapsed && !lines[2].header_only && lines[2].label == "Update 2");
    }
}
