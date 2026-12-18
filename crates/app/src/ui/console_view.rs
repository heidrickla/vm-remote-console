//! Retained framebuffer texture and guest-relative focused input.
use super::App;
use eframe::egui;
use mks::client::Command;

pub struct ConsoleView;
impl ConsoleView {
    pub fn show(app: &mut App, ui: &mut egui::Ui) {
        Self::show_with_input(app, ui, true);
    }
    pub fn show_with_input(app: &mut App, ui: &mut egui::Ui, allow_input: bool) {
        let allow_input = allow_input
            && app.guest_input_allowed()
            && (app.fullscreen || !super::sidebar::Sidebar::editing_group(ui.ctx()))
            && !egui::Popup::is_any_open(ui.ctx());
        let Some(index) = app.active_tab.filter(|i| *i < app.tabs.len()) else {
            ui.label("Select a VM from the connection sidebar.");
            return;
        };
        let console = &mut app.tabs[index].console;
        if console.terminal.is_some() {
            let edit = console.state != crate::console::ConsoleState::Connected
                && ui.button("Edit connection or reconnect…").clicked();
            super::terminal::show(console, ui, allow_input);
            if edit {
                let tab = &app.tabs[index];
                let (host, vm, name, id) = (
                    tab.host.clone(),
                    tab.vm.clone(),
                    tab.vm_name.clone(),
                    tab.console.guest_profile.as_ref().unwrap().id,
                );
                app.edit_guest_profile(&host, &vm, &name, id);
            }
            return;
        }
        if console.state != crate::console::ConsoleState::Connected {
            ui.label(format!(
                "{}: {}",
                console.display_name(),
                console.state.label()
            ));
            if let Some(detail) = console.state.detail() {
                ui.label(detail);
            }
            if let Some(profile) = console
                .guest_profile
                .as_ref()
                .filter(|_| ui.button("Edit connection or reconnect…").clicked())
            {
                let id = profile.id;
                let tab = &app.tabs[index];
                let (host, vm, name) = (tab.host.clone(), tab.vm.clone(), tab.vm_name.clone());
                app.edit_guest_profile(&host, &vm, &name, id);
            }
            return;
        }
        let size = match console.fb.try_lock() {
            Ok(fb) => {
                console.cursor = fb.cursor.clone();
                if fb.width == 0 || fb.height == 0 {
                    ui.label("Waiting for framebuffer");
                    return;
                }
                let size = [fb.width as usize, fb.height as usize];
                if console.texture.is_none()
                    || console.texture_revision != Some(fb.revision)
                    || console.texture_swap != app.config.swap_red_blue
                {
                    let mut image = egui::ColorImage::from_rgba_unmultiplied(size, &fb.pixels);
                    if app.config.swap_red_blue {
                        for p in image.pixels_mut() {
                            *p = egui::Color32::from_rgba_unmultiplied(p.b(), p.g(), p.r(), p.a());
                        }
                    }
                    if let Some(texture) = &mut console.texture {
                        texture.set(image, egui::TextureOptions::LINEAR);
                    } else {
                        console.texture = Some(ui.ctx().load_texture(
                            format!("console-{}-{}", console.host, console.vm),
                            image,
                            egui::TextureOptions::LINEAR,
                        ));
                    }
                    console.texture_revision = Some(fb.revision);
                    console.texture_swap = app.config.swap_red_blue;
                }
                size
            }
            Err(_) => {
                let Some(texture) = console.texture.as_ref() else {
                    ui.label("Updating framebuffer");
                    return;
                };
                texture.resolution()
            }
        };
        let available = ui.available_size();
        if available.x <= 0.0 || available.y <= 0.0 {
            return;
        }
        let pixels_per_point = ui.ctx().pixels_per_point();
        let window_mode = ui.input(|i| {
            if app.fullscreen || i.viewport().fullscreen == Some(true) {
                crate::display::WindowMode::Fullscreen
            } else if i.viewport().maximized == Some(true) {
                crate::display::WindowMode::Maximized
            } else {
                crate::display::WindowMode::Floating
            }
        });
        let actions = console.display.update(
            ui.input(|i| i.time),
            app.config.display_mode,
            crate::display::target_size(available, pixels_per_point),
            [size[0] as u16, size[1] as u16],
            console.server_caps & mks::consts::server_caps::REQUEST_RESOLUTION != 0,
            window_mode,
        );
        if let Some([width, height]) = actions.request {
            let _ = console.cmd_tx.send(Command::RequestResolution {
                width: width.into(),
                height: height.into(),
            });
        }
        if let Some([width, height]) = actions.window_guest_size {
            if let Some(inner) = ui.input(|i| i.viewport().inner_rect) {
                let desired = egui::vec2(width as f32, height as f32) / pixels_per_point
                    + inner.size()
                    - available;
                let maximum = ui
                    .input(|i| i.viewport().monitor_size)
                    .unwrap_or(egui::vec2(16384.0, 16384.0));
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::InnerSize(
                    desired.max(egui::vec2(800.0, 600.0)).min(maximum),
                ));
            }
        }
        let display = crate::display::canvas_size(app.config.display_mode, available, size);
        let texture = console.texture.as_ref().expect("uploaded texture");
        let response = ui.add(
            egui::Image::new(texture)
                .fit_to_exact_size(display)
                .maintain_aspect_ratio(false)
                .sense(egui::Sense::click_and_drag()),
        );
        draw_cursor(console, ui, response.rect, size, allow_input);
        if !allow_input {
            console.release_input();
            response.surrender_focus();
            return;
        }
        if response.clicked() {
            response.request_focus();
            console.grabbed = true;
        }
        let window_focused = ui.input(|i| i.focused);
        if response.lost_focus() || !window_focused {
            console.release_input();
        }
        if !window_focused {
            return;
        }
        if console.is_vm_console() && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            console.release_input();
            response.surrender_focus();
        }
        let grabbed = console.grabbed;
        let events = ui.input(|i| i.events.clone());
        let modifiers_only = |key: egui::Key| {
            matches!(
                key,
                egui::Key::ShiftLeft
                    | egui::Key::ShiftRight
                    | egui::Key::ControlLeft
                    | egui::Key::ControlRight
                    | egui::Key::AltLeft
                    | egui::Key::AltRight
                    | egui::Key::SuperLeft
                    | egui::Key::SuperRight
            )
        };
        let mapped_text=events.iter().any(|e|matches!(e,egui::Event::Key{key,pressed:true,..} if !modifiers_only(*key)&&crate::keymap::vscan(*key).is_some()));
        for event in events {
            match event {
                egui::Event::PointerMoved(pos)
                    if response.rect.contains(pos)
                        || app.tabs[index].console.pointer_buttons != 0 =>
                {
                    let (x, y) = guest_position(response.rect, pos, size);
                    let buttons = app.tabs[index].console.pointer_buttons;
                    app.send_pointer(index, x, y, buttons, 0, 0);
                }
                egui::Event::PointerButton {
                    pos,
                    button,
                    pressed,
                    ..
                } if response.rect.contains(pos)
                    || (!pressed
                        && app.tabs[index].console.pointer_buttons & button_mask(button) != 0) =>
                {
                    let (x, y) = guest_position(response.rect, pos, size);
                    let previous = app.tabs[index].console.pointer_buttons;
                    let mask = button_mask(button);
                    let buttons = if pressed {
                        previous | mask
                    } else {
                        previous & !mask
                    };
                    app.send_pointer(index, x, y, buttons, 0, 0);
                }
                egui::Event::MouseWheel { delta, .. } if response.hovered() => {
                    let pos = ui
                        .input(|i| i.pointer.hover_pos())
                        .unwrap_or(response.rect.min);
                    let (x, y) = guest_position(response.rect, pos, size);
                    let buttons = app.tabs[index].console.pointer_buttons;
                    app.send_pointer(
                        index,
                        x,
                        y,
                        buttons,
                        delta.x.signum() as i8,
                        delta.y.signum() as i8,
                    );
                }
                egui::Event::Key {
                    key,
                    physical_key,
                    pressed,
                    modifiers,
                    ..
                } if grabbed
                    && (key != egui::Key::Escape || !app.tabs[index].console.is_vm_console()) =>
                {
                    if app.tabs[index]
                        .console
                        .guest_profile
                        .as_ref()
                        .is_some_and(|p| p.protocol == crate::guest_profiles::Protocol::Rdp)
                    {
                        rdp_key(
                            &mut app.tabs[index].console,
                            physical_key.unwrap_or(key),
                            pressed,
                            modifiers,
                        );
                        continue;
                    }
                    if let Some(vscan) = crate::keymap::vscan(physical_key.unwrap_or(key)) {
                        let console = &mut app.tabs[index].console;
                        if pressed {
                            console.pressed_keys.insert(vscan);
                        } else {
                            console.pressed_keys.remove(&vscan);
                        }
                        let _ = console.cmd_tx.send(Command::KeyVScan {
                            vscan,
                            down: pressed,
                        });
                    }
                }
                egui::Event::Paste(text) if grabbed => {
                    let _ = app.tabs[index]
                        .console
                        .cmd_tx
                        .send(Command::SendText(text.chars().map(u32::from).collect()));
                }
                egui::Event::Text(text)
                    if grabbed
                        && (!mapped_text
                            || app.tabs[index].console.guest_profile.as_ref().is_some_and(
                                |p| p.protocol == crate::guest_profiles::Protocol::Rdp,
                            )) =>
                {
                    let _ = app.tabs[index]
                        .console
                        .cmd_tx
                        .send(Command::SendText(text.chars().map(u32::from).collect()));
                }
                _ => {}
            }
        }
    }
}
fn rdp_key(
    console: &mut crate::console::ConsoleTab,
    key: egui::Key,
    down: bool,
    modifiers: egui::Modifiers,
) {
    use egui::Key;
    let modifier_codes = [29, 56, 42, 347];
    let is_modifier = matches!(
        key,
        Key::ControlLeft
            | Key::ControlRight
            | Key::AltLeft
            | Key::AltRight
            | Key::ShiftLeft
            | Key::ShiftRight
            | Key::SuperLeft
            | Key::SuperRight
    );
    if key == Key::AltRight {
        console.rdp_alt_graph = down;
    }
    if !down {
        if let Some(code) = crate::keymap::vscan(key) {
            if console.pressed_keys.remove(&code) {
                let _ = console.cmd_tx.send(Command::KeyVScan {
                    vscan: code,
                    down: false,
                });
            }
        }
        for code in modifier_codes {
            if console.pressed_keys.remove(&code) {
                let _ = console.cmd_tx.send(Command::KeyVScan {
                    vscan: code,
                    down: false,
                });
            }
        }
        return;
    }
    if is_modifier {
        return;
    }
    let printable = key.name().chars().count() == 1 || key == Key::Space;
    if printable
        && ((!modifiers.ctrl && !modifiers.alt && !modifiers.mac_cmd) || console.rdp_alt_graph)
    {
        return;
    }
    if down {
        for (enabled, code) in [
            (modifiers.ctrl, 29),
            (modifiers.alt, 56),
            (modifiers.shift, 42),
            (modifiers.mac_cmd, 347),
        ] {
            if enabled && console.pressed_keys.insert(code) {
                let _ = console.cmd_tx.send(Command::KeyVScan {
                    vscan: code,
                    down: true,
                });
            }
        }
    }
    if let Some(code) = crate::keymap::vscan(key) {
        if down {
            console.pressed_keys.insert(code);
        } else {
            console.pressed_keys.remove(&code);
        }
        let _ = console.cmd_tx.send(Command::KeyVScan { vscan: code, down });
    }
}
fn draw_cursor(
    console: &mut crate::console::ConsoleTab,
    ui: &mut egui::Ui,
    canvas: egui::Rect,
    guest: [usize; 2],
    allow_input: bool,
) {
    let cursor = &console.cursor;
    let pointer = ui
        .input(|input| input.pointer.hover_pos())
        .filter(|pos| canvas.contains(*pos));
    if allow_input && pointer.is_some() && (cursor.shape.is_some() || !cursor.visible) {
        ui.ctx().set_cursor_icon(egui::CursorIcon::None);
    }
    let Some(shape) = &cursor.shape else {
        return;
    };
    if shape.rgba.is_empty() || !cursor.visible {
        return;
    }
    if console.cursor_texture_revision != Some(cursor.shape_revision) {
        let image = egui::ColorImage::from_rgba_unmultiplied(shape.size, &shape.rgba);
        if let Some(texture) = &mut console.cursor_texture {
            texture.set(image, egui::TextureOptions::NEAREST);
        } else {
            console.cursor_texture = Some(ui.ctx().load_texture(
                format!("cursor-{}-{}", console.host, console.vm),
                image,
                egui::TextureOptions::NEAREST,
            ));
        }
        console.cursor_texture_revision = Some(cursor.shape_revision);
    }
    let scale = canvas.size() / egui::vec2(guest[0] as f32, guest[1] as f32);
    let position = if allow_input { pointer } else { None }.unwrap_or_else(|| {
        let (x, y) = cursor
            .position
            .map(|(x, y)| (i32::from(x), i32::from(y)))
            .unwrap_or(console.pointer_position);
        canvas.min + egui::vec2(x as f32, y as f32) * scale
    });
    let rect = egui::Rect::from_min_size(
        position - egui::vec2(shape.hotspot[0] as f32, shape.hotspot[1] as f32) * scale,
        egui::vec2(shape.size[0] as f32, shape.size[1] as f32) * scale,
    );
    ui.painter()
        .with_clip_rect(canvas.intersect(ui.clip_rect()))
        .image(
            console
                .cursor_texture
                .as_ref()
                .expect("uploaded cursor")
                .id(),
            rect,
            egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
            egui::Color32::WHITE,
        );
}
fn button_mask(button: egui::PointerButton) -> u32 {
    // VMware PointerEvent2 uses a different order from classic RFB.
    match button {
        egui::PointerButton::Primary => 1,
        egui::PointerButton::Secondary => 2,
        egui::PointerButton::Middle => 4,
        egui::PointerButton::Extra1 => 8,
        egui::PointerButton::Extra2 => 16,
    }
}
fn guest_position(rect: egui::Rect, pos: egui::Pos2, size: [usize; 2]) -> (i32, i32) {
    (
        ((pos.x - rect.min.x) / rect.width() * size[0] as f32)
            .floor()
            .clamp(0.0, size[0].saturating_sub(1) as f32) as i32,
        ((pos.y - rect.min.y) / rect.height() * size[1] as f32)
            .floor()
            .clamp(0.0, size[1].saturating_sub(1) as f32) as i32,
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cursor_sprite_tracks_hover_without_reuploading_desktop_or_cursor_shape() {
        let mut console =
            crate::console::ConsoleTab::new("vm".into(), "VM".into(), "fixture.test".into());
        console.cursor.shape = Some(std::sync::Arc::new(mks::cursor::CursorShape {
            size: [2, 2],
            hotspot: [1, 1],
            rgba: [255, 0, 0, 255].repeat(4),
        }));
        console.cursor.shape_revision = 1;
        let ctx = egui::Context::default();
        let canvas = egui::Rect::from_min_size(egui::pos2(20.0, 30.0), egui::vec2(200.0, 100.0));
        let mut texture_id = None;
        for pos in [egui::pos2(50.0, 60.0), egui::pos2(80.0, 90.0)] {
            let output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(400.0, 300.0),
                    )),
                    events: vec![egui::Event::PointerMoved(pos)],
                    focused: true,
                    ..Default::default()
                },
                |ui| draw_cursor(&mut console, ui, canvas, [100, 100], true),
            );
            assert_eq!(output.platform_output.cursor_icon, egui::CursorIcon::None);
            let id = console.cursor_texture.as_ref().unwrap().id();
            assert_eq!(*texture_id.get_or_insert(id), id);
            assert!(output.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Mesh(mesh) if mesh.texture_id == id && mesh.calc_bounds().min == pos - egui::vec2(2.0,1.0))), "cursor sprite must follow hover and apply scaled hotspot");
            assert_eq!(console.fb.lock().unwrap().revision, 0);
            output.drop_without_applying_deltas();
        }
        console.cursor.visible = false;
        let output = ctx.run_ui(Default::default(), |ui| {
            draw_cursor(&mut console, ui, canvas, [100, 100], true)
        });
        assert!(!output.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Mesh(mesh) if Some(mesh.texture_id) == texture_id)));
        output.drop_without_applying_deltas();
        console.disconnect();
        assert!(console.cursor.shape.is_none() && console.cursor_texture.is_none());
    }
    fn frame(app: &mut App, ctx: &egui::Context, events: Vec<egui::Event>) {
        let output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(400.0, 300.0),
                )),
                events,
                focused: true,
                ..Default::default()
            },
            |ui| ConsoleView::show(app, ui),
        );
        output.drop_without_applying_deltas();
    }
    fn button(button: egui::PointerButton, pressed: bool) -> egui::Event {
        egui::Event::PointerButton {
            pos: egui::pos2(40.0, 40.0),
            button,
            pressed,
            modifiers: Default::default(),
        }
    }
    #[test]
    fn canvas_preserves_coalesced_mouse_transitions_and_vmware_button_order() {
        let mut app = App::from_config(crate::config::Config::default(), None);
        let mut console =
            crate::console::ConsoleTab::new("vm".into(), "VM".into(), "fixture.test".into());
        console.state = crate::console::ConsoleState::Connected;
        console.fb.lock().unwrap().resize(100, 100).unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        console.cmd_tx = tx;
        app.tabs.push(crate::ui::app::Tab {
            vm: "vm".into(),
            vm_name: "VM".into(),
            host: "fixture.test".into(),
            console,
        });
        app.active_tab = Some(0);
        let ctx = egui::Context::default();
        frame(&mut app, &ctx, vec![]);
        for (mouse, expected) in [
            (egui::PointerButton::Primary, 1),
            (egui::PointerButton::Secondary, 2),
            (egui::PointerButton::Middle, 4),
        ] {
            frame(
                &mut app,
                &ctx,
                vec![
                    egui::Event::PointerMoved(egui::pos2(40.0, 40.0)),
                    button(mouse, true),
                    button(mouse, false),
                ],
            );
            let mut masks = Vec::new();
            while let Ok(command) = rx.try_recv() {
                if let Command::Pointer { buttons, .. } = command {
                    masks.push(buttons);
                }
            }
            assert!(
                masks.windows(2).any(|pair| pair == [expected, 0]),
                "missing down/up for {mouse:?}: {masks:?}"
            );
        }
        // A secondary drag owns its release even without keyboard capture.
        frame(
            &mut app,
            &ctx,
            vec![button(egui::PointerButton::Secondary, true)],
        );
        while rx.try_recv().is_ok() {}
        let outside = egui::pos2(600.0, 400.0);
        frame(
            &mut app,
            &ctx,
            vec![
                egui::Event::PointerMoved(outside),
                egui::Event::PointerButton {
                    pos: outside,
                    button: egui::PointerButton::Secondary,
                    pressed: false,
                    modifiers: Default::default(),
                },
            ],
        );
        let mut masks = Vec::new();
        while let Ok(command) = rx.try_recv() {
            if let Command::Pointer { buttons, .. } = command {
                masks.push(buttons);
            }
        }
        assert_eq!(
            masks,
            vec![2, 0],
            "drag motion and release belong to the original canvas"
        );
        assert_eq!(app.tabs[0].console.pointer_buttons, 0);
        frame(
            &mut app,
            &ctx,
            vec![
                egui::Event::PointerMoved(egui::pos2(40.0, 40.0)),
                button(egui::PointerButton::Primary, true),
                egui::Event::PointerMoved(outside),
                egui::Event::PointerButton {
                    pos: outside,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: Default::default(),
                },
            ],
        );
        let mut masks = Vec::new();
        while let Ok(command) = rx.try_recv() {
            if let Command::Pointer { buttons, .. } = command {
                masks.push(buttons);
            }
        }
        assert_eq!(
            masks,
            vec![0, 1, 1, 0],
            "route each coalesced event by its own position"
        );
        frame(
            &mut app,
            &ctx,
            vec![
                egui::Event::PointerButton {
                    pos: outside,
                    button: egui::PointerButton::Secondary,
                    pressed: true,
                    modifiers: Default::default(),
                },
                egui::Event::PointerButton {
                    pos: outside,
                    button: egui::PointerButton::Secondary,
                    pressed: false,
                    modifiers: Default::default(),
                },
            ],
        );
        let mut outside_commands = Vec::new();
        while let Ok(command) = rx.try_recv() {
            outside_commands.push(command);
        }
        assert!(outside_commands.len() <= 1 && outside_commands.iter().all(|command| matches!(command, Command::Pointer { buttons: 0, .. })), "an outside click may release prior focus but must not press a guest button: {outside_commands:?}");
        frame(
            &mut app,
            &ctx,
            vec![
                button(egui::PointerButton::Primary, true),
                button(egui::PointerButton::Primary, true),
                button(egui::PointerButton::Primary, false),
            ],
        );
        let mut masks = Vec::new();
        while let Ok(command) = rx.try_recv() {
            if let Command::Pointer { buttons, .. } = command {
                masks.push(buttons);
            }
        }
        assert!(
            masks.windows(3).any(|values| values == [1, 1, 0]),
            "repeated presses must not toggle a held button: {masks:?}"
        );
        app.tabs[0].console.pressed_keys.insert(29);
        frame(
            &mut app,
            &ctx,
            vec![
                egui::Event::PointerButton {
                    pos: outside,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: Default::default(),
                },
                egui::Event::PointerButton {
                    pos: outside,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: Default::default(),
                },
            ],
        );
        let mut released_key = false;
        while let Ok(command) = rx.try_recv() {
            if matches!(
                command,
                Command::KeyVScan {
                    vscan: 29,
                    down: false
                }
            ) {
                released_key = true;
            }
        }
        assert!(
            released_key && app.tabs[0].console.pressed_keys.is_empty(),
            "losing canvas focus must release keys while the window remains focused"
        );
        frame(&mut app, &ctx, vec![egui::Event::PointerMoved(outside)]);
        assert!(
            rx.try_recv().is_err(),
            "unowned motion outside the canvas must not move the guest pointer"
        );
    }
    #[test]
    fn pointer_coordinates_use_canvas_origin_and_scale() {
        let rect = egui::Rect::from_min_size(egui::pos2(260.0, 80.0), egui::vec2(960.0, 540.0));
        assert_eq!(
            guest_position(rect, egui::pos2(740.0, 350.0), [1920, 1080]),
            (960, 540)
        );
        assert_eq!(
            guest_position(rect, egui::pos2(0.0, 9999.0), [1920, 1080]),
            (0, 1079)
        );
    }
    #[test]
    fn rdp_shortcut_release_uses_the_pressed_route_and_text_uses_unicode() {
        let mut console = crate::console::ConsoleTab::new("vm".into(), "VM".into(), "vc".into());
        let (commands, mut output) = tokio::sync::mpsc::unbounded_channel();
        console.cmd_tx = commands;
        rdp_key(&mut console, egui::Key::A, true, egui::Modifiers::NONE);
        assert!(output.try_recv().is_err());
        rdp_key(&mut console, egui::Key::C, true, egui::Modifiers::CTRL);
        assert!(matches!(
            output.try_recv().unwrap(),
            Command::KeyVScan {
                vscan: 29,
                down: true
            }
        ));
        assert!(matches!(
            output.try_recv().unwrap(),
            Command::KeyVScan {
                vscan: 46,
                down: true
            }
        ));
        rdp_key(
            &mut console,
            egui::Key::ControlLeft,
            false,
            egui::Modifiers::NONE,
        );
        assert!(matches!(
            output.try_recv().unwrap(),
            Command::KeyVScan {
                vscan: 29,
                down: false
            }
        ));
        rdp_key(&mut console, egui::Key::C, false, egui::Modifiers::NONE);
        assert!(matches!(
            output.try_recv().unwrap(),
            Command::KeyVScan {
                vscan: 46,
                down: false
            }
        ));
        assert!(console.pressed_keys.is_empty());
        rdp_key(
            &mut console,
            egui::Key::AltRight,
            true,
            egui::Modifiers {
                ctrl: true,
                alt: true,
                ..Default::default()
            },
        );
        rdp_key(
            &mut console,
            egui::Key::Q,
            true,
            egui::Modifiers {
                ctrl: true,
                alt: true,
                ..Default::default()
            },
        );
        assert!(output.try_recv().is_err());
        console.release_input();
        assert!(!console.rdp_alt_graph);
        rdp_key(
            &mut console,
            egui::Key::ArrowLeft,
            true,
            egui::Modifiers::SHIFT,
        );
        assert!(console.pressed_keys.contains(&42) && console.pressed_keys.contains(&331));
        console.release_input();
        assert!(console.pressed_keys.is_empty());
    }
}
