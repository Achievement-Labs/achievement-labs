//! Inline editor only. All persistence, queue locks and scheduling stay in the planner.
use super::*;

const LIMIT: i32 = 24 * 3600;
const INVALID: &str = "Enter 0–1440 minutes or HH:MM:SS, up to 24 hours.";

fn seconds(input: &str) -> R<i32> {
    let v = input.trim().trim_end_matches(" min");
    let digits = |s: &str| -> R<i32> {
        if s.is_empty() || !s.bytes().all(|c| c.is_ascii_digit()) {
            return Err(INVALID.into());
        }
        s.parse::<i32>()
            .ok()
            .filter(|n| *n <= 1440)
            .ok_or_else(|| INVALID.into())
    };
    let n = if v.contains(':') {
        let mut parts = v.split(':');
        let h = digits(parts.next().unwrap_or_default())?;
        let m = digits(parts.next().unwrap_or_default())?;
        let s = digits(parts.next().unwrap_or("0"))?;
        if parts.next().is_some() || m > 59 || s > 59 {
            return Err(INVALID.into());
        }
        h * 3600 + m * 60 + s
    } else if let Some((whole, fraction)) = v.split_once(['.', ',']) {
        let mins = if whole.is_empty() { 0 } else { digits(whole)? };
        if fraction.len() > 2 {
            return Err(INVALID.into());
        }
        let hundredths = digits(fraction)? * if fraction.len() == 1 { 10 } else { 1 };
        mins * 60 + (hundredths * 60 + 50) / 100
    } else {
        digits(v)? * 60
    };
    if n > LIMIT {
        return Err(INVALID.into());
    }
    Ok(n)
}

fn clock(n: i32) -> String {
    format!("{:02}:{:02}:{:02}", n / 3600, n / 60 % 60, n % 60)
}
fn display(n: i32) -> SharedString {
    match n % 60 {
        0 => format!("{}", n / 60),
        30 => format!("{}.5", n / 60),
        _ => clock(n),
    }
    .into()
}

fn commit(app: &mut App, u: &Labs, key: &str, text: &str, step: i32, all: bool) -> R<SharedString> {
    let n = (seconds(text)? + step.signum() * 30).clamp(0, LIMIT);
    if u.get_planning() || u.get_building() || u.get_selecting() {
        return Err("Stop auto unlock and open the queue before changing delays.".into());
    }
    app.session_cmd(u, "edit", key)?;
    u.set_delay_text(clock(n).into());
    if let Err(e) = app.session_cmd(u, if all { "bulk" } else { "apply" }, "") {
        let _ = app.session_cmd(u, "cancel-edit", "");
        return Err(e);
    }
    if all {
        button_msg(u, "Delay applied to the entire queue.");
    }
    Ok(display(n))
}

// Save before a toolbar action, even when the button does not take keyboard focus.
pub(super) fn flush(app: &mut App, u: &Labs) -> R<()> {
    let key = u.get_inline_delay_key();
    if key.is_empty() {
        return Ok(());
    }
    u.set_inline_delay_key("".into());
    commit(app, u, &key, &u.get_inline_delay_text(), 0, false).map(|_| ())
}

pub(super) fn bind(u: &Labs, app: &Rc<RefCell<App>>) {
    u.on_delay_number(|value| seconds(&value).map(display).unwrap_or(value));
    let state = app.clone();
    let weak = u.as_weak();
    u.on_set_delay(move |key, text, step, all| {
        let Some(ui) = weak.upgrade() else {
            return SharedString::default();
        };
        let Ok(mut app) = state.try_borrow_mut() else {
            return SharedString::default();
        };
        if ui.get_inline_delay_key() == key {
            ui.set_inline_delay_key("".into());
        }
        match commit(&mut app, &ui, &key, &text, step, all) {
            Ok(value) => value,
            Err(e) => {
                button_msg(&ui, e);
                SharedString::default()
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inline_delay_click_type_wheel_bulk_and_reload() {
        use slint::{
            platform::{Key, PointerEventButton, WindowEvent},
            LogicalPosition, LogicalSize,
        };
        let (mut a, u, win) = crate::connect_ui_tests::stats_test_app();
        let id = u.get_game().id.to_string();
        u.set_page(6);
        u.set_signed(true);
        u.set_history_ready(true);
        a.hub.reports.insert(
            (id.clone(), 0),
            [
                "Guide",
                "Explorer",
                "Observer",
                "Pioneer",
                "Journey",
                "Traveller",
                "North",
            ]
            .iter()
            .map(|&name| (name.into(), "10 G".into(), "Locked".into()))
            .collect(),
        );
        a.hub.awards.insert(
            id.clone(),
            (1..=7)
                .map(|i| xbox::AwardInfo {
                    id: i.to_string(),
                    points: 10,
                    reward: "10 G".into(),
                    ..Default::default()
                })
                .collect(),
        );
        a.init_controls(&u).unwrap();
        a.session_view(&u);
        for op in ["build", "all"] {
            a.session_cmd(&u, op, "").unwrap();
        }
        assert_eq!(u.get_plan_rows().row_count(), 7);
        let app = Rc::new(RefCell::new(a));
        bind(&u, &app);
        let row = |i| u.get_plan_rows().row_data(i).unwrap().delay.to_string();
        let click = |x, y| {
            let position = LogicalPosition::new(x, y);
            let button = PointerEventButton::Left;
            u.window()
                .dispatch_event(WindowEvent::PointerPressed { position, button });
            u.window()
                .dispatch_event(WindowEvent::PointerReleased { position, button });
        };
        let key = |text: SharedString| {
            u.window()
                .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            u.window().dispatch_event(WindowEvent::KeyReleased { text });
        };
        let enter = || key(Key::Return.into());
        let type_in = |text: &str| {
            for c in text.chars() {
                key(c.to_string().into());
            }
        };
        u.show().unwrap();
        for (w, h, y) in [(1080usize, 685usize, 578.), (1440, 900, 636.)] {
            let x = w as f32 - 297.;
            u.window().set_size(LogicalSize::new(w as f32, h as f32));
            let draw = |tag: &str| {
                slint::platform::update_timers_and_animations();
                win.request_redraw();
                let mut pixels = vec![slint::Rgb8Pixel::default(); w * h];
                win.draw_if_needed(|renderer| {
                    renderer.render(&mut pixels, w);
                });
                if !tag.is_empty() && std::env::var("LABS_OFFLINE_CHECK").as_deref() == Ok("1") {
                    let data: Vec<_> = pixels.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
                    image::save_buffer(
                        std::env::temp_dir().join(format!("delay-{tag}-{w}.png")),
                        &data,
                        w as u32,
                        h as u32,
                        image::ColorType::Rgb8,
                    )
                    .unwrap();
                }
            };
            let wheel = |amount| {
                u.window().dispatch_event(WindowEvent::PointerScrolled {
                    position: LogicalPosition::new(x, y),
                    delta_x: 0.,
                    delta_y: amount,
                })
            };
            draw("before");
            let second = row(1);
            wheel(60.);
            draw("");
            assert_eq!(row(0), "00:15:30", "up at {w}");
            wheel(-60.);
            draw("");
            assert_eq!(row(0), "15 min", "down at {w}");
            click(x, y);
            draw("focused");
            assert!(!u.get_editing());
            type_in("2.5");
            draw("typed");
            assert_eq!(u.get_inline_delay_text(), "2.5", "typed at {w}");
            enter();
            draw("");
            assert_eq!(row(0), "00:02:30");
            assert_eq!(row(1), second);
            app.borrow_mut().session_cmd(&u, "reload", "").unwrap();
            draw("");
            assert_eq!(row(0), "00:02:30");
            wheel(60.);
            draw("");
            assert_eq!(row(0), "3 min");
            if w == 1440 {
                click(x, y);
                draw("");
                key(Key::Escape.into());
                type_in("4.5");
                click(x, y + 60.);
                draw("");
                assert_eq!(row(0), "00:04:30", "changing rows saves the previous field");
                assert_eq!(row(1), second);
                type_in("5.5");
                assert_eq!(
                    u.get_inline_delay_text(),
                    "5.5",
                    "second row receives input after first saves"
                );
                assert_eq!(
                    u.get_inline_delay_key(),
                    u.get_plan_rows().row_data(1).unwrap().key
                );
                enter();
                draw("");
                assert_eq!(row(1), "00:05:30");
                assert_eq!(row(0), "00:04:30");
            }
            click(x, y);
            draw("");
            key(Key::Escape.into());
            type_in("00:02:13");
            enter();
            draw("");
            assert_eq!(row(0), "00:02:13");
            click(x, y);
            draw("");
            key(Key::Escape.into());
            type_in("25:00:00");
            enter();
            draw("");
            assert_eq!(row(0), "00:02:13");
            click(x, y);
            draw("");
            key(Key::Escape.into());
            type_in("99");
            key(Key::Escape.into());
            draw("");
            assert_eq!(row(0), "00:02:13");
            click(x, y);
            draw("");
            key(Key::Escape.into());
            type_in("15");
            draw("");
            click(x + 60., y);
            draw("saved");
            assert!((0..7).all(|i| row(i) == "15 min"), "bulk at {w}");
            for (input, delta, expected) in [
                ("1440", 60., "1440 min"),
                ("0", -60., "00:00:00"),
                ("15", 0., "15 min"),
            ] {
                click(x, y);
                draw("");
                key(Key::Escape.into());
                type_in(input);
                assert_eq!(
                    u.get_inline_delay_text().as_str(),
                    input,
                    "boundary input at {w}"
                );
                flush(&mut app.borrow_mut(), &u).unwrap();
                draw("");
                assert_eq!(row(0), expected, "toolbar commit at {w}");
                if delta != 0. {
                    wheel(delta);
                    draw("");
                }
                assert_eq!(row(0), expected, "wheel at {w}");
            }
            app.borrow_mut().session_cmd(&u, "run", "").unwrap();
            draw("");
            wheel(60.);
            draw("");
            assert_eq!(row(0), "15 min");
            app.borrow_mut().session_cmd(&u, "halt", "").unwrap();
            assert!(!u.get_editing());
        }
        u.hide().unwrap();
    }
    #[test]
    fn inline_delay_preserves_seconds_and_half_minutes() {
        for n in 0..=LIMIT {
            assert_eq!(seconds(&display(n)).unwrap(), n);
        }
        for (v, n) in [
            ("0", 0),
            ("15 min", 900),
            (".5", 30),
            ("1.5", 90),
            ("2,25", 135),
            ("01:04", 3840),
            ("24:00:00", 86400),
            ("00:02:13", 133),
        ] {
            assert_eq!(seconds(v).unwrap(), n);
        }
        for v in [
            "",
            "-1",
            "1.999",
            "1441",
            "1440.1",
            "12:60",
            "24:00:01",
            "x",
            "NaN",
            "-0.1",
            "99999999999999",
            "1::2",
            "0:0:0:0",
        ] {
            assert!(seconds(v).is_err(), "{v}");
        }
    }
}
