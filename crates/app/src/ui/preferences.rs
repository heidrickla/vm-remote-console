use super::App;
use crate::config::{Config, DisplayMode, ProxyType};
use eframe::egui;

pub struct Preferences {
    pub config: Config,
    pub baseline: Config,
    pub proxy_password: String,
    pub error: String,
    pub password_readable: bool,
    pub forget_proxy: Option<crate::config::ProxyPreferences>,
}

pub fn show(app: &mut App, ctx: &egui::Context) {
    if !app.show_preferences {
        return;
    }
    let mut draft = app.preferences.take().unwrap_or_else(|| {
        let result = app.proxy_password(&app.config.proxy);
        let readable = result.is_ok();
        let error = result.as_ref().err().cloned().unwrap_or_default();
        Preferences {
            config: app.config.clone(),
            baseline: app.config.clone(),
            proxy_password: result.ok().flatten().unwrap_or_default(),
            error,
            password_readable: readable,
            forget_proxy: None,
        }
    });
    let previous_identity = (
        draft.config.proxy.credential_host(),
        draft.config.proxy.username.clone(),
    );
    let mut open = true;
    let mut save = false;
    let mut cancel = false;
    egui::Window::new("Preferences").open(&mut open).collapsible(false)
        .default_width(560.0).show(ctx,|ui| {
            ui.heading("Connection proxy for remote virtual machines");
            ui.checkbox(&mut draft.config.proxy.enabled,"Enable connection proxy");
            ui.add_enabled_ui(draft.config.proxy.enabled,|ui| {
                egui::Grid::new("proxy_settings").num_columns(2).show(ui,|ui| {
                    ui.label("Type");
                    egui::ComboBox::from_id_salt("proxy_type").selected_text(match draft.config.proxy.kind {ProxyType::HttpConnect=>"HTTP CONNECT",ProxyType::Socks5=>"SOCKS5"}).show_ui(ui,|ui| {
                        ui.selectable_value(&mut draft.config.proxy.kind,ProxyType::HttpConnect,"HTTP CONNECT");
                        ui.selectable_value(&mut draft.config.proxy.kind,ProxyType::Socks5,"SOCKS5");
                    }); ui.end_row();
                    ui.label("Host");ui.text_edit_singleline(&mut draft.config.proxy.host);ui.end_row();
                    ui.label("Port");ui.add(egui::DragValue::new(&mut draft.config.proxy.port).range(1..=65535));ui.end_row();
                    ui.label("Username");ui.text_edit_singleline(&mut draft.config.proxy.username);ui.end_row();
                    ui.label("Password");if ui.add(egui::TextEdit::singleline(&mut draft.proxy_password).password(true)).changed() {draft.password_readable=true;draft.error.clear();}ui.end_row();
                });
                if ui.small_button("Forget proxy password").clicked() {
                    draft.forget_proxy = Some(draft.config.proxy.clone());
                    draft.proxy_password.clear();
                    draft.config.proxy.username.clear();
                    draft.password_readable = true;
                }
            });
            ui.small("Used for new vCenter and console connections. Proxy passwords are kept in the operating system credential store.");
            ui.separator();
            ui.heading("Display behavior");
            egui::ComboBox::from_id_salt("display_mode").selected_text(draft.config.display_mode.label()).show_ui(ui,|ui| {
                for mode in [DisplayMode::Fit,DisplayMode::ResizeGuest,DisplayMode::Stretch] {
                    ui.selectable_value(&mut draft.config.display_mode,mode,mode.label());
                }
            });
            ui.small("Guest resizing uses the VM's advertised resolution-control capability.");
            ui.separator();
            ui.heading("Graphics");
            ui.checkbox(&mut draft.config.hardware_acceleration,"Hardware acceleration");
            ui.label(format!("Current renderer: {}",app.renderer_info));
            ui.small("Hardware acceleration changes take effect after restarting the application. Software mode requires a CPU graphics adapter.");
            ui.separator();
            ui.heading("Appearance and sound");
            egui::ComboBox::from_id_salt("appearance-theme").selected_text(draft.config.theme_mode().label()).show_ui(ui, |ui| {
                for theme in crate::config::ThemeMode::ALL { ui.selectable_value(&mut draft.config.theme, Some(theme), theme.label()); }
            });
            ui.checkbox(&mut draft.config.swap_red_blue,"Swap red and blue");
            ui.checkbox(&mut draft.config.audio_enabled,"Audio");
            ui.separator();
            if !draft.error.is_empty() {ui.colored_label(egui::Color32::LIGHT_RED,&draft.error);}
            ui.horizontal(|ui| {save=ui.button("Save").clicked();cancel=ui.button("Cancel").clicked();});
        });
    if previous_identity
        != (
            draft.config.proxy.credential_host(),
            draft.config.proxy.username.clone(),
        )
    {
        match app.proxy_password(&draft.config.proxy) {
            Ok(password) => {
                draft.proxy_password = password.unwrap_or_default();
                draft.password_readable = true;
            }
            Err(e) => {
                draft.proxy_password.clear();
                draft.password_readable = false;
                draft.error = e;
            }
        }
    }
    if save {
        if draft.config.proxy.enabled
            && !draft.config.proxy.username.is_empty()
            && !draft.password_readable
        {
            draft.error = "Enter the proxy password before saving these connection settings".into();
            app.preferences = Some(draft);
            return;
        }
        if let Err(e) = app.save_preferences(
            &draft.config,
            &draft.baseline,
            &draft.proxy_password,
            draft.forget_proxy.as_ref(),
        ) {
            draft.error = e;
            app.preferences = Some(draft);
            return;
        }
        app.show_preferences = false;
        app.status = "Preferences saved".into();
    } else if !open || cancel {
        app.show_preferences = false;
    } else {
        app.preferences = Some(draft);
    }
}
