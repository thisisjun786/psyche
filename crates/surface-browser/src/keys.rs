// SPDX-License-Identifier: AGPL-3.0-only
use psys_surface::{Button, Modifier};
use serde_json::{Value, json};

const NAMED: &[(&str, u32)] = &[
    ("Backspace", 8),
    ("Tab", 9),
    ("Enter", 13),
    ("Escape", 27),
    ("PageUp", 33),
    ("PageDown", 34),
    ("End", 35),
    ("Home", 36),
    ("ArrowLeft", 37),
    ("ArrowUp", 38),
    ("ArrowRight", 39),
    ("ArrowDown", 40),
    ("Insert", 45),
    ("Delete", 46),
    ("F1", 112),
    ("F2", 113),
    ("F3", 114),
    ("F4", 115),
    ("F5", 116),
    ("F6", 117),
    ("F7", 118),
    ("F8", 119),
    ("F9", 120),
    ("F10", 121),
    ("F11", 122),
    ("F12", 123),
];

/// Keys that carry two signs, as on a US keyboard, with their name and number.
const SIGNS: &[(char, char, &str, u32)] = &[
    ('1', '!', "Digit1", 49),
    ('2', '@', "Digit2", 50),
    ('3', '#', "Digit3", 51),
    ('4', '$', "Digit4", 52),
    ('5', '%', "Digit5", 53),
    ('6', '^', "Digit6", 54),
    ('7', '&', "Digit7", 55),
    ('8', '*', "Digit8", 56),
    ('9', '(', "Digit9", 57),
    ('0', ')', "Digit0", 48),
    (';', ':', "Semicolon", 186),
    ('=', '+', "Equal", 187),
    (',', '<', "Comma", 188),
    ('-', '_', "Minus", 189),
    ('.', '>', "Period", 190),
    ('/', '?', "Slash", 191),
    ('`', '~', "Backquote", 192),
    ('[', '{', "BracketLeft", 219),
    ('\\', '|', "Backslash", 220),
    (']', '}', "BracketRight", 221),
    ('\'', '"', "Quote", 222),
];

/// The two events of one key press, or `None` for a key nobody knows.
pub fn press(key: &str, with: &[Modifier]) -> Option<[Value; 2]> {
    let held = modifiers(with);
    let shift = with.contains(&Modifier::Shift);
    let (key, code, number, text) =
        if let Some((name, number)) = NAMED.iter().find(|(name, _)| *name == key) {
            let text = if *name == "Enter" { "\r" } else { "" };
            (key.to_owned(), key.to_owned(), *number, text.to_owned())
        } else {
            let mut all = if key == "Space" { " " } else { key }.chars();
            let one = all.next().filter(|one| !one.is_control())?;
            if all.next().is_some() {
                return None;
            }
            let upper = one.to_ascii_uppercase();
            let sign = SIGNS
                .iter()
                .find(|(plain, shifted, ..)| one == *plain || one == *shifted);
            let (shifted, code, number) = match (upper, sign) {
                (' ', _) => (one, "Space".into(), 32),
                ('A'..='Z', _) => (upper, format!("Key{upper}"), upper.into()),
                (_, Some((_, shifted, code, number))) => (*shifted, (*code).into(), *number),
                _ => (one, String::new(), 0),
            };
            let one = if shift { shifted } else { one };
            (one.to_string(), code, number, one.to_string())
        };
    // With these held a key is a command and types nothing.
    let command = with.iter().any(|held| *held != Modifier::Shift);
    let mut down = json!({
        "type": "rawKeyDown", "key": key, "code": code, "modifiers": held,
        "windowsVirtualKeyCode": number, "nativeVirtualKeyCode": number,
    });
    let mut up = down.clone();
    up["type"] = "keyUp".into();
    if !command && !text.is_empty() {
        down["type"] = "keyDown".into();
        down["text"] = text.into();
    }
    Some([down, up])
}

fn modifiers(with: &[Modifier]) -> u32 {
    with.iter().fold(0, |held, modifier| {
        held | match modifier {
            Modifier::Alt => 1,
            Modifier::Control => 2,
            Modifier::Meta => 4,
            Modifier::Shift => 8,
        }
    })
}

/// Its name and its bit in the set of buttons that are down.
pub const fn button(button: Button) -> (&'static str, u32) {
    match button {
        Button::Left => ("left", 1),
        Button::Right => ("right", 2),
        Button::Middle => ("middle", 4),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_types_unless_it_is_a_command() {
        let [down, up] = press("a", &[Modifier::Shift]).unwrap();
        assert_eq!(
            (&down["text"], &down["code"]),
            (&json!("A"), &json!("KeyA"))
        );
        assert_eq!(up["type"], "keyUp");
        let [down, _] = press("a", &[Modifier::Control]).unwrap();
        assert_eq!(
            (&down["type"], &down["text"]),
            (&json!("rawKeyDown"), &Value::Null)
        );
        for (key, with, types) in [
            ("1", &[Modifier::Shift][..], "!"),
            ("!", &[Modifier::Shift], "!"),
            ("!", &[], "!"),
            ("1", &[], "1"),
        ] {
            let [down, _] = press(key, with).unwrap();
            assert_eq!(
                (&down["text"], &down["code"]),
                (&json!(types), &json!("Digit1"))
            );
        }
        assert_eq!(press("Enter", &[]).unwrap()[0]["text"], "\r");
        assert_eq!(press("가", &[]).unwrap()[0]["text"], "가");
        assert!(press("Entr", &[]).is_none());
        assert!(press("", &[]).is_none());
    }
}
