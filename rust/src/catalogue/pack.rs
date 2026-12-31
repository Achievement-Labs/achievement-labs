//! C# UpstreamEventCatalogue v1/v2 exchange data. Deliberately separate
//! from official downloads, credentials, and any network transport.
use super::{R, V};
use serde::{
    de::{MapAccess, Visitor},
    Deserialize, Deserializer, Serialize,
};
use std::collections::BTreeMap;
use std::fmt;

pub const MB: usize = 1024 * 1024;
pub const MAX_TITLES: usize = 5000;
pub const WORK: usize = 512 * MB;
pub const MAX_FILE: usize = 64 * MB;

#[derive(Debug, Deserialize)]
pub struct Pack {
    #[serde(rename = "schemaVersion")]
    pub version: u8,
    #[serde(deserialize_with = "unique")]
    pub titles: BTreeMap<String, Title>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Title {
    pub template: String,
    pub status: Option<Status>,
    pub recipes: Recipes,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Status {
    classification: String,
    count: usize,
    reason: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Recipes {
    #[serde(deserialize_with = "unique")]
    pub recipes: BTreeMap<String, Vec<Vec<Replace>>>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Replace {
    target: String,
    value: String,
}

// The default JSON map deserializer silently accepts duplicate keys. Title
// and achievement identity must be unambiguous when replacing a saved pack.
fn unique<'de, D, T>(d: D) -> Result<BTreeMap<String, T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct ById<T>(std::marker::PhantomData<T>);
    impl<'de, T: Deserialize<'de>> Visitor<'de> for ById<T> {
        type Value = BTreeMap<String, T>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a map of distinct numeric IDs")
        }
        fn visit_map<M: MapAccess<'de>>(self, mut access: M) -> Result<Self::Value, M::Error> {
            let mut out = BTreeMap::new();
            while let Some(k) = access.next_key::<String>()? {
                if k.is_empty()
                    || k.len() > 10
                    || !k.bytes().all(|c| c.is_ascii_digit())
                    || (k.starts_with('0') && k.len() != 1)
                    || out.contains_key(&k)
                    || out.len() >= MAX_TITLES
                {
                    return Err(serde::de::Error::custom(
                        "invalid, duplicate or excessive IDs",
                    ));
                }
                out.insert(k, access.next_value()?);
            }
            Ok(out)
        }
    }
    d.deserialize_map(ById(std::marker::PhantomData))
}

pub fn parse(data: &[u8]) -> R<Pack> {
    if data.len() > MAX_FILE {
        return Err("Event pack exceeds 64 MiB.".into());
    }
    let pack: Pack = serde_json::from_slice(data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(data))
        .map_err(|e| {
            format!(
                "Expected an event pack with unique numeric IDs (line {}, column {}).",
                e.line(),
                e.column()
            )
        })?;
    if !matches!(pack.version, 1 | 2) || pack.titles.is_empty() || pack.titles.contains_key("0") {
        return Err(
            "Choose a non-empty event pack, schema 1 or 2, with positive title IDs.".into(),
        );
    }
    Ok(pack)
}

fn charge(budget: &mut usize, amount: usize) -> R<()> {
    *budget = budget
        .checked_sub(amount)
        .ok_or("Replacement work is too large. Split this pack into smaller packs.")?;
    Ok(())
}

fn replace(draft: &mut String, from: &str, to: &str, required: bool, budget: &mut usize) -> R<()> {
    if from.is_empty() || from.len() > MB || to.len() > MB {
        return Err("Invalid replacement size.".into());
    }
    charge(budget, draft.len())?;
    let count = draft.matches(from).count();
    if count == 0 {
        return if required {
            Err("A replacement target was absent.".into())
        } else {
            Ok(())
        };
    }
    let n = draft.len() - count * from.len() + count * to.len();
    if n > 2 * MB {
        return Err("Expanded template exceeds 2 MiB.".into());
    }
    charge(budget, n)?;
    *draft = draft.replace(from, to);
    Ok(())
}

// Local syntax and expansion checks only. Dummy values never leave memory.
fn verify_sample(id: &str, template: &str, steps: &[Replace], budget: &mut usize) -> R<()> {
    if !(1..=100).contains(&steps.len()) {
        return Err("Expected 1 to 100 replacements.".into());
    }
    charge(budget, template.len())?;
    let mut draft = template.to_owned();
    for op in steps {
        replace(&mut draft, &op.target, &op.value, true, budget)?;
    }
    if draft.contains("REPLACE") {
        for (marker, example) in [
            ("REPLACESEQ", "1"),
            ("REPLACETIME", "1970-01-01T00:00:00Z"),
            ("REPLACEXUID", "0"),
            ("REPLACESESSIONGUID", "00000000-0000-0000-0000-000000000000"),
        ] {
            replace(&mut draft, marker, example, false, budget)?;
        }
        if draft.as_bytes().windows(8).any(|w| {
            w.starts_with(b"REPLACE")
                && (w[7].is_ascii_uppercase() || w[7].is_ascii_digit() || w[7] == b'_')
        }) {
            return Err("Unresolved field in sample.".into());
        }
    }
    let sample: V = serde_json::from_str(&draft).map_err(|_| "Sample result is invalid JSON.")?;
    if !sample.is_object() {
        return Err("Expected an object in the sample.".into());
    }
    if let Some(tid) = sample.pointer("/data/baseData/titleId") {
        let matches = tid.as_str().is_some_and(|s| s == id)
            || tid.as_u64().is_some_and(|n| n.to_string() == id);
        if !matches {
            return Err("Sample belongs to another game.".into());
        }
    }
    Ok(())
}

pub fn validate(id: &str, title: &Title, legacy: bool, budget: &mut usize) -> R<usize> {
    let list = &title.recipes.recipes;
    if let Some(s) = &title.status {
        if s.classification == "Unsupported" {
            if s.count == 0 && s.reason.is_some() && title.template.is_empty() && list.is_empty() {
                return Ok(0);
            }
            return Err("Invalid disabled record.".into());
        }
        if !matches!(s.classification.as_str(), "Testing" | "Supported")
            || s.reason.is_some()
            || s.count != list.len()
        {
            return Err("Invalid classification or mismatched count.".into());
        }
    } else if !legacy {
        return Err("Schema 2 needs status metadata.".into());
    }
    if title.template.is_empty() || title.template.len() > MB || !(1..=2000).contains(&list.len()) {
        return Err("Expected a template up to 1 MiB and 1 to 2,000 mappings.".into());
    }
    let mut samples = 0;
    for (aid, requests) in list {
        if !(1..=1000).contains(&requests.len()) {
            return Err(format!("Invalid sample count for {aid}."));
        }
        for steps in requests {
            verify_sample(id, &title.template, steps, budget)
                .map_err(|why| format!("Achievement {aid} · {why}"))?;
            samples += 1;
        }
    }
    Ok(samples)
}
