//! Traducción de teclas de egui a secuencias de bytes para el PTY.

use eframe::egui::{Key, Modifiers};

fn modifier_param(m: &Modifiers) -> u8 {
    1 + (m.shift as u8) + 2 * (m.alt as u8) + 4 * (m.ctrl as u8)
}

fn csi_with_mods(m: &Modifiers, final_char: char, app_mode_plain: Option<&str>) -> Vec<u8> {
    let p = modifier_param(m);
    if p == 1 {
        if let Some(app) = app_mode_plain {
            return app.as_bytes().to_vec();
        }
        return format!("\x1b[{final_char}").into_bytes();
    }
    format!("\x1b[1;{p}{final_char}").into_bytes()
}

fn tilde_with_mods(m: &Modifiers, code: u8) -> Vec<u8> {
    let p = modifier_param(m);
    if p == 1 { format!("\x1b[{code}~").into_bytes() } else { format!("\x1b[{code};{p}~").into_bytes() }
}

pub fn letter(key: Key) -> Option<char> {
    let name = key.name();
    let mut chars = name.chars();
    let c = chars.next()?;
    if chars.next().is_none() && c.is_ascii_alphabetic() { Some(c.to_ascii_lowercase()) } else { None }
}

fn digit(key: Key) -> Option<char> {
    let name = key.name();
    let mut chars = name.chars();
    let c = chars.next()?;
    if chars.next().is_none() && c.is_ascii_digit() { Some(c) } else { None }
}

/// Resultado de traducir una tecla.
pub enum KeyAction {
    /// Bytes para el PTY. `suppress_text` indica que hay que ignorar el `Event::Text` que llega después.
    Send { bytes: Vec<u8>, suppress_text: bool },
    /// La tecla generará un `Event::Text`; no hay que hacer nada aquí.
    None,
}

/// `app_cursor`: modo DECCKM activo (las flechas envían `ESC O x`).
/// `option_as_meta`: en macOS la tecla Opción actúa como Meta/Alt (como en Warp/iTerm).
pub fn translate(key: Key, m: &Modifiers, app_cursor: bool, option_as_meta: bool) -> KeyAction {
    let send = |b: Vec<u8>| KeyAction::Send { bytes: b, suppress_text: false };
    let send_sup = |b: Vec<u8>| KeyAction::Send { bytes: b, suppress_text: true };
    let alt = m.alt && (option_as_meta || !cfg!(target_os = "macos"));

    // Atajos de edición estilo macOS (⌘/⌥ + flechas/borrar).
    if m.mac_cmd {
        return match key {
            Key::ArrowLeft => send(vec![0x01]),  // inicio de línea
            Key::ArrowRight => send(vec![0x05]), // fin de línea
            Key::Backspace => send(vec![0x15]),  // borrar línea
            _ => KeyAction::None,
        };
    }

    match key {
        Key::Enter => {
            // Shift+Enter / Alt+Enter → nueva línea en Claude Code / Copilot sin enviar.
            if m.shift || m.alt { send(b"\x1b\r".to_vec()) } else { send(b"\r".to_vec()) }
        }
        Key::Tab => {
            if m.shift { send(b"\x1b[Z".to_vec()) } else { send(b"\t".to_vec()) }
        }
        Key::Backspace => {
            if m.ctrl {
                send(vec![0x08])
            } else if m.alt {
                send(b"\x1b\x7f".to_vec())
            } else {
                send(vec![0x7f])
            }
        }
        Key::Escape => send(vec![0x1b]),
        Key::ArrowUp => send(csi_with_mods(m, 'A', app_cursor.then_some("\x1bOA"))),
        Key::ArrowDown => send(csi_with_mods(m, 'B', app_cursor.then_some("\x1bOB"))),
        Key::ArrowRight => {
            if m.alt && !m.shift && !m.ctrl {
                send(b"\x1bf".to_vec()) // palabra siguiente
            } else {
                send(csi_with_mods(m, 'C', app_cursor.then_some("\x1bOC")))
            }
        }
        Key::ArrowLeft => {
            if m.alt && !m.shift && !m.ctrl {
                send(b"\x1bb".to_vec()) // palabra anterior
            } else {
                send(csi_with_mods(m, 'D', app_cursor.then_some("\x1bOD")))
            }
        }
        Key::Home => send(csi_with_mods(m, 'H', app_cursor.then_some("\x1bOH"))),
        Key::End => send(csi_with_mods(m, 'F', app_cursor.then_some("\x1bOF"))),
        Key::PageUp => send(tilde_with_mods(m, 5)),
        Key::PageDown => send(tilde_with_mods(m, 6)),
        Key::Delete => send(tilde_with_mods(m, 3)),
        Key::Insert => send(tilde_with_mods(m, 2)),
        Key::F1 => send(csi_with_mods(m, 'P', Some("\x1bOP"))),
        Key::F2 => send(csi_with_mods(m, 'Q', Some("\x1bOQ"))),
        Key::F3 => send(csi_with_mods(m, 'R', Some("\x1bOR"))),
        Key::F4 => send(csi_with_mods(m, 'S', Some("\x1bOS"))),
        Key::F5 => send(tilde_with_mods(m, 15)),
        Key::F6 => send(tilde_with_mods(m, 17)),
        Key::F7 => send(tilde_with_mods(m, 18)),
        Key::F8 => send(tilde_with_mods(m, 19)),
        Key::F9 => send(tilde_with_mods(m, 20)),
        Key::F10 => send(tilde_with_mods(m, 21)),
        Key::F11 => send(tilde_with_mods(m, 23)),
        Key::F12 => send(tilde_with_mods(m, 24)),
        _ => {
            if m.ctrl {
                if let Some(c) = letter(key) {
                    let b = (c as u8) & 0x1f;
                    return if alt { send_sup(vec![0x1b, b]) } else { send_sup(vec![b]) };
                }
                let b = match key {
                    Key::Space => Some(0x00),
                    Key::OpenBracket => Some(0x1b),
                    Key::Backslash => Some(0x1c),
                    Key::CloseBracket => Some(0x1d),
                    Key::Slash | Key::Minus => Some(0x1f),
                    _ => None,
                };
                if let Some(b) = b {
                    return send_sup(vec![b]);
                }
                if let Some(d) = digit(key) {
                    // Ctrl+2 = NUL, Ctrl+3..7 = ESC..US (convención xterm)
                    let b = match d {
                        '2' => Some(0x00),
                        '3' => Some(0x1b),
                        '4' => Some(0x1c),
                        '5' => Some(0x1d),
                        '6' => Some(0x1e),
                        '7' => Some(0x1f),
                        _ => None,
                    };
                    if let Some(b) = b {
                        return send_sup(vec![b]);
                    }
                }
                return KeyAction::None;
            }
            if alt {
                if let Some(c) = letter(key) {
                    let c = if m.shift { c.to_ascii_uppercase() } else { c };
                    return send_sup(vec![0x1b, c as u8]);
                }
                // Los números NO: en el teclado español ⌥2 = @, ⌥3 = #, ⌥1 = |.
                if key == Key::Space {
                    return send_sup(b"\x1b ".to_vec());
                }
            }
            KeyAction::None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(a: KeyAction) -> Vec<u8> {
        match a {
            KeyAction::Send { bytes, .. } => bytes,
            KeyAction::None => vec![],
        }
    }

    #[test]
    fn ctrl_c() {
        let m = Modifiers { ctrl: true, ..Default::default() };
        assert_eq!(bytes(translate(Key::C, &m, false, true)), vec![3]);
    }

    #[test]
    fn shift_tab_and_arrows() {
        let s = Modifiers { shift: true, ..Default::default() };
        assert_eq!(bytes(translate(Key::Tab, &s, false, true)), b"\x1b[Z".to_vec());
        let n = Modifiers::default();
        assert_eq!(bytes(translate(Key::ArrowUp, &n, false, true)), b"\x1b[A".to_vec());
        assert_eq!(bytes(translate(Key::ArrowUp, &n, true, true)), b"\x1bOA".to_vec());
        assert_eq!(bytes(translate(Key::ArrowUp, &s, true, true)), b"\x1b[1;2A".to_vec());
    }

    #[test]
    fn option_digit_keeps_text_for_spanish_layout() {
        let m = Modifiers { alt: true, ..Default::default() };
        assert!(matches!(translate(Key::Num2, &m, false, true), KeyAction::None));
        assert!(matches!(translate(Key::Num2, &m, false, false), KeyAction::None));
    }

    #[test]
    fn shift_enter_newline() {
        let s = Modifiers { shift: true, ..Default::default() };
        assert_eq!(bytes(translate(Key::Enter, &s, false, true)), b"\x1b\r".to_vec());
    }
}
