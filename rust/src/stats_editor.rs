//! Xbox statistics catalog, discovery, and write payload builder.
//! Ported from Achievement Labs C# `StatsEditorViewModel.cs` and `XboxApiClient.cs`.
use super::*;
use rand::RngCore;
use std::collections::{BTreeMap, HashSet};
use std::io::Read;
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

const EVENT_BASED_LIST: &str = include_str!("../assets/EventBasedStats.txt");
const TITLE_BASED_LIST: &str = include_str!("../assets/TitleBasedStats.txt");
const TITLE_STAT_DEFS_JSON: &[u8] = include_bytes!("../assets/stats.json");
const BUNDLED_EVENT_STATS_GZ: &[u8] = include_bytes!("../assets/event_stats.gz");

#[derive(Clone, Debug, Default)]
pub struct TitleStatDefinition {
    pub name: String,
    pub display_name: String,
    pub stat_type: String,
    pub source: String,
    pub confidence: String,
    pub suggested_value: String,
}

#[derive(Clone, Debug, Default)]
pub struct RawTitleStat {
    pub name: String,
    pub stat_type: String,
    pub value: String,
    pub scid: String,
    pub title_id: String,
}

#[derive(Clone, Debug, Default)]
pub struct StatItem {
    pub name: String,
    pub display_name: String,
    pub stat_type: String,
    pub current_value: String,
    pub new_value: String,
    pub suggested_value: String,
    pub is_editable: bool,
    pub edit_status: String,
    pub source: String,
    pub confidence: String,
    pub scid: String,
    pub title_id: String,
    pub is_title_based: bool,
    pub is_event_based: bool,
    pub dirty: bool,
}

#[derive(Clone, Debug, Default)]
pub struct LoadedStats {
    pub title_id: String,
    pub game_name: String,
    pub scid: String,
    pub mode: String, // "Title", "Event", or "Unknown"
    pub mode_label: String,
    pub support_label: String,
    pub status_text: String,
    pub items: Vec<StatItem>,
    pub raw_summary: String,
    // Stat fields only. Kept in memory, separate from the editable merged rows.
    pub source_rows: Vec<V>,
    pub live_loaded: bool,
}

#[derive(Debug)]
pub struct StatWriteOutcome {
    pub title_id: String,
    pub stat_name: String,
    pub status_label: String,
    pub observed_value: Option<String>,
    pub confirmed: bool,
    pub unsupported: bool,
    pub message: String,
    pub event_token: Option<xbox::Xbl3Credential>,
}

struct ModeCatalog {
    event_based: HashSet<String>,
    title_based: HashSet<String>,
}

fn parse_mode_list(text: &str) -> HashSet<String> {
    let mut set = HashSet::new();
    for line in text.lines() {
        let trimmed = line.trim_start();
        let digits: String = trimmed.chars().take_while(|c| c.is_ascii_digit()).collect();
        if !digits.is_empty() && digits.len() <= 12 {
            let rest = trimmed[digits.len()..].trim_start();
            if rest.starts_with('-') {
                set.insert(digits);
            }
        }
    }
    set
}

fn mode_catalog() -> &'static ModeCatalog {
    static CAT: OnceLock<ModeCatalog> = OnceLock::new();
    CAT.get_or_init(|| ModeCatalog {
        event_based: parse_mode_list(EVENT_BASED_LIST),
        title_based: parse_mode_list(TITLE_BASED_LIST),
    })
}

fn bundled_event_stats() -> &'static V {
    static ROOT: OnceLock<V> = OnceLock::new();
    ROOT.get_or_init(|| {
        let mut decoder = flate2::read::GzDecoder::new(BUNDLED_EVENT_STATS_GZ);
        let mut buf = String::new();
        if decoder.read_to_string(&mut buf).is_ok() {
            serde_json::from_str::<V>(&buf).unwrap_or(V::Null)
        } else {
            V::Null
        }
    })
}

fn bundled_title_stat_defs() -> &'static V {
    static ROOT: OnceLock<V> = OnceLock::new();
    ROOT.get_or_init(|| serde_json::from_slice::<V>(TITLE_STAT_DEFS_JSON).unwrap_or(V::Null))
}

pub fn catalog_stat_mode(title_id: &str) -> &'static str {
    let id = title_id.trim();
    if id.is_empty() {
        return "Unknown";
    }
    let cat = mode_catalog();
    if cat.title_based.contains(id) {
        return "Title";
    }
    if cat.event_based.contains(id) {
        return "Event";
    }
    "Unknown"
}

fn candidate_events_dirs(configured_dir: Option<&str>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(d) = configured_dir.map(str::trim).filter(|s| !s.is_empty()) {
        dirs.push(PathBuf::from(d));
    }
    let app_local = local();
    for rel in [
        "AchievementLabs-Rust-1310/Events",
        "AchievementLabs/Events",
        "AchievementLabs-Rust-1310/CatalogCache",
        "AchievementLabs/CatalogCache",
    ] {
        let p = app_local.join(rel);
        if !dirs.contains(&p) {
            dirs.push(p);
        }
    }
    dirs
}

pub fn load_title_event_stats_data(title_id: &str, events_dir: Option<&str>) -> Option<V> {
    let id = title_id.trim();
    if id.is_empty() {
        return None;
    }
    for dir in candidate_events_dirs(events_dir) {
        let stats_path = dir.join("Stats.json");
        if let Ok(text) = fs::read_to_string(&stats_path) {
            if let Ok(root) = serde_json::from_str::<V>(&text) {
                if let Some(entry) = root.get(id).filter(|v| v.is_object()) {
                    let mut cloned = entry.clone();
                    add_candidate_replacement_stats(&mut cloned);
                    return Some(cloned);
                }
            }
        }
    }
    if let Some(entry) = bundled_event_stats().get(id).filter(|v| v.is_object()) {
        let mut cloned = entry.clone();
        add_candidate_replacement_stats(&mut cloned);
        return Some(cloned);
    }
    None
}

pub fn read_stat_template(title_id: &str, events_dir: Option<&str>) -> Option<String> {
    let id = title_id.trim();
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let filename = format!("{id}.json");
    for dir in candidate_events_dirs(events_dir) {
        for cand in [
            dir.join(&filename),
            dir.join(id).join(&filename),
            dir.join("Events").join(&filename),
        ] {
            if let Ok(text) = fs::read_to_string(&cand) {
                if !text.trim().is_empty() {
                    return Some(text);
                }
            }
        }
    }
    None
}

pub fn is_editable_stat_definition(stat_data: &V) -> bool {
    let Some(obj) = stat_data.as_object() else {
        return false;
    };
    if obj.is_empty() {
        return false;
    }
    obj.keys().any(|k| {
        let lower = k.to_ascii_lowercase();
        (lower.starts_with("request")
            && lower.len() > 7
            && lower[7..].bytes().all(|b| b.is_ascii_digit()))
            || lower.ends_with("replacement")
            || lower == "eventname"
            || lower == "metadata"
            || lower == "data"
    })
}

fn add_candidate_replacement_stats(title_data: &mut V) {
    let Some(obj) = title_data.as_object_mut() else {
        return;
    };
    let candidate_data = obj.get("CandidateReplacementData").cloned();
    let Some(cand_obj) = candidate_data.as_ref().and_then(V::as_object) else {
        return;
    };
    let Some(candidates) = cand_obj.get("Candidates").and_then(V::as_object) else {
        return;
    };
    let metadata_pattern = cand_obj
        .get("MetadataPattern")
        .and_then(V::as_str)
        .unwrap_or("")
        .to_owned();
    let data_pattern = cand_obj
        .get("DataPattern")
        .and_then(V::as_str)
        .unwrap_or("")
        .to_owned();
    if metadata_pattern.trim().is_empty() || data_pattern.trim().is_empty() {
        return;
    }
    let stats_entry = obj
        .entry("Stats".to_owned())
        .or_insert_with(|| V::Object(serde_json::Map::new()));
    let Some(stats_obj) = stats_entry.as_object_mut() else {
        return;
    };
    for (name, cand_val) in candidates {
        let Some(c) = cand_val.as_object() else {
            continue;
        };
        let event_name = c.get("EventName").and_then(V::as_str).unwrap_or("");
        let property = c.get("Property").and_then(V::as_str).unwrap_or("");
        if event_name.trim().is_empty() || property.trim().is_empty() {
            continue;
        }
        let metadata = metadata_pattern.replace("REPLACEPROPERTY", property);
        let data = data_pattern
            .replace("REPLACEEVENTNAME", event_name)
            .replace("REPLACEPROPERTY", property);
        let suggested = c.get("Value").cloned().unwrap_or_else(|| json!(""));
        let confidence = c
            .get("Confidence")
            .and_then(V::as_str)
            .unwrap_or("static candidate");
        stats_obj.insert(
            name.clone(),
            json!({
                "EventName": {
                    "ReplacementType": "Replace",
                    "Target": "REPLACEEVENTNAME",
                    "Replacement": event_name
                },
                "Metadata": {
                    "ReplacementType": "Replace",
                    "Target": "REPLACEMETADATA",
                    "Replacement": metadata
                },
                "Data": {
                    "ReplacementType": "Replace",
                    "Target": "REPLACEDATA",
                    "Replacement": data
                },
                "SuggestedValue": suggested,
                "Confidence": confidence
            }),
        );
    }
}

fn first_str<'a>(obj: &'a serde_json::Map<String, V>, keys: &[&str]) -> Option<&'a str> {
    for k in keys {
        if let Some(s) = obj.get(*k).and_then(V::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed);
            }
        }
    }
    None
}

pub(crate) fn looks_like_stat_name(value: &str) -> bool {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.len() > 96 {
        return false;
    }
    let mut chars = trimmed.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':' | ' ' | '-'))
}

pub fn load_local_title_stat_definitions(title_id: &str, game_name: &str) -> Vec<TitleStatDefinition> {
    let mut defs = Vec::new();
    let mut seen = HashSet::new();
    let root = bundled_title_stat_defs();
    let id = title_id.trim();
    if let Some(obj) = root.as_object() {
        if let Some(direct) = obj.get(id) {
            extract_defs_from_block(direct, &mut defs, &mut seen);
        }
        for (k, v) in obj {
            if k.eq_ignore_ascii_case(id) {
                continue;
            }
            if let Some(vo) = v.as_object() {
                if is_matching_title_block(vo, id, game_name) {
                    extract_defs_from_block(v, &mut defs, &mut seen);
                }
            }
        }
    }
    defs
}

fn is_matching_title_block(obj: &serde_json::Map<String, V>, title_id: &str, game_name: &str) -> bool {
    if let Some(tid) = first_str(obj, &["titleId", "TitleId", "xboxTitleId", "title_id", "id"]) {
        if tid.eq_ignore_ascii_case(title_id) {
            return true;
        }
    }
    if !game_name.trim().is_empty() {
        if let Some(name) = first_str(
            obj,
            &["gameName", "GameName", "titleName", "TitleName", "name", "Name", "title"],
        ) {
            let nl = name.to_lowercase();
            let gl = game_name.to_lowercase();
            return nl.contains(&gl) || gl.contains(&nl);
        }
    }
    false
}

fn extract_defs_from_block(
    block: &V,
    defs: &mut Vec<TitleStatDefinition>,
    seen: &mut HashSet<String>,
) {
    let stats_tok = block
        .get("Stats")
        .or_else(|| block.get("stats"))
        .or_else(|| block.get("Definitions"))
        .or_else(|| block.get("definitions"))
        .or_else(|| block.is_array().then_some(block));
    let Some(stats_tok) = stats_tok else {
        return;
    };
    if let Some(map) = stats_tok.as_object() {
        for (k, v) in map {
            if let Some(so) = v.as_object() {
                if let Some(def) = build_title_stat_def(Some(k), so) {
                    if seen.insert(def.name.to_lowercase()) {
                        defs.push(def);
                    }
                }
            } else if looks_like_stat_name(k) && seen.insert(k.to_lowercase()) {
                defs.push(TitleStatDefinition {
                    name: k.clone(),
                    stat_type: "Integer".into(),
                    source: "Local title stat catalog".into(),
                    confidence: "Curated title-based stat definition".into(),
                    ..Default::default()
                });
            }
        }
    } else if let Some(arr) = stats_tok.as_array() {
        for v in arr {
            if let Some(so) = v.as_object() {
                if let Some(def) = build_title_stat_def(None, so) {
                    if seen.insert(def.name.to_lowercase()) {
                        defs.push(def);
                    }
                }
            }
        }
    }
}

fn build_title_stat_def(
    fallback_name: Option<&str>,
    so: &serde_json::Map<String, V>,
) -> Option<TitleStatDefinition> {
    let name = first_str(so, &["statName", "StatName", "name", "Name", "id", "Id"])
        .or(fallback_name)?;
    if !looks_like_stat_name(name) {
        return None;
    }
    Some(TitleStatDefinition {
        name: name.trim().to_owned(),
        display_name: first_str(
            so,
            &["displayName", "DisplayName", "label", "Label", "title", "Title", "description", "Description"],
        )
        .unwrap_or("")
        .to_owned(),
        stat_type: first_str(so, &["type", "Type", "valueType", "ValueType", "displayFormat", "DisplayFormat"])
            .unwrap_or("Integer")
            .to_owned(),
        source: first_str(so, &["source", "Source"])
            .unwrap_or("Local title stat catalog")
            .to_owned(),
        confidence: first_str(so, &["confidence", "Confidence"])
            .unwrap_or("Curated title-based stat definition")
            .to_owned(),
        suggested_value: so
            .get("suggestedValue")
            .or_else(|| so.get("SuggestedValue"))
            .or_else(|| so.get("defaultValue"))
            .or_else(|| so.get("DefaultValue"))
            .map(token_to_display_value)
            .unwrap_or_default(),
    })
}

pub fn token_to_display_value(v: &V) -> String {
    match v {
        V::Null => String::new(),
        V::String(s) => s.clone(),
        V::Bool(b) => b.to_string(),
        V::Number(n) => n.to_string(),
        _ => v.to_string(),
    }
}

pub fn infer_stat_type(value: &str) -> &'static str {
    let v = value.trim();
    if v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("false") {
        return "Boolean";
    }
    if v.parse::<i64>().is_ok() {
        return "Integer";
    }
    if v.parse::<f64>().is_ok_and(|f| f.is_finite()) {
        return "Double";
    }
    "String"
}

pub fn build_stat_value(new_value: &str, stat_type: &str, current_value: &str) -> R<V> {
    let trimmed = new_value.trim();
    if trimmed.is_empty() {
        return Err("Enter a value for the stat.".into());
    }
    let type_hint = if stat_type.trim().is_empty() || stat_type.eq_ignore_ascii_case("Unknown") {
        infer_stat_type(current_value).to_ascii_lowercase()
    } else {
        stat_type.to_ascii_lowercase()
    };
    if type_hint.contains("string") {
        return Ok(V::String(new_value.to_owned()));
    }
    if type_hint.contains("bool") {
        if trimmed.eq_ignore_ascii_case("true") {
            return Ok(V::Bool(true));
        }
        if trimmed.eq_ignore_ascii_case("false") {
            return Ok(V::Bool(false));
        }
    }
    if type_hint.contains("int") || type_hint.contains("long") || type_hint.contains("uint") {
        if let Ok(i) = trimmed.parse::<i64>() {
            return Ok(json!(i));
        }
    }
    if type_hint.contains("double")
        || type_hint.contains("float")
        || type_hint.contains("single")
        || type_hint.contains("decimal")
        || type_hint.contains("number")
    {
        if let Ok(f) = trimmed.parse::<f64>() {
            if f.is_finite() {
                return Ok(json!(f));
            }
        }
    }
    Err(format!("Enter a valid {type_hint} value using a '.' decimal point."))
}

pub fn stat_value_matches(observed: &str, expected: &V) -> bool {
    // The original checks the declared representation before accepting a readback.
    match expected {
        V::String(s) => observed == s,
        V::Bool(b) => observed.trim().eq_ignore_ascii_case(&b.to_string()),
        V::Number(n) if n.is_i64() => observed.trim().parse::<i64>().ok() == n.as_i64(),
        V::Number(n) if n.is_u64() => observed.trim().parse::<u64>().ok() == n.as_u64(),
        V::Number(n) => observed.trim().parse::<f64>().is_ok_and(|v| v.is_finite() && Some(v) == n.as_f64()),
        _ => false,
    }
}

pub fn extract_stat_revision(response_body: &str) -> i64 {
    let Ok(root) = serde_json::from_str::<V>(response_body) else {
        return 0;
    };
    let mut stack = vec![&root];
    let mut objs = Vec::new();
    while let Some(tok) = stack.pop() {
        match tok {
            V::Object(m) => {
                objs.push(m);
                for v in m.values() {
                    stack.push(v);
                }
            }
            V::Array(a) => {
                for v in a {
                    stack.push(v);
                }
            }
            _ => {}
        }
    }
    for key in ["previousRevision", "PreviousRevision", "revision", "Revision"] {
        for m in &objs {
            if let Some(val) = m.get(key) {
                if let Some(i) = val.as_i64() {
                    return i;
                }
                if let Some(s) = val.as_str() {
                    if let Ok(i) = s.trim().parse::<i64>() {
                        return i;
                    }
                }
            }
        }
    }
    0
}

pub fn build_title_stat_write_body(
    stat_name: &str,
    stat_value: &V,
    previous_revision: i64,
) -> V {
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(1);
    let revision = now_secs.max(previous_revision.saturating_add(1));
    let timestamp = utc_rfc3339_micros();
    let write_value = match stat_value {
        V::String(s) => s.clone(),
        _ => stat_value.to_string(),
    };
    json!({
        "$schema": "http://stats.xboxlive.com/2017-1/schema#",
        "previousRevision": previous_revision,
        "revision": revision,
        "timestamp": timestamp,
        "stats": {
            "title": {
                stat_name: {
                    "value": write_value
                }
            }
        }
    })
}

pub fn extract_titlehub_scid(response_body: &str, title_id: &str) -> Option<String> {
    let root: V = serde_json::from_str(response_body).ok()?;
    let titles = root.get("titles").and_then(V::as_array)?;
    for t in titles {
        let tid = t
            .get("titleId")
            .or_else(|| t.get("modernTitleId"))
            .map(token_to_display_value)
            .unwrap_or_default();
        if tid.eq_ignore_ascii_case(title_id) {
            if let Some(scid) = t.get("serviceConfigId").and_then(V::as_str) {
                let s = scid.trim();
                if !s.is_empty() {
                    return Some(s.to_owned());
                }
            }
        }
    }
    None
}

pub fn extract_titlehub_visible_stats(
    response_body: &str,
    title_id: &str,
    fallback_scid: &str,
) -> Vec<RawTitleStat> {
    let mut results = Vec::new();
    let mut seen = HashSet::new();
    let Ok(root) = serde_json::from_str::<V>(response_body) else {
        return results;
    };
    let mut stack = vec![&root];
    let mut matching_titles = Vec::new();
    while let Some(tok) = stack.pop() {
        match tok {
            V::Object(m) => {
                let tid = m
                    .get("titleId")
                    .or_else(|| m.get("modernTitleId"))
                    .map(token_to_display_value)
                    .unwrap_or_default();
                if tid.eq_ignore_ascii_case(title_id) {
                    matching_titles.push(m);
                }
                for v in m.values() {
                    stack.push(v);
                }
            }
            V::Array(a) => {
                for v in a {
                    stack.push(v);
                }
            }
            _ => {}
        }
    }
    for tm in matching_titles {
        let Some(stats_tok) = tm.get("stats").or_else(|| tm.get("Stats")) else {
            continue;
        };
        let mut sstack = vec![stats_tok];
        while let Some(st) = sstack.pop() {
            match st {
                V::Object(obj) => {
                    let name = first_str(obj, &["statName", "statname", "statisticName", "id", "name"]);
                    let val = obj
                        .get("value")
                        .or_else(|| obj.get("displayValue"))
                        .or_else(|| obj.get("currentValue"))
                        .or_else(|| obj.get("numberValue"))
                        .or_else(|| obj.get("stringValue"));
                    if let (Some(name), Some(val)) = (name, val) {
                        if !val.is_null() && seen.insert(name.to_lowercase()) {
                            results.push(RawTitleStat {
                                name: name.to_owned(),
                                stat_type: first_str(
                                    obj,
                                    &["type", "valueType", "statisticType", "displayFormat"],
                                )
                                .unwrap_or("")
                                .to_owned(),
                                value: token_to_display_value(val),
                                scid: first_str(obj, &["scid", "serviceConfigId"])
                                    .unwrap_or(fallback_scid)
                                    .to_owned(),
                                title_id: first_str(obj, &["titleId", "modernTitleId"])
                                    .unwrap_or(title_id)
                                    .to_owned(),
                            });
                        }
                    }
                    for v in obj.values() {
                        sstack.push(v);
                    }
                }
                V::Array(a) => {
                    for v in a {
                        sstack.push(v);
                    }
                }
                _ => {}
            }
        }
    }
    results.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    results
}

pub fn extract_raw_title_stats(response_body: &str, fallback_scid: &str) -> Vec<RawTitleStat> {
    let mut results = Vec::new();
    let mut seen = HashSet::new();
    let Ok(root) = serde_json::from_str::<V>(response_body) else {
        return results;
    };
    let mut stack = vec![&root];
    while let Some(tok) = stack.pop() {
        match tok {
            V::Object(obj) => {
                let name = first_str(obj, &["statname", "statName", "name"]);
                let val = obj
                    .get("value")
                    .or_else(|| obj.get("Value"))
                    .or_else(|| obj.get("properties").and_then(|p| p.get("value")))
                    .or_else(|| obj.get("Properties").and_then(|p| p.get("value")));
                if let (Some(name), Some(val)) = (name, val) {
                    if !val.is_null() && seen.insert(name.to_lowercase()) {
                        results.push(RawTitleStat {
                            name: name.to_owned(),
                            stat_type: first_str(obj, &["type", "valueType"])
                                .unwrap_or("")
                                .to_owned(),
                            value: token_to_display_value(val),
                            scid: first_str(obj, &["scid", "Scid"])
                                .unwrap_or(fallback_scid)
                                .to_owned(),
                            title_id: first_str(obj, &["titleId", "TitleId"])
                                .unwrap_or("")
                                .to_owned(),
                        });
                    }
                }
                for v in obj.values() {
                    stack.push(v);
                }
            }
            V::Array(a) => {
                for v in a {
                    stack.push(v);
                }
            }
            _ => {}
        }
    }
    results.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    results
}

pub fn extract_batch_stats(response_body: &str, fallback_scid: &str, title_id: &str) -> Vec<RawTitleStat> {
    let mut results = Vec::new();
    let mut seen = HashSet::new();
    let Ok(root) = serde_json::from_str::<V>(response_body) else {
        return results;
    };
    let Some(lists) = root
        .get("statlistscollection")
        .or_else(|| root.get("statListsCollection"))
        .and_then(V::as_array)
    else {
        return results;
    };
    for col in lists {
        let Some(stats) = col.get("stats").and_then(V::as_array) else {
            continue;
        };
        for s in stats {
            let Some(obj) = s.as_object() else {
                continue;
            };
            let Some(name) = first_str(obj, &["statname", "statName", "name"]) else {
                continue;
            };
            let val = obj
                .get("value")
                .map(token_to_display_value)
                .unwrap_or_default();
            if val.trim().is_empty() && obj.get("value").is_none() {
                continue;
            }
            if seen.insert(name.to_lowercase()) {
                results.push(RawTitleStat {
                    name: name.to_owned(),
                    stat_type: first_str(obj, &["type", "valueType"])
                        .unwrap_or("Unknown")
                        .to_owned(),
                    value: val,
                    scid: first_str(obj, &["scid", "serviceConfigId"])
                        .unwrap_or(fallback_scid)
                        .to_owned(),
                    title_id: first_str(obj, &["titleid", "titleId"])
                        .unwrap_or(title_id)
                        .to_owned(),
                });
            }
        }
    }
    results
}

pub fn built_in_candidate_stat_names() -> &'static [&'static str] {
    &[
        "MinutesPlayed",
        "SecondsPlayed",
        "TimePlayed",
        "PlayedTime",
        "LifetimeScore",
        "TotalScore",
        "HighestScore",
        "Score",
        "GamesPlayed",
        "MatchesPlayed",
        "GamesWon",
        "MatchesWon",
        "Wins",
        "Kills",
        "Deaths",
        "Assists",
        "Headshots",
        "EnemiesKilled",
        "TotalKills",
        "KillCount",
        "Level",
        "PlayerLevel",
        "PlayerXP",
        "Experience",
        "TotalXP",
        "Rank",
        "Coins",
        "Gold",
        "ItemsCollected",
        "Collectibles",
        "QuestsCompleted",
        "MissionsCompleted",
        "DistanceTravelled",
        "DistanceTraveled",
        "Progress",
        "TotalProgress",
    ]
}

fn determine_mode(title_id: &str, event_data: Option<&V>, local_title_defs: &[TitleStatDefinition]) -> (String, bool) {
    let has_editable_event = event_data
        .and_then(|d| d.get("Stats"))
        .and_then(V::as_object)
        .is_some_and(|m| m.values().any(is_editable_stat_definition));
    let cat_mode = catalog_stat_mode(title_id);
    let mode = if cat_mode != "Unknown" {
        cat_mode.to_owned()
    } else if matches!(
        event_data.and_then(|d| d.get("StatsMode")).and_then(V::as_str),
        Some("Title" | "TitleBased")
    ) || !local_title_defs.is_empty()
    {
        "Title".to_owned()
    } else if has_editable_event {
        "Event".to_owned()
    } else {
        "Unknown".to_owned()
    };
    (mode, has_editable_event)
}

fn build_support_labels(
    mode: &str,
    has_editable_event: bool,
    has_template: bool,
) -> (String, String) {
    let mode_label = format!(
        "Stats type: {}",
        match mode {
            "Event" => "Event-based",
            "Title" => "Title-based",
            _ => "Unknown",
        }
    );
    let support_label = if mode == "Title" {
        "Supported · title-based stats (available writable stats are checked when loaded).".into()
    } else if mode == "Event" && has_editable_event && has_template {
        "Supported · mapped event stats in Stats.json.".into()
    } else if mode == "Event" && has_editable_event {
        "Mapped event stats found in Stats.json (event template required to submit).".into()
    } else if mode == "Event" {
        "Not Supported · event-based title without mapped stat events in Stats.json.".into()
    } else {
        "Unknown · live stats are inspected when loaded.".into()
    };
    (mode_label, support_label)
}

/// Instant preview built purely from bundled/local catalogs (shown immediately while Xbox live read runs).
pub fn build_catalog_preview(
    title_id: &str,
    game_name: &str,
    scid_hint: &str,
    events_dir: Option<&str>,
) -> LoadedStats {
    let event_data = load_title_event_stats_data(title_id, events_dir);
    let local_defs = load_local_title_stat_definitions(title_id, game_name);
    let scid = if !scid_hint.trim().is_empty() {
        scid_hint.trim().to_owned()
    } else {
        event_data
            .as_ref()
            .and_then(|d| d.get("ServiceConfigId"))
            .and_then(V::as_str)
            .unwrap_or("")
            .trim()
            .to_owned()
    };
    let (mode, has_editable_event) = determine_mode(title_id, event_data.as_ref(), &local_defs);
    let has_template = event_data
        .as_ref()
        .and_then(|d| d.get("StatTemplate"))
        .and_then(V::as_str)
        .is_some()
        || read_stat_template(title_id, events_dir).is_some()
        || event_data.as_ref().is_some_and(has_self_contained_event_stats);
    let (mode_label, support_label) = build_support_labels(&mode, has_editable_event, has_template);

    let mut items = Vec::new();
    let mut seen = HashSet::new();

    if let Some(stats_obj) = event_data
        .as_ref()
        .and_then(|d| d.get("Stats"))
        .and_then(V::as_object)
    {
        for (name, val) in stats_obj {
            if !seen.insert(name.to_lowercase()) {
                continue;
            }
            let editable = mode == "Event" && is_editable_stat_definition(val);
            let suggested = val
                .get("SuggestedValue")
                .map(token_to_display_value)
                .unwrap_or_default();
            let display = val
                .get("DisplayName")
                .and_then(V::as_str)
                .unwrap_or("")
                .to_owned();
            let confidence = val
                .get("Confidence")
                .and_then(V::as_str)
                .unwrap_or("")
                .to_owned();
            let stype = val
                .get("Type")
                .and_then(V::as_str)
                .unwrap_or("Unknown")
                .to_owned();
            items.push(StatItem {
                name: name.clone(),
                display_name: display,
                stat_type: stype,
                current_value: "Not loaded".into(),
                new_value: suggested.clone(),
                suggested_value: suggested,
                is_editable: editable,
                edit_status: if editable {
                    "Mapped event stat".into()
                } else {
                    "Metadata only".into()
                },
                source: "Stats.json".into(),
                confidence,
                scid: scid.clone(),
                title_id: title_id.to_owned(),
                is_title_based: false,
                is_event_based: editable || mode == "Event",
                dirty: false,
            });
        }
    }

    for def in &local_defs {
        if !seen.insert(def.name.to_lowercase()) {
            continue;
        }
        let editable = mode == "Title" && !scid.is_empty();
        items.push(StatItem {
            name: def.name.clone(),
            display_name: def.display_name.clone(),
            stat_type: def.stat_type.clone(),
            current_value: "Not loaded".into(),
            new_value: def.suggested_value.clone(),
            suggested_value: def.suggested_value.clone(),
            is_editable: editable,
            edit_status: if editable {
                "Editable (Title)".into()
            } else {
                "Title stat catalog".into()
            },
            source: def.source.clone(),
            confidence: def.confidence.clone(),
            scid: scid.clone(),
            title_id: title_id.to_owned(),
            is_title_based: mode == "Title",
            is_event_based: false,
            dirty: false,
        });
    }

    let status_text = if items.is_empty() {
        "Loading live Xbox statistics…".into()
    } else {
        format!(
            "Loaded {} stat definition(s) from catalog. Fetching live values…",
            items.len()
        )
    };

    LoadedStats {
        title_id: title_id.to_owned(),
        game_name: game_name.to_owned(),
        scid,
        mode,
        mode_label,
        support_label,
        status_text,
        items,
        raw_summary: String::new(),
        source_rows: Vec::new(),
        live_loaded: false,
    }
}

/// Checks if a Stats.json title entry uses generic `REPLACEEVENTNAME`/`REPLACEMETADATA`/`REPLACEDATA`
/// targets that can be synthesized without a separate `{titleId}.json` template file.
fn has_self_contained_event_stats(title_data: &V) -> bool {
    let Some(stats) = title_data.get("Stats").and_then(V::as_object) else {
        return false;
    };
    stats.values().any(|stat_obj| {
        stat_obj.as_object().is_some_and(|m| {
            let check_req = |req: &serde_json::Map<String, V>| {
                req.values().any(|r| {
                    r.get("Target")
                        .and_then(V::as_str)
                        .is_some_and(|t| t == "REPLACEDATA" || t == "REPLACEEVENTNAME")
                })
            };
            check_req(m)
                || m.values()
                    .filter_map(V::as_object)
                    .any(check_req)
        })
    })
}

fn generic_onecollector_template(title_id: &str) -> String {
    format!(
        "{{\"ver\":\"3.0\",\"name\":\"Microsoft.XboxLive.T{title_id}.REPLACEEVENTNAME\",\"time\":\"REPLACETIME\",\"popSample\":100,\"iKey\":\"o:00000000000000000000000000000000\",\"flags\":257,\"cV\":\"0\",\"ext\":{{\"utc\":{{\"seq\":REPLACESEQ}}}},REPLACEMETADATA\"data\":REPLACEDATA}}"
    )
}

/// Merge live Xbox responses (TitleHub, SCID raw stats, userstats batch) with catalog metadata.
fn source_rows(groups: [(&str, &[RawTitleStat]);3]) -> Vec<V> {
    let mut rows = vec![];
    let mut left = 96_000;
    for (source, group) in groups {
        for r in group {
            let row = json!({"source":source,"stat":r.name,"type":r.stat_type,"value":r.value});
            let size = row.to_string().len();
            if size > left || rows.len() >= 500 {
                rows.push(json!({"truncated":true}));
                return rows;
            }
            left -= size;
            rows.push(row);
        }
    }
    rows
}

#[test]
fn source_rows_preserve_conflicts_but_omit_service_ids(){
    let first=RawTitleStat{name:"Distance".into(),value:"1".into(),scid:"not-in-report".into(),..Default::default()};
    let second=RawTitleStat{value:"2".into(),..first.clone()};
    let rows=source_rows([("TitleHub",&[first]),("SCID",&[second]),("Batch",&[])]);
    assert_eq!(rows.len(),2);
    assert_eq!(rows[0]["value"],"1");
    assert_eq!(rows[1]["value"],"2");
    assert!(!json!(rows).to_string().contains("not-in-report"));
}

pub fn merge_live_stats(
    title_id: &str,
    game_name: &str,
    resolved_scid: &str,
    events_dir: Option<&str>,
    titlehub_stats: Vec<RawTitleStat>,
    raw_scid_stats: Vec<RawTitleStat>,
    batch_stats: Vec<RawTitleStat>,
    raw_summary: String,
) -> LoadedStats {
    let source_rows=source_rows([("TitleHub",&titlehub_stats),("SCID",&raw_scid_stats),("Batch",&batch_stats)]);
    let event_data = load_title_event_stats_data(title_id, events_dir);
    let local_defs = load_local_title_stat_definitions(title_id, game_name);
    let def_map: HashMap<String, &TitleStatDefinition> = local_defs
        .iter()
        .map(|d| (d.name.to_lowercase(), d))
        .collect();
    let scid = if !resolved_scid.trim().is_empty() {
        resolved_scid.trim().to_owned()
    } else {
        event_data
            .as_ref()
            .and_then(|d| d.get("ServiceConfigId"))
            .and_then(V::as_str)
            .unwrap_or("")
            .trim()
            .to_owned()
    };
    let (mut mode, has_editable_event) = determine_mode(title_id, event_data.as_ref(), &local_defs);
    if mode == "Unknown" && !raw_scid_stats.is_empty() && !scid.is_empty() {
        mode = "Title".to_owned();
    }
    let has_template = event_data
        .as_ref()
        .and_then(|d| d.get("StatTemplate"))
        .and_then(V::as_str)
        .is_some()
        || read_stat_template(title_id, events_dir).is_some()
        || event_data.as_ref().is_some_and(has_self_contained_event_stats);
    let (mode_label, support_label) = build_support_labels(&mode, has_editable_event, has_template);

    let mut editable_event_names = HashSet::new();
    let mut event_meta: BTreeMap<String, (String, String, String, String, bool)> = BTreeMap::new();
    if let Some(stats_obj) = event_data
        .as_ref()
        .and_then(|d| d.get("Stats"))
        .and_then(V::as_object)
    {
        for (name, val) in stats_obj {
            let editable = is_editable_stat_definition(val);
            if editable {
                editable_event_names.insert(name.to_lowercase());
            }
            let suggested = val
                .get("SuggestedValue")
                .map(token_to_display_value)
                .unwrap_or_default();
            let display = val
                .get("DisplayName")
                .and_then(V::as_str)
                .unwrap_or("")
                .to_owned();
            let confidence = val
                .get("Confidence")
                .and_then(V::as_str)
                .unwrap_or("")
                .to_owned();
            let stype = val
                .get("Type")
                .and_then(V::as_str)
                .unwrap_or("Unknown")
                .to_owned();
            event_meta.insert(
                name.clone(),
                (display, stype, suggested, confidence, editable),
            );
        }
    }

    let mut items: Vec<StatItem> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    let mut push_live = |raw: RawTitleStat, default_source: &str, from_raw_scid: bool| {
        let key = raw.name.to_lowercase();
        if !seen.insert(key.clone()) {
            return;
        }
        let is_ev_editable = mode == "Event" && editable_event_names.contains(&key);
        let item_scid = if !raw.scid.is_empty() {
            raw.scid.clone()
        } else {
            scid.clone()
        };
        let has_scid = !item_scid.is_empty();
        let is_title_editable =
            !is_ev_editable && has_scid && (mode == "Title" || (mode == "Unknown" && from_raw_scid));
        let is_editable = is_ev_editable || is_title_editable;
        let display_name = def_map
            .get(&key)
            .map(|d| d.display_name.clone())
            .or_else(|| {
                event_meta
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(&raw.name))
                    .map(|(_, v)| v.0.clone())
            })
            .unwrap_or_default();
        let suggested = event_meta
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(&raw.name))
            .map(|(_, v)| v.2.clone())
            .filter(|s| !s.is_empty())
            .or_else(|| def_map.get(&key).map(|d| d.suggested_value.clone()))
            .unwrap_or_default();
        let current_display = if raw.value.trim().is_empty() {
            "--".to_owned()
        } else {
            raw.value.clone()
        };
        let stat_type = if raw.stat_type.trim().is_empty() {
            infer_stat_type(&current_display).to_owned()
        } else {
            raw.stat_type.clone()
        };
        let edit_status = if is_ev_editable {
            "Editable (Events)".into()
        } else if is_title_editable {
            "Editable (Title)".into()
        } else {
            "Not Supported".into()
        };
        let prefill = if !suggested.is_empty() {
            suggested.clone()
        } else if current_display != "--" {
            current_display.clone()
        } else {
            String::new()
        };
        items.push(StatItem {
            name: raw.name,
            display_name,
            stat_type,
            current_value: current_display,
            new_value: prefill,
            suggested_value: suggested,
            is_editable,
            edit_status,
            source: if is_ev_editable {
                "Stats.json".into()
            } else {
                default_source.into()
            },
            confidence: String::new(),
            scid: item_scid,
            title_id: if raw.title_id.is_empty() {
                title_id.to_owned()
            } else {
                raw.title_id
            },
            is_title_based: is_title_editable,
            is_event_based: is_ev_editable || mode == "Event",
            dirty: false,
        });
    };

    for s in titlehub_stats {
        push_live(s, "TitleHub Stats", false);
    }
    for s in raw_scid_stats {
        push_live(s, "Title Stats API", true);
    }
    for s in batch_stats {
        push_live(s, "UserStats Batch", false);
    }

    // Add curated title-based definitions not yet returned by live API
    for def in &local_defs {
        let key = def.name.to_lowercase();
        if !seen.insert(key) {
            continue;
        }
        let editable = mode == "Title" && !scid.is_empty();
        items.push(StatItem {
            name: def.name.clone(),
            display_name: def.display_name.clone(),
            stat_type: def.stat_type.clone(),
            current_value: "0".into(),
            new_value: if def.suggested_value.is_empty() {
                "0".into()
            } else {
                def.suggested_value.clone()
            },
            suggested_value: def.suggested_value.clone(),
            is_editable: editable,
            edit_status: if editable {
                "Editable (Title)".into()
            } else {
                "Not Supported".into()
            },
            source: def.source.clone(),
            confidence: def.confidence.clone(),
            scid: scid.clone(),
            title_id: title_id.to_owned(),
            is_title_based: editable,
            is_event_based: false,
            dirty: false,
        });
    }

    // Add catalog event-based stats not yet set / not returned by live API
    for (name, (display, stype, suggested, confidence, editable)) in event_meta {
        let key = name.to_lowercase();
        if !seen.insert(key) {
            continue;
        }
        let is_editable = mode == "Event" && editable;
        items.push(StatItem {
            name,
            display_name: display,
            stat_type: stype,
            current_value: "Not Set".into(),
            new_value: suggested.clone(),
            suggested_value: suggested,
            is_editable,
            edit_status: if is_editable {
                "Editable (Events)".into()
            } else {
                "Not Supported".into()
            },
            source: "Stats.json".into(),
            confidence,
            scid: scid.clone(),
            title_id: title_id.to_owned(),
            is_title_based: false,
            is_event_based: is_editable || mode == "Event",
            dirty: false,
        });
    }

    let editable_count = items.iter().filter(|i| i.is_editable).count();
    let title_count = items.iter().filter(|i| i.is_title_based).count();
    let event_count = editable_count.saturating_sub(title_count);
    let unsupported_count = items.len().saturating_sub(editable_count);
    let status_text = format!(
        "Loaded {} stat(s). {} title-based editable, {} event-based editable, {} read-only.",
        items.len(),
        title_count,
        event_count,
        unsupported_count
    );

    LoadedStats {
        title_id: title_id.to_owned(),
        game_name: game_name.to_owned(),
        scid,
        mode,
        mode_label,
        support_label,
        status_text,
        items,
        raw_summary,
        source_rows,
        live_loaded: true,
    }
}

pub fn candidate_batch_stat_names(
    title_id: &str,
    game_name: &str,
    events_dir: Option<&str>,
) -> Vec<String> {
    let mut set = HashSet::new();
    let mut out = Vec::new();
    let mut push = |name: &str| {
        let t = name.trim();
        if !t.is_empty() && t.len() <= 96 && set.insert(t.to_lowercase()) {
            out.push(t.to_owned());
        }
    };
    if let Some(ev) = load_title_event_stats_data(title_id, events_dir) {
        if let Some(stats) = ev.get("Stats").and_then(V::as_object) {
            for k in stats.keys() {
                push(k);
            }
        }
        if let Some(addl) = ev.get("AdditionalStatNames").and_then(V::as_array) {
            for a in addl {
                if let Some(s) = a.as_str() {
                    push(s);
                }
            }
        }
    }
    for def in load_local_title_stat_definitions(title_id, game_name) {
        push(&def.name);
    }
    for &b in built_in_candidate_stat_names() {
        push(b);
    }
    if out.is_empty() {
        out.push("MinutesPlayed".into());
    }
    out
}

fn is_stat_metadata_property(prop: &str) -> bool {
    matches!(
        prop,
        "SuggestedValue" | "Confidence" | "Type" | "PayloadField" | "DisplayName"
    )
}

fn apply_replacement(request_body: &mut String, rep: &V, stat_value: &str) -> R<()> {
    let Some(obj) = rep.as_object() else {
        return Err("Invalid stat replacement entry.".into());
    };
    let kind = obj
        .get("ReplacementType")
        .and_then(V::as_str)
        .unwrap_or("");
    match kind {
        "Replace" => {
            let target = obj
                .get("Target")
                .and_then(V::as_str)
                .ok_or("Missing Target in stat replacement.")?;
            let replacement = obj
                .get("Replacement")
                .and_then(V::as_str)
                .unwrap_or("");
            let replace_with = if replacement == "REPLACEVALUE" {
                stat_value.to_owned()
            } else {
                replacement.replace("REPLACEVALUE", stat_value)
            };
            *request_body = request_body.replace(target, &replace_with);
            Ok(())
        }
        "RangeInt" => {
            let target = obj
                .get("Target")
                .and_then(V::as_str)
                .ok_or("Missing Target in RangeInt replacement.")?;
            let min = obj.get("Min").and_then(V::as_i64).unwrap_or(0);
            let max = obj.get("Max").and_then(V::as_i64).unwrap_or(min + 1);
            let span = (max - min).max(1) as u64;
            let mut b = [0u8; 8];
            rand::thread_rng().fill_bytes(&mut b);
            let val = min + (u64::from_le_bytes(b) % span) as i64;
            *request_body = request_body.replace(target, &val.to_string());
            Ok(())
        }
        "RangeFloat" => {
            let target = obj
                .get("Target")
                .and_then(V::as_str)
                .ok_or("Missing Target in RangeFloat replacement.")?;
            let min = obj.get("Min").and_then(V::as_f64).unwrap_or(0.0);
            let max = obj.get("Max").and_then(V::as_f64).unwrap_or(min + 1.0);
            let mut b = [0u8; 4];
            rand::thread_rng().fill_bytes(&mut b);
            let frac = (u32::from_le_bytes(b) as f64) / (u32::MAX as f64);
            let val = min + frac * (max - min);
            *request_body = request_body.replace(target, &format!("{val:.4}"));
            Ok(())
        }
        "StupidFuckingLDAPTimestamp" => {
            let target = obj
                .get("Target")
                .and_then(V::as_str)
                .ok_or("Missing Target in LDAP timestamp replacement.")?;
            let secs = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let filetime = (secs + 11_644_473_600).saturating_mul(10_000_000);
            *request_body = request_body.replace(target, &filetime.to_string());
            Ok(())
        }
        "StatValue" => {
            let target = obj
                .get("Target")
                .and_then(V::as_str)
                .ok_or("Missing Target in StatValue replacement.")?;
            *request_body = request_body.replace(target, stat_value);
            Ok(())
        }
        other => Err(format!("Unsupported stat replacement type: {other}")),
    }
}

fn apply_common_replacements(body: &str, xuid: &str) -> String {
    let ts = utc_rfc3339_micros();
    let seq = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
        .to_string();
    let guid = random_uuid_v4();
    let replaced = body
        .replace("REPLACETIME", &ts)
        .replace("REPLACESEQ", &seq)
        .replace("REPLACEXUID", xuid)
        .replace("REPLACESESSIONGUID", &guid);
    serde_json::from_str::<V>(&replaced)
        .map(|v| v.to_string())
        .unwrap_or(replaced)
}

fn has_unresolved_placeholder(body: &str) -> bool {
    let bytes = body.as_bytes();
    let needle = b"REPLACE";
    let mut i = 0;
    while i + needle.len() < bytes.len() {
        if &bytes[i..i + needle.len()] == needle {
            let next = bytes[i + needle.len()];
            if next.is_ascii_uppercase() || next.is_ascii_digit() || next == b'_' {
                return true;
            }
        }
        i += 1;
    }
    false
}

/// Build validated OneCollector JSON payloads for an event-based stat update.
pub fn build_event_stat_payloads(
    title_id: &str,
    xuid: &str,
    stat_name: &str,
    new_value: &str,
    stat_type: &str,
    current_value: &str,
    events_dir: Option<&str>,
) -> R<Vec<V>> {
    let title_data = load_title_event_stats_data(title_id, events_dir)
        .ok_or_else(|| format!("No Stats.json entry found for title {title_id}."))?;
    let stat_obj = title_data
        .get("Stats")
        .and_then(V::as_object)
        .and_then(|m| {
            m.get(stat_name).or_else(|| {
                m.iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(stat_name))
                    .map(|(_, v)| v)
            })
        })
        .and_then(V::as_object)
        .ok_or_else(|| format!("No event recipe found for stat '{stat_name}'."))?;
    if !is_editable_stat_definition(&V::Object(stat_obj.clone())) {
        return Err(format!(
            "'{stat_name}' is metadata-only and does not have an event update recipe."
        ));
    }

    let payload_field = stat_obj.get("PayloadField").and_then(V::as_str);
    let template_body = if payload_field.is_some() {
        title_data
            .get("StatTemplate")
            .and_then(V::as_str)
            .map(str::to_owned)
    } else {
        read_stat_template(title_id, events_dir).or_else(|| {
            has_self_contained_event_stats(&title_data)
                .then(|| generic_onecollector_template(title_id))
        })
    }
    .ok_or_else(|| {
        format!(
            "Event template {title_id}.json not found. Set your Local tools Events folder in Settings -> Account."
        )
    })?;

    let mut is_multi_request = false;
    for (k, v) in stat_obj {
        if is_stat_metadata_property(k) {
            continue;
        }
        is_multi_request = v
            .as_object()
            .is_some_and(|m| !m.contains_key("ReplacementType"));
        break;
    }

    let mut raw_bodies = Vec::new();
    if is_multi_request {
        for (k, v) in stat_obj {
            if is_stat_metadata_property(k) {
                continue;
            }
            let Some(req_map) = v.as_object() else {
                continue;
            };
            let mut body = template_body.clone();
            for (rk, rv) in req_map {
                if is_stat_metadata_property(rk) {
                    continue;
                }
                apply_replacement(&mut body, rv, new_value)?;
            }
            raw_bodies.push(apply_common_replacements(&body, xuid));
        }
    } else {
        let mut body = template_body;
        for (rk, rv) in stat_obj {
            if is_stat_metadata_property(rk) {
                continue;
            }
            apply_replacement(&mut body, rv, new_value)?;
        }
        raw_bodies.push(apply_common_replacements(&body, xuid));
    }

    if raw_bodies.is_empty() {
        return Err("No stat event requests were generated.".into());
    }

    let mut validated = Vec::with_capacity(raw_bodies.len());
    for mut body in raw_bodies {
        if payload_field.is_some() {
            let typed = build_stat_value(new_value, stat_type, current_value)?;
            body = body.replace("\"STATPAYLOADINPUT\"", &typed.to_string());
        }
        if has_unresolved_placeholder(&body) {
            return Err("Unresolved stat event placeholder in template.".into());
        }
        let parsed: V =
            serde_json::from_str(&body).map_err(|_| "Generated stat event payload is invalid JSON.")?;
        let payload_tid = parsed
            .pointer("/data/baseData/titleId")
            .map(token_to_display_value)
            .unwrap_or_default();
        if payload_tid != title_id {
            return Err(format!(
                "Stat event title mismatch (expected {title_id}, got {payload_tid})."
            ));
        }
        validated.push(parsed);
    }

    Ok(validated)
}

fn random_uuid_v4() -> String {
    let mut b = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut b);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

fn utc_rfc3339_micros() -> String {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let total_secs = dur.as_secs() as i64;
    let micros = dur.subsec_micros();
    let days = total_secs.div_euclid(86_400);
    let secs_of_day = total_secs.rem_euclid(86_400);
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;
    // Howard Hinnant's civil_from_days algorithm (days since 1970-01-01)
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
    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}.{micros:06}Z")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_modes_and_bundled_stats_load() {
        // Dead Cells is in bundled TitleStatDefinitions (assets/stats.json)
        let defs = load_local_title_stat_definitions("1622132960", "Dead Cells");
        assert!(defs.iter().any(|d| d.name == "EnemyKilledCount"));

        // Batman: Arkham Knight (1479758055) is in bundled event_stats.gz
        let preview = build_catalog_preview("1479758055", "Batman: Arkham Knight", "", None);
        assert_eq!(preview.mode, "Event");
        assert!(preview.items.len() >= 8);
        assert!(preview
            .items
            .iter()
            .any(|i| i.name == "Most Wanted Missions Completed" && i.is_editable));
        assert_eq!(preview.scid, "bedbd988-e7f9-4523-9ad5-a3bbc92658a5");
    }

    #[test]
    fn extract_raw_titlehub_and_batch_stats_work() {
        let raw_json = r#"{"user":{"stats":[{"statname":"Wins","type":"Integer","value":"42","scid":"bedbd988-e7f9-4523-9ad5-a3bbc92658a5"}]}}"#;
        let raw = extract_raw_title_stats(raw_json, "fallback");
        assert_eq!(raw.len(), 1);
        assert_eq!(raw[0].name, "Wins");
        assert_eq!(raw[0].value, "42");

        let th_json = r#"{"titles":[{"titleId":"1622132960","serviceConfigId":"da560100-96d4-445c-a218-18862615d58f","stats":{"source":"userstats","stats":[{"statName":"EnemyKilledCount","value":"99","type":"Integer"}]}}]}"#;
        assert_eq!(
            extract_titlehub_scid(th_json, "1622132960").as_deref(),
            Some("da560100-96d4-445c-a218-18862615d58f")
        );
        let th = extract_titlehub_visible_stats(th_json, "1622132960", "");
        assert_eq!(th.len(), 1);
        assert_eq!(th[0].name, "EnemyKilledCount");
        assert_eq!(th[0].value, "99");

        let batch_json = r#"{"statlistscollection":[{"stats":[{"statname":"MinutesPlayed","type":"Integer","value":"120","titleid":"1622132960"}]}]}"#;
        let batch = extract_batch_stats(batch_json, "scid-1", "1622132960");
        assert_eq!(batch.len(), 1);
        assert_eq!(batch[0].value, "120");
    }

    #[test]
    fn title_stat_write_body_and_revision_parsing() {
        let rev = extract_stat_revision(r#"{"stat":{"revision":12345}}"#);
        assert_eq!(rev, 12345);
        let val = build_stat_value("500", "Integer", "10").unwrap();
        assert_eq!(val, json!(500));
        assert!(stat_value_matches("500", &val));
        let body = build_title_stat_write_body("EnemyKilledCount", &val, rev);
        assert_eq!(body["previousRevision"], json!(12345));
        assert!(body["revision"].as_i64().unwrap() > 12345);
        assert_eq!(body["stats"]["title"]["EnemyKilledCount"]["value"], json!("500"));
    }

    #[test]
    fn self_contained_event_stat_payload_builds_and_validates() {
        // 571417442 uses REPLACEEVENTNAME / REPLACEMETADATA / REPLACEDATA
        let payloads = build_event_stat_payloads(
            "571417442",
            "2533274799999999",
            "PlayerAccountRank",
            "12",
            "Integer",
            "1",
            None,
        )
        .unwrap();
        assert_eq!(payloads.len(), 1);
        assert_eq!(payloads[0]["data"]["baseData"]["titleId"], json!("571417442"));
        assert_eq!(
            payloads[0]["data"]["baseData"]["properties"]["PlayerAccountRank"],
            json!("12")
        );
        assert!(!has_unresolved_placeholder(&payloads[0].to_string()));
    }
}
