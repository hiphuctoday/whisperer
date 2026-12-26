//! Global hotkeys, and reading a new one from the keyboard.

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use global_hotkey::{
    Error, GlobalHotKeyManager,
    hotkey::{Code, HotKey, Modifiers},
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;

use crate::controller::{Action, Controller};

/// Must live on the main thread, where Windows delivers hotkey messages.
pub struct Hotkeys {
    manager: GlobalHotKeyManager,
    registered: Vec<HotKey>,
}

impl Hotkeys {
    pub fn new() -> Result<Self> {
        Ok(Self { manager: GlobalHotKeyManager::new()?, registered: Vec::new() })
    }

    pub fn clear(&mut self) {
        for hotkey in self.registered.drain(..) {
            let _ = self.manager.unregister(hotkey);
        }
    }

    /// Replaces all hotkeys. Returns the ones that could not be used and why.
    pub fn set(
        &mut self,
        wanted: impl IntoIterator<Item = (HotKey, Action)>,
        controller: &Controller,
    ) -> HashMap<u32, String> {
        self.clear();
        let mut actions = HashMap::new();
        let mut problems = HashMap::new();
        for (hotkey, action) in wanted {
            match self.manager.register(hotkey) {
                Ok(()) => {
                    self.registered.push(hotkey);
                    actions.insert(hotkey.id(), action);
                }
                Err(Error::AlreadyRegistered(_)) => {
                    problems.insert(hotkey.id(), "Another app already uses this hotkey".into());
                }
                Err(e) => {
                    problems.insert(hotkey.id(), format!("Windows refused this hotkey: {e}"));
                }
            }
        }
        controller.set_hotkeys(actions);
        problems
    }
}

/// Waits for the user to press a new hotkey.
///
/// This asks Windows for the key state instead of using egui's key events,
/// which cannot tell the numpad from the number row. It is only polled while
/// the capture dialog is open and the window has focus.
pub struct Capture {
    /// Keys that were already down, which don't count until released.
    held: HashSet<i32>,
}

pub enum Captured {
    Waiting(Modifiers),
    Cancelled,
    Key(HotKey),
}

fn is_down(key: i32) -> bool {
    // SAFETY: has no preconditions.
    unsafe { GetAsyncKeyState(key) < 0 }
}

impl Capture {
    pub fn new() -> Self {
        Self { held: keys().map(|(key, _)| key).filter(|key| is_down(*key)).collect() }
    }

    pub fn poll(&mut self) -> Captured {
        let mut mods = Modifiers::empty();
        for (key, modifier) in [
            (0x10, Modifiers::SHIFT),
            (0x11, Modifiers::CONTROL),
            (0x12, Modifiers::ALT),
            (0x5B, Modifiers::META),
            (0x5C, Modifiers::META),
        ] {
            if is_down(key) {
                mods |= modifier;
            }
        }
        for (key, code) in keys() {
            if !is_down(key) {
                self.held.remove(&key);
            } else if !self.held.contains(&key) {
                if code == Code::Escape {
                    return Captured::Cancelled;
                }
                return Captured::Key(HotKey::new(Some(mods), code));
            }
        }
        Captured::Waiting(mods)
    }
}

/// Windows virtual key codes of every key that can be part of a hotkey.
fn keys() -> impl Iterator<Item = (i32, Code)> {
    use Code::*;
    const LETTERS: [Code; 26] = [
        KeyA, KeyB, KeyC, KeyD, KeyE, KeyF, KeyG, KeyH, KeyI, KeyJ, KeyK, KeyL, KeyM, KeyN, KeyO,
        KeyP, KeyQ, KeyR, KeyS, KeyT, KeyU, KeyV, KeyW, KeyX, KeyY, KeyZ,
    ];
    const DIGITS: [Code; 10] =
        [Digit0, Digit1, Digit2, Digit3, Digit4, Digit5, Digit6, Digit7, Digit8, Digit9];
    const NUMPAD: [Code; 16] = [
        Numpad0,
        Numpad1,
        Numpad2,
        Numpad3,
        Numpad4,
        Numpad5,
        Numpad6,
        Numpad7,
        Numpad8,
        Numpad9,
        NumpadMultiply,
        NumpadAdd,
        NumpadComma,
        NumpadSubtract,
        NumpadDecimal,
        NumpadDivide,
    ];
    const FUNCTION: [Code; 24] = [
        F1, F2, F3, F4, F5, F6, F7, F8, F9, F10, F11, F12, F13, F14, F15, F16, F17, F18, F19, F20,
        F21, F22, F23, F24,
    ];
    const NAVIGATION: [Code; 8] =
        [PageUp, PageDown, End, Home, ArrowLeft, ArrowUp, ArrowRight, ArrowDown];
    const OTHER: [(i32, Code); 21] = [
        (0x08, Backspace),
        (0x09, Tab),
        (0x0D, Enter),
        (0x13, Pause),
        (0x1B, Escape),
        (0x20, Space),
        (0x2D, Insert),
        (0x2E, Delete),
        (0x91, ScrollLock),
        (0xBA, Semicolon),
        (0xBB, Equal),
        (0xBC, Comma),
        (0xBD, Minus),
        (0xBE, Period),
        (0xBF, Slash),
        (0xC0, Backquote),
        (0xDB, BracketLeft),
        (0xDC, Backslash),
        (0xDD, BracketRight),
        (0xDE, Quote),
        (0xE2, IntlBackslash),
    ];
    let row = |first: i32, codes: &'static [Code]| (first..).zip(codes.iter().copied());
    row(0x41, &LETTERS)
        .chain(row(0x30, &DIGITS))
        .chain(row(0x60, &NUMPAD))
        .chain(row(0x70, &FUNCTION))
        .chain(row(0x21, &NAVIGATION))
        .chain(OTHER)
}

/// True for keys you also need for typing or playing. Once registered, a key
/// goes to this app only, and games no longer see it.
pub fn is_risky(hotkey: &HotKey) -> bool {
    let name = hotkey.key.to_string();
    let harmless = name.starts_with("Numpad")
        || matches!(hotkey.key, Code::Pause | Code::ScrollLock | Code::Insert)
        || (name.starts_with('F') && name[1..].parse::<u8>().is_ok());
    let plain = (hotkey.mods - Modifiers::SHIFT).is_empty();
    plain && !harmless
}

/// For example "Ctrl + Alt + Numpad 1".
pub fn describe(hotkey: &HotKey) -> String {
    let mut text = describe_modifiers(hotkey.mods);
    let key = hotkey.key.to_string();
    let key = match key.as_str() {
        "Backquote" => "`".into(),
        "Minus" => "-".into(),
        "Equal" => "=".into(),
        "Comma" => ",".into(),
        "Period" => ".".into(),
        "Slash" => "/".into(),
        "Backslash" => "\\".into(),
        "Semicolon" => ";".into(),
        "Quote" => "'".into(),
        "BracketLeft" => "[".into(),
        "BracketRight" => "]".into(),
        "NumpadAdd" => "Numpad +".into(),
        "NumpadSubtract" => "Numpad -".into(),
        "NumpadMultiply" => "Numpad *".into(),
        "NumpadDivide" => "Numpad /".into(),
        "NumpadDecimal" => "Numpad .".into(),
        "PageUp" => "Page Up".into(),
        "PageDown" => "Page Down".into(),
        "ScrollLock" => "Scroll Lock".into(),
        other => match other.strip_prefix("Numpad") {
            Some(digit) => format!("Numpad {digit}"),
            None => {
                let short = other.strip_prefix("Key").or(other.strip_prefix("Digit"));
                short.or(other.strip_prefix("Arrow")).unwrap_or(other).to_owned()
            }
        },
    };
    text.push_str(&key);
    text
}

/// For example "Ctrl + Alt + ", or nothing.
pub fn describe_modifiers(mods: Modifiers) -> String {
    [
        (Modifiers::CONTROL, "Ctrl + "),
        (Modifiers::ALT, "Alt + "),
        (Modifiers::SHIFT, "Shift + "),
        (Modifiers::META, "Win + "),
    ]
    .iter()
    .filter(|(modifier, _)| mods.contains(*modifier))
    .map(|(_, name)| *name)
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hotkey(text: &str) -> HotKey {
        text.parse().unwrap()
    }

    #[test]
    fn hotkeys_read_naturally() {
        assert_eq!(describe(&hotkey("shift+ctrl+alt+Numpad1")), "Ctrl + Alt + Shift + Numpad 1");
        assert_eq!(describe(&hotkey("KeyK")), "K");
        assert_eq!(describe(&hotkey("alt+Digit5")), "Alt + 5");
        assert_eq!(describe(&hotkey("F5")), "F5");
        assert_eq!(describe(&hotkey("NumpadAdd")), "Numpad +");
    }

    #[test]
    fn warns_about_keys_that_games_need() {
        for risky in ["KeyW", "Digit1", "Space", "shift+KeyA", "Enter", "Tab"] {
            assert!(is_risky(&hotkey(risky)), "{risky}");
        }
        for fine in ["Numpad1", "F5", "F13", "ctrl+KeyA", "alt+Digit1", "Pause"] {
            assert!(!is_risky(&hotkey(fine)), "{fine}");
        }
    }

    #[test]
    fn every_key_has_one_code() {
        let codes: HashSet<_> = keys().map(|(_, code)| code).collect();
        let virtual_keys: HashSet<_> = keys().map(|(key, _)| key).collect();
        assert_eq!((codes.len(), virtual_keys.len()), (keys().count(), keys().count()));
        let find = |code| keys().find(|(_, c)| *c == code).unwrap().0;
        assert_eq!(find(Code::KeyZ), 0x5A);
        assert_eq!(find(Code::NumpadDivide), 0x6F);
        assert_eq!(find(Code::F24), 0x87);
        assert_eq!(find(Code::ArrowDown), 0x28);
    }
}
