use super::{App, Tab};
use crate::{
    console::{ConsoleState, ConsoleTab},
    guest_profiles::{self, GuestProfile, ProfileScope, Protocol},
};
use zeroize::Zeroizing;

pub struct Editor {
    connection: String,
    vm: String,
    vm_name: String,
    profile: GuestProfile,
    secret: Zeroizing<String>,
    error: String,
    secret_scope: String,
    load_failed: bool,
}
impl Editor {
    fn console_credentials(&self, app: &App) -> Result<(String, Zeroizing<String>), String> {
        if self.profile.protocol != Protocol::Console
            || !self.profile.belongs_to(&self.connection, &self.vm)
        {
            return Err("Select a matching VM console profile".into());
        }
        if !self.secret.is_empty() {
            return Ok((self.profile.username.clone(), self.secret.clone()));
        }
        if self.load_failed {
            return Err("The saved console password could not be read; enter it again".into());
        }
        let (username, password) = app
            .console_account(&self.connection)
            .ok_or("Connect to this VM's hypervisor or enter console credentials")?;
        Ok((username.to_owned(), Zeroizing::new(password.to_owned())))
    }
    fn standalone(app: &App) -> Self {
        let mut editor = Self::new(app, "", "", "Standalone servers");
        editor.profile.scope = ProfileScope::Standalone;
        editor.profile.name = "New server".into();
        editor.profile.hostname.clear();
        editor.profile.protocol = Protocol::Rdp;
        editor.profile.port = Protocol::Rdp.port();
        editor
    }
    fn fresh(&self, app: &App) -> Self {
        if self.profile.scope == ProfileScope::Standalone {
            Self::standalone(app)
        } else {
            Self::new(app, &self.connection, &self.vm, &self.vm_name)
        }
    }
    fn accepts(&self, profile: &GuestProfile) -> bool {
        self.profile.same_target(profile)
    }
    fn new(app: &App, connection: &str, vm: &str, name: &str) -> Self {
        let id = app
            .config
            .guest_profiles
            .iter()
            .map(|p| p.id)
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .unwrap_or(0);
        let mut editor = Self {
            connection: connection.into(),
            vm: vm.into(),
            vm_name: name.into(),
            profile: GuestProfile {
                id,
                connection: connection.into(),
                vm: vm.into(),
                name: "Default".into(),
                hostname: name.into(),
                ..Default::default()
            },
            secret: Zeroizing::new(String::new()),
            error: String::new(),
            secret_scope: String::new(),
            load_failed: false,
        };
        editor.secret_scope = editor.profile.credential_scope();
        editor
    }
    fn select(&mut self, app: &App, profile: GuestProfile) {
        self.profile = profile;
        self.load_secret(app);
    }
    fn load_secret(&mut self, app: &App) {
        self.secret_scope = self.profile.credential_scope();
        match app.passwords.load(&self.secret_scope, "secret") {
            Ok(secret) => {
                self.load_failed = false;
                self.secret = Zeroizing::new(secret.unwrap_or_default());
                self.error.clear();
            }
            Err(error) => {
                self.load_failed = true;
                self.secret.clear();
                self.error = error;
            }
        }
    }
    fn sync_scope(&mut self, app: &App) {
        if self.secret_scope != self.profile.credential_scope() {
            self.secret.clear();
            self.profile.fingerprint.clear();
            self.load_secret(app);
        }
    }
    fn save(&mut self, app: &mut App) -> bool {
        if self.profile.remember_password && self.load_failed && self.secret.is_empty() {
            self.error =
                "The saved secret could not be read; enter it before saving this account".into();
            return false;
        }
        match guest_profiles::save_profile(
            &mut app.config,
            &app.config_path,
            app.passwords.as_ref(),
            self.profile.clone(),
            Some(&self.secret),
        ) {
            Ok(()) => {
                self.error.clear();
                app.status = "Guest connection saved".into();
                true
            }
            Err(error) => {
                self.error = error;
                false
            }
        }
    }
}

impl App {
    pub fn open_standalone_connections(&mut self) {
        for tab in &mut self.tabs {
            tab.console.release_input();
        }
        self.guest_connections = Some(Editor::standalone(self));
    }
    pub fn open_saved_guest(&mut self, profile: GuestProfile) {
        let name = if profile.scope == ProfileScope::Standalone {
            profile.name.clone()
        } else {
            self.vms
                .get(&profile.connection)
                .and_then(|vms| vms.iter().find(|vm| vm.id == profile.vm))
                .map(|vm| vm.name.clone())
                .unwrap_or_else(|| profile.hostname.clone())
        };
        match self.passwords.load(&profile.credential_scope(), "secret") {
            Ok(Some(secret)) if profile.protocol != Protocol::Console => {
                self.connect_guest(profile, Zeroizing::new(secret), name)
            }
            Ok(None) if profile.protocol == Protocol::Ssh && !profile.private_key.is_empty() => {
                self.connect_guest(profile, Zeroizing::new(String::new()), name)
            }
            Ok(_) => self.edit_guest_profile(&profile.connection, &profile.vm, &name, profile.id),
            Err(error) => self.status = error,
        }
    }
    pub fn edit_guest_profile(&mut self, host: &str, vm: &str, name: &str, id: u64) {
        if let Some(profile) = self
            .config
            .guest_profiles
            .iter()
            .find(|p| {
                p.id == id
                    && p.scope == ProfileScope::Standalone
                    && host.is_empty()
                    && vm.is_empty()
            })
            .cloned()
        {
            self.open_standalone_connections();
            if let Some(mut editor) = self.guest_connections.take() {
                editor.select(self, profile);
                self.guest_connections = Some(editor);
            }
            return;
        }
        self.open_guest_connections(host, vm, name);
        if let Some(profile) = self
            .config
            .guest_profiles
            .iter()
            .find(|p| p.id == id && p.belongs_to(host, vm))
            .cloned()
        {
            if let Some(mut editor) = self.guest_connections.take() {
                editor.select(self, profile);
                self.guest_connections = Some(editor);
            }
        }
    }
    pub fn open_guest_connections(&mut self, host: &str, vm: &str, name: &str) {
        for tab in &mut self.tabs {
            tab.console.release_input();
        }
        let mut editor = Editor::new(self, host, vm, name);
        if let Some(profile) = self
            .config
            .guest_profiles
            .iter()
            .find(|p| p.belongs_to(host, vm))
            .cloned()
        {
            editor.select(self, profile);
        }
        self.guest_connections = Some(editor);
    }

    pub fn connect_guest(
        &mut self,
        profile: GuestProfile,
        secret: Zeroizing<String>,
        vm_name: String,
    ) {
        if let Err(error) = profile.validate() {
            self.status = error;
            return;
        }
        if profile.protocol == Protocol::Console {
            self.select_vm(profile.connection, profile.vm, vm_name);
            return;
        }
        for tab in &mut self.tabs {
            tab.console.release_input();
        }
        let proxy = match self.runtime_proxy() {
            Ok(proxy) => proxy,
            Err(error) => {
                self.status = error;
                return;
            }
        };
        let index = self.tabs.iter().position(|tab| {
            tab.console
                .guest_profile
                .as_ref()
                .is_some_and(|p| p.id == profile.id && p.same_target(&profile))
        });
        if let Some(index) = index {
            self.active_tab = Some(index);
            let console = &mut self.tabs[index].console;
            if console.state == ConsoleState::Connected
                && console.guest_profile.as_ref() == Some(&profile)
            {
                return;
            }
            console.start_guest(&self.rt, profile, secret, proxy);
        } else {
            let mut console = ConsoleTab::new(
                profile.vm.clone(),
                vm_name.clone(),
                profile.connection.clone(),
            );
            console.start_guest(&self.rt, profile.clone(), secret, proxy);
            self.tabs.push(Tab {
                host: profile.connection,
                vm: profile.vm,
                vm_name,
                console,
            });
            self.active_tab = Some(self.tabs.len() - 1);
        }
    }

    fn type_guest_field(&mut self, editor: &Editor, password: bool) {
        let Some(index) = self.tab_for(&editor.connection, &editor.vm) else {
            return;
        };
        if self.active_tab != Some(index)
            || !editor.profile.belongs_to(&editor.connection, &editor.vm)
        {
            return;
        }
        if self.tabs[index].console.state != ConsoleState::Connected {
            return;
        }
        let (username, secret) = match editor.console_credentials(self) {
            Ok(credentials) => credentials,
            Err(error) => {
                self.status = error;
                return;
            }
        };
        let text = if password { &*secret } else { &username };
        if !password && text.trim().is_empty() {
            self.status = "Enter a console username".into();
            return;
        }
        let _ = self.tabs[index]
            .console
            .cmd_tx
            .send(mks::client::Command::SendText(
                text.chars().map(u32::from).collect(),
            ));
        self.status = if password {
            "Password sent to the selected VM console"
        } else {
            "Username sent to the selected VM console"
        }
        .into();
    }
}

pub fn show(app: &mut App, ctx: &egui::Context) {
    if let Some(mut editor) = app.guest_connections.take() {
        let mut open = true;
        let mut connect = false;
        egui::Window::new(format!("Guest connections — {}", editor.vm_name)).id(egui::Id::unique("guest-connections"))
            .open(&mut open).default_size([720.0, 410.0]).min_size([560.0, 340.0]).show(ctx, |ui| {
                ui.set_min_size(ui.available_size());
                egui::Panel::left("guest-profile-list").default_size(195.0).size_range(150.0..=280.0).resizable(true).show(ui, |ui| {
                    let profiles: Vec<_> = app.config.guest_profiles.iter().filter(|p| editor.accepts(p)).cloned().collect();
                    for profile in profiles {
                        if ui.selectable_label(profile.id == editor.profile.id, format!("{} · {}", profile.name, profile.protocol.label())).clicked() { editor.select(app, profile); }
                    }
                    ui.separator();
                    if ui.button("New profile").clicked() { editor = editor.fresh(app); }
                    if ui.add_enabled(app.config.guest_profiles.iter().any(|p| p.id == editor.profile.id), egui::Button::new("Delete profile")).clicked() {
                        match guest_profiles::delete_profile(&mut app.config, &app.config_path, app.passwords.as_ref(), editor.profile.id) {
                            Ok(()) => {
                                let indexes: Vec<_> = app.tabs.iter().enumerate().filter(|(_,t)| t.console.guest_profile.as_ref().is_some_and(|p| p.id == editor.profile.id)).map(|(i,_)|i).collect();
                                for i in indexes.into_iter().rev() { app.close_tab(i); }
                                editor = editor.fresh(app);
                            }
                            Err(error) => editor.error = error,
                        }
                    }
                });
                egui::CentralPanel::default().show(ui, |ui| {
                    egui::Grid::new("guest-profile-fields").num_columns(2).spacing([14.0, 10.0]).show(ui, |ui| {
                        ui.label("Name"); ui.text_edit_singleline(&mut editor.profile.name); ui.end_row();
                        ui.label("Connection");
                        let previous = editor.profile.protocol;
                        egui::ComboBox::from_id_salt("guest-protocol").selected_text(previous.label()).show_ui(ui, |ui| {
                            for protocol in [Protocol::Console, Protocol::Ssh, Protocol::Rdp] { if protocol != Protocol::Console || editor.profile.scope == ProfileScope::VirtualMachine { ui.selectable_value(&mut editor.profile.protocol, protocol, protocol.label()); } }
                        }); ui.end_row();
                        if previous != editor.profile.protocol {
                            editor.profile.port = editor.profile.protocol.port(); editor.profile.fingerprint.clear(); editor.secret.clear();
                            if editor.profile.protocol != Protocol::Ssh { editor.profile.private_key.clear(); }
                            if editor.profile.protocol != Protocol::Rdp { editor.profile.domain.clear(); }
                        }
                        if editor.profile.protocol != Protocol::Console {
                            ui.label("Server host"); ui.text_edit_singleline(&mut editor.profile.hostname); ui.end_row();
                            ui.label("Port"); ui.add(egui::DragValue::new(&mut editor.profile.port).range(1..=65535)); ui.end_row();
                        }
                        ui.label("Username"); ui.text_edit_singleline(&mut editor.profile.username); ui.end_row();
                        if editor.profile.protocol == Protocol::Rdp { ui.label("Domain (optional)"); ui.text_edit_singleline(&mut editor.profile.domain); ui.end_row(); }
                        if editor.profile.protocol == Protocol::Ssh {
                            ui.label("Private key (optional)");
                            ui.horizontal(|ui| { ui.text_edit_singleline(&mut editor.profile.private_key); if ui.button("Browse…").clicked() { if let Some(path) = rfd::FileDialog::new().pick_file() { editor.profile.private_key = path.to_string_lossy().into(); } } }); ui.end_row();
                        }
                        editor.sync_scope(app);
                        ui.label(if editor.profile.private_key.is_empty() { "Password" } else { "Key passphrase" });
                        ui.add(egui::TextEdit::singleline(&mut *editor.secret).password(true)); ui.end_row();
                    });
                    ui.checkbox(&mut editor.profile.remember_password, "Remember in credential store");
                    if editor.profile.protocol == Protocol::Console {
                        ui.label("Leave the password blank to use the connected hypervisor account.");
                        ui.label("Focus the guest's login field, then send the matching value. No Enter or Tab is sent.");
                        let connected = app.tab_for(&editor.connection, &editor.vm).is_some_and(|i| app.active_tab == Some(i) && app.tabs[i].console.state == ConsoleState::Connected);
                        ui.horizontal(|ui| {
                            if ui.add_enabled(connected, egui::Button::new("Type username")).clicked() { app.type_guest_field(&editor, false); }
                            if ui.add_enabled(connected, egui::Button::new("Type password")).clicked() { app.type_guest_field(&editor, true); }
                        });
                    }
                    if !editor.error.is_empty() { ui.colored_label(ui.visuals().error_fg_color, &editor.error); }
                    ui.separator();
                    ui.horizontal(|ui| {
                        if ui.button("Save").clicked() { editor.save(app); }
                        if ui.button("Connect in tab").clicked() && editor.save(app) { connect = true; }
                    });
                });
            });
        if connect {
            let name = if editor.profile.scope == ProfileScope::Standalone {
                editor.profile.name.clone()
            } else {
                editor.vm_name
            };
            app.connect_guest(editor.profile, editor.secret, name);
        } else if open {
            app.guest_connections = Some(editor);
        }
    }
    show_identity(app, ctx);
}

pub(super) fn show_identity(app: &mut App, ctx: &egui::Context) {
    let pending = app.tabs.iter().enumerate().find_map(|(i, t)| {
        Some((
            i,
            t.console.guest_profile.clone()?,
            t.console.guest_identity_prompt.clone()?,
            t.vm_name.clone(),
        ))
    });
    let Some((index, mut profile, fingerprint, name)) = pending else {
        return;
    };
    if !profile_is_current(app, &profile) {
        app.tabs[index].console.guest_identity_prompt = None;
        app.tabs[index].console.guest_secret = None;
        app.status = "The saved connection changed; reconnect with its current settings".into();
        return;
    }
    let mut decision = None;
    egui::Window::new("Verify guest server identity")
        .collapsible(false)
        .resizable(false)
        .show(ctx, |ui| {
            ui.label(format!(
                "{} — {}:{}",
                profile.protocol.label(),
                profile.hostname,
                profile.port
            ));
            if !profile.fingerprint.is_empty() {
                ui.colored_label(ui.visuals().error_fg_color, "The server identity changed.");
                ui.label(format!("Previously: {}", profile.fingerprint));
            }
            ui.label("Verify this fingerprint with the server before accepting:");
            ui.monospace(&fingerprint);
            ui.horizontal(|ui| {
                if ui.button("Accept and remember").clicked() {
                    decision = Some(true);
                }
                if ui.button("Cancel").clicked() {
                    decision = Some(false);
                }
            });
        });
    if let Some(accept) = decision {
        app.tabs[index].console.guest_identity_prompt = None;
        if accept {
            let scope = profile.credential_scope();
            let secret = app.tabs[index]
                .console
                .guest_secret
                .take()
                .map(|s| s.to_string());
            match secret.map_or_else(
                || app.passwords.load(&scope, "secret"),
                |secret| Ok(Some(secret)),
            ) {
                Ok(secret) => {
                    profile.fingerprint = fingerprint;
                    match guest_profiles::save_profile(
                        &mut app.config,
                        &app.config_path,
                        app.passwords.as_ref(),
                        profile.clone(),
                        secret.as_deref(),
                    ) {
                        Ok(()) => app.connect_guest(
                            profile,
                            Zeroizing::new(secret.unwrap_or_default()),
                            name,
                        ),
                        Err(error) => app.status = error,
                    }
                }
                Err(error) => app.status = error,
            }
        } else {
            app.tabs[index].console.guest_secret = None;
        }
    }
}

fn profile_is_current(app: &App, profile: &GuestProfile) -> bool {
    app.config
        .guest_profiles
        .iter()
        .any(|current| current == profile)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, PasswordStore};
    #[derive(Default)]
    struct MemoryCredentials(std::sync::Mutex<std::collections::HashMap<(String, String), String>>);
    impl PasswordStore for MemoryCredentials {
        fn load(&self, host: &str, user: &str) -> Result<Option<String>, String> {
            Ok(self
                .0
                .lock()
                .unwrap()
                .get(&(host.into(), user.into()))
                .cloned())
        }
        fn save(&self, host: &str, user: &str, value: &str) -> Result<(), String> {
            self.0
                .lock()
                .unwrap()
                .insert((host.into(), user.into()), value.into());
            Ok(())
        }
        fn delete(&self, host: &str, user: &str) -> Result<(), String> {
            self.0.lock().unwrap().remove(&(host.into(), user.into()));
            Ok(())
        }
    }
    struct NoCredentials;
    impl PasswordStore for NoCredentials {
        fn load(&self, _: &str, _: &str) -> Result<Option<String>, String> {
            panic!("unexpected credential access")
        }
        fn save(&self, _: &str, _: &str, _: &str) -> Result<(), String> {
            panic!("unexpected credential access")
        }
        fn delete(&self, _: &str, _: &str) -> Result<(), String> {
            panic!("unexpected credential access")
        }
    }
    fn app() -> App {
        App::from_config(
            Config {
                audio_enabled: false,
                remember_passwords: false,
                ..Default::default()
            },
            None,
        )
    }
    fn profile() -> GuestProfile {
        GuestProfile {
            id: 1,
            connection: "vc".into(),
            vm: "vm".into(),
            name: "Account".into(),
            username: "fixture-user".into(),
            ..Default::default()
        }
    }
    #[test]
    fn standalone_tabs_select_by_profile_without_management_or_vm_identity() {
        let mut app = app();
        app.passwords = std::sync::Arc::new(NoCredentials);
        app.open_standalone_connections();
        let editor = app.guest_connections.take().unwrap();
        assert_eq!(editor.profile.scope, ProfileScope::Standalone);
        assert_eq!(editor.profile.protocol, Protocol::Rdp);
        assert!(!editor.accepts(&profile()));
        for id in 1..=2 {
            let saved = GuestProfile {
                scope: ProfileScope::Standalone,
                id,
                hostname: "server.test".into(),
                port: 22,
                username: "fixture".into(),
                name: format!("Server {id}"),
                protocol: Protocol::Ssh,
                ..Default::default()
            };
            assert!(saved.validate().is_ok());
            assert!(editor.accepts(&saved));
            let mut console = ConsoleTab::new(String::new(), saved.name.clone(), String::new());
            console.guest_profile = Some(saved.clone());
            console.state = ConsoleState::Connected;
            app.config.guest_profiles.push(saved.clone());
            app.tabs.push(Tab {
                host: String::new(),
                vm: String::new(),
                vm_name: saved.name.clone(),
                console,
            });
        }
        for index in [0, 1, 0] {
            let saved = app.config.guest_profiles[index].clone();
            app.connect_guest(saved.clone(), Zeroizing::new(String::new()), saved.name);
            assert_eq!(app.active_tab, Some(index));
            assert_eq!(app.tabs.len(), 2);
        }
        assert!(app.hosts.is_empty() && app.vms.is_empty() && app.logged_in.is_empty());
        assert!(app.tab_for("", "").is_none());
        app.type_guest_field(&editor, true);
        assert!(app.net_rx.try_recv().is_err());
        app.close_tab(0);
        assert_eq!(app.tabs.len(), 1);
        assert_eq!(app.tabs[0].console.guest_profile.as_ref().unwrap().id, 2);
        assert_eq!(app.tabs[0].console.state, ConsoleState::Connected);
    }
    #[test]
    fn unreadable_saved_secret_requires_an_explicit_edit_before_overwrite() {
        let mut app = app();
        app.passwords = std::sync::Arc::new(NoCredentials);
        let mut editor = Editor::new(&app, "vc", "vm", "VM");
        editor.profile = profile();
        editor.load_failed = true;
        assert!(!editor.save(&mut app));
        assert!(editor.error.contains("enter it"));
        assert!(app.config.guest_profiles.is_empty());
    }
    #[test]
    fn stale_identity_prompts_cannot_access_credentials_or_overwrite_current_profiles() {
        for variant in 0..5 {
            let mut app = app();
            app.passwords = std::sync::Arc::new(NoCredentials);
            let old = profile();
            let mut current = old.clone();
            match variant {
                0 => current.hostname.push('x'),
                1 => current.protocol = Protocol::Rdp,
                2 => current.username.push('x'),
                3 => current.name.push('x'),
                _ => {}
            }
            if variant != 4 {
                app.config.guest_profiles.push(current);
            }
            let mut console = ConsoleTab::new("vm".into(), "VM".into(), "vc".into());
            console.guest_profile = Some(old);
            console.guest_identity_prompt = Some("fingerprint".into());
            console.guest_secret = Some(Zeroizing::new("one-use-fixture".into()));
            app.tabs.push(Tab {
                host: "vc".into(),
                vm: "vm".into(),
                vm_name: "VM".into(),
                console,
            });
            let before = app.config.guest_profiles.clone();
            let ctx = egui::Context::default();
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                show_identity(&mut app, ui.ctx())
            });
            output.textures_delta.clear();
            assert!(
                app.tabs[0].console.guest_identity_prompt.is_none()
                    && app.tabs[0].console.guest_secret.is_none()
            );
            assert_eq!(app.config.guest_profiles, before);
        }
        let mut app = app();
        let profile = profile();
        app.config.guest_profiles.push(profile.clone());
        assert!(profile_is_current(&app, &profile));
    }
    #[test]
    fn console_credential_entry_requires_the_active_matching_console() {
        let mut app = app();
        let mut editor = Editor::new(&app, "vc", "vm", "VM");
        editor.profile.username = "fixture-user".into();
        editor.secret = Zeroizing::new("fixture-value".into());
        let mut console = ConsoleTab::new("vm".into(), "VM".into(), "vc".into());
        console.state = ConsoleState::Connected;
        let (commands, mut output) = tokio::sync::mpsc::unbounded_channel();
        console.cmd_tx = commands;
        app.tabs.push(Tab {
            host: "vc".into(),
            vm: "vm".into(),
            vm_name: "VM".into(),
            console,
        });
        app.type_guest_field(&editor, true);
        assert!(output.try_recv().is_err());
        app.active_tab = Some(0);
        editor.profile.vm = "other".into();
        app.type_guest_field(&editor, true);
        assert!(output.try_recv().is_err());
        editor.profile.vm = "vm".into();
        app.type_guest_field(&editor, false);
        assert!(
            matches!(output.try_recv().unwrap(), mks::client::Command::SendText(text) if text == "fixture-user".chars().map(u32::from).collect::<Vec<_>>())
        );
        app.type_guest_field(&editor, true);
        assert!(
            matches!(output.try_recv().unwrap(), mks::client::Command::SendText(text) if text == "fixture-value".chars().map(u32::from).collect::<Vec<_>>())
        );
        app.tabs[0].console.state = ConsoleState::Closed("fixture".into());
        app.type_guest_field(&editor, true);
        assert!(output.try_recv().is_err());
    }
    #[test]
    fn blank_console_credentials_use_only_the_matching_hypervisor_account() {
        let mut app = app();
        app.passwords = std::sync::Arc::new(NoCredentials);
        for (host, username, password) in [
            ("vc", "hypervisor-user", "hypervisor-fixture"),
            ("other", "other-user", "other-fixture"),
        ] {
            app.logged_in.push(host.into());
            app.accounts.insert(
                host.into(),
                super::super::app::SessionAccount {
                    username: username.into(),
                    password: Some(Zeroizing::new(password.into())),
                },
            );
        }
        let mut editor = Editor::new(&app, "vc", "vm", "VM");
        editor.profile.username = "unused-guest-user".into();
        assert_eq!(
            editor.console_credentials(&app).unwrap(),
            (
                "hypervisor-user".into(),
                Zeroizing::new("hypervisor-fixture".into())
            )
        );
        let mut console = ConsoleTab::new("vm".into(), "VM".into(), "vc".into());
        console.state = ConsoleState::Connected;
        let (commands, mut output) = tokio::sync::mpsc::unbounded_channel();
        console.cmd_tx = commands;
        app.tabs.push(Tab {
            host: "vc".into(),
            vm: "vm".into(),
            vm_name: "VM".into(),
            console,
        });
        app.active_tab = Some(0);
        for password in [false, true] {
            app.type_guest_field(&editor, password);
            let expected = if password {
                "hypervisor-fixture"
            } else {
                "hypervisor-user"
            };
            assert!(
                matches!(output.try_recv().unwrap(), mks::client::Command::SendText(text) if text == expected.chars().map(u32::from).collect::<Vec<_>>())
            );
            assert!(
                output.try_recv().is_err(),
                "send only the selected value, without Tab or Enter"
            );
        }
        assert!(
            editor.secret.is_empty(),
            "derived password never enters the editor or profile store"
        );
        editor.secret = Zeroizing::new("guest-fixture".into());
        assert_eq!(
            editor.console_credentials(&app).unwrap(),
            (
                "unused-guest-user".into(),
                Zeroizing::new("guest-fixture".into())
            )
        );
        editor.load_failed = true;
        assert!(
            editor.console_credentials(&app).is_ok(),
            "a nonempty explicit password can replace an unreadable value"
        );
        editor.secret.clear();
        assert!(
            editor.console_credentials(&app).is_err(),
            "unreadable is different from absent"
        );
        editor.load_failed = false;
        editor.profile.protocol = Protocol::Ssh;
        assert!(editor.console_credentials(&app).is_err());
        editor.profile.protocol = Protocol::Rdp;
        assert!(editor.console_credentials(&app).is_err());
        editor.profile.protocol = Protocol::Console;
        editor.profile.scope = ProfileScope::Standalone;
        assert!(editor.console_credentials(&app).is_err());
        editor.profile.scope = ProfileScope::VirtualMachine;
        editor.profile.vm = "other-vm".into();
        assert!(editor.console_credentials(&app).is_err());
        editor.profile.vm = "vm".into();
        app.disconnect_host("vc");
        assert!(
            editor.console_credentials(&app).is_err(),
            "another connected hypervisor is never substituted"
        );
    }
    #[test]
    fn a_blank_console_account_can_be_saved_without_copying_hypervisor_credentials() {
        let mut app = app();
        let directory = tempfile::tempdir().unwrap();
        app.config_path = Some(directory.path().join("config.toml"));
        let credentials = std::sync::Arc::new(MemoryCredentials::default());
        app.passwords = credentials.clone();
        let mut editor = Editor::new(&app, "vc", "vm", "VM");
        assert!(editor.save(&mut app));
        let saved = &app.config.guest_profiles[0];
        assert!(saved.username.is_empty());
        assert!(saved.validate().is_ok());
        assert_eq!(saved.protocol, Protocol::Console);
        assert!(credentials.0.lock().unwrap().values().all(String::is_empty));
        let persisted: Config =
            toml::from_str(&std::fs::read_to_string(app.config_path.as_ref().unwrap()).unwrap())
                .unwrap();
        assert_eq!(persisted.guest_profiles, app.config.guest_profiles);
        for protocol in [Protocol::Ssh, Protocol::Rdp] {
            let mut native = saved.clone();
            native.protocol = protocol;
            native.port = protocol.port();
            assert!(native.validate().is_err());
        }
    }
    #[test]
    fn failed_secret_load_survives_edits_until_that_scope_loads_successfully() {
        struct ReadState(std::sync::atomic::AtomicBool);
        impl PasswordStore for ReadState {
            fn load(&self, _: &str, _: &str) -> Result<Option<String>, String> {
                if self.0.load(std::sync::atomic::Ordering::Relaxed) {
                    Err("fixture read failure".into())
                } else {
                    Ok(None)
                }
            }
            fn save(&self, _: &str, _: &str, _: &str) -> Result<(), String> {
                panic!("unexpected save")
            }
            fn delete(&self, _: &str, _: &str) -> Result<(), String> {
                panic!("unexpected delete")
            }
        }
        let mut app = app();
        let store = std::sync::Arc::new(ReadState(std::sync::atomic::AtomicBool::new(true)));
        app.passwords = store.clone();
        app.logged_in.push("vc".into());
        app.accounts.insert(
            "vc".into(),
            super::super::app::SessionAccount {
                username: "provider".into(),
                password: Some(Zeroizing::new("provider-fixture".into())),
            },
        );
        let mut editor = Editor::new(&app, "vc", "vm", "VM");
        editor.select(&app, profile());
        assert!(editor.console_credentials(&app).is_err());
        editor.profile.username.push('x');
        editor.sync_scope(&app);
        assert!(editor.load_failed && editor.console_credentials(&app).is_err());
        editor.profile.protocol = Protocol::Ssh;
        editor.sync_scope(&app);
        editor.profile.protocol = Protocol::Console;
        editor.sync_scope(&app);
        assert!(editor.load_failed && editor.console_credentials(&app).is_err());
        editor.secret = Zeroizing::new("explicit-fixture".into());
        assert!(editor.console_credentials(&app).is_ok());
        editor.secret.clear();
        assert!(editor.console_credentials(&app).is_err());
        assert!(!editor.save(&mut app));
        store.0.store(false, std::sync::atomic::Ordering::Relaxed);
        editor.profile.username.push('y');
        editor.sync_scope(&app);
        assert!(!editor.load_failed);
        assert_eq!(
            editor.console_credentials(&app).unwrap(),
            ("provider".into(), Zeroizing::new("provider-fixture".into()))
        );
    }
}
