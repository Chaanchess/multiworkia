//! Colores de la app y paleta ANSI de la terminal.

use alacritty_terminal::term::color::Colors;
use alacritty_terminal::vte::ansi::{Color, NamedColor, Rgb};
use eframe::egui::Color32;

pub const BG: Color32 = Color32::from_rgb(0x16, 0x18, 0x1d);
pub const FG: Color32 = Color32::from_rgb(0xdc, 0xdf, 0xe4);
pub const CURSOR: Color32 = Color32::from_rgb(0xe8, 0xb4, 0x7a);
pub const SELECTION: Color32 = Color32::from_rgb(0x3a, 0x4a, 0x63);

pub const PANEL_BG: Color32 = Color32::from_rgb(0x1e, 0x21, 0x27);
pub const TAB_BAR_BG: Color32 = Color32::from_rgb(0x12, 0x14, 0x18);
pub const TAB_ACTIVE_BG: Color32 = Color32::from_rgb(0x16, 0x18, 0x1d);
pub const TAB_HOVER_BG: Color32 = Color32::from_rgb(0x1f, 0x22, 0x29);
pub const BORDER: Color32 = Color32::from_rgb(0x2a, 0x2e, 0x36);
pub const MUTED: Color32 = Color32::from_rgb(0x8a, 0x91, 0x9e);

/// Color "café" de acento.
pub const ACCENT: Color32 = Color32::from_rgb(0xd4, 0x9a, 0x5c);

pub const STATUS_IDLE: Color32 = Color32::from_rgb(0x5c, 0x63, 0x70);
pub const STATUS_WORKING: Color32 = Color32::from_rgb(0x61, 0xaf, 0xef);
pub const STATUS_APPROVAL: Color32 = Color32::from_rgb(0xf0, 0x9a, 0x3e);
pub const STATUS_DONE: Color32 = Color32::from_rgb(0x98, 0xc3, 0x79);
pub const STATUS_EXITED: Color32 = Color32::from_rgb(0xe0, 0x6c, 0x75);

pub const DIFF_ADD_BG: Color32 = Color32::from_rgb(0x1f, 0x33, 0x24);
pub const DIFF_DEL_BG: Color32 = Color32::from_rgb(0x3b, 0x20, 0x24);
pub const DIFF_ADD_FG: Color32 = Color32::from_rgb(0xa5, 0xd6, 0x8a);
pub const DIFF_DEL_FG: Color32 = Color32::from_rgb(0xef, 0x8b, 0x92);
pub const DIFF_HUNK_FG: Color32 = Color32::from_rgb(0x79, 0xbd, 0xf5);

const ANSI_16: [(u8, u8, u8); 16] = [
    (0x3f, 0x44, 0x51), // black
    (0xe0, 0x6c, 0x75), // red
    (0x98, 0xc3, 0x79), // green
    (0xe5, 0xc0, 0x7b), // yellow
    (0x61, 0xaf, 0xef), // blue
    (0xc6, 0x78, 0xdd), // magenta
    (0x56, 0xb6, 0xc2), // cyan
    (0xd7, 0xda, 0xe0), // white
    (0x5c, 0x63, 0x70), // bright black
    (0xef, 0x7b, 0x84), // bright red
    (0xa5, 0xd6, 0x8a), // bright green
    (0xf0, 0xcd, 0x8a), // bright yellow
    (0x79, 0xbd, 0xf5), // bright blue
    (0xd5, 0x8c, 0xe8), // bright magenta
    (0x6c, 0xc9, 0xd4), // bright cyan
    (0xff, 0xff, 0xff), // bright white
];

fn c32(r: u8, g: u8, b: u8) -> Color32 {
    Color32::from_rgb(r, g, b)
}

fn dim(c: Color32) -> Color32 {
    Color32::from_rgb(
        (c.r() as f32 * 0.66) as u8,
        (c.g() as f32 * 0.66) as u8,
        (c.b() as f32 * 0.66) as u8,
    )
}

/// Color por defecto para un índice de la tabla de colores de alacritty (0..269).
pub fn default_indexed(idx: usize) -> Color32 {
    match idx {
        0..=15 => {
            let (r, g, b) = ANSI_16[idx];
            c32(r, g, b)
        }
        16..=231 => {
            let i = idx - 16;
            let steps = [0u8, 95, 135, 175, 215, 255];
            c32(steps[i / 36], steps[(i / 6) % 6], steps[i % 6])
        }
        232..=255 => {
            let v = 8 + (idx as u8 - 232) * 10;
            c32(v, v, v)
        }
        256 => FG,
        257 => BG,
        258 => CURSOR,
        259..=266 => dim(default_indexed(idx - 259)),
        267 => Color32::WHITE,
        268 => dim(FG),
        _ => FG,
    }
}

/// Resuelve un índice teniendo en cuenta los colores que la aplicación haya redefinido (OSC 4/10/11).
pub fn indexed(colors: &Colors, idx: usize) -> Color32 {
    match colors[idx] {
        Some(rgb) => c32(rgb.r, rgb.g, rgb.b),
        None => default_indexed(idx),
    }
}

pub fn resolve(colors: &Colors, color: Color) -> Color32 {
    match color {
        Color::Spec(rgb) => c32(rgb.r, rgb.g, rgb.b),
        Color::Indexed(i) => indexed(colors, i as usize),
        Color::Named(n) => indexed(colors, n as usize),
    }
}

pub fn is_default_bg(color: Color) -> bool {
    matches!(color, Color::Named(NamedColor::Background))
}

pub fn to_rgb(c: Color32) -> Rgb {
    Rgb { r: c.r(), g: c.g(), b: c.b() }
}

pub fn dimmed(c: Color32) -> Color32 {
    dim(c)
}
