use super::{actions::vm_menu, App};
use eframe::egui;
pub struct Menubar;
impl Menubar {
    pub fn show(app: &mut App, ui: &mut egui::Ui) {
        egui::MenuBar::new().ui(ui, |ui| {
            ui.menu_button("Connection", |ui| {
                if ui.button("New connection…").clicked() {
                    app.prepare_connection("");
                    ui.close();
                }
                if ui.button("New standalone SSH/RDP connection…").clicked() {
                    app.open_standalone_connections();
                    ui.close();
                }
                ui.menu_button("Saved guest connections", |ui| {
                    for profile in app.config.guest_profiles.clone() {
                        if ui
                            .button(format!(
                                "{} · {} · {}",
                                profile.hostname,
                                profile.name,
                                profile.protocol.label()
                            ))
                            .clicked()
                        {
                            app.open_saved_guest(profile);
                            ui.close();
                        }
                    }
                    if app.config.guest_profiles.is_empty() {
                        ui.weak("Save a connection from a VM's context menu");
                    }
                });
                ui.separator();
                if ui.button("Exit").clicked() {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
            ui.menu_button("Console", |ui| {
                if let Some(index) = app
                    .active_tab
                    .filter(|&i| app.tabs.get(i).is_some_and(|t| !t.console.is_vm_console()))
                {
                    let tab = &app.tabs[index];
                    let profile = tab.console.guest_profile.as_ref().unwrap();
                    let (host, vm, name, id) = (
                        tab.host.clone(),
                        tab.vm.clone(),
                        tab.vm_name.clone(),
                        profile.id,
                    );
                    if profile.protocol == crate::guest_profiles::Protocol::Rdp
                        && ui.button("Send Ctrl+Alt+Del").clicked()
                    {
                        tab.console.send_cad();
                        ui.close();
                    }
                    if ui.button("Edit connection or reconnect…").clicked() {
                        app.edit_guest_profile(&host, &vm, &name, id);
                        ui.close();
                    }
                    if ui.button("Close connection").clicked() {
                        app.close_tab(index);
                        ui.close();
                    }
                    return;
                }
                let target = app
                    .active_tab
                    .and_then(|i| app.tabs.get(i))
                    .map(|t| (t.host.clone(), t.vm.clone(), t.vm_name.clone()));
                if let Some((host, vm, name)) = target {
                    if let Some(action) = vm_menu(app, ui, &host, &vm) {
                        app.apply_vm_action(&host, &vm, &name, action);
                    }
                } else {
                    ui.weak("Open a console from the inventory");
                }
            });
            ui.menu_button("View", |ui| {
                if ui.button("Preferences…").clicked() {
                    app.show_preferences = true;
                    ui.close();
                }
                ui.separator();
                if ui.button("Fullscreen (F11)").clicked() {
                    app.set_fullscreen(!app.fullscreen);
                    ui.close();
                }
                ui.checkbox(&mut app.config.show_sidebar, "Inventory");
                ui.checkbox(&mut app.config.show_statusbar, "Status bar");
                ui.separator();
                ui.menu_button("Theme", |ui| {
                    for theme in crate::config::ThemeMode::ALL {
                        if ui
                            .selectable_label(app.config.theme_mode() == theme, theme.label())
                            .clicked()
                        {
                            app.config.theme = Some(theme);
                            ui.close();
                        }
                    }
                });
                ui.checkbox(&mut app.config.swap_red_blue, "Swap red and blue");
                let mut audio = app.audio.enabled();
                if ui.checkbox(&mut audio, "Audio").changed() {
                    app.audio.set_enabled(audio);
                    app.config.audio_enabled = audio;
                }
                let mut remember = app.config.remember_passwords;
                if ui
                    .checkbox(&mut remember, "Remember vCenter logins")
                    .changed()
                {
                    app.set_remember_passwords(remember);
                }
            });
            ui.menu_button("Help", |ui| {
                ui.label("VM Remote Console");
                ui.label(env!("CARGO_PKG_VERSION"));
            });
        });
    }
}
