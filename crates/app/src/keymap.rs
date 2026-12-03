//! Keyboard mapping: egui logical keys to MKS set-1 vscan codes.
//!
//! A vscan value of 256 or more means the 0xE0 extended prefix is sent first,
//! with the base scan code being `value - 256`.

use egui::Key;

pub const EXTENDED: u16 = 256;

pub const CTRL_LEFT: u16 = 29;
pub const ALT_LEFT: u16 = 56;
pub const DELETE: u16 = 339;

/// MKS set-1 vscan code for an egui key. Unmapped keys return `None` and
/// should fall back to unicode key events.
pub fn vscan(key: Key) -> Option<u16> {
    use Key::*;
    Some(match key {
        Escape => 1,
        Num1 => 2,
        Num2 => 3,
        Num3 => 4,
        Num4 => 5,
        Num5 => 6,
        Num6 => 7,
        Num7 => 8,
        Num8 => 9,
        Num9 => 10,
        Num0 => 11,
        Minus => 12,
        Equals => 13,
        Backspace => 14,
        Tab => 15,
        Q => 16,
        W => 17,
        E => 18,
        R => 19,
        T => 20,
        Y => 21,
        U => 22,
        I => 23,
        O => 24,
        P => 25,
        OpenBracket => 26,
        CloseBracket => 27,
        Enter => 28,
        ControlLeft => 29,
        A => 30,
        S => 31,
        D => 32,
        F => 33,
        G => 34,
        H => 35,
        J => 36,
        K => 37,
        L => 38,
        Semicolon => 39,
        Quote => 40,
        Backtick => 41,
        ShiftLeft => 42,
        Backslash => 43,
        Z => 44,
        X => 45,
        C => 46,
        V => 47,
        B => 48,
        N => 49,
        Comma => 51,
        Period => 52,
        Slash => 53,
        ShiftRight => 54,
        AltLeft => 56,
        Space => 57,
        CapsLock => 58,
        F1 => 59,
        F2 => 60,
        F3 => 61,
        F4 => 62,
        F5 => 63,
        F6 => 64,
        F7 => 65,
        F8 => 66,
        F9 => 67,
        F10 => 68,
        ScrollLock => 70,
        F11 => 87,
        F12 => 88,
        F13 => 100,
        F14 => 101,
        F15 => 102,
        F16 => 103,
        F17 => 104,
        F18 => 105,
        F19 => 106,
        F20 => 107,
        F21 => 108,
        F22 => 109,
        F23 => 110,
        F24 => 111,
        ArrowUp => 328,
        Home => 327,
        PageUp => 329,
        ArrowLeft => 331,
        ArrowRight => 333,
        End => 335,
        ArrowDown => 336,
        PageDown => 337,
        Insert => 338,
        Delete => 339,
        ControlRight => 285,
        AltRight => 312,
        PrintScreen => 311,
        NumLock => 325,
        SuperLeft => 347,
        SuperRight => 348,
        _ => return None,
    })
}

/// The three vscan codes for Ctrl+Alt+Del.
pub fn cad_codes() -> [u16; 3] {
    [29, 56, DELETE]
}
