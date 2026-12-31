//! Read-only dashboard and achievement projection. Ignore every package member
//! except the dashboard and the corresponding title GPDs. Never extract paths.
use super::{
    review::{stamp, Award, GameView},
    R,
};
use std::collections::{BTreeMap, HashSet};
const INVALID: &str = "Incomplete or unsupported Xbox 360 backup. No changes were made.";
const PAGE: usize = 4096;
const MAX_TITLES: usize = 4000;
const MAX_BADGES: usize = 100000;
fn bytes(b: &[u8], start: usize, len: usize) -> R<&[u8]> {
    b.get(start..start.checked_add(len).ok_or(INVALID)?)
        .ok_or_else(|| INVALID.into())
}
fn word(b: &[u8], pos: usize) -> R<usize> {
    Ok(u32::from_be_bytes(bytes(b, pos, 4)?.try_into().unwrap()) as usize)
}
fn le24(b: &[u8]) -> usize {
    u32::from_le_bytes([b[0], b[1], b[2], 0]) as usize
}
fn time(b: &[u8], pos: usize) -> String {
    let t = u64::from_be_bytes(b[pos..pos + 8].try_into().unwrap());
    t.checked_sub(116_444_736_000_000_000)
        .and_then(|ticks| stamp(ticks / 10_000_000))
        .unwrap_or_default()
}
fn text(b: &[u8]) -> String {
    let data: Vec<_> = b
        .chunks_exact(2)
        .map(|p| u16::from_be_bytes([p[0], p[1]]))
        .take_while(|v| *v != 0)
        .take(500)
        .collect();
    String::from_utf16_lossy(&data)
        .replace(char::is_control, " ")
        .trim()
        .to_owned()
}
fn entries(b: &[u8], ns: u16) -> R<Vec<&[u8]>> {
    if !b.starts_with(b"XDBF") {
        return Err(INVALID.into());
    }
    let cap = word(b, 8)?;
    let count = word(b, 12)?;
    let base = 24 + cap * 18 + word(b, 16)? * 8;
    if count > cap || count > 100_000 || base > b.len() {
        return Err(INVALID.into());
    }
    let mut list = Vec::new();
    let mut total = 0;
    for entry in b[24..24 + count * 18].chunks_exact(18) {
        if u16::from_be_bytes([entry[0], entry[1]]) != ns {
            continue;
        }
        let len = word(entry, 14)?;
        total += len;
        if total > b.len() {
            return Err(INVALID.into());
        }
        if len > 0 {
            list.push(bytes(b, base + word(entry, 10)?, len)?)
        }
    }
    Ok(list)
}
fn awards(b: &[u8]) -> R<Vec<Award>> {
    fn read_string(input: &mut &[u8]) -> String {
        let length = input
            .chunks_exact(2)
            .position(|v| v == [0, 0])
            .map(|n| 2 * n)
            .unwrap_or(input.len());
        let result = text(&input[..length]);
        *input = &input[(length + 2).min(input.len())..];
        result
    }
    let mut out = vec![];
    for e in entries(b, 1)? {
        if e.len() < 28 || word(e, 0)? != 28 {
            continue;
        }
        let flags = word(e, 16)?;
        let state = if flags & 0x20000 == 0 {
            "Locked"
        } else if flags & 0x10000 != 0 {
            "Unlocked Online"
        } else {
            "Unlocked Offline"
        };
        let mut strings = &e[28..];
        let name = read_string(&mut strings);
        let unlocked = read_string(&mut strings);
        let locked = read_string(&mut strings);
        out.push(Award {
            id: word(e, 4)?.to_string(),
            name,
            description: if flags & 0x20000 == 0 {
                locked
            } else {
                unlocked
            },
            state: state.into(),
            date: time(e, 20),
            points: word(e, 12)?.to_string(),
            ..Award::default()
        });
        if out.len() > 5000 {
            return Err("Too many achievements in one title.".into());
        }
    }
    out.sort_by_key(|a| a.id.parse::<u32>().unwrap_or_default());
    Ok(out)
}
fn dashboard(b: &[u8]) -> R<Vec<GameView>> {
    let mut out = vec![];
    let mut seen = HashSet::new();
    for d in entries(b, 4)? {
        if d.len() < 40 {
            continue;
        }
        let id = word(d, 0)?;
        if id == 0 {
            continue;
        }
        if !seen.insert(id) || out.len() >= MAX_TITLES {
            return Err(INVALID.into());
        }
        let name = text(&d[40..]);
        let when = time(d, 32);
        let desc = format!(
            "{} / {} achievements   ·   {} / {} G{}",
            word(d, 8)?,
            word(d, 4)?,
            word(d, 16)?,
            word(d, 12)?,
            if when.is_empty() {
                String::new()
            } else {
                format!("   ·   {when}")
            }
        );
        out.push(GameView {
            id: id.to_string(),
            title: if name.is_empty() {
                format!("Title {id:08X}")
            } else {
                name
            },
            desc,
            ..Default::default()
        });
    }
    out.sort_by_cached_key(|g| g.title.to_lowercase());
    Ok(out)
}
struct Package<'a> {
    source: &'a [u8],
    allocated: usize,
    level_one: Option<&'a [u8]>,
}
impl<'a> Package<'a> {
    fn table(source: &'a [u8], offset: usize, expected: &[u8]) -> R<&'a [u8]> {
        for p in [offset, offset + PAGE] {
            let table = bytes(source, p, PAGE)?;
            if ring::digest::digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY, table).as_ref()
                == expected
            {
                return Ok(table);
            }
        }
        Err("Could not verify the active Xbox 360 file table. Try a complete backup.".into())
    }
    fn new(source: &'a [u8]) -> R<Self> {
        if !source.starts_with(b"CON ") || word(source, 0x340)? != 0x971a {
            return Err("Choose an Xbox 360 CON profile backup or a standalone GPD file.".into());
        }
        let allocated = word(source, 0x395)?;
        if allocated == 0 || allocated > 170 * 170 {
            return Err(INVALID.into());
        }
        let level_one = if allocated > 170 {
            Some(Self::table(source, 0xB6000, bytes(source, 0x381, 20)?)?)
        } else {
            None
        };
        Ok(Self {
            source,
            allocated,
            level_one,
        })
    }
    fn member(&self, first: usize, length: usize, budget: &mut usize) -> R<Vec<u8>> {
        if length > 32 * 1024 * 1024 || length > *budget {
            return Err(INVALID.into());
        }
        *budget -= length;
        let mut b = Vec::with_capacity(length);
        let mut visited = HashSet::new();
        let mut block = first;
        let mut groups = BTreeMap::new();
        while b.len() < length {
            if block >= self.allocated || !visited.insert(block) {
                return Err(INVALID.into());
            }
            let group = block / 170;
            let data_page = 12 + block + if group > 0 { (group + 1) * 2 } else { 0 };
            let table = if let Some(&v) = groups.get(&group) {
                v
            } else {
                let expected = match self.level_one {
                    Some(parent) => bytes(parent, group * 24, 20)?,
                    None => bytes(self.source, 0x381, 20)?,
                };
                let idx = if group == 0 { 10 } else { 12 + group * 172 };
                let active = Self::table(self.source, idx * PAGE, expected)?;
                groups.insert(group, active);
                active
            };
            let record = bytes(table, (block % 170) * 24, 24)?;
            let chunk = bytes(self.source, data_page * PAGE, PAGE)?;
            if ring::digest::digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY, chunk).as_ref()
                != &record[..20]
            {
                return Err("The backup contains a damaged data block.".into());
            }
            b.extend_from_slice(&chunk[..(length - b.len()).min(PAGE)]);
            block = u32::from_be_bytes([0, record[21], record[22], record[23]]) as usize;
        }
        Ok(b)
    }
    fn browse(&self) -> R<Vec<GameView>> {
        let mut budget = self.source.len();
        let blocks = u16::from_le_bytes(bytes(self.source, 0x37c, 2)?.try_into().unwrap()) as usize;
        if !(1..=256).contains(&blocks) {
            return Err(INVALID.into());
        }
        let table = self.member(
            le24(bytes(self.source, 0x37e, 3)?),
            blocks * PAGE,
            &mut budget,
        )?;
        let mut files = BTreeMap::new();
        for entry in table.chunks_exact(64) {
            if entry.iter().all(|&b| b == 0) {
                break;
            }
            if entry[40] & 0xbf != 12
                || !entry[8..12].eq_ignore_ascii_case(b".gpd")
                || !entry[..8].iter().all(|c| c.is_ascii_hexdigit())
            {
                continue;
            }
            let id =
                u32::from_str_radix(std::str::from_utf8(&entry[..8]).map_err(|_| INVALID)?, 16)
                    .map_err(|_| INVALID)?;
            if files
                .insert(id, (le24(&entry[47..50]), word(entry, 52)?))
                .is_some()
            {
                return Err(INVALID.into());
            }
        }
        let (start, len) = files
            .remove(&0xfffe07d1)
            .ok_or("No dashboard GPD in this package.")?;
        let mut games = dashboard(&self.member(start, len, &mut budget)?)?;
        let mut n = 0;
        for g in &mut games {
            if let Some((start, len)) = files.remove(&g.id.parse::<u32>().map_err(|_| INVALID)?) {
                let data = self.member(start, len, &mut budget)?;
                g.awards = awards(&data)?;
                n += g.awards.len();
                if n > MAX_BADGES {
                    return Err(INVALID.into());
                }
            }
        }
        Ok(games)
    }
}
pub(super) fn load(src: &[u8], stem: &str) -> R<Vec<GameView>> {
    let entries = if src.starts_with(b"XDBF") {
        let mut entries = dashboard(src)?;
        if entries.is_empty() {
            let list = awards(src)?;
            if !list.is_empty() {
                let id = if stem.len() == 8 {
                    u32::from_str_radix(stem, 16).ok()
                } else {
                    None
                };
                entries.push(GameView {
                    id: id.map(|v| v.to_string()).unwrap_or_default(),
                    title: "Standalone GPD".into(),
                    desc: format!("{} achievement records", list.len()),
                    awards: list,
                    ..Default::default()
                });
            }
        }
        entries
    } else {
        Package::new(src)?.browse()?
    };
    if entries.is_empty() {
        return Err("No games or achievements found.".into());
    }
    Ok(entries)
}
