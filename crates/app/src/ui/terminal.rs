use crate::{
    console::{ConsoleState, ConsoleTab},
    guest_session::TerminalCommand,
};
use egui::{Color32, FontId, Key, Rect, Sense};

pub fn show(console: &mut ConsoleTab, ui: &mut egui::Ui, allow_input: bool) {
    if console.state != ConsoleState::Connected {
        ui.label(format!("SSH: {}", console.state.label()));
        if let Some(detail) = console.state.detail() {
            ui.label(detail);
        }
    }
    let connected = console.state == ConsoleState::Connected;
    let Some(channels) = &mut console.terminal else {
        return;
    };
    let font = FontId::monospace(15.0);
    let cell = ui.fonts_mut(|f| egui::vec2(f.glyph_width(&font, 'M'), f.row_height(&font)));
    let (rect, response) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
    ui.painter().rect_filled(rect, 0.0, Color32::BLACK);
    let rows = ((rect.height() / cell.y).floor() as u16).clamp(1, 240);
    let cols = ((rect.width() / cell.x).floor() as u16).clamp(1, 400);
    let mut parser = channels.terminal.lock();
    let (old_rows, old_cols) = parser.screen().size();
    if (old_rows.get() != rows || old_cols.get() != cols)
        && channels
            .commands
            .try_send(TerminalCommand::Resize(rows, cols))
            .is_ok()
    {
        parser.set_size(rows.try_into().unwrap(), cols.try_into().unwrap());
    }
    let focused =
        allow_input && ui.input(|i| i.focused) && (response.has_focus() || response.clicked());
    if response.clicked() && allow_input {
        response.request_focus();
    }
    if !allow_input {
        response.surrender_focus();
    }
    if response.hovered() {
        let delta = ui.input(|i| i.smooth_scroll_delta.y);
        if delta != 0.0 {
            let old = parser.screen().scrollback();
            parser
                .screen_mut()
                .set_scrollback((old as isize + (delta / 8.0) as isize).max(0) as usize);
        }
    }
    let painter = ui.painter().with_clip_rect(rect);
    for row in 0..rows {
        for col in 0..cols {
            let Some(value) = parser.screen().cell(row, col) else {
                continue;
            };
            if value.is_wide_continuation() {
                continue;
            }
            let mut foreground = color(value.fgcolor(), Color32::from_gray(220));
            let mut background = color(value.bgcolor(), Color32::BLACK);
            if value.inverse() {
                std::mem::swap(&mut foreground, &mut background);
            }
            let pos = rect.min + egui::vec2(f32::from(col) * cell.x, f32::from(row) * cell.y);
            let width = if value.is_wide() { 2.0 } else { 1.0 };
            painter.rect_filled(
                Rect::from_min_size(pos, egui::vec2(cell.x * width, cell.y)),
                0.0,
                background,
            );
            painter.text(
                pos,
                egui::Align2::LEFT_TOP,
                value.contents(),
                font.clone(),
                foreground,
            );
            if value.underline() {
                painter.line_segment(
                    [
                        pos + egui::vec2(0.0, cell.y - 1.0),
                        pos + egui::vec2(cell.x * width, cell.y - 1.0),
                    ],
                    egui::Stroke::new(1.0, foreground),
                );
            }
        }
    }
    if focused && !parser.screen().hide_cursor() && parser.screen().scrollback() == 0 {
        let (row, col) = parser.screen().cursor_position();
        let min = rect.min + egui::vec2(f32::from(col) * cell.x, f32::from(row) * cell.y);
        painter.rect_stroke(
            Rect::from_min_size(min, cell),
            0.0,
            egui::Stroke::new(1.0, Color32::WHITE),
            egui::StrokeKind::Inside,
        );
    }
    if focused && connected {
        let events = ui.input(|i| i.events.clone());
        let pasted = events.iter().any(|e| matches!(e, egui::Event::Paste(_)));
        for event in events {
            let bytes = match event {
                egui::Event::Text(text) => Some(text.into_bytes()),
                egui::Event::Paste(text) => Some(if parser.screen().bracketed_paste() {
                    format!("\x1b[200~{text}\x1b[201~").into_bytes()
                } else {
                    text.into_bytes()
                }),
                egui::Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } => {
                    if pasted
                        && ((key == Key::V && modifiers.ctrl)
                            || (key == Key::Insert && modifiers.shift))
                    {
                        continue;
                    }
                    if key == Key::C && modifiers.ctrl && modifiers.shift {
                        ui.ctx().copy_text(parser.screen().contents());
                        None
                    } else {
                        key_bytes(key, modifiers, parser.screen().application_cursor())
                    }
                }
                _ => None,
            };
            if let Some(bytes) = bytes {
                parser.screen_mut().set_scrollback(0);
                if channels
                    .commands
                    .try_send(TerminalCommand::Data(bytes))
                    .is_err()
                {
                    ui.label("SSH input queue is full; retry after the connection responds");
                }
            }
        }
    }
}

fn key_bytes(key: Key, modifiers: egui::Modifiers, application: bool) -> Option<Vec<u8>> {
    let sequence = match key {
        Key::Enter => "\r",
        Key::Backspace => "\x7f",
        Key::Tab if modifiers.shift => "\x1b[Z",
        Key::Tab => "\t",
        Key::Escape => "\x1b",
        Key::ArrowUp if application => "\x1bOA",
        Key::ArrowDown if application => "\x1bOB",
        Key::ArrowRight if application => "\x1bOC",
        Key::ArrowLeft if application => "\x1bOD",
        Key::ArrowUp => "\x1b[A",
        Key::ArrowDown => "\x1b[B",
        Key::ArrowRight => "\x1b[C",
        Key::ArrowLeft => "\x1b[D",
        Key::Home => "\x1b[H",
        Key::End => "\x1b[F",
        Key::Insert => "\x1b[2~",
        Key::Delete => "\x1b[3~",
        Key::PageUp => "\x1b[5~",
        Key::PageDown => "\x1b[6~",
        Key::F1 => "\x1bOP",
        Key::F2 => "\x1bOQ",
        Key::F3 => "\x1bOR",
        Key::F4 => "\x1bOS",
        Key::F5 => "\x1b[15~",
        Key::F6 => "\x1b[17~",
        Key::F7 => "\x1b[18~",
        Key::F8 => "\x1b[19~",
        Key::F9 => "\x1b[20~",
        Key::F10 => "\x1b[21~",
        Key::F11 => "\x1b[23~",
        Key::F12 => "\x1b[24~",
        _ if modifiers.ctrl && !modifiers.alt => {
            let text = key.name();
            if text.len() == 1 && text.as_bytes()[0].is_ascii_alphabetic() {
                return Some(vec![text.as_bytes()[0].to_ascii_uppercase() & 31]);
            }
            return None;
        }
        _ => return None,
    };
    Some(sequence.as_bytes().to_vec())
}

fn color(color: vt100::Color, default: Color32) -> Color32 {
    match color {
        vt100::Color::Default => default,
        vt100::Color::Rgb(r, g, b) => Color32::from_rgb(r, g, b),
        vt100::Color::Idx(i) if i < 16 => {
            let colors = [
                [0, 0, 0],
                [205, 49, 49],
                [13, 188, 121],
                [229, 229, 16],
                [36, 114, 200],
                [188, 63, 188],
                [17, 168, 205],
                [229, 229, 229],
                [102, 102, 102],
                [241, 76, 76],
                [35, 209, 139],
                [245, 245, 67],
                [59, 142, 234],
                [214, 112, 214],
                [41, 184, 219],
                [255, 255, 255],
            ];
            let [r, g, b] = colors[usize::from(i)];
            Color32::from_rgb(r, g, b)
        }
        vt100::Color::Idx(i) if i >= 232 => Color32::from_gray(8 + (i - 232) * 10),
        vt100::Color::Idx(i) => {
            let n = i - 16;
            let part = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
            Color32::from_rgb(part(n / 36), part((n / 6) % 6), part(n % 6))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn terminal_canvas_routes_focused_text_and_paste_once_and_blocks_dialog_input() {
        let ctx = egui::Context::default();
        let mut console = ConsoleTab::new("vm".into(), "VM".into(), "vc".into());
        console.state = ConsoleState::Connected;
        let (commands, mut output) = tokio::sync::mpsc::channel(128);
        let terminal = crate::guest_session::terminal();
        terminal.lock().process(b"\x1b[?2004h");
        console.terminal = Some(crate::guest_session::GuestChannels { commands, terminal });
        let mut frame = |events: Vec<egui::Event>, allow| {
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(400.0, 300.0),
                    )),
                    events,
                    focused: true,
                    ..Default::default()
                },
                |ui| show(&mut console, ui, allow),
            )
            .drop_without_applying_deltas();
        };
        frame(vec![], true);
        frame(
            vec![
                egui::Event::PointerMoved(egui::pos2(40.0, 40.0)),
                egui::Event::PointerButton {
                    pos: egui::pos2(40.0, 40.0),
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: Default::default(),
                },
                egui::Event::PointerButton {
                    pos: egui::pos2(40.0, 40.0),
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: Default::default(),
                },
            ],
            true,
        );
        frame(
            vec![
                egui::Event::Text("typed".into()),
                egui::Event::Key {
                    key: Key::V,
                    physical_key: Some(Key::V),
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::CTRL,
                },
                egui::Event::Paste("pasted".into()),
            ],
            true,
        );
        frame(vec![egui::Event::Text("blocked".into())], false);
        let mut data = Vec::new();
        while let Ok(command) = output.try_recv() {
            if let TerminalCommand::Data(bytes) = command {
                data.push(bytes);
            }
        }
        assert_eq!(
            data,
            vec![b"typed".to_vec(), b"\x1b[200~pasted\x1b[201~".to_vec()]
        );
    }
}
