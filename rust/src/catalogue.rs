//! Public catalogue metadata, official GitHub catalog updates, and shared achievement totals.
use super::*;
use std::io::Read;
use std::sync::{OnceLock, RwLock};
mod custom;
pub(crate) mod dlc;
mod pack;
mod verified;

pub const OFFICIAL_MANIFEST_URL: &str =
    "https://achievement-labs.github.io/achievement-labs-catalog/v1/manifest.json";
pub const SHARED_TOTALS_URL: &str =
    "https://raw.githubusercontent.com/Achievement-Labs/achievement-labs/main/catalog/achievement-totals.json";
pub const SHARED_UNLOCK_METHODS_URL: &str =
    "https://raw.githubusercontent.com/Achievement-Labs/achievement-labs/main/catalog/shared-unlock-methods.json";

#[derive(Clone, Debug)]
pub struct CatalogUpdateOutcome {
    pub flags: HashMap<String, i32>,
    pub meta: support::CatalogMeta,
    pub skipped_summary: String,
    pub message: String,
}

#[derive(Clone, Debug)]
pub struct SharedTotalEntry {
    pub title_id: String,
    pub platforms: Vec<String>,
    pub total: u32,
}

#[derive(Clone, Debug, Default)]
pub struct SharedTotalsCache {
    entries: HashMap<String, SharedTotalEntry>,
    catalog_fallback: &'static [(u32, u32)],
}

impl SharedTotalsCache {
    pub fn bundled() -> Self {
        Self {
            entries: HashMap::new(),
            catalog_fallback: include!(concat!(env!("OUT_DIR"), "/catalogue_totals.rs")),
        }
    }

    pub fn count(&self) -> usize {
        self.entries.len().max(self.catalog_fallback.len())
    }

    pub fn shared_count(&self) -> usize {
        self.entries.len()
    }

    pub fn merge_json(&mut self, text: &str) -> R<usize> {
        let doc: V = serde_json::from_str(text.trim_start_matches('\u{feff}'))
            .map_err(|_| "Invalid shared achievement totals JSON.")?;
        if doc["schemaVersion"].as_u64() != Some(1) {
            return Err("Unsupported shared achievement totals schema version.".into());
        }
        let arr = doc["entries"]
            .as_array()
            .filter(|a| a.len() <= 100_000)
            .ok_or("Missing entries in shared achievement totals.")?;
        let mut parsed = Vec::with_capacity(arr.len());
        let mut seen = HashSet::new();
        for item in arr {
            let id = item["titleId"]
                .as_str()
                .ok_or("Invalid titleId in shared totals.")?;
            let id_num = id
                .parse::<u32>()
                .ok()
                .filter(|&n| n > 0 && n.to_string() == id)
                .ok_or("Invalid numeric titleId in shared totals.")?;
            if !seen.insert(id_num) {
                return Err("Duplicate titleId in shared totals.".into());
            }
            let total = item["total"]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .filter(|&n| n > 0 && n <= 10_000)
                .ok_or("Invalid total count in shared totals.")?;
            let platforms: Vec<String> = item["platforms"]
                .as_array()
                .ok_or("Missing platforms in shared totals.")?
                .iter()
                .filter_map(|p| p.as_str().map(str::trim).filter(|s| !s.is_empty()))
                .map(str::to_owned)
                .collect();
            if platforms.is_empty() {
                return Err("Empty platforms in shared totals.".into());
            }
            parsed.push(SharedTotalEntry {
                title_id: id.to_owned(),
                platforms,
                total,
            });
        }
        let n = parsed.len();
        for entry in parsed {
            self.entries.insert(entry.title_id.clone(), entry);
        }
        Ok(n)
    }

    pub fn lookup(&self, g: &Game) -> Option<u32> {
        if let Some(entry) = self.entries.get(&g.id) {
            let dev_match = g.devices.is_empty()
                || g.devices.iter().any(|d| {
                    entry.platforms.iter().any(|p| p.eq_ignore_ascii_case(d))
                })
                || g.platform.split(['/', '·']).any(|part| {
                    let t = part.trim();
                    !t.is_empty()
                        && entry.platforms.iter().any(|p| p.eq_ignore_ascii_case(t))
                });
            if dev_match && entry.total >= g.completed {
                return Some(entry.total);
            }
        }
        // Preserve the old exact string match. u32::from_str alone accepts
        // aliases such as leading zeroes and an explicit plus sign.
        if g.id.starts_with(['+', '0']) {
            return None;
        }
        let id = g.id.parse::<u32>().ok()?;
        let pos = self.catalog_fallback.binary_search_by_key(&id, |row| row.0).ok()?;
        let total = self.catalog_fallback[pos].1;
        (total >= g.completed).then_some(total)
    }
}

// Independent reference implementation from 0.9.6. Never run this on startup.
#[cfg(test)]
fn load_bundled_catalog_totals() -> HashMap<String, u32> {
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
    serde_json::from_reader::<_, Catalog>(flate2::read::GzDecoder::new(
        &include_bytes!("../assets/titles.gz")[..],
    ))
    .map(|c| {
        c.titles
            .into_iter()
            .filter_map(|t| Some((t.title_id, t.total_achievements.filter(|&n| n > 0)?)))
            .collect()
    })
    .unwrap_or_default()
}

#[test]
fn precompiled_totals_match_every_original_record() {
    let original = load_bundled_catalog_totals();
    let cache = SharedTotalsCache::bundled();
    assert_eq!(original.len(), 10_455);
    assert_eq!(cache.count(), original.len());
    assert!(cache.catalog_fallback.windows(2).all(|w| w[0].0 < w[1].0));
    for (id, total) in original {
        let mut game = Game { id, completed: total, ..Default::default() };
        assert_eq!(cache.lookup(&game), Some(total), "{}", game.id);
        game.completed += 1;
        assert_eq!(cache.lookup(&game), None);
    }
}

#[test]
fn compiled_totals_keep_exact_ids_and_platform_precedence() {
    let mut cache = SharedTotalsCache::bundled();
    let (id, total) = cache.catalog_fallback[0];
    for alias in [format!("+{id}"), format!("0{id}"), format!("{id} "), "4294967296".into()] {
        assert_eq!(cache.lookup(&Game { id: alias, ..Default::default() }), None);
    }
    let mut game = Game { id: id.to_string(), devices: vec!["PC".into()], ..Default::default() };
    cache.entries.insert(game.id.clone(), SharedTotalEntry {
        title_id: game.id.clone(), platforms: vec!["PC".into()], total: total + 1,
    });
    assert_eq!(cache.lookup(&game), Some(total + 1));
    game.devices = vec!["XboxOne".into()];
    assert_eq!(cache.lookup(&game), Some(total));
}

fn shared_totals_store() -> &'static RwLock<SharedTotalsCache> {
    static STORE: OnceLock<RwLock<SharedTotalsCache>> = OnceLock::new();
    STORE.get_or_init(|| RwLock::new(SharedTotalsCache::bundled()))
}

pub fn load_local_shared_totals(root: &Path) -> usize {
    let candidates = [
        root.join("shared-library-totals.json"),
        local().join("AchievementLabs-Rust-1310/shared-library-totals.json"),
        local().join("AchievementLabs/shared-library-totals.json"),
    ];
    if let Ok(mut guard) = shared_totals_store().write() {
        for p in &candidates {
            if let Ok(text) = fs::read_to_string(p) {
                let _ = guard.merge_json(&text);
            }
        }
        return guard.count();
    }
    0
}

pub fn refresh_shared_totals_remote(root: &Path, stop: &xbox::Stop) -> R<usize> {
    if stop.load(std::sync::atomic::Ordering::Acquire) {
        return Err("Cancelled.".into());
    }
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(12))
        .user_agent("AchievementLabs-CatalogClient/1.0")
        .build()
        .map_err(err)?;
    let resp = client
        .get(SHARED_TOTALS_URL)
        .send()
        .map_err(|e| format!("Could not reach shared totals catalog: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("Shared totals returned HTTP {}.", resp.status().as_u16()));
    }
    let mut body = Vec::new();
    resp.take(16 * 1024 * 1024 + 1)
        .read_to_end(&mut body)
        .map_err(err)?;
    if body.len() > 16 * 1024 * 1024 {
        return Err("Shared totals response exceeds 16 MiB.".into());
    }
    let text = String::from_utf8(body).map_err(|_| "Invalid UTF-8 in shared totals.")?;
    let mut candidate = shared_totals_store()
        .read()
        .map(|g| g.clone())
        .unwrap_or_else(|_| SharedTotalsCache::bundled());
    candidate.merge_json(&text)?;
    let dest = root.join("shared-library-totals.json");
    let _ = fs::create_dir_all(root);
    let tmp = dest.with_extension("tmp");
    if fs::write(&tmp, text.as_bytes()).is_ok() {
        let _ = fs::rename(&tmp, &dest);
    }
    let count = candidate.count();
    if let Ok(mut guard) = shared_totals_store().write() {
        *guard = candidate;
    }
    Ok(count)
}

pub fn shared_totals_status_text() -> String {
    let n = shared_totals_store()
        .read()
        .map(|g| g.count())
        .unwrap_or(0);
    format!(
        "Shared totals available for {} titles. Fill missing totals checks the remaining titles.",
        group(n)
    )
}

pub fn apply_known_and_shared_totals(
    games: &mut [Game],
    account_totals: &HashMap<String, u32>,
) -> usize {
    // Read one consistent view without cloning every shared entry and its device list.
    let guard = shared_totals_store().read();
    let fallback;
    let cache = match &guard {
        Ok(cache) => &**cache,
        Err(_) => {
            fallback = SharedTotalsCache::bundled();
            &fallback
        }
    };
    let mut filled = 0;
    for g in games.iter_mut() {
        if g.total > 0 && g.completed <= g.total {
            continue;
        }
        let known = account_totals
            .get(&g.id)
            .copied()
            .filter(|&n| n > 0 && n >= g.completed)
            .or_else(|| cache.lookup(g));
        if let Some(total) = known {
            g.total = total;
            filled += 1;
        }
    }
    filled
}

pub fn load_account_totals(root: &Path, xuid: &str) -> HashMap<String, u32> {
    if xuid.is_empty() || !xuid.bytes().all(|b| b.is_ascii_digit()) {
        return HashMap::new();
    }
    let mut map = HashMap::new();
    for dir in [
        local().join("AchievementLabs-Rust-1310"),
        root.to_path_buf(),
    ] {
        let path = dir.join(format!("library-totals-{xuid}.json"));
        if let Ok(text) = fs::read_to_string(&path) {
            if let Ok(parsed) = serde_json::from_str::<HashMap<String, u32>>(&text) {
                for (k, v) in parsed {
                    if v > 0 {
                        map.insert(k, v);
                    }
                }
            }
        }
    }
    map
}

pub fn save_account_totals(root: &Path, xuid: &str, totals: &HashMap<String, u32>) {
    if xuid.is_empty() || !xuid.bytes().all(|b| b.is_ascii_digit()) {
        return;
    }
    let _ = fs::create_dir_all(root);
    let path = root.join(format!("library-totals-{xuid}.json"));
    let tmp = path.with_extension("tmp");
    if let Ok(bytes) = serde_json::to_vec(totals) {
        if fs::write(&tmp, &bytes).is_ok() {
            let _ = fs::rename(&tmp, &path);
        }
    }
}

fn local_timestamp() -> String {
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    let mut t = Default::default();
    unsafe {
        GetLocalTime(&mut t);
    }
    format!(
        "{:02}/{:02}/{:04} {:02}:{:02}",
        t.wDay, t.wMonth, t.wYear, t.wHour, t.wMinute
    )
}

// Presentation only. All application call sites are behind Signed::verify.
fn parse_official_manifest(
    text: &str,
    min_revision: u64,
    downloaded: usize,
    checked_at: String,
) -> R<CatalogUpdateOutcome> {
    let doc: V = serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .map_err(|_| "Official catalog manifest is not valid JSON.")?;
    if doc["schema"].as_u64() != Some(1) {
        return Err("Unsupported official catalog schema version.".into());
    }
    let revision = doc["revision"]
        .as_u64()
        .ok_or("Official catalog manifest revision is missing.")?;
    if revision < min_revision {
        return Err(format!(
            "Signed catalog rejected: revision {revision} is older than accepted revision {min_revision}. Existing data retained."
        ));
    }
    let titles = doc["titles"]
        .as_object()
        .filter(|m| m.len() <= 5000)
        .ok_or("Official catalog manifest titles map is missing.")?;
    let mut flags = HashMap::with_capacity(titles.len());
    let mut enabled_count = 0usize;
    let mut skipped = 0usize;
    for (id, entry) in titles {
        if id.is_empty() || id.len() > 10 || !id.bytes().all(|b| b.is_ascii_digit()) {
            skipped += 1;
            continue;
        }
        let Some(obj) = entry.as_object() else {
            skipped += 1;
            continue;
        };
        let enabled = obj
            .get("enabled")
            .and_then(V::as_bool)
            .unwrap_or(false);
        let flag = if !enabled {
            3 // Unsupported
        } else {
            enabled_count += 1;
            if obj.get("fullySupported").and_then(V::as_bool) == Some(true) {
                1 // Supported
            } else if obj.get("partiallySupported").and_then(V::as_bool) == Some(true) {
                2 // Partially supported
            } else {
                4 // Testing
            }
        };
        flags.insert(id.clone(), flag);
    }
    let status_line = if checked_at.is_empty() {
        format!(
            "Catalog revision {revision} · {} cached titles · {downloaded} downloaded",
            group(enabled_count)
        )
    } else {
        format!(
            "Catalog revision {revision} · {} cached titles · {downloaded} downloaded · {checked_at}",
            group(enabled_count)
        )
    };
    let meta = support::CatalogMeta {
        revision,
        cached_titles: enabled_count,
        downloaded,
        checked_at,
        status_line: status_line.clone(),
    };
    let skipped_summary = if skipped == 0 {
        format!("Catalog revision {revision} · 0 skipped entries.")
    } else {
        format!("Catalog revision {revision} · {skipped} malformed manifest entries skipped.")
    };
    Ok(CatalogUpdateOutcome {
        flags,
        meta,
        skipped_summary,
        message: status_line,
    })
}

pub fn load_cached_official_catalog(root: &Path) -> Option<CatalogUpdateOutcome> {
    let dir = root.join("signed-catalog");
    let signed = verified::cached(&dir, support::catalog_meta().revision)?;
    let checked = verified::read(&dir.join("manifests/checked.txt"), 32)
        .and_then(|b| String::from_utf8(b).ok())
        .filter(|s| s.bytes().all(|b| b.is_ascii_digit() || b"/ :".contains(&b)))
        .unwrap_or_default();
    let outcome = signed.outcome(false, checked).ok()?;
    support::apply_live_manifest(outcome.flags.clone(), outcome.meta.clone());
    Some(outcome)
}

fn catalog_client() -> R<reqwest::blocking::Client> {
    reqwest::blocking::Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(25))
        .user_agent("AchievementLabs-CatalogClient/1.0")
        .build()
        .map_err(err)
}

fn fetch_catalog_file(
    client: &reqwest::blocking::Client,
    url: &str,
    limit: u64,
    stop: &xbox::Stop,
) -> R<Vec<u8>> {
    let check = || {
        if stop.load(std::sync::atomic::Ordering::Acquire) {
            return Err("Catalog check cancelled.".to_string());
        }
        Ok(())
    };
    check()?;
    let response = client.get(url).send()
        .map_err(|_| "Official catalog unavailable. Previous data retained.")?;
    if !response.status().is_success() {
        return Err(format!("Catalog file unavailable (HTTP {}). Previous data retained.", response.status().as_u16()));
    }
    if response.content_length().is_some_and(|n| n > limit) {
        return Err("Catalog file exceeds its size limit.".into());
    }
    let mut bytes = Vec::new();
    response.take(limit + 1).read_to_end(&mut bytes).map_err(err)?;
    check()?;
    if bytes.len() as u64 > limit {
        return Err("Catalog file exceeds its size limit.".into());
    }
    Ok(bytes)
}

pub fn check_official_catalog_updates(root: &Path, stop: &xbox::Stop) -> R<CatalogUpdateOutcome> {
    let client = catalog_client()?;
    let bytes = fetch_catalog_file(&client, OFFICIAL_MANIFEST_URL, verified::BODY_LIMIT, stop)?;
    let signature = fetch_catalog_file(
        &client, &format!("{OFFICIAL_MANIFEST_URL}.sig"), verified::SIG_LIMIT, stop
    )?;
    let outcome = verified::install(
        &root.join("signed-catalog"), bytes, &signature, support::catalog_meta().revision, local_timestamp()
    )?;
    // The independent totals list never confers official catalog status.
    let _ = refresh_shared_totals_remote(root, stop);
    Ok(outcome)
}

fn download_bundle(entry: &verified::Entry, stop:&xbox::Stop)->R<Vec<u8>> {
    let base = OFFICIAL_MANIFEST_URL.strip_suffix("manifest.json")
        .ok_or("Invalid official catalog address.")?;
    let url = format!("{base}{}", entry.path);
    fetch_catalog_file(&catalog_client()?, &url, entry.size, stop)
}

/// Read-only suggestions from a verified index. No templates, user data or
/// account requests cross this interface. The caller decides when to opt in.
pub(crate) fn read_stat_names(root:&Path, id:&str, stop:&xbox::Stop)->R<Vec<String>> {
    if stop.load(std::sync::atomic::Ordering::Acquire) {
        return Err("Statistics check cancelled.".into());
    }
    let names = verified::stat_names(&root.join("signed-catalog"), id,
        support::catalog_meta().revision, |entry| download_bundle(entry, stop))?;
    if stop.load(std::sync::atomic::Ordering::Acquire) {
        return Err("Statistics check cancelled.".into());
    }
    Ok(names)
}

fn sha256_lower_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    let digest = sha2::Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn apply_event_catalog_payloads(
    title_id: &str,
    achievement_id: &str,
    xuid: &str,
    block: &V,
    template: &str,
) -> R<Vec<V>> {
    use rand::RngCore;
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

    let entry = block
        .pointer(&format!("/Achievements/{achievement_id}"))
        .and_then(V::as_object)
        .ok_or_else(|| {
            format!(
                "No event mapping is available for achievement {achievement_id} in title {title_id}."
            )
        })?;
    if entry.is_empty() {
        return Err("Empty event mapping.".into());
    }
    let is_single = entry
        .values()
        .next()
        .and_then(V::as_object)
        .is_some_and(|m| m.contains_key("ReplacementType"));
    let requests: Vec<&serde_json::Map<String, V>> = if is_single {
        vec![entry]
    } else {
        entry.values().filter_map(V::as_object).collect()
    };
    if requests.is_empty() {
        return Err("Empty event mapping.".into());
    }

    let mut guid_bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut guid_bytes);
    guid_bytes[6] = (guid_bytes[6] & 0x0f) | 0x40;
    guid_bytes[8] = (guid_bytes[8] & 0x3f) | 0x80;
    let session_guid = format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        guid_bytes[0], guid_bytes[1], guid_bytes[2], guid_bytes[3],
        guid_bytes[4], guid_bytes[5], guid_bytes[6], guid_bytes[7],
        guid_bytes[8], guid_bytes[9], guid_bytes[10], guid_bytes[11],
        guid_bytes[12], guid_bytes[13], guid_bytes[14], guid_bytes[15]
    );

    let dur = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let total_secs = dur.as_secs() as i64;
    let nanos_100 = dur.subsec_nanos() / 100;
    let filetime = (dur.as_secs() + 11_644_473_600)
        .saturating_mul(10_000_000)
        .saturating_add(nanos_100 as u64);
    let days = total_secs.div_euclid(86_400);
    let sod = total_secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    let timestamp = format!(
        "{year:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{nanos_100:07}Z",
        sod / 3600,
        (sod % 3600) / 60,
        sod % 60
    );

    let mut out = Vec::with_capacity(requests.len());
    for req in requests {
        let mut body = template.to_owned();
        for op_val in req.values() {
            let Some(op) = op_val.as_object() else {
                continue;
            };
            let kind = op.get("ReplacementType").and_then(V::as_str).unwrap_or("");
            let rep = match kind {
                "Replace" | "RawBody" => op
                    .get("Replacement")
                    .map(|v| match v {
                        V::String(s) => s.clone(),
                        _ => v.to_string(),
                    })
                    .unwrap_or_default(),
                "RangeInt" => {
                    let min = op.get("Min").and_then(V::as_i64).unwrap_or(0);
                    let max = op.get("Max").and_then(V::as_i64).unwrap_or(min + 1);
                    let span = (max - min).max(1) as u64;
                    let mut b = [0u8; 8];
                    rand::thread_rng().fill_bytes(&mut b);
                    (min + (u64::from_le_bytes(b) % span) as i64).to_string()
                }
                "RangeFloat" => {
                    let min = op.get("Min").and_then(V::as_f64).unwrap_or(0.0);
                    let max = op.get("Max").and_then(V::as_f64).unwrap_or(min + 1.0);
                    let mut b = [0u8; 4];
                    rand::thread_rng().fill_bytes(&mut b);
                    let frac = (u32::from_le_bytes(b) as f64) / (u32::MAX as f64);
                    format!("{}", min + frac * (max - min))
                }
                "StupidFuckingLDAPTimestamp" => filetime.to_string(),
                other => return Err(format!("Unknown replacement operation: {other}")),
            };
            if kind == "RawBody" {
                body = rep;
            } else {
                let target = op
                    .get("Target")
                    .and_then(V::as_str)
                    .ok_or("Missing replacement target.")?;
                body = body.replace(target, &rep);
            }
        }
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        body = body
            .replace("REPLACESEQ", &seq.to_string())
            .replace("REPLACETIME", &timestamp)
            .replace("REPLACEXUID", xuid)
            .replace("REPLACESESSIONGUID", &session_guid);
        let bytes = body.as_bytes();
        let mut i = 0;
        while i + 7 < bytes.len() {
            if &bytes[i..i + 7] == b"REPLACE" {
                let c = bytes[i + 7];
                if c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_' {
                    return Err("The event mapping contains an unresolved placeholder.".into());
                }
            }
            i += 1;
        }
        let parsed: V =
            serde_json::from_str(&body).map_err(|_| "Generated event unlock payload is invalid JSON.")?;
        if let Some(pt) = parsed.pointer("/data/baseData/titleId") {
            let pt_str = match pt {
                V::String(s) => s.clone(),
                _ => pt.to_string(),
            };
            if pt_str != title_id {
                return Err("Event title ID does not match the selected title.".into());
            }
        }
        out.push(parsed);
    }
    Ok(out)
}

fn load_local_event_title(
    events_dir: Option<&str>,
    title_id: &str,
) -> Option<(V, String)> {
    let mut dirs = Vec::new();
    if let Some(d) = events_dir.map(str::trim).filter(|s| !s.is_empty()) {
        dirs.push(PathBuf::from(d));
    }
    dirs.push(local().join("AchievementLabs-Rust-1310/Events"));
    dirs.push(local().join("AchievementLabs/Events"));
    for dir in dirs {
        let events_path = dir.join("Events.json");
        let tpl_path = dir.join(format!("{title_id}.json"));
        if let (Ok(ev_text), Ok(tpl)) = (fs::read_to_string(&events_path), fs::read_to_string(&tpl_path)) {
            if let Ok(doc) = serde_json::from_str::<V>(ev_text.trim_start_matches('\u{feff}')) {
                if let Some(block) = doc.get(title_id).filter(|v| v.is_object()) {
                    if block.get("Enabled").and_then(V::as_bool) != Some(false) {
                        return Some((block.clone(), tpl));
                    }
                }
            }
        }
    }
    None
}

/// Resolve and build OneCollector payloads for an event-based achievement, using local Events
/// overrides first or the official signed catalog (`achievement-labs-catalog/v1`) cached under `root`.
pub fn build_event_achievement_payloads(
    root: &Path,
    events_dir: Option<&str>,
    title_id: &str,
    achievement_id: &str,
    xuid: &str,
    stop: &xbox::Stop,
) -> R<Vec<V>> {
    if !title_id.bytes().all(|b| b.is_ascii_digit())
        || !achievement_id.bytes().all(|b| b.is_ascii_digit())
    {
        return Err("Title and achievement IDs must be numeric.".into());
    }
    // 1. Local Events folder override
    if let Some((block, template)) = load_local_event_title(events_dir, title_id) {
        return apply_event_catalog_payloads(title_id, achievement_id, xuid, &block, &template);
    }

    // Never use the legacy unsigned cache as authority, even when offline.
    let dir = root.join("signed-catalog");
    let floor = support::catalog_meta().revision;
    let signed = match verified::cached(&dir, floor) {
        Some(signed) => signed,
        None => {
            let update = check_official_catalog_updates(root, stop)?;
            verified::cached(&dir, update.meta.revision)
                .ok_or("Verified official catalog is unavailable.")?
        }
    };
    let entry = signed.entry(title_id)?;
    let bundle = verified::official_bundle(&dir, title_id, entry, false, |e| download_bundle(e, stop))?;
    let template = bundle
        .get("template")
        .and_then(V::as_str)
        .filter(|s| !s.is_empty())
        .ok_or("Event bundle is missing its template.")?;
    let data = bundle
        .get("data")
        .filter(|v| v.is_object())
        .ok_or("Event bundle is missing achievement data.")?;
    apply_event_catalog_payloads(title_id, achievement_id, xuid, data, template)
}

thread_local! { static GROUPS:RefCell<HashMap<String,Facts>>=RefCell::new(HashMap::new()); }
pub fn grouping(id: &str) -> Option<Facts> {
    GROUPS.with(|h| h.borrow().get(id).cloned())
}
fn file(p: &Path) -> R<V> {
    let f = fs::File::open(p).map_err(|_| "Local catalogue file is unavailable.")?;
    let mut b = vec![];
    f.take(16 * 1024 * 1024 + 1)
        .read_to_end(&mut b)
        .map_err(err)?;
    if b.len() > 16 * 1024 * 1024 {
        return Err("Choose a JSON file smaller than 16 MiB.".into());
    }
    serde_json::from_slice(b.strip_prefix(&[239, 187, 191]).unwrap_or(&b))
        .map_err(|_| "Invalid catalogue JSON.".to_owned())
}
fn decimal(v: &V) -> Option<String> {
    let n = v
        .as_str()
        .and_then(|v| v.parse::<u32>().ok())
        .or_else(|| v.as_u64().and_then(|i| i.try_into().ok()))?;
    Some(n.to_string())
}
// A legacy achievement may be numbered zero. A title never is.
fn numeric(v: &V) -> Option<String> {
    decimal(v).filter(|n| n != "0")
}
fn extract(t: &V) -> Option<(String, Facts)> {
    let id = numeric(&t["titleId"])?;
    let mut keys = HashSet::new();
    let mut rows = vec![];
    for pack in t["packs"].as_array()? {
        let name = pack["name"].as_str()?.trim();
        if name.is_empty() || name.len() > 500 {
            return None;
        }
        let section = match pack["kind"].as_str()? {
            "base" => "Base game".into(),
            "update" => format!("{name} (Title update)"),
            "dlc" => format!("{name} (Add-on)"),
            _ => return None,
        };
        for a in pack["achievements"].as_array()? {
            let k = decimal(&a["id"])?;
            let n = a["name"].as_str()?.trim();
            if n.is_empty() || n.len() > 1024 || !keys.insert(k.clone()) || rows.len() >= 5000 {
                return None;
            }
            rows.push((n.to_string(), section.clone(), k));
        }
    }
    (!rows.is_empty()).then_some((id, rows))
}
pub fn refresh() -> R<String> {
    if let Some(groups)=dlc::cached(){return Ok(dlc::apply(groups));}
    let p = local().join("AchievementLabs/shared-achievement-packs.json");
    let d = file(&p)?;
    let raw = d["titles"]
        .as_array()
        .filter(|v| d["schemaVersion"] == 1 && !v.is_empty())
        .ok_or("Unsupported DLC catalogue. Previous groups retained.")?;
    let mut map = HashMap::new();
    let mut rejected = 0;
    for t in raw {
        if let Some((id, v)) = extract(t) {
            map.insert(id, v);
        } else {
            rejected += 1;
        }
    }
    let n = map.len();
    if n == 0 {
        return Err("No usable DLC groups. Previous groups retained.".into());
    }
    GROUPS.with(|h| *h.borrow_mut() = map);
    Ok(format!(
        "Local DLC cache · {n} games · {rejected} skipped · bundled fallback enabled"
    ))
}
pub fn restore_imports(root: &Path, u: &Labs) {
    support::set_imports(Default::default());
    u.set_import_undo(false);
    if !custom::exists(root) {
        u.set_import_summary("No custom packs · Import adds local mappings only.".into());
        return;
    }
    match custom::load(root) {
        Ok(view) => {
            u.set_import_summary(view.message.into());
            u.set_import_undo(view.can_undo);
            if let Some(data) = view.data { support::set_imports(data); }
        }
        Err(_) => u.set_import_summary("Could not read the custom catalog. Check saved packs.".into()),
    }
}

fn pack_job(root:&Path, u:&Labs, op:&str) -> R<String> {
    if u.get_import_busy() {return Err("A pack check is already in progress.".into());}
    if u.get_job_busy() {return Err("Wait for the current request to finish first.".into());}
    let path = match op {
        "import-pack" | "inspect-json" => {
            let Some(p) = rfd::FileDialog::new()
                .set_title(if op=="import-pack" {"Import a custom event pack locally"} else {"Preview an event pack without importing"})
                .add_filter("JSON",&["json"]).pick_file() else { return Ok(String::new()) };
            Some(p)
        }
        "undo-pack" => {
            let answer=rfd::MessageDialog::new()
                .set_title("Undo the last custom pack import?")
                .set_description("This restores the previous local catalog. Official data and the original JSON files stay unchanged.")
                .set_buttons(rfd::MessageButtons::YesNo).show();
            if answer!=rfd::MessageDialogResult::Yes {return Ok(String::new());}
            None
        }
        "verify-packs" => None,
        _ => return Err("Unknown pack operation.".into()),
    };
    let weak=u.as_weak();
    let root=root.to_owned();
    let op=op.to_owned();
    u.set_import_busy(true);
    let job=std::thread::Builder::new().name("custom-pack".into()).spawn(move || {
        let result=match (op.as_str(),path) {
            ("import-pack",Some(file))=>custom::from_file(&file,Some(&root)),
            ("inspect-json",Some(file))=>custom::from_file(&file,None),
            ("undo-pack",_)=>custom::undo(&root),
            _=>custom::inspect_saved(&root)
        };
        let _=weak.upgrade_in_event_loop(move |ui| {
            ui.set_import_busy(false);
            let message=match result {
                Ok(view)=>{
                    if let Some(data)=view.data {
                        support::set_imports(data);
                        ui.set_import_undo(view.can_undo);
                        ui.invoke_configure("pack-refreshed".into(),"".into());
                    }
                    view.message
                }
                Err(e)=>format!("Custom pack unchanged · {e}")
            };
            ui.set_import_summary(message.as_str().into());
            ui.set_details_open(true);
            button_msg(&ui,message);
        });
    });
    if let Err(e)=job {
        u.set_import_busy(false);
        return Err(format!("Cannot start pack check. {e}"));
    }
    Ok("Checking custom data locally…".into())
}

fn event_count(v: &V) -> R<String> {
    let data = v.get("data").unwrap_or(v);
    let id = numeric(&data["TitleId"])
        .or_else(|| numeric(&v["titleId"]))
        .ok_or("Select a single-title metadata file with a title ID.")?;
    let a = data["Achievements"]
        .as_object()
        .ok_or("No achievements in this file.")?;
    let n = a.keys().filter(|s| s.parse::<u32>().is_ok()).count();
    Ok(format!(
        "Title {id} · {n} numeric IDs · {} skipped. Preview only.",
        a.len() - n
    ))
}
impl App {
    pub fn catalogue_command(&mut self, u: &Labs, op: &str) -> R<String> {
        match op {
            "events-dir" => {
                if let Some(p) = rfd::FileDialog::new()
                    .set_title("Local Events folder for metadata review")
                    .pick_folder()
                {
                    let name = p.to_string_lossy();
                    self.db.set("pref", "reference-folder", &name)?;
                    u.set_events_dir(name.as_ref().into());
                }
            }
            "inspect-folder" => {
                if u.get_events_dir().is_empty() {
                    return Err("Choose the local Events folder first.".into());
                }
                let mut ids = vec![];
                for f in fs::read_dir(PathBuf::from(u.get_events_dir().as_str()))
                    .map_err(|_| "The selected folder is unavailable.")?
                    .flatten()
                    .take(5001)
                {
                    if f.file_type().is_ok_and(|t| t.is_dir())
                        && f.file_name().to_string_lossy().parse::<u32>().is_ok()
                    {
                        ids.push(f.file_name().to_string_lossy().into_owned());
                    }
                }
                return Ok(format!(
                    "{} numeric game folders found. No events were executed.",
                    ids.len()
                ));
            }
            "inspect-json" | "import-pack" | "undo-pack" | "verify-packs" =>
                return pack_job(&self.root,u,op),
            "pack-refreshed" => self.refresh(u,false),
            "refresh-dlc" => {
                if self.qa || self.mock {return Err("DLC downloads are off in preview.".into());}
                return self.controls.download_groups(u);
            }
            "catalog-check" => {
                let s = support::summary();
                u.set_catalogue_count(s.as_str().into());
                return Ok(s);
            }
            "catalog-update" => {
                return self.check_catalog_updates(u);
            }
            "dlc-audit" | "review-dlc" => {
                let loaded = op == "review-dlc";
                let mut out = vec![];
                for ((id, tab), r) in &self.hub.reports {
                    if *tab != 0 {
                        continue;
                    }
                    let defs = if loaded { packs(id) } else { data::bundled(id) };
                    let rows: Facts = r
                        .iter()
                        .map(|(k, _, v)| (k.clone(), "Achievement".into(), v.clone()))
                        .collect();
                    out.push(json!({"titleId":id,"sections":records::breakdown(&defs,&rows),"definitions":defs.len(),"reported":rows.len()}));
                }
                if out.is_empty() {
                    return Err(
                        "Open at least one game while connected, then run this review.".into(),
                    );
                }
                return export(
                    json!({"useLocalCorrections":loaded,"games":out}),
                    if loaded {
                        "dlc-corrections.json"
                    } else {
                        "dlc-baseline.json"
                    },
                );
            }
            "report-folder" => return self.report_folder(),
            "all-reports" => {
                return self.save_loaded_reports(false);
            }
            "forget" => {
                if u.get_signed() {
                    return Err("Disconnect before forgetting the saved sign-in.".into());
                }
                remember::clear(&self.db)?;
                u.set_saved_login(false);
                return Ok("Saved sign-in removed from this app.".into());
            }
            _ => return Err("This option isn't available here.".into()),
        }
        Ok(String::new())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn achievement_zero_is_valid_but_title_zero_is_not() {
        let mut v = json!({"titleId":"99","packs":[{"name":"Base game","kind":"base","achievements":[{"id":"0","name":"First"}]}]});
        assert_eq!(extract(&v).unwrap().1[0].2, "0");
        v["titleId"] = json!(0);
        assert!(extract(&v).is_none());
    }
    #[test]
    fn dlc_metadata_rejects_repeated_ids() {
        let mut v = json!({"titleId":"99","packs":[{"name":"Extra","kind":"dlc","achievements":[{"id":"7","name":"A"}]}]});
        assert_eq!(extract(&v).unwrap().1[0].1, "Extra (Add-on)");
        v["packs"][0]["achievements"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":7,"name":"B"}));
        assert!(extract(&v).is_none());
    }
    #[test]
    fn official_manifest_and_shared_totals_parse_cleanly() {
        let manifest = r#"{
            "schema": 1,
            "revision": 35,
            "titles": {
                "1695638358": {"enabled": true, "fullySupported": true},
                "1115757811": {"enabled": true, "partiallySupported": true},
                "1998461943": {"enabled": true},
                "999": {"enabled": false},
                "bad_id": {"enabled": true}
            }
        }"#;
        let out = parse_official_manifest(manifest, 31, 1, "28/12/2026 21:04".into()).unwrap();
        assert_eq!(out.meta.revision, 35);
        assert_eq!(out.meta.cached_titles, 3);
        assert_eq!(out.flags.get("1695638358"), Some(&1));
        assert_eq!(out.flags.get("1115757811"), Some(&2));
        assert_eq!(out.flags.get("1998461943"), Some(&4));
        assert_eq!(out.flags.get("999"), Some(&3));
        assert!(out.skipped_summary.contains("1 malformed"));
        assert!(parse_official_manifest(manifest, 40, 0, String::new()).is_err());

        let mut cache = SharedTotalsCache::default();
        let added = cache.merge_json(r#"{
            "schemaVersion": 1,
            "entries": [
                {"titleId": "1695638358", "total": 295, "platforms": ["PC", "XboxSeries"]},
                {"titleId": "1115757811", "total": 50, "platforms": ["XboxOne"]}
            ]
        }"#);
        assert_eq!(added, Ok(2));
        let g1 = Game {
            id: "1695638358".into(),
            devices: vec!["PC".into()],
            completed: 284,
            ..Default::default()
        };
        let g2 = Game {
            id: "1115757811".into(),
            devices: vec!["XboxOne".into()],
            completed: 40,
            ..Default::default()
        };
        assert_eq!(cache.lookup(&g1), Some(295));
        assert_eq!(cache.lookup(&g2), Some(50));
    }
}

#[cfg(test)]
#[test]
fn available_catalogue_accepts_all_checked_groups() {
    if std::env::var("LABS_SESSION_RENDER").as_deref() != Ok("1") {
        return;
    }
    let path = local().join("AchievementLabs/shared-achievement-packs.json");
    if !path.is_file() {
        return;
    }
    let raw = file(&path).unwrap();
    let msg = refresh().unwrap();
    let shown = raw["titles"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|v| extract(v).is_some())
        .count();
    assert!(shown > 0);
    if raw["titles"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| numeric(&v["titleId"]).as_deref() == Some("1115757811"))
    {
        assert_eq!(grouping("1115757811").unwrap().len(), 50);
    }
    fs::write("qa/planner-local-catalogue.txt", msg).unwrap();
    GROUPS.with(|h| h.borrow_mut().clear());
}
