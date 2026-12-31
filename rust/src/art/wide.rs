//! Independent, latest-title-only session art loader. A slow public Store
//! lookup never holds up the regular cover and achievement icon queue.
use super::{cover_url, decode, select_wide, slimage, Labs};
use reqwest::{blocking::Client, Url};
use serde_json::Value;
use slint::ComponentHandle;
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc, Arc,
    },
    time::{Duration, Instant},
};

const STORE: &str = "https://displaycatalog.mp.microsoft.com/v7.0/products";
const META_LIMIT: u64 = 4 * 1024 * 1024;
const IMAGE_LIMIT: u64 = 16 * 1024 * 1024;
const WIDTH: u32 = 1600;
const HEIGHT: u32 = 900;
type Rgb = image::RgbImage;

fn title(value: &str) -> bool {
    !value.starts_with('0')
        && value.bytes().all(|c| c.is_ascii_digit())
        && value.parse::<u32>().is_ok()
}

fn visible(u: &Labs) -> bool {
    u.get_detail() && u.get_tab() == 6 && !u.get_oled() && u.get_wall_mode() == 0
}

struct Job {
    id: String,
    generation: u64,
    online: bool,
}
impl Job {
    fn current(&self, generation: &AtomicU64) -> bool {
        self.generation == generation.load(Ordering::Acquire)
    }
    fn can_fetch(&self, generation: &AtomicU64, enabled: &AtomicBool) -> bool {
        self.online && enabled.load(Ordering::Acquire) && self.current(generation)
    }
}

pub(super) struct Loader {
    tx: mpsc::Sender<Job>,
    generation: Arc<AtomicU64>,
    last: Option<(String, bool, Instant)>,
}

impl Loader {
    pub fn start(u: &Labs, dir: PathBuf, enabled: Arc<AtomicBool>) -> Self {
        let generation = Arc::new(AtomicU64::new(0));
        let current = generation.clone();
        let weak = u.as_weak();
        let (tx, rx) = mpsc::channel::<Job>();
        let _ = std::thread::Builder::new()
            .name("wide-session-art".into())
            .spawn(move || {
                let mut client = None;
                while let Ok(job) = rx.recv() {
                    if !job.current(&current) {
                        continue;
                    }
                    let online = || job.can_fetch(&current, &enabled);
                    let path = dir.join(format!("wide-{}.jpg", job.id));
                    let img = read_image(&path)
                        .or_else(|| {
                            if job.id != "1938834516" {
                                return None;
                            }
                            let exe = std::env::current_exe().ok()?;
                            read_image(&exe.parent()?.join("sod2-full-artwork.jpg"))
                        })
                        .or_else(|| {
                            if !online() {
                                return None;
                            }
                            let agent = client.get_or_insert_with(|| {
                                Client::builder()
                                    .https_only(true)
                                    .redirect(reqwest::redirect::Policy::none())
                                    .timeout(Duration::from_secs(6))
                                    .build()
                            });
                            let c = agent.as_ref().ok()?;
                            let url = resolve(&job.id, |url| {
                                if !online() {
                                    return None;
                                }
                                let bytes = fetch(c, url, META_LIMIT)?;
                                serde_json::from_slice::<Value>(&bytes).ok()
                            })?;
                            if !online() {
                                return None;
                            }
                            let data = fetch(c, url, IMAGE_LIMIT)?;
                            if !online() {
                                return None;
                            }
                            let image = picture(&data)?;
                            if online() {
                                cache_image(&path, &image);
                            }
                            Some(image)
                        });
                    let Some(img) = img else { continue };
                    if !job.current(&current) {
                        continue;
                    }
                    let gen = current.clone();
                    let _ = weak.upgrade_in_event_loop(move |ui| {
                        if job.current(&gen) && visible(&ui) && ui.get_game().id.as_str() == job.id
                        {
                            ui.set_session_art(slimage(img));
                            ui.set_session_art_id(job.id.into());
                        }
                    });
                }
            });
        Self {
            tx,
            generation,
            last: None,
        }
    }

    pub fn select(&mut self, u: &Labs, online: bool) {
        let id = if visible(u) {
            u.get_game().id
        } else {
            Default::default()
        };
        if !title(&id) {
            if self.last.take().is_some() {
                self.generation.fetch_add(1, Ordering::AcqRel);
                u.set_session_art_id(Default::default());
                u.set_session_art(Default::default());
            }
            return;
        }
        // Each session tick can request a refresh. Don't restart active work.
        // Retry transient failures only while this title remains selected.
        if self.last.as_ref().is_some_and(|(last, enabled, start)| {
            last == id.as_str()
                && *enabled == online
                && (u.get_session_art_id() == id || start.elapsed() < Duration::from_secs(300))
        }) {
            return;
        }
        let generation = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        self.last = Some((id.to_string(), online, Instant::now()));
        if u.get_session_art_id() == id {
            return;
        }
        u.set_session_art_id(Default::default());
        u.set_session_art(Default::default());
        let _ = self.tx.send(Job {
            id: id.to_string(),
            generation,
            online,
        });
    }
}
impl Drop for Loader {
    fn drop(&mut self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
    }
}

fn fetch(client: &Client, url: Url, max: u64) -> Option<Vec<u8>> {
    let resp = client.get(url).send().ok()?;
    if !resp.status().is_success() || resp.content_length().is_some_and(|size| size > max) {
        return None;
    }
    let mut bytes = Vec::new();
    resp.take(max + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= max).then_some(bytes)
}

// Preserve the image service's opaque EDS identity. Other Store URIs use
// wide dimensions, never the existing 256px thumbnail query.
fn banner(product: &Value) -> Option<Url> {
    let mut url = cover_url(&select_wide(product)?)?;
    if !url.query_pairs().any(|(k, _)| k == "url") {
        url.set_query(None);
        url.query_pairs_mut()
            .append_pair("w", &WIDTH.to_string())
            .append_pair("h", &HEIGHT.to_string())
            .append_pair("format", "jpg");
    }
    Some(url)
}

fn resolve(id: &str, mut lookup: impl FnMut(Url) -> Option<Value>) -> Option<Url> {
    if !title(id) {
        return None;
    }
    let mut url = Url::parse(&format!("{STORE}/lookup")).ok()?;
    url.query_pairs_mut()
        .append_pair("alternateId", "XboxTitleId")
        .append_pair("Value", id)
        .append_pair("market", "US")
        .append_pair("languages", "en-US");
    let list = lookup(url)?;
    let products = list.get("Products")?.as_array()?;
    // Prefer already available images. Bound follow-up lookups for editions.
    if let Some(img) = products.iter().find_map(banner) {
        return Some(img);
    }
    let ids = products
        .iter()
        .filter_map(|p| p.get("ProductId")?.as_str())
        .filter(|s| s.len() == 12 && s.bytes().all(|c| c.is_ascii_alphanumeric()))
        .take(2);
    for id in ids {
        let url = Url::parse(&format!("{STORE}/{id}?market=US&languages=en-US")).ok()?;
        if let Some(img) = lookup(url).and_then(|v| banner(v.get("Product")?)) {
            return Some(img);
        }
    }
    None
}

fn read_image(path: &Path) -> Option<Rgb> {
    let file = fs::File::open(path).ok()?;
    if file.metadata().ok()?.len() > IMAGE_LIMIT {
        return None;
    }
    let mut bytes = vec![];
    file.take(IMAGE_LIMIT + 1).read_to_end(&mut bytes).ok()?;
    picture(&bytes)
}

fn picture(bytes: &[u8]) -> Option<Rgb> {
    if bytes.len() as u64 > IMAGE_LIMIT {
        return None;
    }
    let (w, h) = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?
        .into_dimensions()
        .ok()?;
    if h == 0 || w < 640 || !(1.5..=2.3).contains(&(w as f64 / h as f64)) {
        return None;
    }
    decode(bytes, WIDTH, HEIGHT, false)
}

fn cache_image(path: &Path, image: &Rgb) {
    let Some(dir) = path.parent() else {
        return;
    };
    if fs::create_dir_all(dir).is_err() {
        return;
    }
    let tmp = path.with_extension(format!("{}.part", rand::random::<u64>()));
    let Ok(mut f) = fs::File::create_new(&tmp) else {
        return;
    };
    let encoded = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut f, 88)
        .encode_image(image)
        .is_ok()
        && f.flush().is_ok();
    drop(f);
    if !encoded || fs::rename(&tmp, path).is_err() {
        let _ = fs::remove_file(tmp);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn product(uri: &str) -> Value {
        json!({"LocalizedProperties":[{"Images":[{"Width":1920,"Height":1080,
            "ImagePurpose":"Hero","Uri":uri}]}]})
    }

    #[test]
    fn directly_available_hero_uses_store_sizing_and_existing_host_allowlist() {
        let mut calls = 0;
        let result=resolve("42",|url|{
            calls+=1;
            assert_eq!(url.host_str(),Some("displaycatalog.mp.microsoft.com"));
            assert!(url.query_pairs().any(|(k,v)|k=="Value" && v=="42"));
            Some(json!({"Products":[product("//store-images.s-microsoft.com/image/a?junk=ignored")]}))
        }).unwrap();
        assert_eq!(calls, 1);
        assert_eq!(
            result.as_str(),
            "https://store-images.s-microsoft.com/image/a?w=1600&h=900&format=jpg"
        );
        assert!(banner(&product(
            "https://store-images.s-microsoft.com.example.com/a"
        ))
        .is_none());
        assert!(banner(&product("http://store-images.s-microsoft.com/a")).is_none());
        assert!(banner(&product("file:///C:/tmp")).is_none());
    }

    #[test]
    fn product_details_fallback_keeps_the_eds_image_identifier() {
        let out = resolve("19", |url| {
            if url.path().ends_with("/lookup") {
                return Some(
                    json!({"Products":[{"ProductId":"../outside"},{"ProductId":"9N8CD0XZKLP4"}]}),
                );
            }
            assert!(url.path().ends_with("/9N8CD0XZKLP4"));
            Some(json!({"Product":product("//images-eds-ssl.xboxlive.com/image?url=fixture_123")}))
        })
        .unwrap();
        assert_eq!(out.query(), Some("url=fixture_123"));
        for id in ["", "0", "01", "../2", "42?a", "4294967296"] {
            assert!(resolve(id, |_| panic!("non-title must not start lookup")).is_none());
        }
    }

    #[test]
    fn generation_and_disconnect_guard_old_and_offline_requests() {
        let generation = AtomicU64::new(1);
        let enabled = AtomicBool::new(true);
        let mut job = Job {
            id: "1".to_string(),
            online: false,
            generation: 1,
        };
        assert!(!job.can_fetch(&generation, &enabled));
        job.online = true;
        assert!(job.can_fetch(&generation, &enabled));
        enabled.store(false, Ordering::Release);
        assert!(!job.can_fetch(&generation, &enabled));
        enabled.store(true, Ordering::Release);
        generation.store(2, Ordering::Release);
        assert!(!job.current(&generation));
        assert!(!job.can_fetch(&generation, &enabled));
    }

    #[test]
    fn disk_cache_round_trip_and_square_fallback() {
        let dir = std::env::temp_dir().join(format!("wide-art-{}", rand::random::<u64>()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("wide-12.jpg");
        let square = Rgb::from_pixel(100, 100, image::Rgb([25, 150, 30]));
        cache_image(&path, &square);
        assert!(read_image(&path).is_none());
        let hero = Rgb::from_pixel(WIDTH, HEIGHT, image::Rgb([40, 20, 190]));
        cache_image(&path, &hero);
        let cached = read_image(&path).unwrap();
        assert_eq!(cached.dimensions(), (WIDTH, HEIGHT));
        assert!(cached.get_pixel(10, 10)[2] > 170);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_file(path).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}
