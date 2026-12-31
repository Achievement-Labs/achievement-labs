//! Share the source games with the library and session monitor. Only materialize
//! display strings when Slint asks for a row. Image writes still notify the view.
use super::*;
use slint::{ModelNotify, ModelTracker};
pub(super) struct VisibleRows {
    games: Rc<Vec<Game>>,
    indexes: Vec<usize>,
    starred: HashSet<String>,
    sample: HashMap<String, Image>,
    tile: Option<Image>,
    visible: RefCell<HashMap<usize, Image>>,
    cache: RefCell<HashMap<usize, Entry>>,
    updates: ModelNotify,
}
impl VisibleRows {
    pub fn new(app: &App, page: i32) -> Self {
        Self {
            games: if page == 3 {
                app.catalog.clone()
            } else {
                app.lib.clone()
            },
            indexes: app.order.clone(),
            starred: app.stars.clone(),
            sample: if app.mock {
                app.images.clone()
            } else {
                HashMap::new()
            },
            tile: app.bench.clone(),
            visible: Default::default(),
            cache: Default::default(),
            updates: Default::default(),
        }
    }
    fn keep(&self, n: usize, r: Entry) {
        let mut rows = self.cache.borrow_mut();
        if rows.len() >= 80 && !rows.contains_key(&n) {
            rows.retain(|i, _| i.abs_diff(n) <= 24);
        }
        rows.insert(n, r);
    }
}
impl Model for VisibleRows {
    type Data = Entry;
    fn row_count(&self) -> usize {
        self.indexes.len()
    }
    fn row_data(&self, i: usize) -> Option<Entry> {
        if let Some(r) = self.cache.borrow().get(&i) {
            return Some(r.clone());
        }
        let g = self.games.get(*self.indexes.get(i)?)?;
        let r = entry(
            g,
            self.starred.contains(&g.id),
            self.visible
                .borrow()
                .get(&i)
                .or(self.tile.as_ref())
                .or_else(|| self.sample.get(&g.id)),
        );
        self.keep(i, r.clone());
        Some(r)
    }
    fn set_row_data(&self, i: usize, r: Entry) {
        if let Some(k) = self.indexes.get(i) {
            if self.games[*k].id == r.id.as_str() {
                // A scan through unrelated rows must never evict visible artwork.
                if r.has_art {
                    self.visible.borrow_mut().insert(i, r.art.clone());
                } else {
                    self.visible.borrow_mut().remove(&i);
                }
                self.keep(i, r);
                self.updates.row_changed(i);
            }
        }
    }
    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.updates
    }
}
#[test]
fn bounded_large_view() {
    let mut list = demo();
    list[0].name = "First entry".into();
    let m = VisibleRows {
        games: Rc::new(list),
        indexes: (0..20000).map(|i| i % 8).collect(),
        starred: HashSet::new(),
        sample: HashMap::new(),
        tile: None,
        visible: Default::default(),
        cache: Default::default(),
        updates: Default::default(),
    };
    assert_eq!(m.row_count(), 20000);
    let mut visible = m.row_data(140).unwrap();
    visible.has_art = true;
    m.set_row_data(140, visible);
    for i in 0..20000 {
        assert!(m.row_data(i).is_some());
    }
    assert!(m.cache.borrow().len() <= 80);
    let mut v = m.row_data(140).unwrap();
    assert!(v.has_art);
    v.has_art = false;
    m.set_row_data(140, v);
    assert!(m.visible.borrow().is_empty());
    assert_eq!(m.row_data(0).unwrap().title.as_str(), "First entry");
    assert!(m.row_data(20000).is_none());
    let wrong = m.row_data(1).unwrap();
    m.set_row_data(0, wrong);
    assert_eq!(m.row_data(0).unwrap().title.as_str(), "First entry");
}
