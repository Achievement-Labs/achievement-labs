use super::*;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::collections::BTreeMap;
use std::io::Write;

fn copy_id(u: &Labs, s: &str) -> R<String> {
    use windows_sys::Win32::{
        Foundation::GlobalFree,
        System::{
            DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData},
            Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE},
        },
    };
    if s.parse::<u32>().unwrap_or_default() == 0 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err("Select a valid title first.".into());
    }
    let handle = u.window().window_handle();
    let Ok(RawWindowHandle::Win32(win)) = handle.window_handle().map(|h| h.as_raw()) else {
        return Err("Window unavailable.".into());
    };
    let data: Vec<u16> = s.encode_utf16().chain([0]).collect();
    unsafe {
        // Windows owns the movable allocation only after a successful SetClipboardData.
        let buf = GlobalAlloc(GMEM_MOVEABLE, data.len() * 2);
        if buf.is_null() {
            return Err("Copy failed.".into());
        }
        let p = GlobalLock(buf);
        if p.is_null() {
            GlobalFree(buf);
            return Err("Copy failed.".into());
        }
        std::ptr::copy_nonoverlapping(data.as_ptr(), p.cast(), data.len());
        GlobalUnlock(buf);
        if OpenClipboard(win.hwnd.get() as _) == 0 {
            GlobalFree(buf);
            return Err("Clipboard busy. Try Copy ID again.".into());
        }
        let success = EmptyClipboard() != 0 && !SetClipboardData(13, buf).is_null();
        CloseClipboard();
        if !success {
            GlobalFree(buf);
            return Err("Could not copy the title ID.".into());
        }
    }
    Ok(format!("Copied title ID {s}."))
}
pub(super) fn save_csv(file: &str, head: &str, rows: Vec<Vec<String>>) -> R<String> {
    if rows.is_empty() {
        return Err("There are no rows to export.".into());
    }
    let Some(p) = rfd::FileDialog::new()
        .set_file_name(file)
        .add_filter("CSV", &["csv"])
        .save_file()
    else {
        return Ok(String::new());
    };
    let mut f = std::io::BufWriter::new(
        fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(p)
            .map_err(|_| "Choose an unused file name.")?,
    );
    write!(f, "\u{feff}{head}\r\n").map_err(err)?;
    for r in &rows {
        write!(
            f,
            "{}\r\n",
            r.iter()
                .map(|s| insights::csv_text(s))
                .collect::<Vec<_>>()
                .join(",")
        )
        .map_err(err)?;
    }
    f.flush().map_err(err)?;
    Ok(format!("Exported {} rows.", group(rows.len())))
}
fn fill_known(list: &[Game], known: &HashMap<String, u32>) -> (Vec<Game>, usize) {
    let mut updated = list.to_vec();
    let mut count = 0;
    for g in &mut updated {
        if let Some(&v) = known.get(&g.id) {
            if g.total == 0 && v > 0 && v >= g.completed {
                g.total = v;
                count += 1;
            }
        }
    }
    (updated, count)
}
fn catalog_totals() -> R<HashMap<String, u32>> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Total {
        title_id: String,
        total_achievements: Option<u32>,
    }
    #[derive(serde::Deserialize)]
    struct Catalog {
        #[serde(rename = "Titles")]
        titles: Vec<Total>,
    }
    let c: Catalog = serde_json::from_reader(flate2::read::GzDecoder::new(
        &include_bytes!("../assets/titles.gz")[..],
    ))
    .map_err(err)?;
    Ok(c.titles
        .into_iter()
        .filter_map(|t| Some((t.title_id, t.total_achievements?)))
        .collect())
}
pub(crate) fn detail_csv(u:&Labs)->(&'static str,Vec<Vec<String>>){
    if u.get_tab()==1 {
        // Export the visible, committed values. Draft text stays in the editor.
        let id = u.get_game().id.to_string();
        let rows = u.get_stat_rows().iter().map(|r|vec![
            id.clone(),r.name.to_string(),r.source.to_string(),r.current_value.to_string(),
        ]).collect();
        return ("Game statistics.csv",rows);
    }
    let headers = u.get_pack_lines();
    let achievements = u.get_tab() == 0;
    let rows = u
        .get_facts()
        .iter()
        .enumerate()
        .filter(|(index, _)| {
            !achievements || !headers.row_data(*index).is_some_and(|p| p.header_only)
        })
        .map(|(_, r)| {
            vec![
                u.get_game().id.to_string(),
                r.title.to_string(),
                r.subtitle.to_string(),
                r.value.to_string(),
            ]
        })
        .collect();
    ("Game details.csv",rows)
}
mod review;
pub(crate) use review::Picker;
pub(crate) mod monitor;
#[cfg(test)]
fn mirror(xbox:&Facts,other:&platform::PlatformGame)->Vec<DeskRow>{
    review::apply(xbox,other,&vec![]).0
}
impl App {
    pub fn classic(&mut self, u: &Labs, op: &str, arg: &str) -> R<String> {
        if op.starts_with("watch-") {return self.watch_command(u,op)}
        match op {
            "toggle-section" => {
                let label = arg.trim();
                if u.get_tab() == 0 && !label.is_empty() {
                    let scroll = u.get_badge_scroll();
                    if !self.hub.collapsed_sections.remove(label) {
                        self.hub.collapsed_sections.insert(label.to_owned());
                    }
                    self.filter_facts(u);
                    // The toggled header keeps its offset. Avoid jumping to the first pack.
                    if scroll < 0.0 {
                        u.set_badge_scroll(scroll);
                        self.queue_badges(u);
                    }
                    self.sync_unlock_rows(u);
                }
            }
            "reopen" => {
                let prev = u.get_game().id;
                let list = self.games(u);
                let found = self
                    .order
                    .iter()
                    .find(|i| list[**i].id == prev.as_str())
                    .or_else(|| self.order.first());
                if let Some(&k) = found {
                    u.set_choice(list[k].id.as_str().into());
                }
            }
            "copy" => return copy_id(u, arg),
            "platform" => {
                let f: i32 = arg.parse().map_err(err)?;
                if !(1..=5).contains(&f) {
                    return Err("Choose a supported platform.".into());
                }
                self.desk_action(u, "page", "2")?;
                u.set_desk_filter(f);
                self.desk_action(u, "filter", "")?;
            }
            "game-csv" => {
                let (name,rows)=detail_csv(u);
                return save_csv(name,"Title ID,Name,Category,Value",rows);
            }
            "support" => {
                let rows = self
                    .order
                    .iter()
                    .map(|&i| &self.games(u)[i])
                    .filter(|g| g.definitions > 0 || !g.stats.is_empty())
                    .map(|g| {
                        vec![
                            g.id.clone(),
                            g.name.clone(),
                            g.platform.clone(),
                            g.definitions.to_string(),
                            g.stats.clone(),
                            g.achievements_type.clone().unwrap_or_default(),
                        ]
                    })
                    .collect();
                return save_csv(
                    "Catalogue coverage.csv",
                    "Title ID,Title,Platform,Definitions,Statistics,Achievement type",
                    rows,
                );
            }
            "totals" => {
                if self.lib.iter().all(|g| g.total > 0) {
                    return Ok("No missing totals in this library.".into());
                }
                let (games, n) = fill_known(&self.lib, &catalog_totals()?);
                if n == 0 {
                    return Ok(
                        "No compatible missing totals found in the bundled catalogue.".into(),
                    );
                }
                let Some(path) = rfd::FileDialog::new()
                    .set_title("Save a new library with catalogue totals")
                    .set_file_name("Library with totals.json")
                    .add_filter("JSON", &["json"])
                    .save_file()
                else {
                    return Ok(String::new());
                };
                let bytes = library_copy(&games)?;
                let mut out = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&path)
                    .map_err(|_| "Choose an unused file name.")?;
                out.write_all(&bytes).map_err(err)?;
                out.sync_all().map_err(err)?;
                drop(out);
                self.lib = Rc::new(load_file(&path)?);
                self.path = Some(path);
                self.totals(u);
                self.refresh(u, true);
                self.updated(u);
                return Ok(format!(
                    "Filled {n} catalogue totals in a separate copy. Opened for this session."
                ));
            }
            "mirror" => {
                if u.get_page() == 6 {
                    return Err("Choose a saved game for a local comparison.".into());
                }
                let Some(g) = self.selected(u) else {
                    return Err("Open a saved game first.".into());
                };
                let mut choices: Vec<_> = platform::snapshots(&self.db)?
                    .into_iter()
                    .map(|(n, p, label, id)| desk::line(n, p, id, label))
                    .collect();
                let mut matching = choices
                    .iter()
                    .enumerate()
                    .filter(|(_, v)| v.title.trim().eq_ignore_ascii_case(g.name.trim()));
                let index = match (matching.next(), matching.next()) {
                    (Some((i, _)), None) => i,
                    _ => {
                        if !choices.is_empty() {
                            choices.insert(
                                0,
                                desk::line(
                                    "Select a platform game",
                                    "Compare saved reports",
                                    "",
                                    "",
                                ),
                            );
                        }
                        0
                    }
                };
                let pinned=self.db.get("mirror-pair-v1",&g.id);
                let index=choices.iter().position(|v|!pinned.is_empty()&&v.key.as_str()==pinned).unwrap_or(index);
                u.set_mirror_mapping(false);
                u.set_mirror_remap(false);
                u.set_mirror_names(model(
                    choices
                        .iter()
                        .map(|v| format!("{}   ·   {}", v.title, v.subtitle).into())
                        .collect(),
                ));
                u.set_mirror_games(model(choices));
                u.set_mirror_query("".into());
                u.set_mirror_diff(false);
                u.set_mirror_extras(false);
                u.set_mirror_pc_first(false);
                u.set_mirror_remap(false);
                u.set_mirror_index(index as i32);
                u.set_mirror_open(true);
                self.classic(u, "pair", "")?;
            }
            "suggest-pair"|"poll-pairs" => {
                if op=="suggest-pair"{self.picker.suggest(u)?;}else{self.picker.poll(u);}
                if self.picker.annotate(&mut self.pairs){
                    u.set_mirror_extra_count(self.picker.extras.len() as i32);
                    self.classic(u,"diff","")?;
                }
            }
            "pair"|"map-save"|"map-ignore"|"map-undo"|"pin-pair" => {
                self.pairs.clear();
                if op!="map-save" && op!="map-ignore" {self.picker.reset(u);}
                u.set_mirror_pinned(false);
                u.set_mirror_maps(0);
                u.set_mirror_rows(model(vec![]));
                let Some(row) = u.get_mirror_games().row_data(u.get_mirror_index() as usize) else {
                    self.picker.reset(u);
                    return Ok(String::new());
                };
                if row.key.is_empty() {
                    self.picker.reset(u);
                    return Ok(String::new());
                }
                let id = u.get_game().id;
                let (mut base,other) = match self.hub.monitor.view(&id,&row.key){
                    Some(view)=>view,
                    None=>match monitor::saved_reports(&self.db,&id,&row.key){
                        Ok(v)=>v,
                        Err(e)=>{self.picker.reset(u);return Err(e)}
                    },
                };
                if base.is_empty() {
                    base = packs(&id);
                    for r in &mut base {
                        r.2.clear();
                    }
                }
                let selection=self.review_pair(u,op,&base,&other,&row.key);
                if let Err(message)=selection{
                    self.picker.reset(u);
                    if op!="pair"{self.classic(u,"pair","")?;}
                    return Err(message)
                }
                self.classic(u, "diff", "")?;
            }
            "diff" => {
                let q = u.get_mirror_query().to_lowercase();
                let rows: Vec<_> = self
                    .pairs
                    .iter()
                    .chain(self.picker.extras.iter().filter(|_|u.get_mirror_extras()))
                    .filter(|v| {
                        (!u.get_mirror_diff() || v.value == "Different")
                            && (v.title.to_lowercase().contains(q.trim())
                                || v.value=="Suggested" && v.subtitle.to_lowercase().contains(q.trim()))
                    })
                    .cloned()
                    .collect();
                u.set_mirror_rows(model(rows));
            }
            "mirror-csv" => {
                return save_csv(
                    "Achievement comparison.csv",
                    "Name,Progress,Comparison",
                    u.get_mirror_rows()
                        .iter()
                        .map(|r| {
                            vec![
                                r.title.to_string(),
                                r.subtitle.to_string(),
                                r.value.to_string(),
                            ]
                        })
                        .collect(),
                )
            }
            "clear-pairs" => {
                u.set_watch_options(false);
                self.picker.reset(u);
                u.set_mirror_mapping(false);
                self.pairs.clear();
                u.set_mirror_open(false);
                u.set_mirror_games(model(vec![]));
                u.set_mirror_names(model(vec![]));
                u.set_mirror_rows(model(vec![]));
            }
            _ => return Err("Unavailable action.".into()),
        }
        Ok(String::new())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn catalogue_totals_sane() {
        assert!(catalog_totals().unwrap().len() > 10000);
    }
    #[test]
    fn never_overwrite_or_undercount() {
        let mut list = demo();
        list[0].total = 0;
        list[1].total = 0;
        let map = HashMap::from([
            (list[0].id.clone(), 164),
            (list[1].id.clone(), 1),
            (list[2].id.clone(), 500),
        ]);
        let (out, n) = fill_known(&list, &map);
        assert_eq!(
            (n, out[0].total, out[1].total, out[2].total, list[0].total),
            (1, 164, 0, 37, 0)
        );
    }
    #[test]
    fn mirror_handles_duplicates_unverified_and_differences() {
        let mut other =
            platform::PlatformGame::parse(include_bytes!("../qa/platform-export.json")).unwrap();
        other.achievements[0].unlocked = Some(true);
        let row = (
            other.achievements[0].name.to_uppercase(),
            "Achievement".into(),
            "Locked".into(),
        );
        let res = mirror(&vec![row.clone()], &other);
        assert!(res.iter().any(|r| r.value == "Different"));
        assert!(res.iter().any(|r| r.value == "One list"));
        assert!(mirror(&vec![row.clone(), row.clone()], &other)
            .iter()
            .any(|r| r.value == "Duplicate"));
        other.achievements[0].unlocked = None;
        assert!(mirror(&vec![row], &other)
            .iter()
            .any(|r| r.value == "Unverified"));
    }
}
