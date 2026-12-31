//! Offline queue transfer. Only the current game's display names, numeric IDs,
//! waiting times and optional owner ID are serialized. Never serialize a session.
use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};
use sha2::{Digest, Sha256};
use std::io::{Cursor, Read, Write};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};

const MAX_BYTES: usize = 128 * 1024;
const MAX_FILE: usize = 8 * 1024 * 1024;
const ACCOUNT: &str = "AchievementLabsQueueTransfer";
const LOCAL: &str = "AchievementLabsLocalQueue";

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Transfer {
    schema_version: u8,
    kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    owner_xuid: Option<String>,
    games: Vec<TransferGame>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TransferGame {
    title_id: String,
    name: String,
    items: Vec<Item>,
    #[serde(skip_serializing_if = "Option::is_none")]
    speed: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    windows8_start_date: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    windows8_start_time: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    windows8_base_timestamp_utc: Option<String>,
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Item {
    achievement_id: String,
    name: String,
    delay_seconds: f64,
    remaining_delay_seconds: Option<f64>,
    status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    windows8_timestamp_utc: Option<String>,
}

fn numeric(s: &str) -> bool {
    (1..=20).contains(&s.len()) && s.bytes().all(|c| c.is_ascii_digit())
}

fn row_id(row: &Award) -> Option<&str> {
    row.key
        .strip_prefix("x/")?
        .rsplit_once('/')
        .map(|(_, id)| id)
        .filter(|id| numeric(id))
}

fn portable(
    id: &str,
    title: &str,
    owner: Option<&str>,
    plan: &Plan,
    rows: &[Award],
) -> R<Transfer> {
    if plan.items.is_empty()
        || plan.items.len() > 5000
        || !numeric(id)
        || owner.is_some_and(|s| !numeric(s))
    {
        return Err("Choose a game and save a valid queue first.".into());
    }
    let by_key: HashMap<_, _> = rows.iter().map(|r| (r.key.as_str(), r)).collect();
    let mut items = Vec::new();
    for target in &plan.items {
        let row = by_key
            .get(target.key.as_str())
            .ok_or("Refresh this game's achievements before exporting the queue.")?;
        let aid = if owner.is_some() {
            row_id(row)
                .ok_or("A target has no portable achievement ID. Refresh this game first.")?
                .to_owned()
        } else {
            // Local reports have names rather than Xbox IDs. Never present these as ALQ1.
            (items.len() + 1).to_string()
        };
        items.push(Item {
            achievement_id: aid,
            name: row.name.clone(),
            delay_seconds: f64::from(target.secs()),
            remaining_delay_seconds: None,
            status: if row.done() { "Accepted" } else { "Waiting" }.into(),
            windows8_timestamp_utc: None,
        });
    }
    let tx = Transfer {
        schema_version: 1,
        kind: if owner.is_some() { ACCOUNT } else { LOCAL }.into(),
        owner_xuid: owner.map(str::to_owned),
        games: vec![TransferGame {
            title_id: id.into(),
            name: title.into(),
            items,
            speed: Some(plan.speed()),
            windows8_start_date: None,
            windows8_start_time: None,
            windows8_base_timestamp_utc: None,
        }],
    };
    tx.validate(owner)?;
    Ok(tx)
}

impl Transfer {
    fn validate(&self, owner: Option<&str>) -> R<()> {
        let kind = if owner.is_some() { ACCOUNT } else { LOCAL };
        if self.schema_version != 1
            || self.kind != kind
            || owner.is_some_and(|s| !numeric(s))
            || self.owner_xuid.as_deref() != owner
        {
            return Err(
                "Queue owner or format mismatch. Open the matching account or local library."
                    .into(),
            );
        }
        let mut ids = HashSet::new();
        if self.games.is_empty()
            || self.games.len() > 500
            || self.games.iter().map(|g| g.items.len()).sum::<usize>() > 50_000
        {
            return Err("Invalid game count or transfer too large.".into());
        }
        for g in &self.games {
            if !numeric(&g.title_id)
                || !ids.insert(&g.title_id)
                || g.name.encode_utf16().count() > 256
                || g.items.is_empty()
                || g.speed.is_some_and(|s| !(1..=16).contains(&s))
            {
                return Err("Invalid or duplicate queue game.".into());
            }
            let mut keys = HashSet::new();
            for item in &g.items {
                if !numeric(&item.achievement_id)
                    || !keys.insert(&item.achievement_id)
                    || item.name.encode_utf16().count() > 256
                    || item.status.encode_utf16().count() > 512
                    || !(0.0..=31536000.0).contains(&item.delay_seconds)
                    || item
                        .remaining_delay_seconds
                        .is_some_and(|d| !(0.0..=31536000.0).contains(&d))
                {
                    return Err("Invalid or duplicate queue target or delay.".into());
                }
            }
        }
        Ok(())
    }

    fn import(&self, owner: Option<&str>, id: &str, rows: &[Award]) -> R<(Plan, usize)> {
        self.validate(owner)?;
        let game = self
            .games
            .iter()
            .find(|g| g.title_id == id)
            .ok_or("This queue has no matching title ID.")?;
        if game.windows8_start_date.is_some()
            || game.windows8_start_time.is_some()
            || game.windows8_base_timestamp_utc.is_some()
            || game
                .items
                .iter()
                .any(|i| i.windows8_timestamp_utc.is_some())
        {
            return Err(
                "Windows 8 timestamped queues cannot be imported as simple reminders.".into(),
            );
        }
        if game.items.len() > 5000 {
            return Err("The selected game has more than 5,000 targets.".into());
        }
        let mut plan = Plan {
            speed: game.speed.unwrap_or(1),
            items: vec![],
        };
        let mut names: HashMap<(String, String), Option<&Award>> = HashMap::new();
        for row in rows.iter().filter(|r| !r.key.is_empty()) {
            let code = if owner.is_some() {
                row_id(row).unwrap_or_default()
            } else {
                ""
            };
            names
                .entry((code.into(), row.name.to_lowercase()))
                .and_modify(|v| *v = None)
                .or_insert(Some(row));
        }
        let mut seen = HashSet::new();
        let mut skipped = 0;
        for item in &game.items {
            let code = if owner.is_some() {
                item.achievement_id.clone()
            } else {
                String::new()
            };
            let row=names.get(&(code,item.name.to_lowercase())).copied().flatten()
                .ok_or("A transferred achievement does not match this game's loaded report. Nothing imported.")?;
            if !seen.insert(&row.key) {
                return Err("Repeated queue achievement.".into());
            }
            if row.done() {
                skipped += 1;
                continue;
            }
            if item.status != "Waiting" {
                return Err("Unconfirmed entries require review in the original app.".into());
            }
            let seconds = item.remaining_delay_seconds.unwrap_or(item.delay_seconds);
            if seconds > 86400. {
                return Err("A delay exceeds the supported 24 hours.".into());
            }
            let seconds = seconds.ceil() as u32;
            plan.items.push(Target {
                key: row.key.clone(),
                title: row.name.clone(),
                minutes: seconds.div_ceil(60),
                seconds: Some(seconds),
            });
        }
        Ok((plan, skipped))
    }
}

pub(super) fn from_json(
    bytes: &[u8],
    owner: Option<&str>,
    id: &str,
    rows: &[Award],
) -> R<(Plan, usize)> {
    if bytes.len() > MAX_FILE {
        return Err("Queue transfer exceeds 8 MiB.".into());
    }
    let transfer: Transfer = serde_json::from_slice(bytes)
        .map_err(|_| "Unsupported queue document. No changes were saved.")?;
    transfer.import(owner, id, rows)
}

fn frames(transfer: &Transfer) -> R<Vec<String>> {
    let bytes = serde_json::to_vec(transfer).map_err(err)?;
    if bytes.len() > MAX_BYTES {
        return Err("Queue too large for QR. Use a sync file.".into());
    }
    let tag = if transfer.owner_xuid.is_some() {
        "ALQ1"
    } else {
        "ALP1"
    };
    let digest = format!("{:x}", Sha256::digest(&bytes));
    let payload = STANDARD.encode(bytes);
    let count = payload.len().div_ceil(800);
    Ok((0..count)
        .map(|i| {
            let piece = &payload[i * 800..((i + 1) * 800).min(payload.len())];
            format!("{tag}|{digest}|{i}|{count}|{piece}")
        })
        .collect())
}

fn collect(parts: &[String], connected: bool) -> R<Vec<u8>> {
    let mut digest = None;
    let mut data = Vec::new();
    let expected = if connected { "ALQ1" } else { "ALP1" };
    let invalid = "Select all QR frames for one matching queue and library.";
    if parts.is_empty() || parts.len() > 256 {
        return Err(invalid.into());
    }
    for frame in parts {
        if frame.len() > 1000 {
            return Err(invalid.into());
        }
        let fields = frame.split('|').collect::<Vec<_>>();
        if fields.len() != 5
            || fields[0] != expected
            || fields[1].len() != 64
            || !fields[1]
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
            || !(1..=800).contains(&fields[4].len())
        {
            return Err(invalid.into());
        }
        let i = fields[2].parse::<usize>().map_err(|_| invalid)?;
        let n = fields[3].parse::<usize>().map_err(|_| invalid)?;
        if !(1..=256).contains(&n) || i >= n {
            return Err(invalid.into());
        }
        if digest.is_none() {
            digest = Some(fields[1]);
            data.resize(n, "");
        }
        if digest != Some(fields[1])
            || n != data.len()
            || (!data[i].is_empty() && data[i] != fields[4])
        {
            return Err("Mixed or conflicting queue QR frames.".into());
        }
        data[i] = fields[4];
    }
    if data.iter().any(|v| v.is_empty()) {
        return Err("Missing QR images. Select the complete set.".into());
    }
    let bytes = STANDARD.decode(data.concat()).map_err(|_| invalid)?;
    if bytes.len() > MAX_BYTES
        || format!("{:x}", Sha256::digest(&bytes)) != digest.unwrap_or_default()
    {
        return Err("Queue QR checksum failed.".into());
    }
    Ok(bytes)
}

fn png(frame: &str) -> R<Vec<u8>> {
    let qr = qrcode::QrCode::with_error_correction_level(frame.as_bytes(), qrcode::EcLevel::M)
        .map_err(|_| "Cannot encode this QR frame.")?;
    let size = (qr.width() + 8) as u32 * 6;
    let pixels = image::GrayImage::from_fn(size, size, |x, y| {
        let (x, y) = (x as usize / 6, y as usize / 6);
        let inside = (4..qr.width() + 4).contains(&x) && (4..qr.width() + 4).contains(&y);
        let dark = inside && qr[(x - 4, y - 4)] == qrcode::Color::Dark;
        image::Luma([if dark { 0u8 } else { 255 }])
    });
    let mut buffer = Cursor::new(Vec::new());
    pixels
        .write_to(&mut buffer, image::ImageFormat::Png)
        .map_err(err)?;
    Ok(buffer.into_inner())
}

fn decode_png(data: &[u8]) -> R<String> {
    let mut reader = image::ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .map_err(err)?;
    let (w, h) = image::ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .map_err(err)?
        .into_dimensions()
        .map_err(|_| "Cannot read QR image dimensions.")?;
    if w < 21 || h < 21 || (w as u64) * (h as u64) > 16_000_000 {
        return Err("Choose a QR image up to 16 megapixels.".into());
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    let gray = reader
        .decode()
        .map_err(|_| "Could not read QR image.")?
        .into_luma8();
    let mut prepared = rqrr::PreparedImage::prepare(gray);
    let grids = prepared.detect_grids();
    let mut found = grids
        .iter()
        .filter_map(|grid| grid.decode().ok().map(|(_, s)| s));
    let result = found
        .next()
        .ok_or("No readable QR code found in an image.")?;
    if found.next().is_some() {
        return Err("Choose images containing one code each.".into());
    }
    Ok(result)
}

enum ResultData {
    Saved(usize),
    Loaded(Vec<u8>),
}
pub(super) struct Job {
    result: Receiver<R<ResultData>>,
    scope: String,
    title: String,
}

fn save_pngs(folder: PathBuf, frames: &[String]) -> R<ResultData> {
    let dest = folder.join(format!("Queue-QR-{:016x}", rand::random::<u64>()));
    fs::create_dir(&dest).map_err(|_| "Could not create a new queue QR folder.")?;
    for (i, s) in frames.iter().enumerate() {
        let path = dest.join(format!("Queue-{:03}-of-{:03}.png", i + 1, frames.len()));
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .map_err(err)?;
        f.write_all(&png(s)?).map_err(err)?;
    }
    Ok(ResultData::Saved(frames.len()))
}

fn read_pngs(paths: &[PathBuf], connected: bool) -> R<ResultData> {
    if paths.is_empty() || paths.len() > 256 {
        return Err("Choose up to 256 queue QR images.".into());
    }
    let mut total = 0usize;
    let mut parts = vec![];
    for path in paths {
        let mut bytes = Vec::new();
        fs::File::open(path)
            .map_err(err)?
            .take(MAX_FILE as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(err)?;
        total += bytes.len();
        if bytes.len() > MAX_FILE || total > 64 * 1024 * 1024 {
            return Err("Choose images up to 8 MiB each and 64 MiB total.".into());
        }
        parts.push(decode_png(&bytes)?);
    }
    collect(&parts, connected).map(ResultData::Loaded)
}

impl App {
    pub(super) fn queue_transfer(&mut self, u: &Labs, op: &str) -> R<String> {
        let s = &self.sessions;
        if !u.get_detail()
            || u.get_tab() != 6
            || self.scope(u) != s.scope
            || s.id != u.get_game().id.as_str()
        {
            return Err("Reopen the Game session first.".into());
        }
        if s.qr.is_some() {
            return Err("Wait for the current queue transfer to finish.".into());
        }
        let connected = u.get_page() == 6;
        let owner = if connected {
            Some(
                self.hub
                    .queue_owner_id()
                    .ok_or("Connect the matching Xbox account first.")?,
            )
        } else {
            None
        };
        let (send, result) = mpsc::channel();
        if op == "import-queue-qr" {
            if s.schedule.active() || s.lineup.active() {
                return Err("Stop auto unlock before importing a queue.".into());
            }
            let Some(paths) = rfd::FileDialog::new()
                .set_title("Select the complete set of queue QR images")
                .add_filter("Queue images", &["png", "jpg", "jpeg", "webp"])
                .pick_files()
            else {
                return Ok(String::new());
            };
            std::thread::Builder::new()
                .name("read-queue-qr".into())
                .spawn(move || {
                    let _ = send.send(read_pngs(&paths, connected));
                })
                .map_err(err)?;
        } else {
            let tx = portable(
                &s.id,
                u.get_game().title.as_str(),
                owner,
                &s.plan,
                &s.available,
            )?;
            if op == "export-queue-original" {
                if !connected {
                    return Err("The original queue format requires a connected account.".into());
                }
                return export(
                    serde_json::to_value(tx).map_err(err)?,
                    &format!("Queue-{}.json", s.id),
                );
            }
            let parts = frames(&tx)?;
            let Some(folder) = rfd::FileDialog::new()
                .set_title(if connected {
                    "Save QR images containing the current queue and Xbox user ID"
                } else {
                    "Save local queue QR images"
                })
                .pick_folder()
            else {
                return Ok(String::new());
            };
            std::thread::Builder::new()
                .name("write-queue-qr".into())
                .spawn(move || {
                    let _ = send.send(save_pngs(folder, &parts));
                })
                .map_err(err)?;
        }
        self.sessions.qr = Some(Job {
            result,
            scope: s.scope.clone(),
            title: s.id.clone(),
        });
        Ok("Processing queue QR images in the background…".into())
    }

    pub(super) fn queue_transfer_tick(&mut self, u: &Labs) {
        let Some(job) = self.sessions.qr.as_ref() else {
            return;
        };
        let result = match job.result.try_recv() {
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err("QR processing was interrupted.".into()),
            Ok(value) => value,
        };
        let Some(job) = self.sessions.qr.take() else {
            return;
        };
        let result=result.and_then(|out|match out{
            ResultData::Saved(count)=>Ok(format!("Saved {count} images in a new Queue-QR folder.")),
            ResultData::Loaded(bytes)=>{
                let scope=self.scope(u);
                let owner=if u.get_page()==6 {self.hub.queue_owner_id()} else {None};
                let s=&mut self.sessions;
                if !u.get_detail() || u.get_tab()!=6 || s.id!=job.title || s.scope!=job.scope
                    || u.get_game().id.as_str()!=s.id || scope!=s.scope || s.schedule.active() || s.lineup.active() {
                    return Err("Game, account or reminders changed. Reopen this game and import again.".into());
                }
                let (plan,skipped)=from_json(&bytes,owner,&s.id,&s.available)?;
                let mut next=s.plan.clone();
                let n=append(&mut next,plan)?;
                next.save(&self.db,&queue_key(&s.scope,&s.id))?;
                s.plan=next;
                s.schedule.reset_edit();
                u.set_building(false);
                u.set_queue_search("".into());
                self.saved_games(u);
                self.render_plan(u);
                Ok(format!("Added {n} new reminders. {skipped} completed targets skipped. Existing entries kept."))
            }
        });
        button_msg(u, result.unwrap_or_else(|e| e));
    }
}

pub(super) fn append(existing: &mut Plan, mut incoming: Plan) -> R<usize> {
    let mut keys: HashSet<_> = existing.items.iter().map(|t| t.key.clone()).collect();
    incoming.items.retain(|t| keys.insert(t.key.clone()));
    if keys.len() > 5000 {
        return Err("The combined queue would exceed 5,000 targets.".into());
    }
    if existing.items.is_empty() {
        existing.speed = incoming.speed();
    }
    let count = incoming.items.len();
    existing.items.extend(incoming.items);
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup(n: usize, connected: bool) -> (Plan, Vec<Award>) {
        let rows = (1..=n)
            .map(|i| Award {
                key: if connected {
                    format!("x/test-only/{i}")
                } else {
                    format!("n/café {i}")
                },
                name: format!("Café {i}"),
                state: "Locked".into(),
                ..Default::default()
            })
            .collect::<Vec<_>>();
        let mut plan = Plan {
            items: vec![],
            speed: 2,
        };
        for row in &rows {
            plan.add(row);
        }
        plan.items[0].minutes = 0;
        plan.items[0].seconds = Some(0);
        (plan, rows)
    }

    #[test]
    fn original_csharp_document_checks_account_and_matching_title_and_only_appends() {
        let doc = json!({
            "schemaVersion":1,"kind":"AchievementLabsQueueTransfer","ownerXuid":"12345",
            "games":[{"titleId":"14","name":"Example","items":[
                {"achievementId":"1","name":"Café 1","delaySeconds":0.0,"remainingDelaySeconds":null,"status":"Waiting"},
                {"achievementId":"2","name":"Café 2","delaySeconds":500.0,"remainingDelaySeconds":17.0,"status":"Waiting"}
            ]}]
        });
        let (_, mut rows) = setup(2, true);
        let bytes = serde_json::to_vec(&doc).unwrap();
        let (found, skipped) = from_json(&bytes, Some("12345"), "14", &rows).unwrap();
        assert_eq!(skipped, 0);
        assert_eq!(found.items[0].secs(), 0);
        assert_eq!(found.items[1].secs(), 17);
        let mut existing = Plan::default();
        existing.add(&rows[0]);
        assert_eq!(append(&mut existing, found).unwrap(), 1);
        assert_eq!(existing.items[0].secs(), 900);
        for owner in [None, Some("54321")] {
            assert!(from_json(&bytes, owner, "14", &rows).is_err());
        }
        assert!(from_json(&bytes, Some("12345"), "15", &rows).is_err());
        rows[0].name = "Different edition".into();
        assert!(from_json(&bytes, Some("12345"), "14", &rows).is_err());
    }

    #[test]
    fn alq1_multiframe_roundtrip_rejects_mixed_incomplete_or_corrupt_data() {
        let (plan, rows) = setup(12, true);
        let tx = portable("14", "Example", Some("12345"), &plan, &rows).unwrap();
        let mut codes = frames(&tx).unwrap();
        assert!(
            codes.len() > 1
                && codes
                    .iter()
                    .all(|s| s.starts_with("ALQ1|") && s.len() <= 1000)
        );
        assert!(collect(&codes[1..], true).is_err());
        assert!(collect(&codes, false).is_err());
        assert_eq!(decode_png(&png(&codes[0]).unwrap()).unwrap(),codes[0]);
        codes.reverse();
        codes.push(codes[0].clone());
        let clear = collect(&codes, true).unwrap();
        let document: V = serde_json::from_slice(&clear).unwrap();
        assert_eq!(document["ownerXuid"], "12345");
        assert_eq!(document["games"][0]["items"][0]["achievementId"], "1");
        assert!(!String::from_utf8_lossy(&clear).contains("test-only"));
        let (out, skipped) = from_json(&clear, Some("12345"), "14", &rows).unwrap();
        assert_eq!(out.items.len(), 12);
        assert_eq!(skipped, 0);
        let last = codes.last_mut().unwrap();
        last.push('A');
        assert!(collect(&codes, true).is_err());
        codes.pop();
        let piece_start = codes[0].rfind('|').unwrap() + 1;
        let new = if codes[0].as_bytes()[piece_start] == b'A' {
            "B"
        } else {
            "A"
        };
        codes[0].replace_range(piece_start..piece_start + 1, new);
        assert!(collect(&codes, true).is_err());
    }

    #[test]
    fn local_png_roundtrip_has_no_owner_and_is_rejected_by_account_imports() {
        let (plan, rows) = setup(1, false);
        let tx = portable("14", "Example", None, &plan, &rows).unwrap();
        let codes = frames(&tx).unwrap();
        assert_eq!(codes.len(), 1);
        let image = png(&codes[0]).unwrap();
        let recovered = decode_png(&image).unwrap();
        assert_eq!(recovered, codes[0]);
        let bytes = collect(&[recovered], false).unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains("ownerXuid"));
        assert!(from_json(&bytes, Some("12345"), "14", &rows).is_err());
        let (plan, _) = from_json(&bytes, None, "14", &rows).unwrap();
        assert_eq!(plan.speed(), 2);
        assert_eq!(plan.items[0].secs(), 0);
        assert_eq!(plan.items[0].key, "n/café 1");
    }

    #[test]
    fn original_transfer_validation_refuses_ambiguous_stale_or_unsafe_inputs() {
        let (plan, rows) = setup(2, true);
        let tx = portable("14", "Example", Some("12345"), &plan, &rows).unwrap();
        let doc = serde_json::to_value(tx).unwrap();
        for (field, val) in [
            ("achievementId", json!("2")),
            ("delaySeconds", json!(-1)),
            ("status", json!("Needs review")),
            ("windows8TimestampUtc", json!("2030-01-01")),
            ("unexpected", json!("x")),
        ] {
            let mut bad = doc.clone();
            bad["games"][0]["items"][0][field] = val;
            assert!(
                from_json(
                    &serde_json::to_vec(&bad).unwrap(),
                    Some("12345"),
                    "14",
                    &rows
                )
                .is_err(),
                "{field}"
            );
        }
        assert!(decode_png(b"invalid image").is_err());
        assert!(collect(&["ALQ1|invalid|0|1|xx".into()], true).is_err());
    }
}
