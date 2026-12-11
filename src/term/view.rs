//! Widget egui que pinta una `TermSession` y le envía teclado, ratón y portapapeles.

use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::TermMode;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::vte::ansi::CursorShape;
use eframe::egui::{
    self, Color32, CornerRadius, EventFilter, FontId, Pos2, Rect, Sense, Stroke, StrokeKind, Vec2, pos2, vec2,
};

use super::keys::{self, KeyAction};
use super::session::TermSession;
use crate::theme;

const PAD: f32 = 8.0;

#[derive(Default)]
pub struct ViewState {
    scroll_accum: f32,
}

pub struct ViewOptions {
    pub font_size: f32,
    pub option_as_meta: bool,
    pub request_focus: bool,
}

pub fn cell_size(ctx: &egui::Context, font: &FontId) -> Vec2 {
    ctx.fonts_mut(|f| {
        let w = f.glyph_width(font, 'M');
        let h = f.row_height(font);
        vec2(w, h.ceil())
    })
}

/// Columnas y filas que caben en `rect` con el tamaño de letra dado.
pub fn grid_for(ctx: &egui::Context, rect: Rect, font_size: f32) -> (u16, u16, Vec2) {
    let cell = cell_size(ctx, &FontId::monospace(font_size));
    let cols = ((rect.width() - 2.0 * PAD) / cell.x).floor().max(2.0) as u16;
    let rows = ((rect.height() - 2.0 * PAD) / cell.y).floor().max(1.0) as u16;
    (cols, rows, cell)
}

struct Run {
    text: String,
    row: usize,
    col: usize,
    next_col: usize,
    fg: Color32,
    bold: bool,
}

pub fn show(ui: &mut egui::Ui, session: &mut TermSession, state: &mut ViewState, opts: &ViewOptions) -> egui::Response {
    let font = FontId::monospace(opts.font_size);
    let rect = ui.available_rect_before_wrap();
    let (cols, rows, cell) = grid_for(ui.ctx(), rect, opts.font_size);
    let id = ui.scope_id().with("terminal");
    let response = ui.interact(rect, id, Sense::click_and_drag());
    ui.advance_cursor_after_rect(rect);

    // --- Tamaño ---------------------------------------------------------------------------
    session.resize(cols, rows, cell.x, cell.y);
    let origin = rect.min + vec2(PAD, PAD);

    // --- Foco -----------------------------------------------------------------------------
    if opts.request_focus || response.clicked() || response.drag_started() {
        response.request_focus();
    }
    let focused = response.has_focus();
    if focused {
        ui.memory_mut(|m| {
            m.set_focus_lock_filter(
                id,
                EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true },
            )
        });
        // Posición del cursor para el IME (acentos, emojis, CJK…)
        let cur = session.term.lock().grid().cursor.point;
        let cpos = origin + vec2(cur.column.0 as f32 * cell.x, cur.line.0 as f32 * cell.y);
        let crect = Rect::from_min_size(cpos, cell);
        ui.output_mut(|o| {
            o.ime = Some(egui::output::IMEOutput {
                purpose: Default::default(),
                rect,
                cursor_rect: crect,
                should_interrupt_composition: false,
            });
        });
    }

    let to_point = |pos: Pos2, display_offset: usize| -> (Point, Side) {
        let rel = pos - origin;
        let colf = (rel.x / cell.x).max(0.0);
        let col = (colf as usize).min(cols as usize - 1);
        let side = if colf.fract() < 0.5 { Side::Left } else { Side::Right };
        let row = ((rel.y / cell.y).max(0.0) as usize).min(rows as usize - 1);
        (Point::new(Line(row as i32 - display_offset as i32), Column(col)), side)
    };

    // --- Ratón: selección -----------------------------------------------------------------
    if let Some(pos) = response.interact_pointer_pos() {
        let mut t = session.term.lock();
        let off = t.grid().display_offset();
        let (point, side) = to_point(pos, off);
        if response.triple_clicked() {
            t.selection = Some(Selection::new(SelectionType::Lines, point, side));
        } else if response.double_clicked() {
            t.selection = Some(Selection::new(SelectionType::Semantic, point, side));
        } else if response.drag_started_by(egui::PointerButton::Primary) {
            t.selection = Some(Selection::new(SelectionType::Simple, point, side));
        } else if response.dragged_by(egui::PointerButton::Primary) {
            if let Some(sel) = t.selection.as_mut() {
                sel.update(point, side);
            }
            // Autodesplazamiento al arrastrar fuera del área.
            if pos.y < rect.top() {
                t.scroll_display(Scroll::Delta(1));
            } else if pos.y > rect.bottom() {
                t.scroll_display(Scroll::Delta(-1));
            }
        } else if response.clicked() {
            t.selection = None;
        }
    }

    // --- Ratón: rueda ---------------------------------------------------------------------
    if response.hovered() {
        let (dy, shift) = ui.input(|i| {
            let d = i.smooth_scroll_delta;
            (if d.y != 0.0 { d.y } else { d.x }, i.modifiers.shift)
        });
        if dy != 0.0 {
            state.scroll_accum += dy;
            let lines = (state.scroll_accum / cell.y).trunc() as i32;
            if lines != 0 {
                state.scroll_accum -= lines as f32 * cell.y;
                let mode = *session.term.lock().mode();
                if !shift && mode.intersects(TermMode::MOUSE_MODE) && mode.contains(TermMode::SGR_MOUSE) {
                    let pos = ui.input(|i| i.pointer.hover_pos()).unwrap_or(origin);
                    let (p, _) = to_point(pos, 0);
                    let btn = if lines > 0 { 64 } else { 65 };
                    let mut seq = String::new();
                    for _ in 0..lines.abs() {
                        seq.push_str(&format!("\x1b[<{btn};{};{}M", p.column.0 + 1, p.line.0 + 1));
                    }
                    session.shared.write(seq.as_bytes());
                } else if !shift && mode.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL) {
                    let app = mode.contains(TermMode::APP_CURSOR);
                    let seq = match (lines > 0, app) {
                        (true, true) => "\x1bOA",
                        (true, false) => "\x1b[A",
                        (false, true) => "\x1bOB",
                        (false, false) => "\x1b[B",
                    };
                    session.shared.write(seq.repeat(lines.unsigned_abs() as usize).as_bytes());
                } else {
                    session.term.lock().scroll_display(Scroll::Delta(lines));
                }
            }
        }
    }

    // --- Teclado y portapapeles -----------------------------------------------------------
    if focused {
        let events = ui.input(|i| i.events.clone());
        let app_cursor = session.term.lock().mode().contains(TermMode::APP_CURSOR);
        let mut skip_next_text = false;
        for ev in events {
            match ev {
                egui::Event::Text(text) => {
                    if std::mem::take(&mut skip_next_text) {
                        continue;
                    }
                    session.input(text.as_bytes());
                }
                egui::Event::Ime(egui::ImeEvent::Commit(text)) => {
                    skip_next_text = false;
                    if !text.is_empty() {
                        session.input(text.as_bytes());
                    }
                }
                egui::Event::Key { key, pressed: true, modifiers, .. } => {
                    skip_next_text = false;
                    if let KeyAction::Send { bytes, suppress_text } =
                        keys::translate(key, &modifiers, app_cursor, opts.option_as_meta)
                    {
                        session.input(&bytes);
                        skip_next_text = suppress_text;
                    }
                }
                egui::Event::Copy => {
                    skip_next_text = false;
                    let text = session.term.lock().selection_to_string();
                    match text.filter(|s| !s.is_empty()) {
                        Some(s) => ui.ctx().copy_text(s),
                        // En Linux/Windows Ctrl+C llega como "Copy": si no hay selección es SIGINT.
                        None if !cfg!(target_os = "macos") => session.input(&[0x03]),
                        None => {}
                    }
                }
                egui::Event::Cut => {
                    if !cfg!(target_os = "macos") {
                        session.input(&[0x18]);
                    }
                }
                egui::Event::Paste(text) => {
                    skip_next_text = false;
                    session.paste(&text);
                }
                // ⌘V con una imagen (sin texto) en el portapapeles.
                egui::Event::PasteImage(image) => {
                    skip_next_text = false;
                    if session.foreground_is_program() {
                        // Claude Code y Copilot CLI leen la imagen del portapapeles con Ctrl+V.
                        session.input(&[0x16]);
                    } else if let Some(path) = save_pasted_image(&image) {
                        // En el shell: guardamos la imagen y pegamos su ruta.
                        session.paste(&format!("{} ", crate::app::shell_quote(&path)));
                    }
                }
                _ => {}
            }
        }
    }

    // OSC 52: el programa quiere copiar algo al portapapeles.
    if let Some(text) = session.shared.clipboard_request.lock().unwrap().take() {
        ui.ctx().copy_text(text);
    }

    // --- Pintado --------------------------------------------------------------------------
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, CornerRadius::ZERO, theme::BG);

    let t = session.term.lock();
    let content = t.renderable_content();
    let offset = content.display_offset;
    let colors = content.colors;
    let selection = content.selection;
    let cursor = content.cursor;
    let screen_rows = t.screen_lines();

    let cell_rect = |row: usize, col: usize, width: usize| {
        Rect::from_min_size(
            origin + vec2(col as f32 * cell.x, row as f32 * cell.y),
            vec2(cell.x * width as f32, cell.y),
        )
    };

    let draw_text = |text: &str, pos: Pos2, color: Color32, bold: bool| {
        let galley = painter.layout_no_wrap(text.to_owned(), font.clone(), color);
        painter.galley(pos, galley.clone(), color);
        if bold {
            painter.galley(pos + vec2(0.6, 0.0), galley, color);
        }
    };

    let mut run: Option<Run> = None;
    let flush = |run: &mut Option<Run>| {
        if let Some(r) = run.take() {
            let text = r.text.trim_end();
            if !text.is_empty() {
                draw_text(text, origin + vec2(r.col as f32 * cell.x, r.row as f32 * cell.y), r.fg, r.bold);
            }
        }
    };

    for indexed in content.display_iter {
        let c = indexed.cell;
        let point = indexed.point;
        let row_i = point.line.0 + offset as i32;
        if row_i < 0 || row_i as usize >= screen_rows {
            continue;
        }
        let row = row_i as usize;
        let col = point.column.0;
        let flags = c.flags;
        if flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
            continue;
        }

        let mut fg = theme::resolve(colors, c.fg);
        let mut bg = theme::resolve(colors, c.bg);
        let mut paint_bg = !theme::is_default_bg(c.bg);
        if flags.contains(Flags::INVERSE) {
            std::mem::swap(&mut fg, &mut bg);
            paint_bg = true;
        }
        if flags.contains(Flags::DIM) {
            fg = theme::dimmed(fg);
        }
        if flags.contains(Flags::HIDDEN) {
            fg = bg;
        }
        if selection.is_some_and(|s| s.contains(point)) {
            bg = theme::SELECTION;
            paint_bg = true;
        }
        let width = if flags.contains(Flags::WIDE_CHAR) { 2 } else { 1 };
        if paint_bg {
            painter.rect_filled(cell_rect(row, col, width), CornerRadius::ZERO, bg);
        }

        let ch = c.c;
        let bold = flags.contains(Flags::BOLD);
        let zw = c.zerowidth();
        let simple = (ch.is_ascii_graphic() || ch == ' ') && zw.is_none() && width == 1;
        if simple {
            let same = run
                .as_ref()
                .is_some_and(|r| r.row == row && r.next_col == col && r.fg == fg && r.bold == bold);
            if same {
                let r = run.as_mut().unwrap();
                r.text.push(ch);
                r.next_col += 1;
            } else {
                flush(&mut run);
                if ch != ' ' {
                    run = Some(Run { text: ch.to_string(), row, col, next_col: col + 1, fg, bold });
                }
            }
        } else {
            flush(&mut run);
            if ch != '\0' && ch != ' ' {
                let mut s = ch.to_string();
                if let Some(zw) = zw {
                    s.extend(zw.iter());
                }
                draw_text(&s, cell_rect(row, col, width).min, fg, bold);
            }
        }

        if flags.intersects(Flags::ALL_UNDERLINES) {
            let r = cell_rect(row, col, width);
            let y = r.bottom() - 1.5;
            painter.line_segment([pos2(r.left(), y), pos2(r.right(), y)], Stroke::new(1.0, fg));
        }
        if flags.contains(Flags::STRIKEOUT) {
            let r = cell_rect(row, col, width);
            let y = r.center().y;
            painter.line_segment([pos2(r.left(), y), pos2(r.right(), y)], Stroke::new(1.0, fg));
        }
    }
    flush(&mut run);

    // Cursor
    let cur_row = cursor.point.line.0 + offset as i32;
    if cursor.shape != CursorShape::Hidden && cur_row >= 0 && (cur_row as usize) < screen_rows {
        let ccell = &t.grid()[cursor.point];
        let width = if ccell.flags.contains(Flags::WIDE_CHAR) { 2 } else { 1 };
        let r = cell_rect(cur_row as usize, cursor.point.column.0, width);
        let ccol = theme::indexed(colors, 258);
        match (focused, cursor.shape) {
            (true, CursorShape::Block) => {
                painter.rect_filled(r, CornerRadius::same(1), ccol);
                let ch = ccell.c;
                if ch != ' ' && ch != '\0' {
                    draw_text(&ch.to_string(), r.min, theme::BG, false);
                }
            }
            (true, CursorShape::Beam) => {
                painter.rect_filled(Rect::from_min_size(r.min, vec2(2.0, r.height())), CornerRadius::ZERO, ccol);
            }
            (true, CursorShape::Underline) => {
                painter.rect_filled(
                    Rect::from_min_size(pos2(r.left(), r.bottom() - 2.0), vec2(r.width(), 2.0)),
                    CornerRadius::ZERO,
                    ccol,
                );
            }
            _ => {
                painter.rect_stroke(r.shrink(0.5), CornerRadius::same(1), Stroke::new(1.0, ccol), StrokeKind::Inside);
            }
        }
    }

    // Indicador de "estás viendo el historial"
    if offset > 0 {
        let label = format!("↑ {offset} líneas en el historial · escribe para volver abajo");
        let galley = painter.layout_no_wrap(label, FontId::proportional(11.0), theme::FG);
        let size = galley.size() + vec2(16.0, 8.0);
        let r = Rect::from_min_size(rect.right_bottom() - size - vec2(12.0, 10.0), size);
        painter.rect_filled(r, CornerRadius::same(6), Color32::from_black_alpha(200));
        painter.galley(r.min + vec2(8.0, 4.0), galley, theme::FG);
    }
    drop(t);

    response
}

/// Guarda una imagen pegada como PNG en la caché de la app y devuelve su ruta.
fn save_pasted_image(image: &egui::ColorImage) -> Option<std::path::PathBuf> {
    let dir = dirs::cache_dir()?.join("multiworkia").join("pegados");
    std::fs::create_dir_all(&dir).ok()?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_millis();
    let path = dir.join(format!("imagen-{stamp}.png"));
    let [w, h] = image.resolution();
    let rgba: Vec<u8> = image.pixels().iter().flat_map(|c| c.to_srgba_unmultiplied()).collect();
    image::save_buffer(&path, &rgba, w as u32, h as u32, image::ColorType::Rgba8).ok()?;
    Some(path)
}
