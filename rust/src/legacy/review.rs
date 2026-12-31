use super::R;
use crate::{
    title::{normalize, platforms::SHARED},
    Game,
};
use serde_json::Value as V;
use std::collections::{BTreeMap, HashMap, HashSet};
#[derive(Default, Clone)]
pub(super) struct GameView {
    pub scope: String,
    pub id: String,
    pub title: String,
    pub desc: String,
    pub awards: Vec<Award>,
    pub visible: bool,
}
#[derive(Default, Clone)]
pub(super) struct Award {
    pub id: String,
    pub name: String,
    pub description: String,
    pub state: String,
    pub points: String,
    pub date: String,
    pub reference: String,
}
// UTC display for FILETIME and Exophase Unix timestamps. Based on civil_from_days.
pub(super) fn stamp(seconds: u64) -> Option<String> {
    if seconds > 253402300799 {
        return None;
    }
    let days = seconds / 86400 + 719468;
    let era = days / 146097;
    let day = days % 146097;
    let y = (day - day / 1460 + day / 36524 - day / 146096) / 365;
    let doy = day - (365 * y + y / 4 - y / 100);
    let pm = (5 * doy + 2) / 153;
    let date = doy - (153 * pm + 2) / 5 + 1;
    let month = if pm < 10 { pm + 3 } else { pm - 9 };
    let year = y + era * 400 + u64::from(month <= 2);
    Some(format!(
        "{year:04}-{month:02}-{date:02}T{:02}:{:02}:{:02}Z",
        seconds / 3600 % 24,
        seconds / 60 % 60,
        seconds % 60
    ))
}
/// Import ISO-8601 dates from both readers. Keep subsecond digits when
/// converting an offset to UTC, and reject dates outside a real calendar.
pub(super) fn utc_date(raw: &str) -> Option<String> {
    let b = raw.as_bytes();
    if !(20..=40).contains(&b.len())
        || !raw.is_ascii()
        || b[4] != b'-'
        || b[7] != b'-'
        || b[10] != b'T'
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let (wall, offset) = if let Some(z) = raw.strip_suffix('Z') {
        (z, 0i64)
    } else {
        let (t, z) = raw.split_at(b.len() - 6);
        let sign = match z.as_bytes()[0] {
            b'+' => 1,
            b'-' => -1,
            _ => return None,
        };
        if z.as_bytes()[3] != b':'
            || !z[1..3]
                .bytes()
                .chain(z[4..].bytes())
                .all(|c| c.is_ascii_digit())
        {
            return None;
        }
        let hours = z[1..3].parse::<i64>().ok()?;
        let mins = z[4..].parse::<i64>().ok()?;
        if mins >= 60 || hours > 14 || (hours == 14 && mins != 0) {
            return None;
        }
        (t, sign * (hours * 3600 + mins * 60))
    };
    if wall.len() < 19
        || wall.len() > 19 && !wall[19..].starts_with('.')
        || !wall[..19]
            .bytes()
            .enumerate()
            .all(|(i, c)| matches!(i, 4 | 7 | 10 | 13 | 16) || c.is_ascii_digit())
    {
        return None;
    }
    let time = crate::xbox::parse_rfc3339_utc(&format!("{wall}Z"))?;
    let secs = i64::try_from(time.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs())
        .ok()?
        .checked_sub(offset)?;
    let mut result = stamp(u64::try_from(secs).ok()?)?;
    if result[..4].parse::<u32>().ok()? < 2005 {
        return None;
    }
    result.insert_str(19, &wall[19..]);
    Some(result)
}
fn text(v: &V) -> String {
    match v {
        V::String(x) => x
            .trim()
            .chars()
            .filter(|v| !v.is_control())
            .take(500)
            .collect(),
        V::Number(x) => x.to_string(),
        _ => String::new(),
    }
}
#[derive(Default)]
pub(super) struct Reference {
    pub name: String,
    pub date: String,
    // Supplied only by saved award pages. Never assume these are Xbox IDs.
    pub id: String,
    pub points: u32,
}
pub(super) fn date(ts: u64, now: u64) -> R<String> {
    match ts {
        0 => Ok("Offline".to_owned()),
        1132617600.. if ts <= now => stamp(ts).ok_or_else(|| "Invalid reference date.".into()),
        _ => Err("A reference date is in the future or before 22 November 2005.".into()),
    }
}
pub(super) fn reference(input: &V, now: u64) -> R<Vec<Reference>> {
    let rows = input["list"]
        .as_array()
        .filter(|v| !v.is_empty() && v.len() <= 5000)
        .ok_or("Choose Exophase JSON with a list of up to 5,000 achievements.")?;
    rows.iter()
        .map(|r| {
            let mut name = r["name"].as_str().unwrap_or_default().trim().to_owned();
            if name.is_empty() {
                let slug = r["slug"].as_str().unwrap_or_default();
                if slug.len() > 6000 {
                    return Err("Invalid reference slug.".into());
                }
                let encoded = format!("slug={}", slug.replace('&', "%26").replace('+', "%2B"));
                if let Some((_, value)) = url::form_urlencoded::parse(encoded.as_bytes()).next() {
                    name = value.replace('-', " ").trim().to_owned();
                }
            }
            if name.is_empty() || name.chars().any(char::is_control) || name.chars().count() > 500 {
                return Err("Invalid reference name.".into());
            }
            let ts = r["timestamp"]
                .as_u64()
                .ok_or("Every reference needs a numeric Unix timestamp.")?;
            Ok(Reference {
                name,
                date: date(ts, now)?,
                ..Default::default()
            })
        })
        .collect()
}
pub(super) fn compare(base: &mut [Award], rows: &[Reference], win8: bool) -> R<usize> {
    let mut keys: HashMap<_, Vec<usize>> = HashMap::new();
    for (i, a) in base.iter().enumerate() {
        keys.entry(normalize(&a.name)).or_default().push(i)
    }
    let mut found = HashSet::new();
    let mut pending = Vec::new();
    for r in rows {
        let k = normalize(&r.name);
        let Some(ids) = keys.get(&k) else { continue };
        if ids.len() != 1 || k.is_empty() || !found.insert(k) {
            return Err(
                "Ambiguous achievement name. Check the game edition and duplicate rows.".into(),
            );
        }
        if win8 && r.date == "Offline" {
            continue;
        }
        pending.push((ids[0], r.date.clone()));
    }
    // Windows8ReferenceDates permits translated titles only when every ID
    // occurs once in both lists and all positive point values agree.
    if win8 && pending.is_empty() && rows.len() == base.len() {
        let index = base
            .iter()
            .enumerate()
            .map(|(i, a)| (a.id.as_str(), i))
            .collect::<HashMap<_, _>>();
        let mut ids = HashSet::new();
        let mut names = HashSet::new();
        if index.len() == base.len() {
            for r in rows {
                let Some(&i) = index.get(r.id.as_str()) else {
                    pending.clear();
                    break;
                };
                let name = normalize(&r.name);
                if r.id.parse::<u32>().is_err()
                    || !ids.insert(&r.id)
                    || name.is_empty()
                    || !names.insert(name)
                    || r.points == 0
                    || base[i].points.parse::<u32>().ok() != Some(r.points)
                {
                    pending.clear();
                    break;
                }
                if r.date != "Offline" {
                    pending.push((i, r.date.clone()));
                }
            }
        }
    }
    if pending.is_empty() {
        return Err("No matching reference dates. Verify the game and edition.".into());
    }
    for v in base.iter_mut() {
        v.reference.clear()
    }
    let count = pending.len();
    for (i, s) in pending {
        base[i].reference = s
    }
    Ok(count)
}
pub(super) fn report(d: &V, expected: &str) -> R<GameView> {
    let saved = d.get("Rows").is_some() && d.get("Game").is_some();
    let id = text(if saved {
        &d["Game"]["Id"]
    } else {
        &d["titleId"]
    });
    let id = if id.is_empty() {
        expected.to_owned()
    } else {
        id
    };
    if id.parse::<u32>().ok().filter(|n| *n > 0).is_none()
        || (!expected.is_empty() && id != expected)
    {
        return Err("Missing title ID or a report for a different title.".into());
    }
    let mut rows: BTreeMap<String, Award> = BTreeMap::new();
    if saved {
        if d["Version"] != 1
            || d["Rows"]
                .as_array()
                .is_none_or(|a| a.is_empty() || a.len() > 5000)
            || text(&d["Game"]["Id"]) != id
            || d.get("titleId").is_some_and(|v| text(v) != id)
        {
            return Err("Invalid bulk report or conflicting title ID.".into());
        }
        for row in d["Rows"].as_array().unwrap() {
            let key = text(&row["Id"]);
            let name = text(&row["Name"]);
            if key.is_empty() || name.is_empty() || rows.contains_key(&key) {
                return Err("Missing or repeated bulk achievement ID or name.".into());
            }
            let status = text(&row["Status"]);
            let state = if crate::records::earned(&status) {
                "Earned".to_owned()
            } else {
                status
            };
            rows.insert(
                key.clone(),
                Award {
                    id: key,
                    name,
                    description: text(&row["Description"]),
                    state,
                    points: text(&row["Score"]),
                    date: utc_date(&text(&row["UnlockedAt"])).unwrap_or_default(),
                    ..Default::default()
                },
            );
        }
    }
    for p in std::iter::once(d)
        .chain(d["pages"].as_array().into_iter().flatten())
        .filter(|_| !saved)
    {
        let earned = text(&p["source"]).eq_ignore_ascii_case("earned");
        for (i, item) in p["achievements"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
            if i >= 5000 || rows.len() > 5000 {
                return Err("Too many achievements.".into());
            }
            for tid in [&item["titleId"], &item["titleAssociations"][0]["id"]] {
                if !tid.is_null() && text(tid) != id {
                    return Err("The file contains another game.".into());
                }
            }
            let key = text(&item["id"]);
            let name = text(&item["name"]);
            if key.is_empty() && name.is_empty() {
                continue;
            }
            let entry = rows
                .entry(if key.is_empty() {
                    format!("name:{name}")
                } else {
                    format!("id:{key}")
                })
                .or_default();
            entry.id = key;
            if !name.is_empty() {
                entry.name = name
            }
            let description = text(&item["description"]);
            if !description.is_empty() {
                entry.description = description;
            }
            let mut points = text(&item["gamerscore"]);
            if points.is_empty() {
                if let Some(score) = item["rewards"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|r| text(&r["type"]).eq_ignore_ascii_case("Gamerscore"))
                {
                    points = text(&score["value"]);
                }
            }
            if !points.is_empty() {
                entry.points = points
            }
            let date = text(
                item.pointer("/progression/timeUnlocked")
                    .unwrap_or(&item["timeUnlocked"]),
            );
            let stamp = utc_date(&date);
            let has_date = stamp.is_some();
            if let Some(value) = stamp {
                if item["unlocked"] != false || earned {
                    entry.date = value;
                }
            }
            let state = text(&item["progressState"]);
            if item["unlocked"] == true
                || (item["unlocked"] != false
                    && (item["unlockedOnline"] == true || has_date && state.is_empty()))
                || earned
                || crate::records::earned(&state)
            {
                entry.state = "Earned".into()
            } else if entry.state != "Earned" {
                if item["unlocked"] == false {
                    entry.state = "Locked".into()
                } else if !state.is_empty() {
                    entry.state = state
                }
            }
        }
    }
    let mut awards: Vec<_> = rows.into_values().filter(|r| !r.name.is_empty()).collect();
    if awards.is_empty() {
        for (name, kind, state) in crate::report(d, &id)? {
            if kind == "Achievement" {
                awards.push(Award {
                    name,
                    state,
                    ..Award::default()
                })
            }
        }
    }
    if awards.is_empty() || awards.len() > 5000 {
        return Err("Expected a title report with 1 to 5,000 achievements.".into());
    }
    let title = [&d["titleName"], &d["gameName"], &d["Game"]["Name"]]
        .into_iter()
        .map(text)
        .find(|s| !s.is_empty())
        .unwrap_or_default();
    Ok(GameView {
        title: if title.is_empty() {
            format!("Title {id}")
        } else {
            title
        },
        id,
        desc: format!("{} records from local report", awards.len()),
        awards,
        ..Default::default()
    })
}
pub(super) fn games(mode: i32, library: &[Game]) -> Vec<GameView> {
    let mut seen = HashSet::new();
    let catalog = crate::catalogue();
    let mut games = Vec::new();
    for g in library.iter().chain(catalog.iter()) {
        let shared = SHARED.contains(&g.id.as_str());
        let ok = if mode == 3 {
            g.allowed("GFWL")
        } else {
            g.is_windows8() || mode == 7 && g.uses_legacy_reader()
        };
        let record_id = if mode == 3 {
            g.id.as_str()
        } else {
            g.windows8_record_id()
        };
        if !ok || !seen.insert(record_id.to_owned()) {
            continue;
        }
        let label = if mode == 3 {
            if shared {
                "Xbox 360 / GFWL shared list"
            } else {
                "GFWL"
            }
        } else if g.is_windows8() {
            "Windows 8"
        } else if shared {
            "Xbox 360 / GFWL shared list"
        } else if g.allowed("Xbox 360") {
            "Xbox 360"
        } else if g.allowed("GFWL") {
            "GFWL"
        } else {
            "Legacy"
        };
        games.push(GameView {
            title: g.name.clone(),
            id: record_id.to_owned(),
            desc: format!("{label}   ·   {} definitions", g.definitions),
            ..Default::default()
        });
    }
    games.sort_by_cached_key(|g| g.title.to_lowercase());
    games
}
pub(super) fn detect(views: &mut [GameView], windows: &HashSet<String>) -> usize {
    let mut count = 0;
    for game in views {
        let key = normalize(&game.title);
        game.visible = !key.is_empty() && windows.contains(&key);
        count += usize::from(game.visible)
    }
    count
}
#[cfg(windows)]
pub(super) fn visible_titles() -> HashSet<String> {
    use windows_sys::Win32::{
        Foundation::{HWND, LPARAM},
        UI::WindowsAndMessaging::{EnumWindows, GetWindowTextW, IsWindowVisible},
    };
    unsafe extern "system" fn visit(hwnd: HWND, l: LPARAM) -> i32 {
        if unsafe { IsWindowVisible(hwnd) } != 0 {
            let mut chars = [0u16; 512];
            let n = unsafe { GetWindowTextW(hwnd, chars.as_mut_ptr(), 512) };
            if n > 0 && n < 511 {
                let name = normalize(&String::from_utf16_lossy(&chars[..n as usize]));
                unsafe { &mut *(l as *mut HashSet<String>) }.insert(name);
            }
        }
        1
    }
    let mut list = HashSet::new();
    unsafe { EnumWindows(Some(visit), &mut list as *mut HashSet<String> as LPARAM) };
    list
}
#[cfg(not(windows))]
pub(super) fn visible_titles() -> HashSet<String> {
    HashSet::new()
}
