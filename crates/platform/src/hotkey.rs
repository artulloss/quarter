//! Global shortcut parsing, shared by every platform so stored shortcuts are
//! validated the same way everywhere.

use global_hotkey::hotkey::{Code, HotKey, Modifiers};

/// Converts a gpui keystroke (`cmd-shift-space`) to a global hotkey.
pub fn parse_hotkey(key: &str) -> Result<HotKey, String> {
    let mut rest = key;
    let mut mods = Modifiers::empty();
    loop {
        let (flag, prefix) = match rest {
            r if r.starts_with("cmd-") => (Modifiers::META, "cmd-"),
            r if r.starts_with("ctrl-") => (Modifiers::CONTROL, "ctrl-"),
            r if r.starts_with("alt-") => (Modifiers::ALT, "alt-"),
            r if r.starts_with("shift-") => (Modifiers::SHIFT, "shift-"),
            _ => break,
        };
        mods |= flag;
        rest = &rest[prefix.len()..];
    }
    let code = match rest {
        "space" => Code::Space,
        "enter" => Code::Enter,
        "tab" => Code::Tab,
        "," => Code::Comma,
        "." => Code::Period,
        "/" => Code::Slash,
        ";" => Code::Semicolon,
        "'" => Code::Quote,
        "[" => Code::BracketLeft,
        "]" => Code::BracketRight,
        "\\" => Code::Backslash,
        "-" => Code::Minus,
        "=" => Code::Equal,
        "`" => Code::Backquote,
        k => {
            const LETTERS: [Code; 26] = [
                Code::KeyA,
                Code::KeyB,
                Code::KeyC,
                Code::KeyD,
                Code::KeyE,
                Code::KeyF,
                Code::KeyG,
                Code::KeyH,
                Code::KeyI,
                Code::KeyJ,
                Code::KeyK,
                Code::KeyL,
                Code::KeyM,
                Code::KeyN,
                Code::KeyO,
                Code::KeyP,
                Code::KeyQ,
                Code::KeyR,
                Code::KeyS,
                Code::KeyT,
                Code::KeyU,
                Code::KeyV,
                Code::KeyW,
                Code::KeyX,
                Code::KeyY,
                Code::KeyZ,
            ];
            const DIGITS: [Code; 10] = [
                Code::Digit0,
                Code::Digit1,
                Code::Digit2,
                Code::Digit3,
                Code::Digit4,
                Code::Digit5,
                Code::Digit6,
                Code::Digit7,
                Code::Digit8,
                Code::Digit9,
            ];
            const FUNCTION: [Code; 12] = [
                Code::F1,
                Code::F2,
                Code::F3,
                Code::F4,
                Code::F5,
                Code::F6,
                Code::F7,
                Code::F8,
                Code::F9,
                Code::F10,
                Code::F11,
                Code::F12,
            ];
            let b = k.as_bytes();
            match b {
                [c @ b'a'..=b'z'] => LETTERS[(c - b'a') as usize],
                [c @ b'0'..=b'9'] => DIGITS[(c - b'0') as usize],
                [b'f', ..] => match k[1..].parse::<usize>() {
                    Ok(n @ 1..=12) => FUNCTION[n - 1],
                    _ => return Err("unsupported key".into()),
                },
                _ => return Err("unsupported key".into()),
            }
        }
    };
    Ok(HotKey::new((!mods.is_empty()).then_some(mods), code))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_modifiers_and_named_keys() {
        assert_eq!(
            parse_hotkey("cmd-shift-space").unwrap(),
            HotKey::new(Some(Modifiers::META | Modifiers::SHIFT), Code::Space)
        );
        assert_eq!(
            parse_hotkey("ctrl-alt-k").unwrap(),
            HotKey::new(Some(Modifiers::CONTROL | Modifiers::ALT), Code::KeyK)
        );
    }

    #[test]
    fn parses_punctuation_digits_and_function_keys() {
        assert_eq!(
            parse_hotkey("cmd-.").unwrap(),
            HotKey::new(Some(Modifiers::META), Code::Period)
        );
        assert_eq!(parse_hotkey("cmd--").unwrap(), HotKey::new(Some(Modifiers::META), Code::Minus));
        assert_eq!(parse_hotkey("alt-7").unwrap(), HotKey::new(Some(Modifiers::ALT), Code::Digit7));
        assert_eq!(parse_hotkey("f12").unwrap(), HotKey::new(None, Code::F12));
    }

    #[test]
    fn rejects_unsupported_keys() {
        assert!(parse_hotkey("cmd-pageup").is_err());
        assert!(parse_hotkey("").is_err());
    }
}
