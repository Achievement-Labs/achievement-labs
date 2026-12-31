//! Optional account artwork. No session headers, disk cache, URL logging or redirects.
use crate::{art, Labs};
use reqwest::{blocking::Client, redirect::Policy, Url};
use std::io::Read;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

const LIMIT: usize = 2 * 1024 * 1024;
pub(crate) const MAX_URL: usize = 4096;
type Pixels = image::RgbImage;

fn picture_url(raw: &str) -> Option<Url> {
    let raw = raw.trim();
    if raw.is_empty()
        || raw.len() > MAX_URL
        || raw.contains('\\')
        || raw.chars().any(char::is_control)
    {
        return None;
    }
    let mut expanded = if raw.starts_with("//") {
        format!("https:{raw}")
    } else {
        raw.to_owned()
    };
    for (key, value) in [
        ("{width}", "512"),
        ("{height}", "512"),
        ("{formatter}", ""),
        ("{ext}", "jpg"),
    ] {
        while let Some(i) = expanded.to_ascii_lowercase().find(key) {
            expanded.replace_range(i..i + key.len(), value);
        }
    }
    if expanded.contains(['{', '}']) {
        return None;
    }
    let mut url = Url::parse(&expanded).ok()?;
    if !matches!(
        url.host_str()?,
        "images-eds-ssl.xboxlive.com"
            | "images-eds.xboxlive.com"
            | "avatar-ssl.xboxlive.com"
            | "avatar.xboxlive.com"
            | "images-eds.xboxlive.com.edgesuite.net"
    ) || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || !matches!(url.scheme(), "https" | "http")
        || url.path() == "/"
    {
        return None;
    }
    // Older links from the service can be HTTP. Only ever issue an HTTPS request.
    url.set_scheme("https").ok()?;
    match url.host_str()? {
        "images-eds.xboxlive.com" => url.set_host(Some("images-eds-ssl.xboxlive.com")).ok()?,
        "avatar.xboxlive.com" => url.set_host(Some("avatar-ssl.xboxlive.com")).ok()?,
        _ => {}
    }
    url.set_fragment(None);
    Some(url)
}

fn decode(input: impl Read) -> Option<Pixels> {
    let mut bytes = Vec::new();
    input.take(LIMIT as u64 + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() > LIMIT {
        return None;
    }
    let (w, h) = image::ImageReader::new(std::io::Cursor::new(&bytes))
        .with_guessed_format()
        .ok()?
        .into_dimensions()
        .ok()?;
    if !(1..=2048).contains(&w) || !(1..=2048).contains(&h) {
        return None;
    }
    art::decode(&bytes, 128, 128, true)
}

// Some EDS /image links reject sizing options. Only discard known presentation
// options after a 400 response. Form decoding would turn literal '+' into a space.
fn eds_original(url: &Url) -> Option<Url> {
    if url.host_str()? != "images-eds-ssl.xboxlive.com" || url.path() != "/image" {
        return None;
    }
    let query = url.query()?;
    let mut identity = None;
    for pair in query.split('&') {
        match pair.split_once('=')? {
            ("url", val) if !val.is_empty() && identity.is_none() => identity = Some(pair),
            ("w" | "h" | "width" | "height" | "format" | "f", _) => {}
            _ => return None,
        }
    }
    let pair = identity?;
    if query == pair {
        return None;
    }
    let mut original = url.clone();
    original.set_query(Some(pair));
    Some(original)
}

type PictureResult = Result<Pixels, &'static str>;
const UNAVAILABLE: &str = "Gamerpic unavailable. Try again later.";
const INVALID: &str = "Couldn’t read the gamerpic image.";

fn fetch<R: Read>(
    url: Url,
    mut get: impl FnMut(&Url) -> Result<(u16, R), &'static str>,
) -> PictureResult {
    let (mut code, mut body) = get(&url)?;
    if code == 400 {
        if let Some(original) = eds_original(&url) {
            drop(body);
            (code, body) = get(&original)?;
        }
    }
    match code {
        200 => decode(body).ok_or(INVALID),
        400 | 403 | 404 | 410 => Err("Xbox didn’t return a gamerpic for this link."),
        _ => Err(UNAVAILABLE),
    }
}

fn download(url: Url) -> PictureResult {
    if cfg!(test) || std::env::var_os("LABS_OFFLINE_CHECK").is_some() {
        return Err(UNAVAILABLE);
    }
    let client = Client::builder()
        .https_only(true)
        .user_agent(concat!("AchievementLabs/", env!("CARGO_PKG_VERSION")))
        .redirect(Policy::none())
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(7))
        .build()
        .map_err(|_| UNAVAILABLE)?;
    fetch(url, |target| {
        let reply = client
            .get(target.clone())
            .send()
            .map_err(|_| "Couldn’t reach the gamerpic service.")?;
        if reply
            .content_length()
            .is_some_and(|size| size > LIMIT as u64)
        {
            return Err("Gamerpic exceeds the 2 MB download limit.");
        }
        Ok((reply.status().as_u16(), reply))
    })
}

#[derive(Default)]
pub(crate) struct Picture {
    url: Option<Url>,
    job: Option<Receiver<PictureResult>>,
}

impl Picture {
    fn hide(&mut self, u: &Labs) {
        // Detach the prior receiver. An old account's late reply has no route to the new UI.
        self.job = None;
        u.set_picture_error("".into());
        u.set_picture_pending(false);
        u.set_picture_ready(false);
        u.set_gamerpic(Default::default());
    }
    pub(crate) fn clear(&mut self, u: &Labs) {
        self.hide(u);
        self.url = None;
    }
    pub(crate) fn replace(&mut self, u: &Labs, raw: &str, offline: bool) {
        self.clear(u);
        self.refresh(u, raw, offline);
    }
    pub(crate) fn refresh(&mut self, u: &Labs, raw: &str, offline: bool) {
        let previous = self.url.take();
        self.url = picture_url(raw);
        // Only a refresh of the very same verified picture may keep prior pixels.
        if self.url.is_none() || previous != self.url || !u.get_signed() || u.get_private_mode() {
            self.hide(u);
        }
        self.start(u, offline);
    }
    pub(crate) fn privacy_changed(&mut self, u: &Labs, offline: bool) {
        self.hide(u);
        self.start(u, offline);
    }
    fn start(&mut self, u: &Labs, offline: bool) {
        self.job = None;
        u.set_picture_pending(false);
        u.set_picture_error("".into());
        if u.get_private_mode()
            || !u.get_signed()
            || offline
            || cfg!(test)
            || std::env::var_os("LABS_OFFLINE_CHECK").is_some()
        {
            return;
        }
        let Some(url) = self.url.clone() else {
            u.set_picture_error("Xbox didn’t provide a usable gamerpic link.".into());
            return;
        };
        self.spawn(u, url, download);
    }
    fn spawn(
        &mut self,
        u: &Labs,
        url: Url,
        load: impl FnOnce(Url) -> PictureResult + Send + 'static,
    ) {
        let (tx, rx) = mpsc::channel();
        if std::thread::Builder::new()
            .name("profile-art".into())
            .spawn(move || {
                let _ = tx.send(load(url));
            })
            .is_ok()
        {
            self.job = Some(rx);
            u.set_picture_pending(true);
        } else {
            u.set_picture_error(UNAVAILABLE.into());
        }
    }
    pub(crate) fn poll(&mut self, u: &Labs) {
        if !u.get_signed() {
            self.clear(u);
            return;
        }
        if u.get_private_mode() {
            self.hide(u);
            return;
        }
        let Some(job) = self.job.as_ref() else {
            u.set_picture_pending(false);
            return;
        };
        let pixels = match job.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Disconnected) => Err(UNAVAILABLE),
            Err(TryRecvError::Empty) => return,
        };
        self.job = None;
        u.set_picture_pending(false);
        match pixels {
            Ok(im) => {
                u.set_picture_error("".into());
                u.set_gamerpic(art::slimage(im));
                u.set_picture_ready(true);
            }
            Err(reason) => u.set_picture_error(reason.into()),
        }
    }
}

// Exercise the same decode, UI polling, privacy and stale-reply paths using generated pixels.
pub(crate) fn mock_views(u: &Labs, screen: fn(&Labs, &str), app: &std::cell::RefCell<crate::App>) {
    assert!(std::env::var_os("LABS_OFFLINE_CHECK").is_some());
    assert!(!u.get_signed());
    let saved = (
        u.get_profile_name(),
        u.get_profile_points(),
        u.get_xbox_label(),
        u.get_private_mode(),
    );
    let mut data = std::io::Cursor::new(Vec::new());
    let badge = Pixels::from_fn(160, 160, |x, y| {
        let dx = x as i32 - 80;
        let dy = y as i32 - 80;
        let c = if (dx + 16).pow(2) + (dy + 8).pow(2) < 900
            && (dx + 4).pow(2) + (dy + 17).pow(2) > 760
        {
            [255, 201, 84]
        } else if (dx - 25).abs() * 2 + (dy + 18).abs() < 18 || (dx - 8).abs() + (dy + 40).abs() < 7
        {
            [255, 252, 205]
        } else if dy > 40 - dx.abs() / 2 {
            [27, 95, 134]
        } else {
            [59 + (y / 4) as u8, 49, 164 + (x / 5) as u8]
        };
        image::Rgb(c)
    });
    badge.write_to(&mut data, image::ImageFormat::Png).unwrap();
    let frame = decode(data.get_ref().as_slice()).unwrap();
    u.set_signed(true);
    u.set_private_mode(false);
    crate::sync::set_profile(u, "Sample Explorer", "12345");
    // Pass an opaque link through the same parser, worker, decoder and UI callback
    // as a real profile. Only the HTTP response is supplied locally.
    let expected = format!(
        "https://images-eds-ssl.xboxlive.com/image?url={}+%2B%3D&format=png",
        "a9_A-".repeat(90)
    );
    let raw = crate::xbox::profile_picture(&serde_json::json!({"settings":[
        {"id":"GameDisplayPicRaw","value":expected}
    ]}));
    let previous_status = u.get_status();
    u.set_status("Syncing sample library".into());
    let wait = || {
        let start = std::time::Instant::now();
        while u.get_picture_pending() {
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(5));
            u.invoke_tool("gamerpic-tick".into());
        }
        assert_eq!(u.get_status().as_str(), "Syncing sample library");
    };
    {
        let pic = &mut app.borrow_mut().hub.picture;
        pic.replace(u, &raw, true);
        assert!(!u.get_picture_pending() && !u.get_picture_ready());
        let url = pic.url.clone().unwrap();
        assert_eq!(url.as_str(), expected);
        pic.spawn(u, url, |url| fetch(url, |_| Ok((404, &b""[..]))));
    }
    wait();
    assert!(!u.get_show_picture() && !u.get_picture_error().is_empty());
    assert!(!u.get_picture_error().contains("http"));
    screen(u, "Gamerpic retry.png");
    {
        let pic = &mut app.borrow_mut().hub.picture;
        pic.refresh(u, &raw, true);
        let url = pic.url.clone().unwrap();
        pic.spawn(u, url, move |url| {
            fetch(url, |requested| {
                assert_eq!(requested.as_str(), expected);
                Ok((200, std::io::Cursor::new(data.get_ref().clone())))
            })
        });
    }
    wait();
    assert!(u.get_picture_error().is_empty());
    u.set_status(previous_status);
    assert!(u.get_show_picture());
    screen(u, "Gamerpic.png");
    u.set_tools_open(true);
    screen(u, "Gamerpic tools.png");
    u.set_tools_open(false);
    let page = u.get_page();
    let tab = u.get_settings_tab();
    u.set_settings_tab(0);
    u.set_page(5);
    screen(u, "Gamerpic settings.png");
    u.set_page(page);
    u.set_settings_tab(tab);
    let mut pic = std::mem::take(&mut app.borrow_mut().hub.picture);
    pic.refresh(u, &raw, true);
    assert!(u.get_show_picture());
    let (tx, rx) = mpsc::channel();
    pic.job = Some(rx);
    tx.send(Err(UNAVAILABLE)).unwrap();
    pic.poll(u);
    assert!(u.get_show_picture() && !u.get_picture_error().is_empty());
    u.set_private_mode(true);
    assert!(!u.get_show_picture());
    pic.privacy_changed(u, true);
    assert!(!u.get_picture_ready());
    screen(u, "Gamerpic private.png");
    u.set_private_mode(false);
    let (old_tx, old_rx) = mpsc::channel();
    pic.job = Some(old_rx);
    pic.replace(
        u,
        "https://images-eds-ssl.xboxlive.com/image?url=other",
        true,
    );
    assert!(old_tx.send(Ok(frame.clone())).is_err());
    let (pending, rx) = mpsc::channel();
    pic.job = Some(rx);
    u.set_signed(false);
    pic.clear(u);
    assert!(pending.send(Ok(frame)).is_err());
    pic.poll(u);
    assert!(pic.url.is_none() && !u.get_show_picture() && !u.get_picture_pending());
    u.set_profile_name(saved.0);
    u.set_profile_points(saved.1);
    u.set_xbox_label(saved.2);
    u.set_private_mode(saved.3);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn supports_xbox_templates_and_preserves_opaque_queries() {
        let url=picture_url(" //images-eds-ssl.xboxlive.com/image?url=x%2By%3D&w={Width}&h={HEIGHT}&f={ext}{formatter} ").unwrap();
        assert_eq!(
            url.as_str(),
            "https://images-eds-ssl.xboxlive.com/image?url=x%2By%3D&w=512&h=512&f=jpg"
        );
        assert_eq!(
            picture_url("http://avatar.xboxlive.com/avatar/sample/avatarpic-l.png#x")
                .unwrap()
                .as_str(),
            "https://avatar-ssl.xboxlive.com/avatar/sample/avatarpic-l.png"
        );
        assert_eq!(download(url).unwrap_err(), UNAVAILABLE);
    }
    #[test]
    fn eds_retry_preserves_raw_identity() {
        let base = format!(
            "https://images-eds-ssl.xboxlive.com/image?url={}+%2B%3D",
            "XY-_".repeat(123)
        );
        let full = format!("{base}&w=256&h=256&format=png");
        let mut bytes = std::io::Cursor::new(Vec::new());
        Pixels::new(192, 192)
            .write_to(&mut bytes, image::ImageFormat::Png)
            .unwrap();
        let mut calls = vec![];
        let got = fetch(picture_url(&full).unwrap(), |next| {
            calls.push(next.as_str().to_owned());
            Ok((
                if calls.len() == 1 { 400 } else { 200 },
                bytes.get_ref().as_slice(),
            ))
        })
        .unwrap();
        assert_eq!(calls, [full, base.clone()]);
        assert_eq!(got.dimensions(), (128, 128));
        for extra in ["", "&custom=keep", "&url=second", "&width=512&sig=keep"] {
            assert!(eds_original(&picture_url(&format!("{base}{extra}")).unwrap()).is_none());
        }
    }
    #[test]
    fn image_failures_are_bounded_and_do_not_leak_links() {
        let url =
            picture_url("https://images-eds-ssl.xboxlive.com/image?url=opaque&h=128").unwrap();
        for code in [200, 302, 400, 403, 404, 429, 503] {
            let mut attempts = 0;
            let reason = fetch(url.clone(), |_| {
                attempts += 1;
                Ok((code, &b"not an image"[..]))
            })
            .unwrap_err();
            assert_eq!(attempts, if code == 400 { 2 } else { 1 });
            assert!(!reason.contains("opaque"));
        }
    }
    #[test]
    fn rejects_other_hosts_credentials_and_unsafe_links() {
        for raw in [
            "",
            "file:///tmp/x",
            "https://images-eds-ssl.xboxlive.com.evil.example/a",
            "https://images-eds-ssl.xboxlive.com@other.example/a",
            "https://user@avatar-ssl.xboxlive.com/a",
            "https://avatar-ssl.xboxlive.com:432/a",
            "//127.0.0.1/pic",
            "https://images-eds-ssl.xboxlive.com/{unknown}",
        ] {
            assert!(picture_url(raw).is_none(), "{raw}");
        }
    }
    #[test]
    fn crop_to_square_and_reject_corruption_and_oversize() {
        let mut cursor = std::io::Cursor::new(Vec::new());
        Pixels::new(280, 140)
            .write_to(&mut cursor, image::ImageFormat::Png)
            .unwrap();
        assert_eq!(
            decode(cursor.get_ref().as_slice()).unwrap().dimensions(),
            (128, 128)
        );
        let mut bytes = cursor.into_inner();
        bytes.resize(LIMIT + 1, 0);
        assert!(decode(bytes.as_slice()).is_none());
        assert!(decode(b"not an image".as_slice()).is_none());
        let mut wide = std::io::Cursor::new(Vec::new());
        Pixels::new(2049, 10)
            .write_to(&mut wide, image::ImageFormat::Png)
            .unwrap();
        assert!(decode(wide.get_ref().as_slice()).is_none());
    }
}
