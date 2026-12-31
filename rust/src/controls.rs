//! Preferences, read-only diagnostics and local notifications.
use super::*;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};
use windows_sys::Win32::{
    System::SystemInformation::GetLocalTime,
    UI::{Shell::*, WindowsAndMessaging::*},
};
static OPTIONS: &[(&str, &str, bool)] = &[
    ("fail", "Notify on failure", true),
    ("stop-read", "Pause auto unlock on failure", true),
    ("stop-session", "Stop auto unlock if tracking ends", true),
    ("complete", "Notify on auto unlock completion", true),
    ("windows", "Windows notifications", true),
    ("due", "Notify when an achievement unlocks", true),
    ("earned", "Notify on verified progress", true),
    ("interrupted", "Notify on unexpected session loss", true),
    ("retry", "Retry temporary read errors twice", true),
    ("remember", "Remember window size and position", true),
    ("max", "Always open maximised", false),
    ("mint", "Mint accent", true),
    ("privacy", "Privacy mode", false),
    ("launch", "Launch Xbox app at startup", false),
    ("english", "Force English", true),
    (
        "persist",
        "Keep game artwork across pages and launches",
        true,
    ),
    ("oled", "Pure black OLED mode", false),
    ("quick-all", "Show Add all remaining in Achievements", true),
    (
        "auto-track",
        "Track selected game when viewing achievements",
        false,
    ),
    ("daily", "Check local catalogues daily", true),
    ("quiet", "Start Xbox minimised when supported", false),
    ("dlc-online", "Download daily", false),
];
pub fn stamp(after: u64) -> String {
    let mut time = Default::default();
    unsafe {
        GetLocalTime(&mut time);
    }
    let sec = time.wHour as u64 * 3600 + time.wMinute as u64 * 60 + time.wSecond as u64 + after;
    let suffix = if sec >= 86400 {
        format!(" +{}d", sec / 86400)
    } else {
        String::new()
    };
    format!(
        "{:02}:{:02}:{:02}{suffix}",
        sec / 3600 % 24,
        sec / 60 % 60,
        sec % 60
    )
}
fn wide<const N: usize>(s: &str) -> [u16; N] {
    let mut out = [0u16; N];
    for (i, c) in s.encode_utf16().take(N - 1).enumerate() {
        out[i] = c;
    }
    if (0xd800..=0xdbff).contains(&out[N - 2]) {
        out[N - 2] = 0;
    }
    out
}
#[derive(Default)]
struct Tray {
    handle: isize,
}
impl Tray {
    fn remove(&mut self) {
        if self.handle == 0 {
            return;
        }
        let data = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.handle as _,
            uID: 93,
            ..Default::default()
        };
        unsafe {
            Shell_NotifyIconW(NIM_DELETE, &data);
        }
        self.handle = 0;
    }
    fn notify(&mut self, u: &Labs, name: &str, body: &str) -> bool {
        let win = u.window().window_handle();
        let Ok(RawWindowHandle::Win32(w)) = win.window_handle().map(|h| h.as_raw()) else {
            return false;
        };
        let hwnd = w.hwnd.get();
        if self.handle != hwnd {
            self.remove();
        }
        let mut data = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd as _,
            uID: 93,
            hIcon: unsafe { LoadIconW(std::ptr::null_mut(), IDI_INFORMATION) },
            uFlags: NIF_ICON | NIF_TIP,
            szTip: wide("Achievement Labs"),
            ..Default::default()
        };
        unsafe {
            if self.handle == 0 {
                if Shell_NotifyIconW(NIM_ADD, &data) == 0 {
                    return false;
                }
                self.handle = hwnd;
            }
            data.uFlags = NIF_INFO;
            data.szInfoTitle = wide(name);
            data.szInfo = wide(body);
            data.dwInfoFlags = NIIF_INFO;
            if Shell_NotifyIconW(NIM_MODIFY, &data) == 0 {
                self.remove();
                return false;
            }
        }
        true
    }
}
impl Drop for Tray {
    fn drop(&mut self) {
        self.remove();
    }
}
#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
struct Look {
    mode: i32,
    alpha: f32,
    blur: f32,
    glass: String,
    icon: String,
    highlight: String,
}
impl Default for Look {
    fn default() -> Self {
        Self {
            mode: 0,
            alpha: 35.,
            blur: 30.,
            glass: "#111E27".into(),
            icon: "#70C98A".into(),
            highlight: "#183A27".into(),
        }
    }
}
fn colour(code: &str, alpha: bool) -> R<Color> {
    let s = code
        .trim()
        .strip_prefix('#')
        .ok_or("Colours must start with #.")?;
    if !(s.len() == 6 || (alpha && s.len() == 8)) || !s.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err("Use #RRGGBB or #AARRGGBB for completion colours.".into());
    }
    let hex = u32::from_str_radix(s, 16).map_err(err)?;
    Ok(Color::from_argb_encoded(if s.len() == 6 {
        hex | 0xff000000
    } else {
        hex
    }))
}
#[derive(Default)]
pub struct Controls {
    flags: HashMap<String, bool>,
    look: Look,
    log: Vec<Fact>,
    until: Option<Instant>,
    tray: Tray,
    last_wall: String,
    next_check: Option<Instant>,
    groups: Option<std::sync::mpsc::Receiver<R<catalogue::dlc::Groups>>>,
}
impl Controls {
    pub fn on(&self, k: &str) -> bool {
        self.flags
            .get(k)
            .copied()
            .unwrap_or_else(|| OPTIONS.iter().any(|v| v.0 == k && v.2))
    }
    pub fn alert(&mut self, u: &Labs, name: &str, body: &str, qa: bool) {
        let body = if self.on("privacy") {
            "Open Achievement Labs to view this update."
        } else {
            body
        };
        let desktop = !qa && self.on("windows");
        let ok = desktop && self.tray.notify(u, name, body);
        let suffix = if desktop && !ok {
            " · In-app only"
        } else {
            ""
        };
        self.log.insert(
            0,
            Fact {
                title: name.into(),
                subtitle: body.into(),
                value: stamp(0).into(),
            },
        );
        self.log.truncate(80);
        u.set_notices(model(self.log.clone()));
        u.set_notice(format!("{name}   ·   {body}{suffix}").into());
        self.until = Some(Instant::now() + Duration::from_secs(7));
    }
    pub fn expire_notice(&mut self, u: &Labs, now: Instant) {
        if self.until.is_some_and(|t| t <= now) {
            self.until = None;
            u.set_notice("".into());
        }
    }
    pub fn download_groups(&mut self,u:&Labs)->R<String>{
        if self.groups.is_some(){return Err("DLC refresh is already running.".into())}
        if cfg!(test) || std::env::var_os("LABS_OFFLINE_CHECK").is_some(){return Err("DLC downloads are off in offline mode.".into())}
        let (tx,rx)=std::sync::mpsc::channel();
        std::thread::Builder::new().name("dlc-metadata".into()).spawn(move||{let _=tx.send(catalogue::dlc::get());}).map_err(err)?;
        self.groups=Some(rx);
        u.set_dlc_check("Fetching both public catalogs…".into());
        Ok("Checking public DLC and hub metadata…".into())
    }
    pub fn expire(&mut self, u: &Labs, now: Instant) {
        if let Some(rx)=self.groups.as_ref(){
            let result=match rx.try_recv(){
                Ok(res)=>Some(res),
                Err(std::sync::mpsc::TryRecvError::Disconnected)=>Some(Err("DLC update stopped.".into())),
                Err(_)=>None,
            };
            if let Some(result)=result{
                self.groups=None;
                let msg=result.map(catalogue::dlc::apply).unwrap_or_else(|e|format!("Previous data kept. {e}"));
                u.set_dlc_check(msg.into());
            }
        }
        self.expire_notice(u, now);
        if (self.on("daily") || self.on("dlc-online")) && self.next_check.is_none_or(|t| t <= now) {
            u.set_catalogue_count(support::summary().into());
            #[cfg(not(test))]
            u.set_dlc_check(
                catalogue::refresh()
                    .unwrap_or_else(|_| "Using bundled DLC groups. Local cache unavailable.".into())
                    .into(),
            );
            self.next_check = Some(now + Duration::from_secs(86400));
            if self.on("dlc-online") && catalogue::dlc::due(){let _=self.download_groups(u);}
        }
    }
    pub fn clear_log(&mut self, u: &Labs) {
        self.log.clear();
        u.set_notices(model(vec![]));
        u.set_notice("".into());
    }
    fn switches(&self, u: &Labs) {
        u.set_switches(model(
            OPTIONS
                .iter()
                .map(|(k, label, _)| SwitchRow {
                    key: (*k).into(),
                    label: (*label).into(),
                    checked: self.on(k),
                })
                .collect(),
        ));
        u.set_private_mode(self.on("privacy"));
        u.set_mint(self.on("mint"));
        u.set_oled(self.on("oled"));
        u.set_keep_art(self.on("persist"));
        xbox::language(self.on("english"));
    }
}

impl App {
    pub fn init_controls(&mut self, u: &Labs) -> R<()> {
        let db = &self.db;
        self.controls.flags =
            serde_json::from_str(&db.get("pref", "queue-switches-v1")).unwrap_or_default();
        let mut look: Look =
            serde_json::from_str(&db.get("pref", "queue-look-v1")).unwrap_or_else(|_| {
                let mut l = Look::default();
                if !db.get("pref", "wall").is_empty() {
                    l.mode = 1;
                }
                if !db.get("pref", "completion-hex").is_empty() {
                    l.icon = db.get("pref", "completion-hex");
                }
                l
            });
        if colour(&look.glass, false).is_err() {
            look.glass = "#111E27".into();
        }
        self.controls.switches(u);
        if colour(&look.icon, true).is_err() {
            look.icon = Look::default().icon;
        }
        if colour(&look.highlight, true).is_err() {
            look.highlight = Look::default().highlight;
        }
        self.controls.last_wall = db.get("pref", "planner-wall");
        u.set_events_dir(db.get("pref", "reference-folder").into());
        u.set_catalogue_count(support::summary().into());
        self.apply_look(u, look)?;
        if !self.qa {
            self.controls.expire(u, Instant::now());
            if self.controls.on("remember") {
                if let Ok((x, y, w, h)) = serde_json::from_str::<(i32, i32, u32, u32)>(
                    &self.db.get("pref", "queue-geometry"),
                ) {
                    let (vx, vy, vw, vh) = unsafe {
                        (
                            GetSystemMetrics(SM_XVIRTUALSCREEN),
                            GetSystemMetrics(SM_YVIRTUALSCREEN),
                            GetSystemMetrics(SM_CXVIRTUALSCREEN),
                            GetSystemMetrics(SM_CYVIRTUALSCREEN),
                        )
                    };
                    if w >= 840
                        && h >= 500
                        && w <= vw.max(0) as u32
                        && h <= vh.max(0) as u32
                        && x >= vx
                        && y >= vy
                        && x < vx + vw - 128
                        && y < vy + vh - 80
                    {
                        u.window().set_size(slint::PhysicalSize::new(w, h));
                        u.window().set_position(slint::PhysicalPosition::new(x, y));
                    }
                }
            }
            if self.controls.on("max") {
                u.window().set_maximized(true);
            }
            if self.controls.on("launch") {
                if self.controls.on("quiet") {
                    let name: Vec<u16> =
                        r"shell:AppsFolder\Microsoft.GamingApp_8wekyb3d8bbwe!Microsoft.Xbox.App"
                            .encode_utf16()
                            .chain([0])
                            .collect();
                    let result = unsafe {
                        ShellExecuteW(
                            std::ptr::null_mut(),
                            std::ptr::null(),
                            name.as_ptr(),
                            std::ptr::null(),
                            std::ptr::null(),
                            SW_SHOWMINNOACTIVE,
                        )
                    };
                    if (result as isize) <= 32 {
                        button_msg(u, "Xbox could not start minimised. Open it from Start.");
                    }
                } else if let Err(e) = library_link::launch("open-xbox") {
                    button_msg(u, e);
                }
            }
        }
        Ok(())
    }
    pub fn save_geometry(&self, u: &Labs) {
        if self.qa
            || !self.controls.on("remember")
            || u.window().is_maximized()
            || u.window().is_minimized()
        {
            return;
        }
        let pos = u.window().position();
        let size = u.window().size();
        if let Ok(s) = serde_json::to_string(&(pos.x, pos.y, size.width, size.height)) {
            let _ = self.db.set("pref", "queue-geometry", &s);
        }
    }
    fn apply_look(&mut self, u: &Labs, mut l: Look) -> R<()> {
        let glass = colour(&l.glass, false)?;
        let icon = colour(&l.icon, true)?;
        let highlight = colour(&l.highlight, true)?;
        l.mode = l.mode.clamp(0, 2);
        l.alpha = l.alpha.clamp(0., 85.);
        l.blur = l.blur.clamp(0., 80.);
        u.set_glass(glass);
        self.panel_style(u);
        u.set_glass_input(l.glass.as_str().into());
        u.set_glass_amount(l.alpha);
        u.set_blur_amount(l.blur);
        u.set_wall_mode(l.mode);
        u.set_icon_input(l.icon.as_str().into());
        u.set_highlight_input(l.highlight.as_str().into());
        u.set_completion_colour(icon);
        u.set_completion_tint(highlight);
        self.controls.look = l;
        self.frost(u);
        Ok(())
    }
    pub fn frost(&mut self, u: &Labs) {
        if u.get_oled() || u.get_wall_mode() == 2 {
            u.set_has_frost(false);
            return;
        }
        let g = u.get_game();
        let mut src = if u.get_wall_mode() == 1 {
            u.get_backdrop()
        } else if g.has_art {
            g.art
        } else {
            u.get_hero().art
        };
        if u.get_wall_mode() == 0 && u.get_keep_art() {
            let id = g.id.as_str();
            if !id.is_empty()
                && id.bytes().all(|c| c.is_ascii_digit())
                && g.has_art
                && self.controls.last_wall != id
            {
                self.controls.last_wall = id.into();
                if !self.qa {
                    let _ = self.db.set("pref", "planner-wall", id);
                }
            } else if id.is_empty()
                && !self.controls.last_wall.is_empty()
                && self.controls.last_wall.bytes().all(|c| c.is_ascii_digit())
            {
                if let Some(im) = art::file(
                    &self
                        .root
                        .join("covers")
                        .join(format!("{}.jpg", self.controls.last_wall)),
                    320,
                    320,
                    true,
                ) {
                    src = im;
                }
            }
        }
        let Some(b) = src.to_rgb8() else {
            u.set_has_frost(false);
            return;
        };
        let Some(rgb) = image::RgbImage::from_raw(b.width(), b.height(), b.as_bytes().to_vec())
        else {
            return;
        };
        if rgb.width() == 0 || rgb.height() == 0 {
            u.set_has_frost(false);
            return;
        }
        let mut thumb = image::imageops::thumbnail(&rgb, 520, 380);
        if u.get_blur_amount() >= 1. {
            thumb = image::imageops::blur(&thumb, (u.get_blur_amount() / 8.).max(0.35));
        }
        u.set_frost(art::slimage(thumb));
        u.set_has_frost(true)
    }
    fn store_controls(&mut self, u: &Labs) -> R<()> {
        let mut look = self.controls.look.clone();
        look.alpha = u.get_glass_amount();
        look.blur = u.get_blur_amount();
        look.mode = u.get_wall_mode();
        look.glass = u.get_glass_input().trim().to_owned();
        look.icon = u.get_icon_input().trim().to_owned();
        look.highlight = u.get_highlight_input().trim().to_owned();
        self.apply_look(u, look)?;
        self.db.set(
            "pref",
            "queue-look-v1",
            &serde_json::to_string(&self.controls.look).map_err(err)?,
        )?;
        self.db.set(
            "pref",
            "queue-switches-v1",
            &serde_json::to_string(&self.controls.flags).map_err(err)?,
        )?;
        self.save_geometry(u);
        Ok(())
    }
    pub fn configure(&mut self, u: &Labs, op: &str, key: &str) -> R<String> {
        match op {
            "methods" => return export(self.hub.unlock_methods.session_export()?, "achievement-unlock-methods.json"),
            "toggle" => {
                if !OPTIONS.iter().any(|r| r.0 == key) {
                    return Err("Unknown setting".into());
                }
                let mut next = self.controls.flags.clone();
                next.insert(key.into(), !self.controls.on(key));
                self.db.set(
                    "pref",
                    "queue-switches-v1",
                    &serde_json::to_string(&next).map_err(err)?,
                )?;
                self.controls.flags = next;
                self.controls.switches(u);
                if key=="dlc-online" || key=="daily" {self.controls.next_check=None;}
                self.panel_style(u);
                if key == "privacy" {
                    self.controls.clear_log(u);
                    self.hub.picture.privacy_changed(u, self.qa || self.mock);
                }
                if key == "windows" && !self.controls.on("windows") {
                    self.controls.tray.remove();
                }
                if key == "oled" || key == "persist" {
                    self.frost(u);
                }
                if key == "retry" && !self.controls.on("retry") {
                    self.cancel_retries();
                }
            }
            "save" => {
                self.store_controls(u)?;
                return Ok("Settings saved.".into());
            }
            "preview" => {
                u.set_glass(colour(&u.get_glass_input(), false)?);
                self.panel_style(u);
                self.frost(u);
            }
            "reset-colours" => {
                u.set_icon_input("#70C98A".into());
                u.set_highlight_input("#183A27".into());
                self.store_controls(u)?;
            }
            "reset-look" => {
                let mut l = Look::default();
                l.icon = u.get_icon_input().to_string();
                l.highlight = u.get_highlight_input().to_string();
                self.controls.flags.insert("oled".into(), false);
                self.controls.flags.insert("persist".into(), true);
                self.controls.switches(u);
                self.apply_look(u, l)?;
                self.store_controls(u)?;
            }
            "test" => {
                self.controls.alert(
                    u,
                    "Achievement Labs",
                    "Notification test. Your reminders are ready.",
                    self.qa,
                );
            }
            "log-clear" => self.controls.clear_log(u),
            "log-export" => {
                return export(
                    json!({"notices":self.controls.log.iter().map(|r|json!({"time":r.value.as_str(),"event":r.title.as_str()})).collect::<Vec<_>>()}),
                    "session-diagnostics.json",
                );
            }
            "read-profile" => return self.tools(u, "profile"),
            "event-token-refresh" => return self.acquire_event_token_cmd(u, true),
            "event-token-save" => return self.save_event_token_cmd(u),
            "event-token-remove" => return self.clear_event_token_cmd(u),
            "choose-wall" => {
                self.action(u, "wall")?;
                u.set_wall_mode(1);
                self.store_controls(u)?;
            }
            _ => return self.catalogue_command(u, op),
        }
        Ok(String::new())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn colours_and_native_strings_are_bounded() {
        assert!(colour("#80ABCDEF", true).is_ok());
        assert!(colour("#12345", false).is_err());
        assert!(colour("#00000000", false).is_err());
        assert_eq!(wide::<4>("abcdef"), [97, 98, 99, 0]);
        assert_eq!(wide::<3>("a🦉")[1], 0);
    }
}
