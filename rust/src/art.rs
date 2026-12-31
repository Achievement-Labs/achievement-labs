use super::{Entry, Labs};
mod wide;
use crate::data::{Game, R};
use slint::{ComponentHandle, Image, Model, Rgb8Pixel, SharedPixelBuffer};
use std::{
    collections::HashSet,
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    time::Duration,
};
pub fn decode(bytes: &[u8], w: u32, h: u32, fill: bool) -> Option<image::RgbImage> {
    if bytes.len() > 24 * 1024 * 1024 {
        return None;
    }
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut lim = image::Limits::default();
    lim.max_image_width = Some(8192);
    lim.max_image_height = Some(8192);
    lim.max_alloc = Some(192 * 1024 * 1024);
    reader.limits(lim);
    let raw = reader.decode().ok()?;
    // At native size the fill path would copy the entire image twice (resize, crop).
    if fill && raw.width() == w && raw.height() == h {
        return Some(raw.into_rgb8());
    }
    if fill {
        Some(
            raw.resize_to_fill(w, h, image::imageops::FilterType::Triangle)
                .into_rgb8(),
        )
    } else {
        Some(raw.thumbnail(w, h).into_rgb8())
    }
}
pub fn slimage(im: image::RgbImage) -> Image {
    let (w, h) = im.dimensions();
    Image::from_rgb8(SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(
        im.as_raw(),
        w,
        h,
    ))
}
pub fn file(path: &Path, w: u32, h: u32, fill: bool) -> Option<Image> {
    if path.metadata().ok()?.len() > 24 * 1024 * 1024 {
        return None;
    }
    decode(&fs::read(path).ok()?, w, h, fill).map(slimage)
}
pub fn example(id: &str) -> &'static str {
    match id {
        "2043073184" => "9PP5G1F0C2B6",
        "2030093255" => "9NKX70BBCDRN",
        "1659804324" => "9N8CD0XZKLP4",
        "2079794073" => "9NCJSXWZTP88",
        "1791712750" => "9NBLGGH537BL",
        _ => "",
    }
}
fn safe(input: &str) -> Option<reqwest::Url> {
    let mut url = reqwest::Url::parse(&format!(
        "https://{}",
        input
            .strip_prefix("https://")
            .or_else(|| input.strip_prefix("//"))?
    ))
    .ok()?;
    if !matches!(
        url.host_str()?,
        "images-eds-ssl.xboxlive.com"
            | "images-eds.xboxlive.com"
            | "store-images.s-microsoft.com"
            | "images-eds.xboxlive.com.edgesuite.net"
            | "store-images.microsoft.com"
    ) || url.port().is_some()
        || url.password().is_some()
        || !url.username().is_empty()
    {
        return None;
    }
    url.set_fragment(None);
    // EDS stores the image identity in an opaque ?url=... parameter.
    // Keep only that identifier on known EDS endpoints, never arbitrary options.
    let identity = if url.path()=="/image" && matches!(url.host_str()?, "images-eds-ssl.xboxlive.com" | "images-eds.xboxlive.com") {
        url.query_pairs().find(|(k,_)|k=="url").map(|(_,v)|v.into_owned())
          .filter(|s|!s.is_empty() && s.len()<=3072 && s.bytes().all(|c|c.is_ascii_alphanumeric() || b"._~-=".contains(&c)))
    } else {None};
    url.set_query(None);
    if let Some(key)=identity {
        // This endpoint returns HTTP 400 when Store-style sizing parameters
        // are appended. Fetch its original PNG and resize it in the decoder.
        url.query_pairs_mut().append_pair("url",&key);
    } else {
        url.query_pairs_mut().append_pair("w","256").append_pair("h","256").append_pair("format","jpg");
    }
    Some(url)
}
// Upgrade legacy catalogue URLs before validation. HTTP is never sent.
// Both covers and icons use the same host checks and public, no-redirect client.
pub fn cover_url(raw:&str) -> Option<reqwest::Url> {
    let v=raw.trim();
    if v.len()>4096 || v.contains('\\') || v.chars().any(|c|c.is_control()) {return None;}
    let mut url=if let Some(rest)=v.strip_prefix("http://") {safe(&format!("https://{rest}"))?} else {safe(v)?};
    if url.host_str()==Some("images-eds.xboxlive.com") {
        url.set_host(Some("images-eds-ssl.xboxlive.com")).ok()?;
    }
    Some(url)
}
pub fn icon_key(url:&reqwest::Url)->String{
    use sha2::{Sha256,Digest};
    format!("badge-{:x}",Sha256::digest(url.as_str().as_bytes()))
}

type Jobs = std::collections::VecDeque<(String, Option<reqwest::Url>)>;
pub struct Covers {
    wide: wide::Loader,
    queue: Arc<std::sync::Mutex<Jobs>>,
    wake: mpsc::SyncSender<()>,
    pub enabled: Arc<AtomicBool>,
    asked: HashSet<String>,
    dir: PathBuf,
    badges_start:usize,
}
impl Covers {
    pub fn start(w: &Labs, base: &Path, online: bool) -> Self {
        let dir = base.join("covers");
        let folder = dir.clone();
        let enabled = Arc::new(AtomicBool::new(online));
        let active = enabled.clone();
        let (tx, rx) = mpsc::sync_channel::<()>(1);
        let queue = Arc::new(std::sync::Mutex::new(Jobs::new()));
        let jobs = queue.clone();
        let weak = w.as_weak();
        std::thread::spawn(move || {
            let mut client = None;
            // Obsolete unstarted jobs are removed on scroll or a change of view.
            let pending = std::iter::from_fn(move || loop {
                if let Some(item) = jobs.lock().ok()?.pop_front() {
                    return Some(item);
                }
                rx.recv().ok()?;
            });
            for (id, url) in pending {
                let path = folder.join(format!("{id}.jpg"));
                let side = if id.starts_with("badge-"){88}else{256};
                let mut art = file_as_rgb(&path,side);
                if art.is_none() && active.load(Ordering::Acquire) {
                    if let Some(url) = url {
                        let agent = client.get_or_insert_with(|| {
                            reqwest::blocking::Client::builder()
                                .https_only(true)
                                .redirect(reqwest::redirect::Policy::none())
                                .timeout(Duration::from_secs(5))
                                .build()
                        });
                        if let Ok(c) = agent {
                            if let Ok(resp) = c.get(url).send().and_then(|r| r.error_for_status()) {
                                let mut bytes = Vec::new();
                                if resp.take(2097153).read_to_end(&mut bytes).is_ok()
                                    && bytes.len() <= 2097152
                                {
                                    art = decode(&bytes, side, side, true);
                                    if let Some(ref a) = art {
                                        if active.load(Ordering::Acquire) {
                                            let _ = fs::create_dir_all(&folder);
                                            let _ = a.save(&path);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                if let Some(im) = art {
                    let _ = weak.upgrade_in_event_loop(move |ui| {
                        let img = slimage(im);
                        if id.starts_with("badge-") {
                            if !ui.get_detail() || ui.get_tab()!=0 {return;}
                            let list=ui.get_badges();
                            let start=crate::sections::visible_start(&ui);
                            for i in start..(start+18).min(list.row_count()){
                                if let Some(mut item)=list.row_data(i){
                                    if item.key.as_str()==id {
                                        item.icon=img.clone();
                                        item.has_icon=true;
                                        list.set_row_data(i,item);
                                    }
                                }
                            }
                            return;
                        }
                        let list = ui.get_rows();
                        let set = |r: &mut Entry| {
                            r.art = img.clone();
                            r.has_art = true;
                        };
                        let first = (-ui.get_scroll() / 70.0).max(0.0) as usize;
                        let start = first.saturating_sub(2);
                        for i in start..(start + 22).min(list.row_count()) {
                            if let Some(mut r) = list.row_data(i) {
                                if r.id.as_str() == id {
                                    set(&mut r);
                                    list.set_row_data(i, r);
                                    break;
                                }
                            }
                        }
                        let mut hero=ui.get_hero();
                        if hero.id.as_str()==id {
                            set(&mut hero);
                            ui.set_hero(hero);
                        }
                        let mut g = ui.get_game();
                        if g.id.as_str() == id {
                            set(&mut g);
                            ui.set_game(g)
                        }
                    });
                }
            }
        });
        Self {
            wide: wide::Loader::start(w, dir.clone(), enabled.clone()),
            queue,
            wake: tx,
            enabled,
            asked: HashSet::new(),
            badges_start:0,
            dir,
        }
    }
    pub fn reset(&mut self, active: bool) {
        self.queue.lock().unwrap().clear();
        self.asked.clear();
        self.enabled.store(active, Ordering::Release)
    }
    pub fn session(&mut self, ui: &Labs, can_fetch: bool) {
        self.wide.select(ui, can_fetch && ui.get_remote() && self.enabled.load(Ordering::Acquire));
    }
    pub fn release(&mut self, id: &str) {
        self.queue.lock().unwrap().retain(|(n, _)| n != id);
        self.asked.remove(id);
    }
    pub fn badges(&mut self,ui:&Labs) {
        let list=ui.get_badges();
        let start=crate::sections::visible_start(&ui);
        let end=(start+18).min(list.row_count());
        for i in self.badges_start..(self.badges_start+18).min(list.row_count()){
            if !(start..end).contains(&i) {
                if let Some(mut item)=list.row_data(i) {
                    if item.has_icon {
                        item.has_icon=false;
                        item.icon=Image::default();
                        list.set_row_data(i,item);
                    }
                }
            }
        }
        self.badges_start=start;
        let mut jobs=self.queue.lock().unwrap();
        jobs.retain(|(key,_)| !key.starts_with("badge-"));
        if !ui.get_detail() || ui.get_tab()!=0 {return;}
        // Titles below the current screen should not delay the active game's icons.
        for i in (start..end).rev() {
            let Some(b)=list.row_data(i) else{continue};
            if b.has_icon || b.key.is_empty(){continue;}
            let Some(url)=cover_url(&b.url) else {continue};
            let key=icon_key(&url);
            if key!=b.key.as_str() || jobs.iter().any(|j|j.0==key){continue;}
            if self.enabled.load(Ordering::Acquire) {
                jobs.push_front((key,Some(url)));
            } else if self.dir.join(format!("{key}.jpg")).is_file() {
                jobs.push_front((key,None));
            }
        }
        drop(jobs);
        let _=self.wake.try_send(());
    }

    pub fn ask(&mut self, g: &Game) {
        if self.asked.contains(&g.id) || g.id.parse::<u32>().is_err() {
            return;
        }
        let url = if self.enabled.load(Ordering::Acquire) {
            g.image.as_deref().and_then(cover_url)
        } else {
            None
        };
        if url.is_none() && !self.dir.join(format!("{}.jpg", g.id)).exists() {
            return;
        }
        self.queue.lock().unwrap().push_back((g.id.clone(), url));
        self.asked.insert(g.id.clone());
        let _ = self.wake.try_send(());
    }
}
fn file_as_rgb(p: &Path, side:u32) -> Option<image::RgbImage> {
    if p.metadata().ok()?.len() > 2097152 {
        return None;
    }
    decode(&fs::read(p).ok()?, side, side, true)
}

/// Mirrors WideArtwork.SelectWide: pick the best wide hero image from a
/// displaycatalog product's LocalizedProperties.
pub fn select_wide(product: &serde_json::Value) -> Option<String> {
    let locales = product.get("LocalizedProperties")?.as_array()?;
    let priority = [
        "TitledHeroArt",
        "SuperHeroArt",
        "Hero",
        "FeaturePromotionalArt",
    ];
    // Candidates are collected first, then ordered by purpose rank and
    // descending width, exactly like the C# Where/OrderBy/ThenByDescending.
    let mut candidates: Vec<(usize, i32, String)> = Vec::new();
    for locale in locales {
        let Some(images) = locale.get("Images").and_then(|i| i.as_array()) else {
            continue;
        };
        for image in images {
            let (Some(w), Some(h)) = (
                image.get("Width").and_then(serde_json::Value::as_u64),
                image.get("Height").and_then(serde_json::Value::as_u64),
            ) else {
                continue;
            };
            // The reference uses Int32. A narrowing cast could wrap a
            // malformed dimension into a valid-looking banner size.
            let (Ok(w), Ok(h)) = (i32::try_from(w), i32::try_from(h)) else {
                continue;
            };
            if h == 0 || w < 1280 {
                continue;
            }
            let ratio = w as f64 / h as f64;
            if !(1.5..=2.3).contains(&ratio) {
                continue;
            }
            // WideArtwork.cs (lines 80-90) skips a candidate whose Uri is
            // absent, but a present JSON null is treated as the empty string
            // during ranking: it keeps its rank and width, yet normalizes to
            // nothing, so a null Uri that outranks every real URL must yield
            // None rather than fall back to the lower-priority candidate.
            let uri = match image.get("Uri") {
                Some(uri) => match uri {
                    serde_json::Value::String(s) => Some(s.as_str()),
                    serde_json::Value::Null => Some(""),
                    _ => None,
                },
                None => None,
            };
            let Some(url) = uri else {
                continue;
            };
            let purpose = image
                .get("ImagePurpose")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            let Some(rank) = priority.iter().position(|p| *p == purpose) else {
                continue;
            };
            candidates.push((rank, w, url.to_owned()));
        }
    }
    candidates.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
    normalize_wide(&candidates.first()?.2)
}

/// Mirrors WideArtwork.Normalize: https-only, protocol-relative allowed.
pub fn normalize_wide(url: &str) -> Option<String> {
    let url = url.trim();
    if url.is_empty() {
        return None;
    }
    let url = if url.starts_with("//") {
        format!("https:{url}")
    } else {
        url.to_owned()
    };
    let parsed = reqwest::Url::parse(&url).ok()?;
    (parsed.scheme() == "https").then_some(url)
}

pub fn choose_wall() -> R<(String, Image)> {
    let f = rfd::FileDialog::new()
        .add_filter("Background", &["png", "jpg", "jpeg", "webp"])
        .pick_file()
        .ok_or("")?;
    let im = file(&f, 1480, 450, true)
        .ok_or("Unsupported image. Choose a JPG, WebP or PNG up to 24 MiB.")?;
    Ok((f.to_string_lossy().to_string(), im))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_fill_and_resized_art_match_previous_pixels() {
        use image::{ImageFormat, Rgb, RgbImage, Rgba, RgbaImage};
        let rgb = RgbImage::from_fn(41, 27, |x, y| Rgb([(x * 6) as u8, (y * 9) as u8, 193]));
        let alpha = RgbaImage::from_fn(41, 27, |x, y| Rgba([53, 142, 237, (x * y) as u8]));
        for format in [ImageFormat::Jpeg, ImageFormat::Png, ImageFormat::WebP] {
            let mut out = std::io::Cursor::new(Vec::new());
            if format == ImageFormat::Jpeg {
                rgb.write_to(&mut out, format).unwrap();
            } else {
                alpha.write_to(&mut out, format).unwrap();
            }
            let bytes = out.get_ref();
            let raw = image::load_from_memory(bytes).unwrap();
            for (w, h) in [(41, 27), (41, 19), (32, 27), (96, 96)] {
                let expected = raw.resize_to_fill(w, h, image::imageops::FilterType::Triangle).into_rgb8();
                let got = decode(bytes, w, h, true).unwrap();
                assert_eq!(got.dimensions(), (w, h));
                assert_eq!(got.as_raw(), expected.as_raw());
            }
            let thumb = raw.thumbnail(41, 27).into_rgb8();
            assert_eq!(decode(bytes, 41, 27, false).unwrap().as_raw(), thumb.as_raw());
        }
        let mut too_wide = std::io::Cursor::new(Vec::new());
        RgbImage::new(8193, 1).write_to(&mut too_wide, ImageFormat::Png).unwrap();
        assert!(decode(too_wide.get_ref(), 8193, 1, true).is_none());
    }

    #[test]
    fn eds_image_request_matches_original_png_endpoint() {
        let url="https://images-eds-ssl.xboxlive.com/image?url=Z81_aaa.test";
        assert_eq!(cover_url(url).unwrap().as_str(),url);
        assert_eq!(cover_url(&format!("{url}&w=256&h=256&format=jpg")).unwrap().as_str(),url);
        assert!(cover_url("https://store-images.s-microsoft.com/image/x").unwrap().as_str().ends_with("?w=256&h=256&format=jpg"));
    }
    #[test]
    fn eds_identifiers_do_not_collapse_to_the_same_thumbnail() {
        let a=cover_url("http://images-eds.xboxlive.com/image?url=Zz.01_a&other=no").unwrap();
        let b=cover_url("https://images-eds-ssl.xboxlive.com/image?url=Zz.02_b").unwrap();
        assert_eq!(a.host_str(),Some("images-eds-ssl.xboxlive.com"));
        assert_eq!(a.scheme(),"https");
        assert!(a.as_str().contains("url=Zz.01_a") && !a.as_str().contains("other="));
        assert_ne!(icon_key(&a),icon_key(&b));
        assert_eq!(cover_url(a.as_str()).unwrap(),a);
        assert!(!cover_url("https://images-eds-ssl.xboxlive.com/image?url=http://localhost").unwrap().as_str().contains("localhost"));
    }
    #[test]
    fn old_artwork_is_upgraded_only_on_image_hosts() {
        let u=cover_url("http://store-images.s-microsoft.com/img?a=1").unwrap();
        assert_eq!(u.scheme(),"https");
        assert_eq!(u.path(),"/img");
        assert_eq!(cover_url("http://images-eds.xboxlive.com/a").unwrap().host_str(),Some("images-eds-ssl.xboxlive.com"));
        for bad in ["http://localhost/a","http://images-eds.xboxlive.com.example/abc",
            "http://someone@store-images.s-microsoft.com/x", "file:///test", "http://store-images.s-microsoft.com:8192/x"]{
            assert!(cover_url(bad).is_none());
        }
        assert_ne!(icon_key(&u),icon_key(&cover_url("//store-images.s-microsoft.com/other").unwrap()));
    }
    #[test]
    fn allowlist() {
        assert!(safe("//store-images.s-microsoft.com/image").is_some());
        for x in [
            "http://store-images.s-microsoft.com/a",
            "https://localhost/a",
            "https://a.com@store-images.s-microsoft.com/a",
            "https://images-eds.xboxlive.com.bad/a",
            "file:///etc",
        ] {
            assert!(safe(x).is_none())
        }
    }

    #[test]
    fn select_wide_prefers_purpose_then_width() {
        let product: serde_json::Value = serde_json::json!({
            "LocalizedProperties": [{
                "Images": [
                    {"Width": 1920, "Height": 1080, "Uri": "https://cdn/hero.jpg", "ImagePurpose": "Hero"},
                    {"Width": 1280, "Height": 720, "Uri": "https://cdn/titled.jpg", "ImagePurpose": "TitledHeroArt"},
                    {"Width": 1920, "Height": 1080, "Uri": "https://cdn/titled-big.jpg", "ImagePurpose": "TitledHeroArt"},
                    {"Width": 1920, "Height": 1920, "Uri": "https://cdn/square.jpg", "ImagePurpose": "TitledHeroArt"},
                    {"Width": 1920, "Height": 2560, "Uri": "https://cdn/tall.jpg", "ImagePurpose": "TitledHeroArt"},
                    {"Width": 1920, "Height": 1080, "Uri": "https://cdn/box.jpg", "ImagePurpose": "BoxArt"}
                ]
            }]
        });
        // TitledHeroArt outranks Hero; among equal-purpose candidates the
        // widest wins; BoxArt is not in the priority list.
        assert_eq!(
            select_wide(&product).as_deref(),
            Some("https://cdn/titled-big.jpg")
        );
    }
    #[test]
    fn select_wide_filters_and_fallbacks() {
        // Missing LocalizedProperties.
        assert!(select_wide(&serde_json::json!({})).is_none());
        // The winning purpose has an insecure URL even though lower ranks have HTTPS.
        let product: serde_json::Value = serde_json::json!({
            "LocalizedProperties": [{
                "Images": [
                    {"Width": 1920, "Height": 1080, "Uri": "https://cdn/sq.jpg", "ImagePurpose": "Hero"},
                    {"Width": 1920, "Height": 1080, "Uri": "https://cdn/promo.jpg", "ImagePurpose": "FeaturePromotionalArt"},
                    {"Width": 1920, "Height": 1080, "Uri": "http://cdn/insecure.jpg", "ImagePurpose": "TitledHeroArt"}
                ]
            }]
        });
        // The insecure TitledHeroArt candidate is still selected (Normalize runs
        // only on the winner), so selection returns None — matching C#.
        assert!(select_wide(&product).is_none());
        // Protocol-relative URL is normalized to https.
        let product: serde_json::Value = serde_json::json!({
            "LocalizedProperties": [{
                "Images": [
                    {"Width": 1920, "Height": 1080, "Uri": "//cdn/rel.jpg", "ImagePurpose": "Hero"}
                ]
            }]
        });
        assert_eq!(
            select_wide(&product).as_deref(),
            Some("https://cdn/rel.jpg")
        );
    }
    #[test]
    fn select_wide_tie_breaks_to_first_seen() {
        // C# OrderBy/ThenByDescending is stable, so equal rank and equal
        // width keep the first candidate encountered.
        let product: serde_json::Value = serde_json::json!({
            "LocalizedProperties": [{
                "Images": [
                    {"Width": 1920, "Height": 1080, "Uri": "https://cdn/first.jpg", "ImagePurpose": "Hero"},
                    {"Width": 1920, "Height": 1080, "Uri": "https://cdn/second.jpg", "ImagePurpose": "Hero"}
                ]
            }]
        });
        assert_eq!(
            select_wide(&product).as_deref(),
            Some("https://cdn/first.jpg")
        );
    }
    #[test]
    fn select_wide_ignores_images_missing_fields() {
        // Images without Width/Height/Uri are skipped, like the C# TryGetProperty guard.
        let product: serde_json::Value = serde_json::json!({
            "LocalizedProperties": [{
                "Images": [
                    {"Width": 1920, "Uri": "https://cdn/noheight.jpg", "ImagePurpose": "Hero"},
                    {"Height": 1080, "Uri": "https://cdn/nowidth.jpg", "ImagePurpose": "Hero"},
                    {"Width": 1920, "Height": 1080, "ImagePurpose": "Hero"},
                    {"Width": 1920, "Height": 1080, "Uri": "https://cdn/ok.jpg", "ImagePurpose": "Hero"}
                ]
            }]
        });
        assert_eq!(select_wide(&product).as_deref(), Some("https://cdn/ok.jpg"));
    }
    #[test]
    fn normalize_wide_rules() {
        assert_eq!(normalize_wide("  ").as_deref(), None);
        assert_eq!(normalize_wide("http://cdn/a.jpg").as_deref(), None);
        assert_eq!(normalize_wide("ftp://cdn/a.jpg").as_deref(), None);
        assert_eq!(normalize_wide("not a url").as_deref(), None);
        assert_eq!(
            normalize_wide("//cdn/a.jpg").as_deref(),
            Some("https://cdn/a.jpg")
        );
        assert_eq!(
            normalize_wide("https://cdn/a.jpg").as_deref(),
            Some("https://cdn/a.jpg")
        );
    }

    #[test]
    fn wide_purpose_beats_width() {
        use serde_json::json;

        // A wider image with the next purpose must lose every adjacent pair.
        let order = [
            "TitledHeroArt",
            "SuperHeroArt",
            "Hero",
            "FeaturePromotionalArt",
            "BoxArt",
        ];
        for pair in order.windows(2) {
            let product = json!({"LocalizedProperties": [{"Images": [
                {"Width": 3840, "Height": 2160, "ImagePurpose": pair[1], "Uri": "//cdn/large.jpg"},
                {"Width": 1280, "Height": 720, "ImagePurpose": pair[0], "Uri": "//cdn/chosen.jpg"}
            ]}]});
            assert_eq!(
                select_wide(&product).as_deref(),
                Some("https://cdn/chosen.jpg"),
                "{pair:?}"
            );
        }
        let unsupported = json!({"LocalizedProperties": [{"Images": [
            {"Width": 1920, "Height": 1080, "ImagePurpose": "BoxArt", "Uri": "//cdn/box.jpg"}
        ]}]});
        assert_eq!(select_wide(&unsupported), None);
    }

    #[test]
    fn wide_bounds_and_priority_across_locales() {
        use serde_json::json;

        let candidate = |w: u64, h: u64, purpose: &str, url: &str| json!({"Width": w, "Height": h, "ImagePurpose": purpose, "Uri": url});
        for (w, h, expected) in [
            (1279, 720, false),
            (1280, 720, true),
            (1499, 1000, false),
            (1500, 1000, true),
            (2300, 1000, true),
            (2301, 1000, false),
            (1920, 0, false),
            (4294969216, 1080, false),
        ] {
            let item = candidate(w, h, "FeaturePromotionalArt", "//cdn/promo.jpg");
            let product = json!({"LocalizedProperties": [{"Images": [item]}]});
            assert_eq!(
                select_wide(&product).as_deref(),
                expected.then_some("https://cdn/promo.jpg"),
                "{w} by {h}",
            );
        }

        let product = json!({"LocalizedProperties": [
            {"Images": [candidate(3840, 2160, "Hero", "//cdn/large.jpg")]},
            {"Images": [
                candidate(1920, 1080, "SuperHeroArt", "//cdn/first.jpg"),
                candidate(1920, 1080, "SuperHeroArt", "//cdn/second.jpg"),
                candidate(3840, 2160, "BoxArt", "//cdn/box.jpg"),
            ]}
        ]});
        assert_eq!(
            select_wide(&product).as_deref(),
            Some("https://cdn/first.jpg")
        );
    }
    #[test]
    fn select_wide_null_uri_wins_over_absent_uri() {
        // WideArtwork.cs lines 80-90: an absent Uri is skipped during ranking,
        // but a present JSON null is ranked as an empty string. When the best
        // candidate carries a null Uri, Normalize("") fails and the whole
        // selection is None — it must NOT fall back to a lower-priority URL.
        let null_uri: serde_json::Value = serde_json::json!({
            "LocalizedProperties": [{
                "Images": [
                    {"Width": 1920, "Height": 1080, "Uri": null, "ImagePurpose": "TitledHeroArt"},
                    {"Width": 1920, "Height": 1080, "Uri": "https://cdn/hero.jpg", "ImagePurpose": "Hero"}
                ]
            }]
        });
        assert!(select_wide(&null_uri).is_none());
        // A candidate with an absent Uri is skipped, so the valid Hero URL wins.
        let absent_uri: serde_json::Value = serde_json::json!({
            "LocalizedProperties": [{
                "Images": [
                    {"Width": 1920, "Height": 1080, "ImagePurpose": "TitledHeroArt"},
                    {"Width": 1920, "Height": 1080, "Uri": "https://cdn/hero.jpg", "ImagePurpose": "Hero"}
                ]
            }]
        });
        assert_eq!(
            select_wide(&absent_uri).as_deref(),
            Some("https://cdn/hero.jpg")
        );
    }
}
