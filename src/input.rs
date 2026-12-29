//! The terminal's keys and pointer as a page hears them: the parameters of
//! DevTools' `Input.dispatchKeyEvent` and `Input.dispatchMouseEvent`.

use nsh_core::{keymap::Modifiers, prelude::*};
use serde_json::{Value, json};

/// How far one line of the wheel scrolls a page, in CSS pixels.
const WHEEL_LINE: f32 = 40.0;

/// A key as the browser takes it: the DOM's `key` and `code`, the virtual
/// key number pages still read (`keyCode`), and the text typed.
struct Named {
    key: String,
    code: String,
    number: u32,
    text: Option<String>,
}

/// The parameters of the press of `key` and of its release; `None` for a key
/// a page has no use for (a modifier alone). A terminal reports no release of
/// a key that types text, so each press is a whole one.
pub(crate) fn key(key: &str, modifiers: Modifiers, repeat: bool) -> Option<[Value; 2]> {
    let named = named(key)?;
    // A plain terminal sends `A` without saying that Shift is held.
    let modifiers = Modifiers {
        shift: modifiers.shift || is_shifted(key),
        ..modifiers
    };
    // Control, Alt and Command type nothing.
    let text = named
        .text
        .filter(|_| !(modifiers.ctrl || modifiers.alt || modifiers.cmd));
    let mut down = json!({
        "type": if text.is_some() { "keyDown" } else { "rawKeyDown" },
        "key": named.key,
        "code": named.code,
        "windowsVirtualKeyCode": named.number,
        "nativeVirtualKeyCode": named.number,
        "modifiers": bits(modifiers),
        "autoRepeat": repeat,
    });
    let mut up = down.clone();
    up["type"] = "keyUp".into();
    if let Some(text) = text {
        down["text"] = text.into();
    }
    // A Mac edits with Command, which only the system's menus turn into
    // editing: named here for the page.
    if cfg!(target_os = "macos")
        && modifiers.cmd
        && let Some(command) = match key {
            "a" => Some("selectAll"),
            "z" if modifiers.shift => Some("redo"),
            "z" => Some("undo"),
            _ => None,
        }
    {
        down["commands"] = json!([command]);
    }
    Some([down, up])
}

/// The held modifiers as the protocol counts them.
fn bits(modifiers: Modifiers) -> u32 {
    u32::from(modifiers.alt)
        | u32::from(modifiers.ctrl) << 1
        | u32::from(modifiers.cmd) << 2
        | u32::from(modifiers.shift) << 3
}

/// The key of a US keyboard that types `typed`, and whether with Shift. A
/// character of another layout has only itself.
fn base(typed: char) -> (char, bool) {
    const SHIFTED: &str = "~!@#$%^&*()_+{}|:\"<>?";
    const PLAIN: &str = "`1234567890-=[]\\;',./";
    if typed.is_ascii_uppercase() {
        return (typed.to_ascii_lowercase(), true);
    }
    match SHIFTED.chars().position(|c| c == typed) {
        Some(at) => (PLAIN.chars().nth(at).unwrap_or(typed), true),
        None => (typed, false),
    }
}

fn single(key: &str) -> Option<char> {
    let mut chars = key.chars();
    chars.next().filter(|_| chars.next().is_none())
}

fn is_shifted(key: &str) -> bool {
    single(key).is_some_and(|typed| base(typed).1)
}

fn named(key: &str) -> Option<Named> {
    if let Some(typed) = single(key) {
        if typed.is_control() {
            return None;
        }
        let (code, number) = match base(typed).0 {
            key @ 'a'..='z' => {
                let upper = key.to_ascii_uppercase();
                (format!("Key{upper}"), upper as u32)
            }
            key @ '0'..='9' => (format!("Digit{key}"), key as u32),
            key => {
                let (code, number) = match key {
                    ' ' => ("Space", 32),
                    ';' => ("Semicolon", 186),
                    '=' => ("Equal", 187),
                    ',' => ("Comma", 188),
                    '-' => ("Minus", 189),
                    '.' => ("Period", 190),
                    '/' => ("Slash", 191),
                    '`' => ("Backquote", 192),
                    '[' => ("BracketLeft", 219),
                    '\\' => ("Backslash", 220),
                    ']' => ("BracketRight", 221),
                    '\'' => ("Quote", 222),
                    _ => ("", 0),
                };
                (code.to_owned(), number)
            }
        };
        return Some(Named {
            key: typed.to_string(),
            code,
            number,
            text: Some(typed.to_string()),
        });
    }
    let number = match key {
        "Backspace" => 8,
        "Tab" => 9,
        "Enter" => 13,
        "Escape" => 27,
        "PageUp" => 33,
        "PageDown" => 34,
        "End" => 35,
        "Home" => 36,
        "ArrowLeft" => 37,
        "ArrowUp" => 38,
        "ArrowRight" => 39,
        "ArrowDown" => 40,
        "Insert" => 45,
        "Delete" => 46,
        _ => {
            let number: u32 = key.strip_prefix('F')?.parse().ok()?;
            (1..=24).contains(&number).then_some(111 + number)?
        }
    };
    Some(Named {
        key: key.to_owned(),
        code: key.to_owned(),
        number,
        text: (key == "Enter").then(|| "\r".to_owned()),
    })
}

/// What the pointer does over a page.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Pointer {
    Down(MouseButton, u32),
    Up(MouseButton, u32),
    /// Moved, with this button held.
    Move(Option<MouseButton>),
    Wheel(WheelDelta),
}

/// The parameters of `action` at `at`, in the page's CSS pixels: the points
/// of its view.
pub(crate) fn pointer(at: Point<Points>, modifiers: Modifiers, action: Pointer) -> Value {
    let name = |button| match button {
        MouseButton::Left => ("left", 1),
        MouseButton::Right => ("right", 2),
        MouseButton::Middle => ("middle", 4),
        _ => ("none", 0),
    };
    let mut params = json!({
        "x": at.x.0,
        "y": at.y.0,
        "modifiers": bits(modifiers),
        "button": "none",
        "buttons": 0,
    });
    let kind = match action {
        Pointer::Down(button, clicks) => {
            params["button"] = name(button).0.into();
            params["buttons"] = name(button).1.into();
            params["clickCount"] = clicks.max(1).into();
            "mousePressed"
        }
        Pointer::Up(button, clicks) => {
            params["button"] = name(button).0.into();
            params["clickCount"] = clicks.max(1).into();
            "mouseReleased"
        }
        Pointer::Move(held) => {
            if let Some(button) = held {
                params["button"] = name(button).0.into();
                params["buttons"] = name(button).1.into();
            }
            "mouseMoved"
        }
        Pointer::Wheel(delta) => {
            let by = delta.points(Points(WHEEL_LINE));
            params["deltaX"] = by.x.0.into();
            params["deltaY"] = by.y.0.into();
            "mouseWheel"
        }
    };
    params["type"] = kind.into();
    params
}

#[cfg(test)]
mod tests {
    use super::*;

    fn held(ctrl: bool, shift: bool) -> Modifiers {
        Modifiers {
            ctrl,
            shift,
            ..Default::default()
        }
    }

    fn down(name: &str, modifiers: Modifiers) -> Value {
        key(name, modifiers, false).unwrap()[0].clone()
    }

    #[test]
    fn keys_have_the_names_pages_know() {
        let a = down("A", held(false, false));
        assert_eq!(a["key"], "A");
        assert_eq!(a["code"], "KeyA");
        assert_eq!(a["windowsVirtualKeyCode"], 65);
        assert_eq!(a["text"], "A");
        assert_eq!(a["modifiers"], 8, "Shift, though the terminal did not say");
        let question = down("?", held(false, true));
        assert_eq!(question["key"], "?");
        assert_eq!(question["code"], "Slash");
        assert_eq!(down("é", held(false, false))["text"], "é");
        assert_eq!(down(" ", held(false, false))["code"], "Space");
        assert_eq!(down("F5", held(false, false))["windowsVirtualKeyCode"], 116);
        assert_eq!(down("ArrowLeft", held(false, false))["type"], "rawKeyDown");
        assert!(key("Shift", held(false, true), false).is_none());
    }

    #[test]
    fn enter_is_typed_and_released() {
        let [down, up] = key("Enter", held(false, false), true).unwrap();
        assert_eq!(down["type"], "keyDown");
        assert_eq!(down["text"], "\r");
        assert_eq!(down["autoRepeat"], true);
        assert_eq!(up["type"], "keyUp");
        assert_eq!(up["text"], Value::Null);
    }

    #[test]
    fn a_shortcut_types_nothing() {
        let select = down("a", held(true, false));
        assert_eq!(select["type"], "rawKeyDown");
        assert_eq!(select["text"], Value::Null);
        assert_eq!(select["modifiers"], 2);
    }

    #[test]
    fn the_pointer_goes_over_in_css_pixels() {
        let at = Point::new(Points(12.0), Points(40.0));
        let press = pointer(at, held(true, false), Pointer::Down(MouseButton::Left, 2));
        assert_eq!(press["type"], "mousePressed");
        assert_eq!((&press["x"], &press["y"]), (&json!(12.0), &json!(40.0)));
        assert_eq!(
            (&press["button"], &press["buttons"]),
            (&json!("left"), &json!(1))
        );
        assert_eq!(
            (&press["clickCount"], &press["modifiers"]),
            (&json!(2), &json!(2))
        );
        let release = pointer(at, held(false, false), Pointer::Up(MouseButton::Right, 0));
        assert_eq!(release["type"], "mouseReleased");
        assert_eq!(
            (&release["button"], &release["buttons"]),
            (&json!("right"), &json!(0))
        );
        assert_eq!(release["clickCount"], 1);
        let drag = pointer(
            at,
            held(false, false),
            Pointer::Move(Some(MouseButton::Left)),
        );
        assert_eq!(
            (&drag["type"], &drag["buttons"]),
            (&json!("mouseMoved"), &json!(1))
        );
        let lines = WheelDelta::Lines(Point::new(0.0, 3.0));
        let wheel = pointer(at, held(false, false), Pointer::Wheel(lines));
        assert_eq!(wheel["type"], "mouseWheel");
        assert_eq!(wheel["deltaY"], 120.0);
    }
}
