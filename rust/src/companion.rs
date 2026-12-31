//! User-mediated transfer of a single game checklist. No listener, accounts,
//! credentials, filesystem paths or arbitrary text from a paired device.
use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};
use ring::{
    aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_128_GCM},
    rand::{SecureRandom, SystemRandom},
};
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use zeroize::Zeroizing;
const WINDOW: Duration = Duration::from_secs(30 * 60);
const MAX_REPLY: u64 = 96 * 1024;
const MAX_GOALS: usize = 5000;
const TEMPLATE: &str = include_str!("companion/page.html");

#[derive(Default)]
pub(crate) struct Pairing {
    invitation: Option<Invitation>,
    preview: Vec<usize>,
    choices: Vec<(String, String)>,
}
struct Invitation {
    title_id: String,
    report: Report,
    id: String,
    key: Zeroizing<[u8; 16]>,
    created: Instant,
    revealed: bool,
}
#[derive(Serialize)]
struct Report {
    game: String,
    items: Vec<(String, Option<bool>)>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    id: String,
    picks: Vec<usize>,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02X}")).collect()
}
fn random<const N: usize>() -> R<[u8; N]> {
    let mut bytes = [0; N];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| "Windows could not create an invitation.")?;
    Ok(bytes)
}
impl Report {
    fn build(game: &str, facts: &Facts, labels: impl FnOnce() -> Facts) -> R<Self> {
        let mut items = Vec::new();
        let mut seen = HashSet::new();
        let mut add = |name: &str, state| {
            let name = name.trim();
            if !name.is_empty()
                && name.len() <= 1000
                && !name.chars().any(char::is_control)
                && seen.insert(name.to_lowercase())
            {
                items.push((name.to_owned(), state))
            }
        };
        let found = facts.iter().any(|r| r.1 == "Achievement");
        if found {
            for (n, _, state) in facts.iter().filter(|r| r.1 == "Achievement") {
                add(
                    n,
                    if records::earned(state) {
                        Some(true)
                    } else if records::locked(state) {
                        Some(false)
                    } else {
                        None
                    },
                )
            }
        } else {
            for (n, _, _) in labels() {
                add(&n, None)
            }
        }
        if items.is_empty() {
            return Err("No achievement list for this game. Import an achievement report or choose another title.".into());
        }
        if items.len() > MAX_GOALS {
            return Err("This list exceeds 5,000 achievements.".into());
        }
        Ok(Self {
            game: game.chars().take(256).collect(),
            items,
        })
    }
}
impl Invitation {
    fn create(title_id: String, report: Report) -> R<Self> {
        Ok(Self {
            title_id,
            report,
            id: hex(&random::<5>()?),
            key: Zeroizing::new(random()?),
            created: Instant::now(),
            revealed: false,
        })
    }
    fn cipher(&self) -> R<LessSafeKey> {
        UnboundKey::new(&AES_128_GCM, &self.key[..])
            .map(LessSafeKey::new)
            .map_err(|_| "Cannot open this invitation.".into())
    }
    fn html(&self) -> R<String> {
        let mut buf = serde_json::to_vec(&self.report).map_err(err)?;
        if buf.len() > 2 * 1024 * 1024 {
            return Err("The selected game report is too large.".into());
        }
        let nonce = random::<12>()?;
        self.cipher()?
            .seal_in_place_append_tag(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(format!("AL-report-1/{}", self.id).as_bytes()),
                &mut buf,
            )
            .map_err(|_| "Could not protect this game report.")?;
        // Only fixed-format hex/base64 go into the markup. No user-controlled HTML.
        Ok(TEMPLATE
            .replace("@@ID@@", &self.id)
            .replace("@@DATA@@", &STANDARD.encode(buf))
            .replace("@@IV@@", &STANDARD.encode(nonce)))
    }
    fn check(&self) -> R<()> {
        if self.created.elapsed() >= WINDOW {
            return Err("This pairing has expired. Create a new invitation.".into());
        }
        Ok(())
    }
    fn parse(&self, text: &str) -> R<Vec<usize>> {
        self.check()?;
        if !self.revealed {
            return Err("Match the invitation ID and share the key first.".into());
        }
        let invalid = "Select a goals reply from this invitation. No changes were made.";
        if text.len() > MAX_REPLY as usize {
            return Err("The reply is too large.".into());
        }
        let mut parts = text.trim().split('.');
        if parts.next() != Some("ALG1") || parts.next() != Some(self.id.as_str()) {
            return Err(invalid.into());
        }
        let iv: [u8; 12] = STANDARD
            .decode(parts.next().ok_or(invalid)?)
            .map_err(|_| invalid)?
            .try_into()
            .map_err(|_| invalid)?;
        let mut payload = STANDARD
            .decode(parts.next().ok_or(invalid)?)
            .map_err(|_| invalid)?;
        if parts.next().is_some() {
            return Err(invalid.into());
        }
        let json = self
            .cipher()?
            .open_in_place(
                Nonce::assume_unique_for_key(iv),
                Aad::from(format!("AL-goals-1/{}", self.id).as_bytes()),
                &mut payload,
            )
            .map_err(|_| invalid)?;
        let reply: Reply = serde_json::from_slice(json).map_err(|_| invalid)?;
        let mut seen = HashSet::new();
        if reply.id != self.id
            || reply.picks.is_empty()
            || reply.picks.len() > self.report.items.len()
            || reply.picks.iter().any(|&i| {
                i >= self.report.items.len()
                    || !seen.insert(i)
                    || self.report.items[i].1 == Some(true)
            })
        {
            return Err(invalid.into());
        }
        Ok(reply.picks)
    }
    fn add(&self, db: &Db, picks: &[usize]) -> R<usize> {
        let id = self.title_id.as_str();
        self.check()?;
        if !self.revealed || picks.is_empty() {
            return Err("Preview a reply first.".into());
        }
        let raw = db.get("goals-v4", id);
        let mut goals: Facts = if raw.is_empty() {
            vec![]
        } else {
            serde_json::from_str(&raw)
                .map_err(|_| "Existing goals could not be read. They were left untouched.")?
        };
        let before = goals.len();
        let mut seen: HashSet<_> = goals.iter().map(|g| g.0.trim().to_lowercase()).collect();
        for index in picks {
            let (name, done) = self
                .report
                .items
                .get(*index)
                .ok_or("Select a valid return file.")?;
            if *done != Some(true) && seen.insert(name.to_lowercase()) {
                goals.push((name.clone(), "Offline companion".into(), "To do".into()));
            }
        }
        if goals.len() != before {
            records::set_goals(db, id, &goals)?;
        }
        Ok(goals.len() - before)
    }
}
fn qr_image(key: &str) -> R<Image> {
    let qr = qrcode::QrCode::new(key).map_err(err)?;
    let w = qr.width() + 8;
    let unit = 200 / w;
    let side = w * unit;
    let mut rgb = vec![255u8; side * side * 3];
    for y in 0..side {
        for x in 0..side {
            let (a, b) = (x / unit, y / unit);
            if (4..w - 4).contains(&a)
                && (4..w - 4).contains(&b)
                && qr[(a - 4, b - 4)] == qrcode::Color::Dark
            {
                let p = (y * side + x) * 3;
                rgb[p..p + 3].fill(0);
            }
        }
    }
    Ok(Image::from_rgb8(
        slint::SharedPixelBuffer::<slint::Rgb8Pixel>::clone_from_slice(
            &rgb,
            side as u32,
            side as u32,
        ),
    ))
}
fn read_reply(p: &Path) -> R<String> {
    let mut reply = String::new();
    fs::File::open(p)
        .map_err(|_| "Could not open the goals reply.")?
        .take(MAX_REPLY + 1)
        .read_to_string(&mut reply)
        .map_err(|_| "Choose the companion goals file.")?;
    if reply.len() as u64 > MAX_REPLY {
        return Err("The reply is too large.".into());
    }
    Ok(reply)
}

impl Pairing {
    pub(crate) fn cancel(&mut self, u: &Labs) {
        self.invitation = None;
        self.preview.clear();
        u.set_device_key("".into());
        u.set_device_code(Image::default());
        u.set_device_id("".into());
        u.set_device_reply("".into());
        u.set_device_preview(model(vec![]));
        u.set_device_step(0);
        u.set_device_minutes(0);
    }
    fn close(&mut self, u: &Labs) {
        self.cancel(u);
        self.choices.clear();
        u.set_device_titles(model(vec![]));
        u.set_device_query("".into());
        u.set_device_open(false);
        u.set_device_message("".into());
    }
    fn tick(&mut self, u: &Labs) -> R<()> {
        if let Some(i) = &self.invitation {
            if i.check().is_err() {
                self.cancel(u);
                return Err("Pairing expired. Create a new invitation.".into());
            }
            u.set_device_minutes(
                (WINDOW
                    .saturating_sub(i.created.elapsed())
                    .as_secs()
                    .div_ceil(60)) as i32,
            );
        }
        Ok(())
    }
}
impl App {
    pub(crate) fn device_action(&mut self, u: &Labs, op: &str) {
        if let Err(message) = self.device_command(u, op) {
            u.set_device_message(message.into())
        }
    }
    fn device_command(&mut self, u: &Labs, op: &str) -> R<()> {
        let pairing = &mut self.hub.companion;
        if op == "close" {
            pairing.close(u);
            return Ok(());
        }
        if u.get_private_mode() {
            pairing.close(u);
            return Err("Turn off privacy mode before creating a pairing.".into());
        }
        if op == "tick" {
            return pairing.tick(u);
        }
        if op == "open" {
            u.set_device_open(true);
            if pairing.invitation.is_some() {
                return pairing.tick(u);
            }
        } else if !u.get_device_open() {
            return Ok(());
        }
        u.set_device_message("".into());
        if op == "open" || op == "search" || op == "cancel" {
            if op == "cancel" {
                pairing.cancel(u)
            }
            if pairing.invitation.is_some() {
                return Ok(());
            }
            let q = u.get_device_query().trim().to_lowercase();
            pairing.choices = self
                .lib
                .iter()
                .filter(|g| {
                    g.id.parse::<u32>().is_ok_and(|id| id > 0)
                        && (q.is_empty() || g.id.contains(&q) || g.name.to_lowercase().contains(&q))
                })
                .map(|g| (g.id.clone(), g.name.clone()))
                .collect();
            pairing.choices.sort_by_cached_key(|g| g.1.to_lowercase());
            if pairing.choices.is_empty() && !q.is_empty() {
                pairing.choices = catalogue()
                    .into_iter()
                    .filter(|g| g.id == q || g.name.to_lowercase().contains(&q))
                    .take(100)
                    .map(|g| (g.id, g.name))
                    .collect();
            }
            u.set_device_titles(model(
                pairing
                    .choices
                    .iter()
                    .map(|(id, name)| format!("{name}    ·    {id}").into())
                    .collect(),
            ));
            u.set_device_index(if pairing.choices.is_empty() { -1 } else { 0 });
            if pairing.choices.is_empty() {
                u.set_device_message("Search the title catalog by name or ID.".into())
            }
            return Ok(());
        }
        if op == "save" {
            if pairing.invitation.is_some() {
                return Err("End the current pairing before creating another.".into());
            }
            let (title, name) = pairing
                .choices
                .get(u.get_device_index() as usize)
                .ok_or("Select a game first.")?;
            let saved = self.db.get("report", title);
            let facts = if saved.is_empty() {
                vec![]
            } else {
                serde_json::from_str::<Facts>(&saved)
                    .map_err(|_| "The selected report is invalid.")?
            };
            let invite =
                Invitation::create(title.clone(), Report::build(name, &facts, || packs(title))?)?;
            let html = invite.html()?;
            if !self.qa && !self.mock {
                let Some(path) = rfd::FileDialog::new()
                    .set_title("Save a private companion for this game")
                    .set_file_name(format!("Achievement-Labs-{}.html", invite.id))
                    .add_filter("Offline page", &["html"])
                    .save_file()
                else {
                    return Ok(());
                };
                if !path
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("html"))
                {
                    return Err("Save the invitation as an HTML file.".into());
                }
                let mut file = fs::OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .open(path)
                    .map_err(|_| "Choose a new file name. Existing files are never replaced.")?;
                file.write_all(html.as_bytes())
                    .and_then(|_| file.sync_all())
                    .map_err(|_| {
                        "Could not finish saving the companion. Create another invitation."
                    })?;
            }
            u.set_device_id(invite.id.as_str().into());
            u.set_device_step(1);
            pairing.invitation = Some(invite);
            pairing.tick(u)?;
            return Ok(());
        }
        let invite = pairing
            .invitation
            .as_mut()
            .ok_or("Create an invitation first.")?;
        invite.check()?;
        match op {
            "reveal" => {
                let code = Zeroizing::new(hex(invite.key.as_slice()));
                let grouped = code
                    .as_bytes()
                    .chunks(4)
                    .map(|chunk| std::str::from_utf8(chunk).unwrap())
                    .collect::<Vec<_>>()
                    .join(" ");
                u.set_device_code(qr_image(&code)?);
                u.set_device_key(grouped.into());
                invite.revealed = true;
                u.set_device_step(2)
            }
            "hide" => {
                u.set_device_code(Image::default());
                u.set_device_key("".into());
                u.set_device_step(3)
            }
            "read" | "paste" => {
                let text = if op == "paste" {
                    u.get_device_reply().to_string()
                } else {
                    if self.qa || self.mock {
                        return Err("Preview mode does not open files.".into());
                    }
                    let Some(path) = rfd::FileDialog::new()
                        .set_title("Open a goals reply")
                        .add_filter("Paired checklist", &["labsreply", "txt"])
                        .pick_file()
                    else {
                        return Ok(());
                    };
                    read_reply(&path)?
                };
                pairing.preview = invite.parse(&text)?;
                u.set_device_reply("".into());
                u.set_device_preview(model(
                    pairing
                        .preview
                        .iter()
                        .map(|i| invite.report.items[*i].0.as_str().into())
                        .collect(),
                ));
                u.set_device_step(4)
            }
            "back" => {
                pairing.preview.clear();
                u.set_device_preview(model(vec![]));
                u.set_device_step(3)
            }
            "accept" if u.get_device_step() == 4 => {
                let count = invite.add(&self.db, &pairing.preview)?;
                pairing.cancel(u);
                u.set_device_message(
                    format!(
                        "Added {count} new local goals. Existing goals were kept. Pairing closed."
                    )
                    .into(),
                );
                self.set_checklist(u);
            }
            _ => return Err("Select a companion action.".into()),
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests;
