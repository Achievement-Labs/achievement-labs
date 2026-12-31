use super::*;
use std::ptr::null_mut;
use std::sync::mpsc::{channel, Sender};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::{
    Input::KeyboardAndMouse::{
        RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
    },
    WindowsAndMessaging::{
        GetMessageW, PeekMessageW, PostThreadMessageW, MSG, PM_NOREMOVE, WM_HOTKEY, WM_QUIT,
    },
};
pub struct ToggleKey {
    id: u32,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl Drop for ToggleKey {
    fn drop(&mut self) {
        if unsafe { PostThreadMessageW(self.id, WM_QUIT, 0, 0) } != 0 {
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        }
    }
}
fn run_hotkey(weak: slint::Weak<Labs>, ready: Sender<u32>) {
    // Windows delivers only the registered chord. No keyboard hook or key polling.
    unsafe {
        let mut msg: MSG = std::mem::zeroed();
        let _ = PeekMessageW(&mut msg, null_mut(), 0, 0, PM_NOREMOVE);
        if RegisterHotKey(
            null_mut(),
            1,
            MOD_CONTROL | MOD_ALT | MOD_NOREPEAT,
            b'L' as u32,
        ) == 0
        {
            let _ = ready.send(0);
            return;
        }
        if ready.send(GetCurrentThreadId()).is_ok() {
            while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                if msg.message == WM_HOTKEY && msg.wParam == 1 {
                    if weak
                        .upgrade_in_event_loop(|ui| ui.invoke_desk("overlay".into(), "".into()))
                        .is_err()
                    {
                        break;
                    }
                }
            }
        }
        UnregisterHotKey(null_mut(), 1);
    }
}
impl ToggleKey {
    pub fn start(u: &Labs) -> R<Self> {
        let (tx, rx) = channel();
        let weak = u.as_weak();
        let thread = std::thread::Builder::new()
            .name("overlay-hotkey".into())
            .spawn(move || run_hotkey(weak, tx))
            .map_err(err)?;
        let id = rx.recv().unwrap_or(0);
        if id == 0 {
            return Err("Ctrl + Alt + L is unavailable. Use the overlay button instead.".into());
        }
        Ok(Self {
            id,
            thread: Some(thread),
        })
    }
}
impl App {
    pub fn enable_key(&mut self, u: &Labs, on: bool) -> R<()> {
        if on && self.desk.key.is_none() {
            self.desk.key = Some(ToggleKey::start(u)?);
        }
        if !on {
            self.desk.key = None
        }
        u.set_key_on(self.desk.key.is_some());
        Ok(())
    }
    pub fn toggle_panel(&mut self, u: &Labs) -> R<()> {
        if let Some(panel) = &self.desk.overlay {
            if panel.window().is_visible() {
                return panel.hide().map_err(err);
            }
        } else {
            let panel = Companion::new().map_err(err)?;
            let main = u.as_weak();
            panel.on_choose(move |id| {
                if let Some(ui) = main.upgrade() {
                    ui.invoke_desk("overlay-select".into(), id);
                }
            });
            let main = u.as_weak();
            panel.on_toggle(move |id| {
                if let Some(ui) = main.upgrade() {
                    ui.invoke_desk("overlay-goal".into(), id);
                }
            });
            let main = u.as_weak();
            panel.on_return_main(move || {
                if let Some(ui) = main.upgrade() {
                    let _ = ui.show();
                    ui.invoke_desk("overlay-open".into(), "".into());
                }
            });
            self.desk.overlay = Some(panel);
        }
        self.panel_style(u);
        self.update_panel();
        let panel = self.desk.overlay.as_ref().unwrap();
        panel.show().map_err(err)?;
        if self.mock {
            let frame = panel.window().take_snapshot().map_err(err)?;
            image::save_buffer(
                "Overlay.png",
                frame.as_bytes(),
                frame.width(),
                frame.height(),
                image::ColorType::Rgba8,
            )
            .map_err(err)?;
        }
        Ok(())
    }
    pub fn panel_style(&self,u:&Labs){
        if let Some(panel)=self.desk.overlay.as_ref(){
            panel.set_oled(u.get_oled());
            panel.set_glass(u.get_glass());
            panel.set_mint(u.get_mint());
            panel.set_shade(u.get_glass_amount());
        }
    }
    pub fn update_panel(&mut self) {
        let Some(panel) = &self.desk.overlay else {
            return;
        };
        let tracked = hub::tracker(&self.db);
        if !tracked.iter().any(|(id, _)| id == &self.desk.focus) {
            self.desk.focus = tracked
                .first()
                .map(|(id, _)| id.clone())
                .unwrap_or_default();
        }
        let selected = &self.desk.focus;
        let mut labels = vec![];
        for (id, name) in &tracked {
            let g = self.lib.iter().find(|g| g.id == *id);
            let progress = g
                .filter(|g| g.percent() >= 0)
                .map(|g| format!("{} / {}", g.completed, g.total))
                .unwrap_or_else(|| "—".into());
            labels.push(super::desk::line(name, progress, id, ""));
        }
        panel.set_tracks(model(labels));
        panel.set_focus_id(selected.as_str().into());
        panel.set_goals(model(super::desk::goal_rows(&self.db, selected)));
        panel.set_banner(self.desk.session_label(&self.lib).into());
    }
}
