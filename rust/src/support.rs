//! Presentation index of support flags and numeric IDs only, from local
//! 1.3.10 display flags plus additional cached titles. Signed updates take precedence.
use super::*;
use std::sync::{OnceLock, RwLock};
type Index = HashMap<String, (i32, u8, HashSet<String>)>;

// Custom metadata is a separate, local overlay. A newly published official
// title must immediately take precedence, even if a custom pack was open.
pub(crate) type Imported = HashMap<String, HashSet<String>>;

fn imports() -> &'static RwLock<Imported> {
    static IMPORTS: OnceLock<RwLock<Imported>> = OnceLock::new();
    IMPORTS.get_or_init(|| RwLock::new(Imported::new()))
}

pub(crate) fn set_imports(data: Imported) {
    if let Ok(mut current) = imports().write() {
        *current = data;
    }
}

pub(crate) fn official(id: &str) -> bool {
    index().contains_key(id) ||
        live_support().read().map(|map| map.contains_key(id)).unwrap_or(true)
}

#[derive(Clone, Debug)]
pub struct CatalogMeta {
    pub revision: u64,
    pub cached_titles: usize,
    pub downloaded: usize,
    pub checked_at: String,
    pub status_line: String,
}

impl Default for CatalogMeta {
    fn default() -> Self {
        let count = index().len();
        Self {
            revision: 31,
            cached_titles: count,
            downloaded: 0,
            checked_at: String::new(),
            status_line: format!("Catalog revision 31 · {count} bundled titles"),
        }
    }
}

fn index() -> &'static Index {
    static DATA: OnceLock<Index> = OnceLock::new();
    DATA.get_or_init(|| {
        serde_json::from_str(include_str!("support_index.json"))
            .expect("invalid bundled support index")
    })
}

fn live_support() -> &'static RwLock<HashMap<String, i32>> {
    static LIVE: OnceLock<RwLock<HashMap<String, i32>>> = OnceLock::new();
    LIVE.get_or_init(|| RwLock::new(HashMap::new()))
}

fn live_meta() -> &'static RwLock<CatalogMeta> {
    static META: OnceLock<RwLock<CatalogMeta>> = OnceLock::new();
    META.get_or_init(|| RwLock::new(CatalogMeta::default()))
}

pub fn apply_live_manifest(flags: HashMap<String, i32>, meta: CatalogMeta) {
    if let Ok(mut guard) = live_support().write() {
        *guard = flags;
    }
    if let Ok(mut guard) = live_meta().write() {
        *guard = meta;
    }
}

pub fn catalog_meta() -> CatalogMeta {
    live_meta()
        .read()
        .map(|g| g.clone())
        .unwrap_or_default()
}

pub fn status(g: &Game) -> i32 {
    if let Ok(guard) = live_support().read() {
        if let Some(&flag) = guard.get(&g.id) {
            return flag;
        }
    }
    if let Some((flag, _, _)) = index().get(&g.id) {
        return *flag;
    }
    if let Ok(guard) = imports().read() {
        if let Some(ids) = guard.get(&g.id) {
            return if ids.is_empty() { 6 } else { 5 };
        }
    }
    match g.achievements_type.as_deref() {
        // Title-based games do not require individual event mappings.
        Some("Title Based") => 1,
        _ => 0,
    }
}
pub fn mapping(id: &str, achievement: &str) -> i32 {
    if achievement.is_empty() {
        return 0;
    }
    // A manifest is a title summary. Never imply that a stale bundled per-row
    // list was confirmed by a newer release which did not supply the rows.
    if live_support().read().map(|map|map.contains_key(id)).unwrap_or(true){return 0;}
    if !official(id) {
        if let Ok(guard) = imports().read() {
            if let Some(ids) = guard.get(id) {
                return if ids.contains(achievement) { 5 } else { 6 };
            }
        }
    }
    match index().get(id) {
        Some((_, source, ids)) if *source > 0 => match (*source, ids.contains(achievement)) {
            (2, true) => 1,
            (2, false) => 2,
            (_, true) => 3,
            (_, false) => 4,
        },
        _ => 0,
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn support_uses_catalogue_flags_and_actual_ids() {
        let g = Game {
            id: "1115757811".into(),
            ..Game::default()
        };
        assert_eq!(status(&g), 2);
        assert_eq!(index().get("19060482").unwrap().0,4);
        assert_eq!(index().get("945909358").unwrap().0,1);
        assert_eq!(mapping(&g.id, "13"), 1);
        assert_eq!(mapping(&g.id, "99999"), 2);
        assert_eq!(mapping("unknown", "13"), 0);
        assert_eq!(status(&Game::default()), 0);
        for k in 1..=4 {
            assert!(index().values().any(|t| t.0 == k));
        }
        assert!(index()
            .values()
            .all(|(_, _, ids)| ids.iter().all(|s| s.bytes().all(|c| c.is_ascii_digit()))));
    }
}

pub fn summary() -> String {
    let meta = catalog_meta();
    if !meta.status_line.is_empty() {
        return meta.status_line;
    }
    let all = index();
    format!(
        "Catalog revision {} · {} titles · {} ID lists · {} mapped IDs",
        meta.revision,
        all.len(),
        all.values().filter(|v| v.1 > 0).count(),
        all.values().map(|v| v.2.len()).sum::<usize>()
    )
}
