// SPDX-License-Identifier: AGPL-3.0-only
//! What a key means, whatever the terminal or the input method made of it.
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// The modifiers that make a key a command instead of text.
const COMMAND: KeyModifiers = KeyModifiers::CONTROL
    .union(KeyModifiers::ALT)
    .union(KeyModifiers::SUPER)
    .union(KeyModifiers::HYPER)
    .union(KeyModifiers::META);

/// Where a cursor goes, or how far a deletion reaches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Left,
    Right,
    Up,
    Down,
    WordLeft,
    WordRight,
    LineStart,
    LineEnd,
}

/// A change to a text field, the same in the composer and in a refusal reason.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edit {
    Type(char),
    NewLine,
    Move { to: Step, select: bool },
    Delete(Step),
    SelectAll,
    Undo,
}

/// The Latin key under a letter of the two-set Korean layout. An active input
/// method sends the letter even while a modifier is held.
fn latin(c: char) -> Option<char> {
    Some(match c {
        'ㅂ' => 'q',
        'ㅈ' => 'w',
        'ㄷ' => 'e',
        'ㄱ' => 'r',
        'ㅅ' => 't',
        'ㅛ' => 'y',
        'ㅕ' => 'u',
        'ㅑ' => 'i',
        'ㅐ' => 'o',
        'ㅔ' => 'p',
        'ㅁ' => 'a',
        'ㄴ' => 's',
        'ㅇ' => 'd',
        'ㄹ' => 'f',
        'ㅎ' => 'g',
        'ㅗ' => 'h',
        'ㅓ' => 'j',
        'ㅏ' => 'k',
        'ㅣ' => 'l',
        'ㅋ' => 'z',
        'ㅌ' => 'x',
        'ㅊ' => 'c',
        'ㅍ' => 'v',
        'ㅠ' => 'b',
        'ㅜ' => 'n',
        'ㅡ' => 'm',
        'ㅃ' => 'Q',
        'ㅉ' => 'W',
        'ㄸ' => 'E',
        'ㄲ' => 'R',
        'ㅆ' => 'T',
        'ㅒ' => 'O',
        'ㅖ' => 'P',
        _ => return None,
    })
}

/// One form for the same key from every terminal. `None` is a key that types and
/// commands nothing, which only some terminals report.
pub fn normalize(mut key: KeyEvent) -> Option<KeyEvent> {
    use KeyCode::*;
    match key.code {
        CapsLock | ScrollLock | NumLock | PrintScreen | Pause | Menu | KeypadBegin | Media(_)
        | Modifier(_) | Null => return None,
        Char(c) if key.modifiers.intersects(COMMAND) => {
            let c = latin(c).unwrap_or(c);
            // Shift arrives as a modifier, as a capital letter or as both.
            if c.is_ascii_uppercase() {
                key.modifiers |= KeyModifiers::SHIFT;
            }
            key.code = Char(c.to_ascii_lowercase());
        }
        _ => (),
    }
    Some(key)
}

/// The character a key types. A shortcut nobody knows types nothing.
pub fn text(key: KeyEvent) -> Option<char> {
    match key.code {
        KeyCode::Char(c) if !key.modifiers.intersects(COMMAND) => Some(c),
        _ => None,
    }
}

/// The edit a key asks for. Ghostty and others already turn Cmd+Left, Cmd+Right
/// and Cmd+Backspace into Ctrl+A, Ctrl+E and Ctrl+U, and Option with an arrow into
/// Alt+B and Alt+F, so those keep the meaning they have in a shell.
pub fn edit(key: KeyEvent) -> Option<Edit> {
    use KeyCode::*;
    const PLAIN: KeyModifiers = KeyModifiers::NONE;
    const CTRL: KeyModifiers = KeyModifiers::CONTROL;
    const ALT: KeyModifiers = KeyModifiers::ALT;
    const CMD: KeyModifiers = KeyModifiers::SUPER;
    if let Some(c) = text(key) {
        return Some(Edit::Type(c));
    }
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);
    let to = match (key.code, key.modifiers.difference(KeyModifiers::SHIFT)) {
        (Enter, PLAIN) if shift => return Some(Edit::NewLine),
        (Enter, ALT) | (Char('j'), CTRL) => return Some(Edit::NewLine),
        (Char('a'), CMD) => return Some(Edit::SelectAll),
        // A terminal without the newer protocol sends Ctrl+_ as Ctrl+7.
        (Char('z'), CTRL | CMD) if !shift => return Some(Edit::Undo),
        (Char('_' | '-' | '7'), CTRL) => return Some(Edit::Undo),
        (Backspace, PLAIN) => return Some(Edit::Delete(Step::Left)),
        (Delete, PLAIN) => return Some(Edit::Delete(Step::Right)),
        (Backspace, ALT | CTRL) | (Char('w'), CTRL) => {
            return Some(Edit::Delete(Step::WordLeft));
        }
        (Delete, ALT | CTRL) | (Char('d'), ALT) => return Some(Edit::Delete(Step::WordRight)),
        (Backspace, CMD) | (Char('u'), CTRL) => return Some(Edit::Delete(Step::LineStart)),
        (Delete, CMD) | (Char('k'), CTRL) => return Some(Edit::Delete(Step::LineEnd)),
        (Left, PLAIN) => Step::Left,
        (Right, PLAIN) => Step::Right,
        (Up, PLAIN) => Step::Up,
        (Down, PLAIN) => Step::Down,
        (Left, ALT | CTRL) | (Char('b'), ALT) => Step::WordLeft,
        (Right, ALT | CTRL) | (Char('f'), ALT) => Step::WordRight,
        (Left, CMD) | (Home, _) | (Char('a'), CTRL) => Step::LineStart,
        (Right, CMD) | (End, _) | (Char('e'), CTRL) => Step::LineEnd,
        _ => return None,
    };
    Some(Edit::Move { to, select: shift })
}

#[cfg(test)]
mod tests {
    use super::*;
    use KeyCode::*;

    const CTRL: KeyModifiers = KeyModifiers::CONTROL;
    const ALT: KeyModifiers = KeyModifiers::ALT;
    const CMD: KeyModifiers = KeyModifiers::SUPER;
    const SHIFT: KeyModifiers = KeyModifiers::SHIFT;

    fn press(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        normalize(KeyEvent::new(code, modifiers)).unwrap()
    }

    #[test]
    fn a_shortcut_works_while_the_korean_input_method_is_on() {
        assert_eq!(press(Char('ㅊ'), CTRL), press(Char('c'), CTRL));
        assert_eq!(press(Char('ㅋ'), CMD), press(Char('z'), CMD));
        assert_eq!(press(Char('ㅠ'), ALT), press(Char('b'), ALT));
        assert_eq!(press(Char('ㅃ'), CTRL), press(Char('q'), CTRL | SHIFT));
        let (mut from, mut to) = (Vec::new(), Vec::new());
        for c in '\u{3131}'..='\u{3163}' {
            if let Some(key) = latin(c) {
                from.push(c);
                to.push(key);
            }
        }
        to.sort_unstable();
        assert_eq!(
            to.iter().collect::<String>(),
            "EOPQRTWabcdefghijklmnopqrstuvwxyz"
        );
        // Without a modifier they are text.
        for c in from {
            assert_eq!(press(Char(c), KeyModifiers::NONE).code, Char(c));
            assert_eq!(edit(press(Char(c), SHIFT)), Some(Edit::Type(c)));
        }
    }

    #[test]
    fn a_shortcut_never_types_its_letter() {
        for modifiers in [CTRL, ALT, CMD, KeyModifiers::META, CMD | SHIFT] {
            for c in ('a'..='z').chain(['ㅋ', 'Z', '한']) {
                let key = press(Char(c), modifiers);
                assert_eq!(text(key), None);
                assert!(!matches!(edit(key), Some(Edit::Type(_))), "{key:?}");
            }
        }
        // Redo is another key. It must not undo.
        assert_eq!(edit(press(Char('Z'), CMD)), None);
        assert_eq!(edit(press(Char('z'), CTRL | SHIFT)), None);
    }

    #[test]
    fn the_forms_a_terminal_can_send_mean_the_same_edit() {
        let go = |to, select| Some(Edit::Move { to, select });
        for (forms, expected) in [
            (
                vec![(Char('a'), CTRL), (Left, CMD)],
                go(Step::LineStart, false),
            ),
            (
                vec![(Char('e'), CTRL), (Right, CMD)],
                go(Step::LineEnd, false),
            ),
            (
                vec![(Char('b'), ALT), (Left, ALT)],
                go(Step::WordLeft, false),
            ),
            (
                vec![(Char('f'), ALT), (Right, ALT)],
                go(Step::WordRight, false),
            ),
            (vec![(Left, ALT | SHIFT)], go(Step::WordLeft, true)),
            (
                vec![(Left, CMD | SHIFT), (Home, SHIFT)],
                go(Step::LineStart, true),
            ),
            (vec![(Up, SHIFT)], go(Step::Up, true)),
            (
                vec![(Char('u'), CTRL), (Backspace, CMD)],
                Some(Edit::Delete(Step::LineStart)),
            ),
            (
                vec![(Char('w'), CTRL), (Backspace, ALT)],
                Some(Edit::Delete(Step::WordLeft)),
            ),
            (
                vec![(Char('d'), ALT), (Delete, ALT)],
                Some(Edit::Delete(Step::WordRight)),
            ),
            (
                vec![
                    (Char('z'), CTRL),
                    (Char('z'), CMD),
                    (Char('7'), CTRL),
                    (Char('_'), CTRL),
                ],
                Some(Edit::Undo),
            ),
            (
                vec![(Enter, SHIFT), (Enter, ALT), (Char('j'), CTRL)],
                Some(Edit::NewLine),
            ),
            (vec![(Char('a'), CMD)], Some(Edit::SelectAll)),
            (
                vec![(Enter, KeyModifiers::NONE), (Up, CMD), (Char('c'), CTRL)],
                None,
            ),
        ] {
            for (code, modifiers) in forms {
                assert_eq!(
                    edit(press(code, modifiers)),
                    expected,
                    "{code:?} {modifiers:?}"
                );
            }
        }
    }

    #[test]
    fn a_key_that_does_nothing_is_left_out() {
        use crossterm::event::MediaKeyCode;
        for code in [Media(MediaKeyCode::MuteVolume), CapsLock, PrintScreen] {
            assert_eq!(normalize(code.into()), None);
        }
    }
}
