use super::{
    gpd,
    review::{self, Award, GameView},
    R,
};
use crate::{classic, desk, err, model, App, Db, Labs};
use sha2::{Digest, Sha256};
use slint::Model;
use std::io::Read;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{SystemTime, UNIX_EPOCH};

enum Output {
    Profile(Vec<GameView>, String),
    Report(GameView, String),
    Dates(Vec<review::Reference>),
}
#[derive(Default)]
pub(super) struct Review {
    games: Vec<GameView>,
    current: Option<usize>,
    picked: Option<usize>,
    worker: Option<Receiver<R<Output>>>,
    source: String,
}
fn read(path: PathBuf, op: String, id: String) -> R<Output> {
    let f = super::open(&path)?;
    let limit = match op.as_str() {
        "profile" => 128 * 1024 * 1024,
        "gpd" => 32 * 1024 * 1024,
        "dates" => 2 * 1024 * 1024,
        _ => 8 * 1024 * 1024,
    };
    let mut bytes = Vec::new();
    if f.metadata().map_err(err)?.len() > limit {
        return Err("File is too large for this view.".into());
    }
    f.take(limit + 1).read_to_end(&mut bytes).map_err(err)?;
    if bytes.len() as u64 > limit {
        return Err("File grew during import. Try again.".into());
    }
    let hash = format!("{:x}", Sha256::digest(&bytes));
    if matches!(op.as_str(), "profile" | "gpd") {
        if op == "gpd" && !bytes.starts_with(b"XDBF") {
            return Err("Choose a standalone game or dashboard GPD.".into());
        }
        let stem = path
            .file_stem()
            .and_then(|v| v.to_str())
            .unwrap_or_default();
        return Ok(Output::Profile(gpd::load(&bytes, stem)?, hash));
    }
    let data = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    let parse_json = || serde_json::from_slice(data).map_err(|_| "Choose a valid JSON document.");
    if op == "dates" {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(err)?
            .as_secs();
        if data.iter().find(|c| !c.is_ascii_whitespace()) == Some(&b'<') {
            let html = std::str::from_utf8(data).map_err(|_| "Save the HTML page as UTF-8.")?;
            return Ok(Output::Dates(super::saved_page::parse(html, now)?));
        }
        return Ok(Output::Dates(review::reference(&parse_json()?, now)?));
    }
    Ok(Output::Report(review::report(&parse_json()?, &id)?, hash))
}
fn title_id(game: &GameView, mode: i32) -> String {
    if mode == 4 {
        if let Ok(n) = game.id.parse::<u32>() {
            return format!("{n:08X}");
        }
    }
    game.id.clone()
}
fn when(a: &Award) -> String {
    let mut parts = vec![];
    if !a.id.is_empty() {
        parts.push(format!("ID {}", a.id))
    }
    if !a.points.is_empty() {
        parts.push(format!("{} G", a.points))
    }
    if !a.date.is_empty() {
        parts.push(a.date.clone())
    }
    if !a.reference.is_empty() {
        parts.push(format!("Reference  {}", a.reference))
    }
    parts.join("   ·   ")
}
impl Review {
    fn game(&self) -> Option<&GameView> {
        self.games.get(self.current?)
    }
    fn clear(&mut self, u: &Labs) {
        self.picked = None;
        u.set_legacy_selected(false);
        u.set_legacy_note("".into());
        u.set_legacy_picked("".into());
        u.set_legacy_query("".into());
    }
    fn render(&self, u: &Labs) {
        let q = u.get_legacy_query().to_lowercase();
        let mode = u.get_legacy_mode();
        let rows = if let Some(g) = self.game() {
            u.set_legacy_heading(format!("{}    ·    {}", g.title, title_id(g, mode)).into());
            g.awards
                .iter()
                .enumerate()
                .filter_map(|(i, a)| {
                    let desc = when(a);
                    if !q.is_empty()
                        && !format!("{} {desc} {} {}", a.name, a.state, a.description)
                            .to_lowercase()
                            .contains(&q)
                    {
                        return None;
                    }
                    Some(desk::line(
                        a.name.as_str(),
                        desc,
                        i.to_string(),
                        a.state.as_str(),
                    ))
                })
                .collect()
        } else {
            u.set_legacy_heading(
                match mode {
                    4 => "Profile browser",
                    3 => "GFWL games",
                    _ => "Achievement timelines",
                }
                .into(),
            );
            self.games
                .iter()
                .enumerate()
                .filter_map(|(i, g)| {
                    if u.get_legacy_running() && !g.visible {
                        return None;
                    }
                    let id = title_id(g, mode);
                    if !q.is_empty()
                        && !format!("{} {id} {}", g.title, g.id)
                            .to_lowercase()
                            .contains(&q)
                    {
                        return None;
                    }
                    Some(desk::line(
                        g.title.as_str(),
                        format!("{id}   ·   {}", g.desc),
                        i.to_string(),
                        if g.visible {
                            "Window matched"
                        } else {
                            "Open  ›"
                        },
                    ))
                })
                .collect()
        };
        u.set_legacy_detail(self.current.is_some());
        u.set_legacy_rows(model(rows));
    }
    fn open_row(&mut self, db: &Db, u: &Labs, i: i32) -> R<()> {
        let ix: usize = u
            .get_legacy_rows()
            .row_data(i as usize)
            .ok_or("Choose a visible row.")?
            .key
            .parse()
            .map_err(err)?;
        if let Some(g) = self.game() {
            let row = g.awards.get(ix).ok_or("Choose an achievement.")?;
            u.set_legacy_note(db.get("legacy-notes", &self.note_key(g, row)).into());
            u.set_legacy_status(
                if row.description.is_empty() {
                    format!("{}    {}", row.name, when(row))
                } else {
                    format!("{}    {}", row.name, row.description)
                }
                .into(),
            );
            self.picked = Some(ix);
            u.set_legacy_picked(ix.to_string().into());
            u.set_legacy_selected(true);
            return Ok(());
        }
        let game = self.games.get_mut(ix).ok_or("Choose a game.")?;
        if game.awards.is_empty() && u.get_legacy_mode() != 4 {
            let saved = db.get("report", &game.id);
            let report: crate::Facts = serde_json::from_str(&saved).unwrap_or_default();
            if !report.is_empty() {
                game.awards = report
                    .into_iter()
                    .filter(|v| v.1 == "Achievement")
                    .map(|(name, _, state)| Award {
                        name,
                        state,
                        ..Default::default()
                    })
                    .collect();
            }
            if !game.awards.is_empty() {
                game.scope = format!("{:x}", Sha256::digest(saved.as_bytes()));
            } else {
                game.awards = crate::packs(&game.id)
                    .into_iter()
                    .map(|(name, _, id)| Award {
                        id,
                        name,
                        state: "Definition".into(),
                        ..Default::default()
                    })
                    .collect();
            }
        }
        let hint = if game.awards.is_empty() {
            "No achievement list in this backup or catalog. Load an Xbox report for this title."
        } else {
            "Choose an achievement to review. Compare dates accepts saved Exophase JSON or a fully loaded HTML page."
        };
        u.set_legacy_status(hint.into());
        self.current = Some(ix);
        self.clear(u);
        Ok(())
    }
    fn note_key(&self, g: &GameView, a: &Award) -> String {
        let scope = if g.scope.is_empty() {
            &self.source
        } else {
            &g.scope
        };
        serde_json::json!([scope, g.id, a.id, a.name]).to_string()
    }
    fn export(&self, db: &Db, u: &Labs) -> R<String> {
        let mut rows = vec![];
        let detail = self.game();
        for row in u.get_legacy_rows().iter() {
            let i: usize = row.key.parse().map_err(err)?;
            if let Some(g) = detail {
                let a = g.awards.get(i).ok_or("Refresh the list first.")?;
                rows.push(vec![
                    title_id(g, u.get_legacy_mode()),
                    g.title.clone(),
                    a.id.clone(),
                    a.name.clone(),
                    a.state.clone(),
                    a.points.clone(),
                    a.date.clone(),
                    a.reference.clone(),
                    a.description.clone(),
                    db.get("legacy-notes", &self.note_key(g, a)),
                ]);
            } else {
                let g = self.games.get(i).ok_or("Refresh the list first.")?;
                rows.push(vec![
                    title_id(g, u.get_legacy_mode()),
                    g.title.clone(),
                    g.desc.clone(),
                    g.awards.len().to_string(),
                    g.visible.to_string(),
                ]);
            }
        }
        if detail.is_some() {
            classic::save_csv(
                "Achievement review.csv",
                "Title ID,Game,Achievement ID,Name,Status,Points,Date UTC,Reference UTC,Description,Local note",
                rows,
            )
        } else {
            classic::save_csv(
                "Game review.csv",
                "Title ID,Game,Details,Loaded achievements,Window matched",
                rows,
            )
        }
    }
    fn accept(&mut self, u: &Labs, out: Output) -> R<()> {
        match out {
            Output::Profile(games, hash) => {
                self.games = games;
                self.source = hash;
                self.current = None;
                self.clear(u);
                u.set_legacy_status(
                    format!(
                        "{} games read from the backup. Select a row to inspect achievements.",
                        self.games.len()
                    )
                    .into(),
                );
            }
            Output::Report(mut game, hash) => {
                let ix = self.games.iter().position(|v| v.id == game.id);
                if let Some(i) = ix {
                    if game.title == format!("Title {}", game.id) {
                        game.title = self.games[i].title.clone()
                    }
                    game.visible = self.games[i].visible;
                }
                game.scope = hash;
                let i = if let Some(i) = ix {
                    self.games[i] = game;
                    i
                } else {
                    self.games.push(game);
                    self.games.len() - 1
                };
                self.current = Some(i);
                self.clear(u);
                u.set_legacy_status(if u.get_legacy_mode() == 4 {
                    "Showing the report for this game. Reopen the backup to restore the original view."
                } else {
                    "Showing your report. Use Compare dates to review a reference or close to return to the catalog."
                }.into());
            }
            Output::Dates(entries) => {
                let i = self.current.ok_or("Select a title first.")?;
                let windows8 = u.get_legacy_mode() == 6
                    || (u.get_legacy_mode() == 7
                        && (self.games[i].desc.starts_with("Windows 8")
                            || crate::catalogue()
                                .iter()
                                .any(|g| g.id == self.games[i].id && g.is_windows8())));
                let count = review::compare(&mut self.games[i].awards, &entries, windows8)?;
                self.clear(u);
                u.set_legacy_status(
                    format!(
                        "{count} of {} reference entries matched. Export CSV to compare dates.",
                        entries.len()
                    )
                    .into(),
                );
            }
        }
        Ok(())
    }
}
impl App {
    pub(crate) fn legacy_cmd(&mut self, u: &Labs, op: &str, i: i32) -> R<()> {
        let view = &mut self.hub.legacy.review;
        if op == "poll" {
            let out = match view.worker.as_ref().map(|rx| rx.try_recv()) {
                Some(Ok(v)) => v,
                Some(Err(TryRecvError::Empty)) => return Ok(()),
                _ => Err("The local read stopped unexpectedly.".into()),
            };
            view.worker = None;
            u.set_legacy_loading(false);
            view.accept(u, out?)?;
            view.render(u);
            return Ok(());
        }
        if op == "close" {
            u.set_legacy_open(false);
            u.set_legacy_rows(model(vec![]));
            u.set_legacy_loading(false);
            *view = Review::default();
            view.clear(u);
            return Ok(());
        }
        if view.worker.is_some() {
            return Err("Finish the local read first.".into());
        }
        match op {
            "open" => {
                if !matches!(i, 3 | 4 | 6 | 7) {
                    return Err("Choose a legacy platform.".into());
                }
                *view = Review::default();
                u.set_legacy_mode(i);
                u.set_legacy_open(true);
                u.set_legacy_running(false);
                if i != 4 {
                    view.games = review::games(i, &self.lib)
                }
                u.set_legacy_status(match i{4=>"Open a profile backup or GPD file from a fixed local drive. Use Backup tools to verify a second copy.",3=>"Choose a catalog title or match currently visible game windows. Load a report for saved progress.",_=>"Select a Windows title or open an Xbox achievement report. Use Compare dates to review a reference."}.into());
                view.clear(u);
            }
            "filter" => {}
            "pick" => view.open_row(&self.db, u, i)?,
            "back" => {
                view.current = None;
                view.clear(u);
                u.set_legacy_status("Choose a game to inspect its achievements.".into());
            }
            "scan" => {
                if self.qa || self.mock {
                    return Err("Window matching is disabled in offline tests.".into());
                }
                let count = review::detect(&mut view.games, &review::visible_titles());
                u.set_legacy_status(
                    format!(
                        "{count} matching window titles. A match does not establish a connection."
                    )
                    .into(),
                );
                u.set_legacy_running(count > 0);
                view.clear(u);
            }
            "running" => {
                u.set_legacy_running(!u.get_legacy_running());
            }
            "note" => {
                let g = view.game().ok_or("Choose a game.")?;
                let a = g
                    .awards
                    .get(view.picked.ok_or("Select an achievement first.")?)
                    .ok_or("Select an achievement first.")?;
                let note = u.get_legacy_note();
                if note.len() > 4096 {
                    return Err("Shorten the note to at most 4 KB.".into());
                }
                self.db
                    .set("legacy-notes", &view.note_key(g, a), note.trim())?;
                u.set_legacy_status("Note saved locally. The source file was not modified.".into());
            }
            "csv" => {
                if self.qa || self.mock {
                    return Err("Saving files is disabled in this preview.".into());
                }
                u.set_legacy_status(view.export(&self.db, u)?.into());
            }
            "profile" | "gpd" | "report" | "dates" => {
                if self.qa || self.mock {
                    return Err("File selection is disabled in this preview.".into());
                }
                let dialog = rfd::FileDialog::new();
                let dialog = match op {
                    "profile" => dialog.set_title("Select an Xbox 360 CON backup or GPD"),
                    "gpd" => dialog
                        .set_title("Choose a standalone game or dashboard GPD")
                        .add_filter("GPD", &["gpd"]),
                    "report" => dialog
                        .set_title("Load saved Xbox achievement report")
                        .add_filter("JSON", &["json"]),
                    _ => dialog
                        .set_title("Choose saved Exophase data for the same edition")
                        .add_filter("JSON or HTML", &["json", "html", "htm"]),
                };
                if let Some(p) = dialog.pick_file() {
                    let id = view.game().map(|g| g.id.clone()).unwrap_or_default();
                    let op = op.to_owned();
                    let (send, recv) = mpsc::channel();
                    std::thread::Builder::new()
                        .name("legacy-local-read".into())
                        .spawn(move || {
                            let _ = send.send(read(p, op, id));
                        })
                        .map_err(err)?;
                    view.worker = Some(recv);
                    u.set_legacy_loading(true);
                    u.set_legacy_status("Checking local data…".into())
                }
            }
            _ => return Err("Unknown legacy action.".into()),
        }
        view.render(u);
        Ok(())
    }
}
