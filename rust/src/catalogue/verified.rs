//! Public key and formats pinned to AchievementLabs.Core/SignedEventCatalog.cs.
//! Never parse or cache an official download before checking its detached
//! signature over the exact bytes, including any BOM and line endings.
use super::{err, fs, sha256_lower_hex, CatalogUpdateOutcome, Path, PathBuf, R, V};
use base64::{engine::general_purpose::STANDARD, Engine};
use ring::signature::{UnparsedPublicKey, ECDSA_P256_SHA256_FIXED};
use serde::{
    de::{MapAccess, Visitor},
    Deserialize, Deserializer,
};
use std::{
    collections::BTreeMap,
    io::{Read, Write},
};

pub(super) const BODY_LIMIT: u64 = 8 * 1024 * 1024;
pub(super) const SIG_LIMIT: u64 = 4096;
// Uncompressed SEC1 public point from the C# release's P-256 SPKI.
// No user setting, network field or cached file can replace this key.
const PUBLIC_POINT: &str =
    "BIiGqs6pUP7IRUv7WKNvfyGoyExF+G7Z/DUmgsd7QlWFstX5LwRllqmCBioObqLiyfd5uZhTWIPDZO0Hww1KGBM=";
fn release_key() -> R<Vec<u8>> {
    STANDARD
        .decode(PUBLIC_POINT)
        .map_err(|_| "Pinned catalog key unavailable.".into())
}

#[derive(Deserialize)]
struct Index {
    schema: u32,
    revision: u32,
    #[serde(deserialize_with = "entries")]
    titles: BTreeMap<String, Entry>,
    #[serde(rename = "statsTitles", default, deserialize_with = "entries")]
    stats: BTreeMap<String, Entry>,
}
#[derive(Deserialize)]
pub(super) struct Entry {
    revision: u32,
    enabled: Option<bool>,
    #[serde(default, deserialize_with = "optional")]
    pub path: String,
    #[serde(default, deserialize_with = "optional")]
    pub size: u64,
    #[serde(default, deserialize_with = "optional")]
    sha256: String,
    #[serde(rename = "fullySupported")]
    _fully: Option<bool>,
    #[serde(rename = "partiallySupported")]
    _partly: Option<bool>,
}

// Disabled records may explicitly carry null fields. For enabled entries
// the strict checks below reject all three default values.
fn optional<'de, D: Deserializer<'de>, T: Deserialize<'de> + Default>(d: D) -> Result<T, D::Error> {
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

fn entries<'de, D: Deserializer<'de>>(d: D) -> Result<BTreeMap<String, Entry>, D::Error> {
    struct Entries;
    impl<'de> Visitor<'de> for Entries {
        type Value = BTreeMap<String, Entry>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("distinct catalog IDs")
        }
        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
            let mut out = BTreeMap::new();
            while let Some(k) = map.next_key::<String>()? {
                if k.is_empty()
                    || k.len() > 10
                    || !k.bytes().all(|c| c.is_ascii_digit())
                    || out.contains_key(&k)
                    || out.len() >= 5000
                {
                    return Err(serde::de::Error::custom(
                        "Invalid, repeated or excessive title IDs",
                    ));
                }
                out.insert(k, map.next_value()?);
            }
            Ok(out)
        }
    }
    d.deserialize_map(Entries)
}

fn hex_lower(s: &str, n: usize) -> bool {
    s.len() == n
        && s.bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

impl Entry {
    fn valid(&self, id: &str, parent: u32, stat_only: bool) -> bool {
        if self.revision > parent {
            return false;
        }
        if !stat_only {
            match self.enabled {
                None => return false,
                Some(false) => return true,
                _ => {}
            }
        }
        let rev = self
            .path
            .strip_prefix(&format!("titles/{id}."))
            .and_then(|s| s.strip_suffix(".json"));
        (1..=64 * 1024 * 1024).contains(&self.size)
            && hex_lower(&self.sha256, 64)
            && rev.is_some_and(|s| hex_lower(s, 12))
    }

    pub(super) fn bundle(&self, id: &str, bytes: &[u8]) -> R<V> {
        self.checked_bundle(id, bytes, false)
    }

    fn checked_bundle(&self, id: &str, bytes: &[u8], stat_only: bool) -> R<V> {
        if (!stat_only && self.enabled != Some(true))
            || bytes.len() as u64 != self.size
            || sha256_lower_hex(bytes) != self.sha256
        {
            return Err(
                "Official bundle size or SHA-256 does not match the signed catalog.".into(),
            );
        }
        let v: V = serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes))
            .map_err(|_| "Invalid official bundle JSON.")?;
        let same = v["titleId"].as_str() == Some(id)
            || v["titleId"].as_u64().is_some_and(|n| n.to_string() == id);
        if !same || v["revision"].as_u64() != Some(self.revision as u64) {
            return Err("Official bundle title or revision mismatch.".into());
        }
        if stat_only {
            if v.get("data") != Some(&V::Null)
                || !v["stats"].is_object()
                || !v["template"].as_str().is_some_and(|s| !s.trim().is_empty())
            {
                return Err("Invalid statistics-only bundle.".into());
            }
            return Ok(v);
        }
        if !v["data"].is_object()
            || v["data"]["Enabled"].as_bool() == Some(false)
            || !v["template"].as_str().is_some_and(|s| !s.is_empty())
            || !(v["stats"].is_null() || v["stats"].is_object())
        {
            return Err("Official bundle is invalid or disabled.".into());
        }
        Ok(v)
    }
}

pub(super) struct Signed {
    body: Vec<u8>,
    index: Index,
}
impl Signed {
    fn verify(key: &[u8], body: Vec<u8>, signature: &[u8]) -> R<Self> {
        if body.is_empty()
            || body.len() as u64 > BODY_LIMIT
            || signature.is_empty()
            || signature.len() as u64 > SIG_LIMIT
        {
            return Err("Missing or oversized official catalog or signature.".into());
        }
        let signature = signature
            .iter()
            .copied()
            .filter(|b| !b.is_ascii_whitespace())
            .collect::<Vec<_>>();
        let sig = STANDARD
            .decode(signature)
            .map_err(|_| "Invalid catalog signature encoding.")?;
        UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, key)
            .verify(&body, &sig)
            .map_err(|_| "Bad official catalog signature. Previous data retained.")?;
        let parsed: Index =
            serde_json::from_slice(body.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&body))
                .map_err(|_| "Invalid signed catalog structure.")?;
        if parsed.schema != 1
            || parsed.revision > i32::MAX as u32
            || parsed.titles.len() + parsed.stats.len() > 5000
            || parsed
                .titles
                .iter()
                .any(|(id, e)| !e.valid(id, parsed.revision, false))
            || parsed.stats.iter().any(|(id, e)| {
                parsed.titles.contains_key(id) || !e.valid(id, parsed.revision, true)
            })
        {
            return Err("Invalid title entry in signed catalog. Previous data retained.".into());
        }
        Ok(Self {
            body,
            index: parsed,
        })
    }

    pub(super) fn entry(&self, id: &str) -> R<&Entry> {
        let e = self
            .index
            .titles
            .get(id)
            .ok_or_else(|| format!("Title {id} is not listed in the signed catalog."))?;
        if e.enabled != Some(true) {
            return Err("Title disabled in the signed catalog.".into());
        }
        Ok(e)
    }

    fn stat_entry(&self, id: &str) -> Option<(&Entry, bool)> {
        self.index
            .stats
            .get(id)
            .map(|e| (e, true))
            .or_else(|| self.entry(id).ok().map(|e| (e, false)))
    }

    pub(super) fn outcome(&self, changed: bool, checked: String) -> R<CatalogUpdateOutcome> {
        let text = std::str::from_utf8(&self.body).map_err(err)?;
        super::parse_official_manifest(text, 0, usize::from(changed), checked)
    }
}

pub(super) fn read(path: &Path, limit: u64) -> Option<Vec<u8>> {
    let f = fs::File::open(path).ok()?;
    let info = f.metadata().ok()?;
    if !info.is_file() || info.len() > limit {
        return None;
    }
    let mut bytes = Vec::new();
    f.take(limit + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= limit).then_some(bytes)
}

fn pair(path: &Path, key: &[u8]) -> Option<Signed> {
    let sig = read(&path.with_extension("json.sig"), SIG_LIMIT)?;
    Signed::verify(key, read(path, BODY_LIMIT)?, &sig).ok()
}

// The C# cache layout keeps verified pairs by revision. A stray file, an
// interrupted update or an unsigned pre-upgrade cache must never be trusted.
fn revisions(dir: &Path, floor: u64) -> Vec<(u32, PathBuf)> {
    let mut candidates = Vec::<(u32, PathBuf)>::new();
    if let Ok(files) = fs::read_dir(dir.join("manifests")) {
        for f in files.flatten() {
            if !f.file_type().is_ok_and(|t| t.is_file()) {
                continue;
            }
            let p = f.path();
            if p.extension().and_then(|s| s.to_str()) != Some("json") {
                continue;
            }
            let Some(rev) = p
                .file_stem()
                .and_then(|s| s.to_str())
                .and_then(|s| s.parse::<u32>().ok())
            else {
                continue;
            };
            if rev as u64 >= floor {
                candidates.push((rev, p));
            }
        }
    }
    candidates.sort_unstable_by_key(|(r, _)| std::cmp::Reverse(*r));
    candidates
}

fn latest(dir: &Path, key: &[u8], floor: u64) -> Option<Signed> {
    let newest = revisions(dir, floor)
        .into_iter()
        .find_map(|(rev, path)| pair(&path, key).filter(|m| m.index.revision == rev));
    // Legacy standalone format is read-only and accepted only with its own signature.
    let old = pair(&dir.join("manifest.json"), key).filter(|s| s.index.revision as u64 >= floor);
    match (newest, old) {
        (Some(a), Some(b)) if b.index.revision > a.index.revision => Some(b),
        (Some(a), _) => Some(a),
        (_, b) => b,
    }
}

pub(super) fn cached(dir: &Path, floor: u64) -> Option<Signed> {
    latest(dir, &release_key().ok()?, floor)
}

pub(super) fn official_bundle(
    dir: &Path,
    id: &str,
    entry: &Entry,
    stat_only: bool,
    fetch: impl FnOnce(&Entry) -> R<Vec<u8>>,
) -> R<V> {
    let cached = dir.join(&entry.path);
    let validate = |b: &[u8]| {
        if stat_only {
            entry.checked_bundle(id, b, true)
        } else {
            entry.bundle(id, b)
        }
    };
    if let Some(doc) = read(&cached, entry.size).and_then(|b| validate(&b).ok()) {
        return Ok(doc);
    }
    let bytes = fetch(entry)?;
    let doc = validate(&bytes)?;
    if fs::create_dir_all(dir.join("titles")).is_ok() {
        let _ = atomic_save(&cached, &bytes);
    }
    Ok(doc)
}

fn names(doc: &V) -> Vec<String> {
    let stats = &doc["stats"];
    let mut seen = std::collections::HashSet::new();
    let regular = stats
        .get("Stats")
        .and_then(V::as_object)
        .into_iter()
        .flat_map(|m| m.keys())
        .map(|s| s.as_str());
    let extra = stats
        .get("AdditionalStatNames")
        .and_then(V::as_array)
        .into_iter()
        .flatten()
        .filter_map(V::as_str);
    regular
        .chain(extra)
        .filter(|s| s.trim() == *s && crate::stats_editor::looks_like_stat_name(s))
        .filter(|s| seen.insert(s.to_ascii_lowercase()))
        .take(80)
        .map(str::to_owned)
        .collect()
}

pub(super) fn stat_names(
    dir: &Path,
    id: &str,
    floor: u64,
    fetch: impl FnOnce(&Entry) -> R<Vec<u8>>,
) -> R<Vec<String>> {
    lookup_names(dir, id, floor, &release_key()?, fetch)
}

fn lookup_names(
    dir: &Path,
    id: &str,
    floor: u64,
    key: &[u8],
    fetch: impl FnOnce(&Entry) -> R<Vec<u8>>,
) -> R<Vec<String>> {
    let Some(current) = latest(dir, key, floor) else {
        return Ok(Vec::new());
    };
    let Some((listed, stat_only)) = current.stat_entry(id) else {
        return Ok(Vec::new());
    };
    let failure = match official_bundle(dir, id, listed, stat_only, fetch) {
        Ok(v) => return Ok(names(&v)),
        Err(e) => e,
    };
    // On a failed download only, try earlier verified metadata for this exact
    // title and category. Never roll back the official index or revive a
    // removed, disabled or reclassified entry. No second network request.
    for (revision, path) in revisions(dir, 0)
        .into_iter()
        .filter(|(rev, _)| *rev < current.index.revision)
        .take(16)
    {
        let Some(old) = pair(&path, key).filter(|m| m.index.revision == revision) else {
            continue;
        };
        let Some((prior, prior_stat_only)) = old.stat_entry(id) else {
            break;
        };
        if prior_stat_only != stat_only {
            break;
        }
        if prior.path == listed.path && prior.sha256 == listed.sha256 {
            continue;
        }
        if let Some(doc) = read(&dir.join(&prior.path), prior.size)
            .and_then(|b| prior.checked_bundle(id, &b, stat_only).ok())
        {
            return Ok(names(&doc));
        }
    }
    Err(failure)
}

pub(super) fn atomic_save(path: &Path, bytes: &[u8]) -> R<()> {
    let tmp = path.with_extension(format!("{}.partial", rand::random::<u64>()));
    let mut out = fs::File::create_new(&tmp).map_err(err)?;
    let saved = out.write_all(bytes).and_then(|_| out.sync_all());
    drop(out);
    if let Err(e) = saved.and_then(|_| fs::rename(&tmp, path)) {
        let _ = fs::remove_file(tmp);
        return Err(err(e));
    }
    Ok(())
}

pub(super) fn install(
    dir: &Path,
    body: Vec<u8>,
    sig: &[u8],
    floor: u64,
    now: String,
) -> R<CatalogUpdateOutcome> {
    accept(dir, &release_key()?, body, sig, floor, now)
}

fn accept(
    dir: &Path,
    key: &[u8],
    body: Vec<u8>,
    sig: &[u8],
    floor: u64,
    now: String,
) -> R<CatalogUpdateOutcome> {
    let signed = Signed::verify(key, body, sig)?;
    let manifests = dir.join("manifests");
    fs::create_dir_all(&manifests).map_err(err)?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(manifests.join("update.lock"))
        .map_err(err)?;
    lock.try_lock()
        .map_err(|_| "Another catalog check is applying an update.")?;
    let previous = latest(dir, key, floor);
    let revision = signed.index.revision;
    let minimum = previous.as_ref().map_or(floor, |p| p.index.revision as u64);
    if (revision as u64) < minimum {
        return Err(format!(
            "Signed revision {revision} predates {minimum}. Previous data retained."
        ));
    }
    let unchanged = previous.is_some_and(|p| p.body == signed.body);
    if !unchanged && previous_revision_conflict(dir, key, revision, &signed.body) {
        return Err("A signed catalog revision changed content. Previous data retained.".into());
    }
    let outcome = signed.outcome(!unchanged, now.clone())?;
    if !unchanged {
        // Write the detached signature first. Incomplete pairs are ignored and
        // earlier revisions remain readable even if power is lost between files.
        let path = manifests.join(format!("{revision}.json"));
        atomic_save(&path.with_extension("json.sig"), sig)?;
        atomic_save(&path, &signed.body)?;
    }
    let _ = atomic_save(&manifests.join("checked.txt"), now.as_bytes());
    Ok(outcome)
}

fn previous_revision_conflict(dir: &Path, key: &[u8], rev: u32, body: &[u8]) -> bool {
    [
        dir.join("manifests").join(format!("{rev}.json")),
        dir.join("manifest.json"),
    ]
    .iter()
    .any(|path| pair(path, key).is_some_and(|p| p.index.revision == rev && p.body != body))
}

#[cfg(test)]
mod tests;
