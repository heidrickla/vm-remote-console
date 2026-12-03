//! UI state, host-scoped requests and console session ownership.
use super::{console_view::ConsoleView, menubar::Menubar, sidebar::Sidebar, statusbar::Statusbar};
use crate::audio::AudioSink;
use crate::config::{Config, NativePasswords, PasswordStore};
use crate::console::{ConsoleState, ConsoleTab};
use crate::net::{HostEvent, HostRequest, NetError, NetEvent, NetRequest, VmTaskOwner};
use eframe::egui;
use mks::tls::TlsPolicy;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use tokio::sync::mpsc;
use vcenter::VmSummary;

pub struct Tab {
    pub vm: String,
    pub vm_name: String,
    pub host: String,
    pub console: ConsoleTab,
}

#[derive(Clone)]
struct CertificatePrompt {
    host: String,
    thumbprint: String,
    console: Option<(String, String, url::Url)>,
}
struct LoginAttempt {
    username: String,
    password: String,
    remember_account: bool,
    proxy: Option<mks::proxy::ProxyConfig>,
    sent_generation: Option<u64>,
}
pub(super) struct SessionAccount {
    pub(super) username: String,
    pub(super) password: Option<zeroize::Zeroizing<String>>,
}
struct VmQuestionPrompt {
    host: String,
    generation: u64,
    vm: String,
    request_id: u64,
    owner: VmTaskOwner,
    question: vcenter::settings::VmQuestion,
    error: String,
    submitted: bool,
}
impl LoginAttempt {
    fn new(username: String, password: String) -> Self {
        Self {
            username,
            password,
            remember_account: true,
            proxy: None,
            sent_generation: None,
        }
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum DeferredHostAction {
    FreshLogin,
    RetryLogin,
    Disconnect,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CloseTransition {
    None,
    Cancel,
    AutoClose,
    Allow,
}
pub struct App {
    pub rt: tokio::runtime::Runtime,
    pub net_tx: mpsc::UnboundedSender<HostRequest>,
    pub net_rx: mpsc::Receiver<HostEvent>,
    pub config: Config,
    pub config_path: Option<std::path::PathBuf>,
    pub hosts: Vec<String>,
    pub logged_in: Vec<String>,
    pub vms: HashMap<String, Vec<VmSummary>>,
    pub tabs: Vec<Tab>,
    pub active_tab: Option<usize>,
    pub fullscreen: bool,
    fullscreen_exit: super::fullscreen::ExitControl,
    fullscreen_shortcut: Option<egui::Key>,
    pub show_connect: bool,
    pub connect_host: String,
    pub connect_username: String,
    pub connect_password: String,
    certificates: VecDeque<CertificatePrompt>,
    vm_questions: Vec<VmQuestionPrompt>,
    task_auth_paused: HashSet<(String, String, u64, VmTaskOwner)>,
    task_auth_needs_login: HashSet<(String, String, u64, VmTaskOwner)>,
    settings_tasks: HashSet<(String, String, u64)>,
    pending_logins: HashMap<String, LoginAttempt>,
    deferred_host_actions: HashMap<String, DeferredHostAction>,
    generations: HashMap<String, u64>,
    pub(crate) passwords: Arc<dyn PasswordStore>,
    restore_pending: bool,
    login_prompts: VecDeque<(String, String)>,
    pub(super) accounts: HashMap<String, SessionAccount>,
    pub selected_vm: Option<(String, String)>,
    pub inventory_search: String,
    pub(super) inventory_sync: crate::inventory::InventorySync,
    pub audio: AudioSink,
    pub status: String,
    pub renderer_info: String,
    pub show_preferences: bool,
    pub preferences: Option<super::preferences::Preferences>,
    pub settings: Option<super::vm_settings::SettingsDialog>,
    pub guest_connections: Option<super::guest_connections::Editor>,
    pub removable: super::removable::RemovableUi,
    settings_request_id: u64,
    next_ticket_id: u64,
    pending_tickets: HashMap<(String, String), u64>,
    last_audio_tab: Option<(String, String)>,
    close_pending: bool,
    auto_close_sent: bool,
}

pub fn endpoint(url: &url::Url) -> String {
    let mut authority = url.clone();
    authority.set_path("");
    authority.set_query(None);
    authority.set_fragment(None);
    authority[url::Position::BeforeHost..url::Position::AfterPort].to_ascii_lowercase()
}

fn vmware_question_choice_label(label: &str) -> &str {
    match label {
        "button.yes" => "Yes",
        "button.no" => "No",
        "button.ok" => "OK",
        "button.cancel" => "Cancel",
        "button.retry" => "Retry",
        _ => label,
    }
}

impl App {
    pub fn new() -> Self {
        let (config, path) = Config::load();
        Self::from_config(config, path)
    }
    pub fn from_config(config: Config, config_path: Option<std::path::PathBuf>) -> Self {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("tokio runtime");
        let (net_tx, net_req_rx) = mpsc::unbounded_channel();
        let (net_evt_tx, net_rx) = mpsc::channel(16);
        rt.spawn(crate::net::run(net_req_rx, net_evt_tx));
        let mut audio = AudioSink::new();
        audio.set_enabled(config.audio_enabled);
        let mut hosts = Vec::new();
        for saved in &config.hosts {
            if !hosts.contains(&saved.host) {
                hosts.push(saved.host.clone());
            }
        }
        Self {
            rt,
            net_tx,
            net_rx,
            config,
            config_path,
            hosts,
            logged_in: Vec::new(),
            vms: HashMap::new(),
            tabs: Vec::new(),
            active_tab: None,
            fullscreen: false,
            fullscreen_exit: super::fullscreen::ExitControl::default(),
            fullscreen_shortcut: None,
            show_connect: false,
            connect_host: String::new(),
            connect_username: String::new(),
            connect_password: String::new(),
            certificates: VecDeque::new(),
            vm_questions: Vec::new(),
            task_auth_paused: HashSet::new(),
            task_auth_needs_login: HashSet::new(),
            settings_tasks: HashSet::new(),
            pending_logins: HashMap::new(),
            deferred_host_actions: HashMap::new(),
            passwords: Arc::new(NativePasswords),
            restore_pending: true,
            login_prompts: VecDeque::new(),
            accounts: HashMap::new(),
            generations: HashMap::new(),
            selected_vm: None,
            inventory_search: String::new(),
            inventory_sync: crate::inventory::InventorySync::default(),
            audio,
            status: "ready".into(),
            renderer_info: "Default graphics adapter".into(),
            show_preferences: false,
            preferences: None,
            settings: None,
            guest_connections: None,
            removable: super::removable::RemovableUi::default(),
            settings_request_id: 0,
            next_ticket_id: 0,
            pending_tickets: HashMap::new(),
            last_audio_tab: None,
            close_pending: false,
            auto_close_sent: false,
        }
    }
    pub fn request(&self, host: &str, request: NetRequest) {
        let _ = self.request_checked(host, request);
    }

    pub(crate) fn request_checked(&self, host: &str, request: NetRequest) -> bool {
        if self.pending_logins.contains_key(host)
            && !matches!(
                request,
                NetRequest::Login { .. }
                    | NetRequest::NativeRelease { .. }
                    | NetRequest::VmQuestionAnswer { .. }
                    | NetRequest::VmTaskCancel { .. }
            )
        {
            return false;
        }
        self.net_tx
            .send(HostRequest {
                host: host.to_owned(),
                generation: self.generations.get(host).copied().unwrap_or(0),
                request,
            })
            .is_ok()
    }
    pub(crate) fn generation(&self, host: &str) -> u64 {
        self.generations.get(host).copied().unwrap_or(0)
    }
    fn console_unavailable(&self, host: &str, vm: &str) -> Option<&'static str> {
        if self.inventory_sync.pending(host, vm) {
            Some("VM power operation is in progress")
        } else {
            self.vms
                .get(host)
                .and_then(|vms| vms.iter().find(|entry| entry.id == vm))
                .and_then(|entry| match entry.power_state.as_str() {
                    "POWERED_OFF" => Some("VM is powered off"),
                    "SUSPENDED" => Some("VM is suspended"),
                    _ => None,
                })
        }
    }
    fn revoke_mks_session(&mut self, host: &str, vm: &str) {
        self.pending_tickets.remove(&(host.into(), vm.into()));
        self.certificates.retain(|prompt| {
            !prompt
                .console
                .as_ref()
                .is_some_and(|(owner, machine, _)| owner == host && machine == vm)
        });
        if let Some(index) = self.tab_for(host, vm) {
            self.tabs[index].console.disconnect();
        }
    }
    fn release_mks_owner(&mut self, host: &str, vm: &str) {
        self.revoke_mks_session(host, vm);
        self.removable.stop_owner(host, vm);
    }
    fn revoke_host_mks(&mut self, host: &str, preserve_waiting: bool) {
        let owners: Vec<_> = self
            .tabs
            .iter()
            .filter(|tab| tab.host == host && tab.console.is_vm_console())
            .map(|tab| {
                (
                    tab.vm.clone(),
                    tab.console.state == ConsoleState::WaitingTicket,
                )
            })
            .collect();
        for (vm, waiting) in owners {
            self.revoke_mks_session(host, &vm);
            if preserve_waiting && waiting {
                if let Some(index) = self.tab_for(host, &vm) {
                    self.tabs[index].console.state = ConsoleState::WaitingTicket;
                }
            }
        }
        self.pending_tickets.retain(|(owner, _), _| owner != host);
        self.certificates.retain(|prompt| {
            prompt.host != host
                && !prompt
                    .console
                    .as_ref()
                    .is_some_and(|(owner, _, _)| owner == host)
        });
    }
    fn request_console_ticket(&mut self, host: &str, vm: &str) {
        self.revoke_mks_session(host, vm);
        if let Some(reason) = self.console_unavailable(host, vm) {
            if let Some(index) = self.tab_for(host, vm) {
                self.tabs[index].console.state = ConsoleState::Closed(reason.into());
            }
            return;
        }
        if let Some(index) = self.tab_for(host, vm) {
            self.tabs[index].console.state = ConsoleState::WaitingTicket;
        }
        self.next_ticket_id = self.next_ticket_id.wrapping_add(1).max(1);
        let ticket_id = self.next_ticket_id;
        self.pending_tickets
            .insert((host.into(), vm.into()), ticket_id);
        self.request(
            host,
            NetRequest::Ticket {
                vm: vm.into(),
                ticket_id,
            },
        );
    }
    fn flush_native_releases(&mut self) {
        for (host, vm, request_id) in self.removable.unsent_releases() {
            self.request(&host, NetRequest::NativeRelease { vm, request_id });
        }
    }
    fn resume_host_actions(&mut self) {
        let ready: Vec<_> = self
            .deferred_host_actions
            .iter()
            .filter(|(host, action)| match action {
                DeferredHostAction::Disconnect => !self.removable.host_busy(host),
                DeferredHostAction::FreshLogin | DeferredHostAction::RetryLogin => {
                    if self.host_retained_operation(host) {
                        !self.removable.host_helper_busy(host)
                    } else {
                        !self.removable.host_login_busy(host)
                    }
                }
            })
            .map(|(host, action)| (host.clone(), *action))
            .collect();
        for (host, action) in ready {
            self.deferred_host_actions.remove(&host);
            match action {
                DeferredHostAction::FreshLogin => self.start_login(&host),
                DeferredHostAction::RetryLogin => {
                    if self.host_retained_operation(&host) {
                        self.start_login(&host);
                    } else {
                        self.send_login(&host);
                    }
                }
                DeferredHostAction::Disconnect => self.request(&host, NetRequest::Disconnect),
            }
        }
    }
    fn start_login(&mut self, host: &str) {
        *self.generations.entry(host.to_owned()).or_default() += 1;
        self.mark_logged_out(host);
        self.vms.remove(host);
        self.send_login(host);
    }
    fn mark_logged_out(&mut self, host: &str) {
        self.revoke_host_mks(host, true);
        self.inventory_sync.forget_host(host);
        self.logged_in.retain(|h| h != host);
        if let Some(account) = self.accounts.get_mut(host) {
            account.password = None;
        }
    }
    pub(super) fn console_account(&self, host: &str) -> Option<(&str, &str)> {
        if !self.logged_in.iter().any(|connected| connected == host) {
            return None;
        }
        let account = self.accounts.get(host)?;
        Some((&account.username, account.password.as_ref()?.as_str()))
    }
    pub fn disconnect_host(&mut self, host: &str) {
        self.revoke_host_mks(host, false);
        self.mark_logged_out(host);
        self.pending_logins.remove(host);
        self.deferred_host_actions.remove(host);
        *self.generations.entry(host.to_owned()).or_default() += 1;
        self.removable.stop_host(host);
        self.flush_native_releases();
        if self.removable.host_busy(host) {
            self.deferred_host_actions
                .insert(host.to_owned(), DeferredHostAction::Disconnect);
            self.status = format!("Disconnecting native devices from {host}");
        } else {
            self.request(host, NetRequest::Disconnect);
        }
    }
    pub fn login(&mut self) {
        let host = self.connect_host.trim().to_ascii_lowercase();
        if host.is_empty() || self.connect_username.trim().is_empty() {
            self.status = "Enter a vCenter hostname and username".into();
            return;
        }
        self.connect_host = host.clone();
        if self.settings.as_ref().is_some_and(|s| s.host == host)
            && self
                .accounts
                .get(&host)
                .is_some_and(|account| account.username != self.connect_username)
        {
            self.settings = None;
        }
        // One immutable login transaction per host, including certificate resolution.
        let task_needs_login = self
            .task_auth_needs_login
            .iter()
            .any(|(owner, _, _, _)| owner == &host);
        if self.pending_logins.contains_key(&host) && !task_needs_login {
            self.status = format!("A connection to {host} is already pending");
            return;
        }
        let proxy = match self.runtime_proxy() {
            Ok(p) => p,
            Err(e) => {
                self.status = e;
                return;
            }
        };
        let retained_operation = self.host_retained_operation(&host);
        if retained_operation {
            self.removable.stop_local_sessions_for_login(&host);
        } else {
            self.removable.stop_host(&host);
            self.flush_native_releases();
        }
        let mut attempt = LoginAttempt::new(
            self.connect_username.clone(),
            std::mem::take(&mut self.connect_password),
        );
        attempt.proxy = proxy;
        if task_needs_login {
            self.task_auth_needs_login
                .retain(|(owner, _, _, _)| owner != &host);
        }
        self.pending_logins.insert(host.clone(), attempt);
        let helper_busy = if retained_operation {
            self.removable.host_helper_busy(&host)
        } else {
            self.removable.host_login_busy(&host)
        };
        if helper_busy {
            self.deferred_host_actions
                .insert(host.clone(), DeferredHostAction::FreshLogin);
            self.status = format!("Disconnecting native devices before connecting to {host}");
        } else {
            self.start_login(&host);
        }
        self.show_connect = false;
    }
    pub fn prepare_connection(&mut self, host: &str) {
        self.connect_host = host.trim().to_ascii_lowercase();
        self.connect_username = self.config.username_for(&self.connect_host);
        self.fill_password();
        self.show_connect = true;
    }
    pub fn proxy_password(
        &self,
        proxy: &crate::config::ProxyPreferences,
    ) -> Result<Option<String>, String> {
        if proxy.username.is_empty() {
            return Ok(None);
        }
        self.passwords
            .load(&proxy.credential_host(), &proxy.username)
            .map_err(|_| "Proxy password could not be read from the credential store".into())
    }
    pub fn runtime_proxy(&self) -> Result<Option<mks::proxy::ProxyConfig>, String> {
        let settings = &self.config.proxy;
        if !settings.enabled {
            return Ok(None);
        }
        let proxy = settings.runtime(self.proxy_password(settings)?);
        if let Some(p) = &proxy {
            p.validate().map_err(|e| e.to_string())?;
        }
        Ok(proxy)
    }
    pub fn save_preferences(
        &mut self,
        editable: &Config,
        baseline: &Config,
        password: &str,
        forget: Option<&crate::config::ProxyPreferences>,
    ) -> Result<(), String> {
        if self.config.proxy != baseline.proxy {
            return Err("Proxy settings changed while Preferences was open; reopen the dialog before saving".into());
        }
        let settings = &editable.proxy;
        if let Some(proxy) = settings.runtime(Some(password.into())) {
            proxy.validate().map_err(|e| e.to_string())?;
        }
        let mut updates = HashMap::new();
        if let Some(forgotten) = forget.filter(|p| !p.username.is_empty()) {
            updates.insert(
                (forgotten.credential_host(), forgotten.username.clone()),
                None,
            );
        }
        if settings.enabled && !settings.username.is_empty() {
            updates.insert(
                (settings.credential_host(), settings.username.clone()),
                Some(password.to_string()),
            );
        }
        let mut previous = Vec::new();
        for ((host, username), value) in updates {
            let old = self.passwords.load(&host, &username).map_err(|_| {
                "Previous proxy credentials could not be read; preferences were not saved"
            })?;
            previous.push((host, username, old, value));
        }
        let write = |host: &str, username: &str, value: &Option<String>| match value {
            Some(value) => self.passwords.save(host, username, value),
            None => self.passwords.delete(host, username),
        };
        let rollback = |applied: usize| {
            let mut failed = false;
            for (host, username, old, _) in previous[..applied].iter().rev() {
                failed |= write(host, username, old).is_err();
            }
            failed
        };
        for (index, (host, username, _, value)) in previous.iter().enumerate() {
            if write(host, username, value).is_err() {
                return Err(if rollback(index + 1) {
                    "Proxy credentials could not be saved and previous credentials could not be restored"
                } else { "Proxy credentials could not be saved; preferences were not changed" }.into());
            }
        }
        let mut config = self.config.clone();
        config.proxy = settings.clone();
        macro_rules! apply_changed {
            ($($field:ident),+) => { $(if editable.$field != baseline.$field { config.$field = editable.$field; })+ };
        }
        apply_changed!(
            display_mode,
            hardware_acceleration,
            dark,
            theme,
            swap_red_blue,
            audio_enabled
        );
        if let Err(error) = config.save(&self.config_path) {
            if rollback(previous.len()) {
                return Err(format!("{error}. Previous proxy credentials could not be restored in the credential store"));
            }
            return Err(error);
        }
        self.config = config;
        self.audio.set_enabled(self.config.audio_enabled);
        Ok(())
    }
    fn persist_config(&mut self) {
        if let Err(error) = self.config.save(&self.config_path) {
            self.status = format!("{}; {error}", self.status);
        }
    }
    fn fill_password(&mut self) {
        self.connect_password.clear();
        if self.connect_host.trim().is_empty() || self.connect_username.is_empty() {
            return;
        }
        if self.config.remember_passwords {
            match self.passwords.load(
                &self.connect_host.trim().to_ascii_lowercase(),
                &self.connect_username,
            ) {
                Ok(Some(password)) => self.connect_password = password,
                Ok(None) => {}
                Err(_) => {
                    self.status =
                        "Saved password could not be read from the credential store".into()
                }
            }
        }
    }
    pub fn reconnect_host(&mut self, host: &str) {
        self.prepare_connection(host);
        if !self.connect_password.is_empty() {
            self.login();
        }
    }
    fn restore_connections(&mut self) {
        if self.config.remember_passwords {
            for host in self.hosts.clone() {
                let username = self.config.username_for(&host);
                match self.passwords.load(&host, &username) {
                    Ok(Some(password)) if !password.is_empty() => {
                        let proxy = match self.runtime_proxy() {
                            Ok(p) => p,
                            Err(e) => {
                                self.status = e;
                                continue;
                            }
                        };
                        self.pending_logins
                            .insert(host.clone(), LoginAttempt::new(username, password));
                        self.pending_logins.get_mut(&host).unwrap().proxy = proxy;
                        *self.generations.entry(host.clone()).or_default() += 1;
                        self.retry_login(&host);
                    }
                    result => {
                        if result.is_err() {
                            self.status =
                                "Saved password could not be read from the credential store".into();
                        }
                        self.prompt_login(host, username);
                    }
                }
            }
        }
    }
    fn prompt_login(&mut self, host: String, username: String) {
        if self.show_connect {
            if (self.connect_host != host || self.connect_username != username)
                && !self
                    .login_prompts
                    .iter()
                    .any(|(h, u)| h == &host && u == &username)
            {
                self.login_prompts.push_back((host, username));
            }
        } else {
            self.connect_host = host;
            self.connect_username = username;
            self.connect_password.clear();
            self.show_connect = true;
        }
    }
    pub fn forget_account(&mut self, host: &str, username: &str) {
        match self.passwords.delete(host, username) {
            Ok(()) => {
                if let Some(attempt) = self
                    .pending_logins
                    .get_mut(host)
                    .filter(|a| a.username == username)
                {
                    attempt.remember_account = false;
                }
                self.config.forget_host_account(host, username);
                self.persist_config();
                self.connect_password.clear();
                self.status = "Saved login removed".into();
            }
            Err(_) => {
                self.status = "Saved login could not be removed from the credential store".into()
            }
        }
    }
    pub fn set_remember_passwords(&mut self, remember: bool) {
        self.config.remember_passwords = remember;
        if !remember {
            let mut failed = 0;
            for saved in self.config.hosts.clone() {
                if self.passwords.delete(&saved.host, &saved.username).is_err() {
                    failed += 1;
                }
            }
            self.connect_password.clear();
            self.status = if failed == 0 {
                "Password saving disabled; saved passwords removed".into()
            } else {
                format!("Password saving disabled; {failed} saved passwords could not be removed. Use Forget this saved login to retry.")
            };
        }
        self.persist_config();
    }
    fn retry_login(&mut self, host: &str) {
        let retained_operation = self.host_retained_operation(host);
        if retained_operation {
            self.removable.stop_local_sessions_for_login(host);
        } else {
            self.removable.stop_host(host);
            self.flush_native_releases();
        }
        let busy = if retained_operation {
            self.removable.host_helper_busy(host)
        } else {
            self.removable.host_login_busy(host)
        };
        if busy {
            self.deferred_host_actions
                .insert(host.to_owned(), DeferredHostAction::RetryLogin);
            return;
        }
        if retained_operation {
            self.start_login(host);
        } else {
            self.send_login(host);
        }
    }
    fn send_login(&mut self, host: &str) {
        if let Some(attempt) = self.pending_logins.get_mut(host) {
            attempt.sent_generation = Some(self.generations.get(host).copied().unwrap_or(0));
            let request = NetRequest::Login {
                host: host.to_owned(),
                username: attempt.username.clone(),
                password: attempt.password.clone(),
                thumbprint: self.config.pin_for(host),
                proxy: attempt.proxy.clone(),
            };
            self.request(host, request);
        }
    }
    pub fn tab_for(&self, host: &str, vm: &str) -> Option<usize> {
        self.tabs
            .iter()
            .position(|t| t.host == host && t.vm == vm && t.console.is_vm_console())
    }
    pub fn set_fullscreen(&mut self, fullscreen: bool) {
        self.fullscreen = fullscreen;
        self.fullscreen_exit = Default::default();
        for tab in &mut self.tabs {
            tab.console.release_input();
        }
    }
    pub fn guest_input_allowed(&self) -> bool {
        self.vm_questions.is_empty()
            && !self
                .tabs
                .iter()
                .any(|t| t.console.guest_identity_prompt.is_some())
            && (self.fullscreen
                || !(self.show_connect
                    || !self.certificates.is_empty()
                    || self.show_preferences
                    || self.settings.is_some()
                    || self.guest_connections.is_some()
                    || self.removable.dialog_open()))
    }

    pub(crate) fn track_settings_save(&mut self, host: &str, vm: &str, request_id: u64) -> bool {
        if self.pending_logins.contains_key(host)
            || self
                .settings_tasks
                .iter()
                .any(|(owner, machine, _)| owner == host && machine == vm)
        {
            return false;
        }
        self.settings_tasks
            .insert((host.into(), vm.into(), request_id))
    }

    pub(crate) fn untrack_settings_save(&mut self, host: &str, vm: &str, request_id: u64) {
        self.settings_tasks
            .remove(&(host.into(), vm.into(), request_id));
    }

    fn has_blocking_task(&self) -> bool {
        self.removable.has_local_sessions()
            || !self.removable.awaiting_prepares().is_empty()
            || self.removable.has_releases()
            || !self.settings_tasks.is_empty()
            || !self.vm_questions.is_empty()
    }

    pub(crate) fn close_transition(&mut self, requested: bool) -> CloseTransition {
        if requested && !self.close_pending {
            self.close_pending = true;
            self.removable.begin_close_cleanup();
            self.flush_native_releases();
        }
        if self.close_pending && self.has_blocking_task() {
            self.auto_close_sent = false;
            return if requested {
                CloseTransition::Cancel
            } else {
                CloseTransition::None
            };
        }
        if self.close_pending {
            if requested {
                self.close_pending = false;
                self.auto_close_sent = false;
                CloseTransition::Allow
            } else if !self.auto_close_sent {
                self.auto_close_sent = true;
                CloseTransition::AutoClose
            } else {
                CloseTransition::None
            }
        } else {
            CloseTransition::None
        }
    }

    fn host_retained_operation(&self, host: &str) -> bool {
        self.removable.host_operation_pending(host)
            || self
                .settings_tasks
                .iter()
                .any(|(owner, _, _)| owner == host)
            || self
                .task_auth_paused
                .iter()
                .any(|(owner, _, _, _)| owner == host)
    }

    fn owns_vm_task(&self, host: &str, vm: &str, request_id: u64, owner: VmTaskOwner) -> bool {
        match owner {
            VmTaskOwner::NativePrepare => self.removable.owns_task(host, vm, request_id, true),
            VmTaskOwner::NativeRelease => {
                self.removable.owns_task(host, vm, request_id, false)
                    || self.removable.owns_task(host, vm, request_id, true)
            }
            VmTaskOwner::SettingsSave => {
                self.settings_tasks
                    .contains(&(host.into(), vm.into(), request_id))
            }
        }
    }

    pub fn open_removable(
        &mut self,
        host: &str,
        vm: &str,
        name: &str,
        page: super::removable::DevicePage,
    ) {
        if self.close_pending {
            return;
        }
        if self.config.proxy.enabled {
            self.status = "Native redirection cannot use the configured connection proxy".into();
            return;
        }
        if !self
            .tab_for(host, vm)
            .is_some_and(|i| self.tabs[i].console.state == ConsoleState::Connected)
        {
            self.status = "Open the VM console before connecting a local device".into();
            return;
        }
        for tab in &mut self.tabs {
            tab.console.release_input();
        }
        let request_id = self.removable.open(&self.rt, host, vm, name, page);
        self.request(
            host,
            NetRequest::NativeInfo {
                vm: vm.into(),
                request_id,
            },
        );
    }
    pub fn open_settings(&mut self, host: &str, vm: &str, name: &str) {
        self.settings_request_id += 1;
        let request_id = self.settings_request_id;
        self.settings = Some(super::vm_settings::SettingsDialog::new(
            host.into(),
            vm.into(),
            name.into(),
        ));
        self.settings.as_mut().unwrap().request_id = request_id;
        self.request(
            host,
            NetRequest::SettingsLoad {
                vm: vm.into(),
                request_id,
            },
        );
        self.request(
            host,
            NetRequest::SettingsTargets {
                vm: vm.into(),
                request_id,
            },
        );
        self.request(host, NetRequest::Datastores);
    }
    pub fn select_vm(&mut self, host: String, vm: String, name: String) {
        for tab in &mut self.tabs {
            tab.console.release_input();
        }
        if let Some(i) = self.tab_for(&host, &vm) {
            self.active_tab = Some(i);
            if matches!(
                self.tabs[i].console.state,
                ConsoleState::Failed(_) | ConsoleState::Closed(_)
            ) {
                self.tabs[i].console.state = ConsoleState::WaitingTicket;
                self.request_console_ticket(&host, &vm);
            }
            return;
        }
        let console = ConsoleTab::new(vm.clone(), name.clone(), host.clone());
        self.tabs.push(Tab {
            vm: vm.clone(),
            vm_name: name,
            host: host.clone(),
            console,
        });
        self.active_tab = Some(self.tabs.len() - 1);
        self.request_console_ticket(&host, &vm);
    }
    pub fn open_tab(&mut self, host: String, vm: String, vm_name: String, url: url::Url) {
        self.pending_tickets.remove(&(host.clone(), vm.clone()));
        let i = match self.tab_for(&host, &vm) {
            Some(i) => i,
            None => {
                let console = ConsoleTab::new(vm.clone(), vm_name.clone(), host.clone());
                self.tabs.push(Tab {
                    vm,
                    vm_name,
                    host,
                    console,
                });
                self.tabs.len() - 1
            }
        };
        let policy = self
            .config
            .pin_for(&endpoint(&url))
            .map(TlsPolicy::AcceptThumbprint)
            .unwrap_or(TlsPolicy::System);
        let proxy = match self.runtime_proxy() {
            Ok(p) => p,
            Err(e) => {
                self.tabs[i].console.state = ConsoleState::Failed(e);
                return;
            }
        };
        self.tabs[i].console.start_session_with_options(
            &self.rt,
            url,
            mks::ConnectOptions { tls: policy, proxy },
        );
        if self.active_tab.is_none() {
            self.active_tab = Some(i);
        }
    }
    pub fn close_tab(&mut self, index: usize) {
        if index >= self.tabs.len() {
            return;
        }
        if self.tabs[index].console.is_vm_console() {
            let (host, vm) = (self.tabs[index].host.clone(), self.tabs[index].vm.clone());
            self.release_mks_owner(&host, &vm);
            self.flush_native_releases();
        } else {
            self.tabs[index].console.disconnect();
        }
        self.tabs.remove(index);
        self.active_tab = match self.active_tab {
            _ if self.tabs.is_empty() => None,
            Some(active) if active > index => Some(active - 1),
            Some(active) if active == index => Some(index.min(self.tabs.len() - 1)),
            other => other,
        };
    }
    pub fn send_power(&mut self, action: &str) {
        if let Some((host, vm)) = self
            .active_tab
            .and_then(|i| self.tabs.get(i))
            .filter(|tab| tab.console.is_vm_console())
            .map(|tab| (tab.host.clone(), tab.vm.clone()))
        {
            self.begin_power(&host, &vm, action);
        }
    }
    pub(super) fn begin_power(&mut self, host: &str, vm: &str, action: &str) -> bool {
        let Some(operation) = crate::inventory::PowerAction::parse(action) else {
            return false;
        };
        if !self.logged_in.iter().any(|owner| owner == host)
            || !self.inventory_sync.begin_power(host, vm, operation)
        {
            return false;
        }
        if self.request_checked(
            host,
            NetRequest::Power {
                vm: vm.into(),
                action: action.into(),
            },
        ) {
            self.status = format!("Power operation requested for {}", self.vm_label(host, vm));
            true
        } else {
            self.inventory_sync
                .acknowledge(host, vm, operation, false, std::time::Instant::now());
            false
        }
    }
    pub(super) fn refresh_inventory(&mut self, host: &str, force: bool) {
        if !self.logged_in.iter().any(|owner| owner == host) {
            return;
        }
        let now = std::time::Instant::now();
        if self.inventory_sync.begin_refresh(host, now, force)
            && !self.request_checked(host, NetRequest::ListVms)
        {
            self.inventory_sync.finish_refresh(host, now);
        }
    }
    fn poll_inventory(&mut self, now: std::time::Instant) {
        for (host, vm) in self.inventory_sync.expire(now) {
            self.status = format!("Power transition for {} on {host} was not confirmed within two minutes; inventory monitoring continues",self.vm_label(&host,&vm));
        }
        for host in self.logged_in.clone() {
            if self.inventory_sync.begin_refresh(&host, now, false)
                && !self.request_checked(&host, NetRequest::ListVms)
            {
                self.inventory_sync.finish_refresh(&host, now);
            }
        }
    }
    fn vm_label(&self, host: &str, vm: &str) -> String {
        self.vms
            .get(host)
            .and_then(|vms| vms.iter().find(|entry| entry.id == vm))
            .map(|entry| entry.name.clone())
            .unwrap_or_else(|| vm.into())
    }
    pub fn send_pointer(
        &mut self,
        index: usize,
        x: i32,
        y: i32,
        buttons: u32,
        wheel_x: i8,
        wheel_y: i8,
    ) {
        if let Some(tab) = self.tabs.get_mut(index) {
            tab.console.pointer_buttons = buttons;
            tab.console.pointer_position = (x, y);
            let _ = tab.console.cmd_tx.send(mks::client::Command::Pointer {
                absolute: true,
                x,
                y,
                buttons,
                wheel_x,
                wheel_y,
            });
        }
    }
    pub fn take_screenshot(&mut self) {
        let Some(tab) = self.active_tab.and_then(|i| self.tabs.get(i)) else {
            return;
        };
        let (width, height, pixels) = {
            let f = tab.console.fb.lock().expect("framebuffer");
            (f.width, f.height, f.pixels.clone())
        };
        if width == 0 || height == 0 {
            self.status = "No framebuffer to save".into();
            return;
        }
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("PNG image", &["png"])
            .set_file_name("console.png")
            .save_file()
        {
            self.status = match image::save_buffer_with_format(
                path,
                &pixels,
                width as u32,
                height as u32,
                image::ColorType::Rgba8,
                image::ImageFormat::Png,
            ) {
                Ok(()) => "Screenshot saved".into(),
                Err(e) => format!("Screenshot failed: {e}"),
            };
        }
    }
    fn certificate_is_current(&self, prompt: &CertificatePrompt) -> bool {
        if let Some((host, vm, url)) = &prompt.console {
            self.tab_for(host, vm).is_some_and(|index| {
                self.logged_in.iter().any(|owner| owner == host)
                    && self.console_unavailable(host, vm).is_none()
                    && matches!(self.tabs[index].console.state, ConsoleState::Failed(_))
                    && self.tabs[index].console.pending_url.as_deref() == Some(url.as_str())
            })
        } else {
            true
        }
    }
    fn accept_certificate(&mut self) {
        let Some(prompt) = self.certificates.pop_front() else {
            return;
        };
        if !self.certificate_is_current(&prompt) {
            return;
        }
        self.config
            .pin_certificate(&prompt.host, &prompt.thumbprint);
        self.persist_config();
        if let Some((host, vm, url)) = prompt.console {
            if let Some(index) = self.tab_for(&host, &vm) {
                self.tabs[index]
                    .console
                    .restart_pinned_session(&self.rt, url, prompt.thumbprint);
            }
        } else {
            self.retry_login(&prompt.host);
        }
    }

    fn cancel_certificate(&mut self) {
        if let Some(prompt) = self.certificates.pop_front() {
            if prompt.console.is_none() {
                self.pending_logins.remove(&prompt.host);
            }
        }
    }
    fn handle_net_event(&mut self, event: HostEvent) {
        let host = event.host;
        let current = event.generation == self.generations.get(&host).copied().unwrap_or(0);
        if matches!(&event.event, NetEvent::Login { .. })
            && (!current
                || !self
                    .pending_logins
                    .get(&host)
                    .is_some_and(|attempt| attempt.sent_generation == Some(event.generation)))
        {
            return;
        }
        let retained_settings_result = matches!(&event.event,
            NetEvent::SettingsSaved { vm, request_id, .. }
                if self.settings_tasks.contains(&(host.clone(), vm.clone(), *request_id)));
        match &event.event {
            NetEvent::NativePrepared { vm, request_id, .. }
            | NetEvent::NativeReleased { vm, request_id, .. }
            | NetEvent::SettingsSaved { vm, request_id, .. } => {
                self.task_auth_paused.retain(|(owner, machine, id, _)| {
                    owner != &host || machine != vm || id != request_id
                });
                self.task_auth_needs_login
                    .retain(|(owner, machine, id, _)| {
                        owner != &host || machine != vm || id != request_id
                    });
            }
            _ => {}
        }
        if let NetEvent::SettingsSaved { vm, request_id, .. } = &event.event {
            self.settings_tasks
                .remove(&(host.clone(), vm.clone(), *request_id));
        }
        match &event.event {
            NetEvent::VmTaskQuestion {
                vm,
                request_id,
                owner,
                question,
            } => {
                if !self.owns_vm_task(&host, vm, *request_id, *owner) {
                    return;
                }
                if let Some(prompt) = self.vm_questions.iter_mut().find(|prompt| {
                    prompt.host == host
                        && prompt.generation == event.generation
                        && prompt.vm == *vm
                        && prompt.request_id == *request_id
                        && prompt.owner == *owner
                }) {
                    if prompt.question.id != question.id {
                        prompt.error.clear();
                        prompt.submitted = false;
                    }
                    prompt.question = question.clone();
                } else {
                    self.vm_questions.push(VmQuestionPrompt {
                        host,
                        generation: event.generation,
                        vm: vm.clone(),
                        request_id: *request_id,
                        owner: *owner,
                        question: question.clone(),
                        error: String::new(),
                        submitted: false,
                    });
                }
                return;
            }
            NetEvent::VmTaskAuthenticationRequired {
                vm,
                request_id,
                owner,
            } => {
                if self.owns_vm_task(&host, vm, *request_id, *owner) {
                    self.mark_logged_out(&host);
                    self.task_auth_paused
                        .insert((host.clone(), vm.clone(), *request_id, *owner));
                    self.task_auth_needs_login.insert((
                        host.clone(),
                        vm.clone(),
                        *request_id,
                        *owner,
                    ));
                    if self.fullscreen {
                        self.set_fullscreen(false);
                    }
                    let username = self
                        .accounts
                        .get(&host)
                        .map(|account| account.username.clone())
                        .unwrap_or_else(|| self.config.username_for(&host));
                    self.prompt_login(host, username);
                    self.status =
                        "VM task is still running; sign in again to continue tracking it".into();
                }
                return;
            }
            NetEvent::VmQuestionAnswerFailed {
                vm,
                request_id,
                owner,
                message,
            } => {
                if let Some(prompt) = self.vm_questions.iter_mut().find(|prompt| {
                    prompt.host == host
                        && prompt.generation == event.generation
                        && prompt.vm == *vm
                        && prompt.request_id == *request_id
                        && prompt.owner == *owner
                }) {
                    prompt.error = message.clone();
                    prompt.submitted = false;
                } else {
                    self.status = message.clone();
                }
                return;
            }
            NetEvent::VmQuestionAnswered {
                vm,
                request_id,
                owner,
            } => {
                if let Some(prompt) = self.vm_questions.iter_mut().find(|prompt| {
                    prompt.host == host
                        && prompt.generation == event.generation
                        && prompt.vm == *vm
                        && prompt.request_id == *request_id
                        && prompt.owner == *owner
                }) {
                    prompt.submitted = true;
                    prompt.error.clear();
                }
                return;
            }
            NetEvent::VmTaskQuestionCleared {
                vm,
                request_id,
                owner,
            } => {
                self.vm_questions.retain(|prompt| {
                    !(prompt.host == host
                        && prompt.generation == event.generation
                        && prompt.vm == *vm
                        && prompt.request_id == *request_id
                        && prompt.owner == *owner)
                });
                return;
            }
            _ => {}
        }
        let event = match event.event {
            NetEvent::NativePrepared {
                vm,
                request_id,
                result,
            } => {
                let auth_failed = current && matches!(&result, Err(NetError::Authentication));
                if current {
                    self.removable.on_prepared(
                        &self.rt,
                        &host,
                        &vm,
                        request_id,
                        result,
                        self.config.proxy.enabled,
                    );
                } else {
                    self.removable.prepared_finished(&host, &vm, request_id);
                    self.removable.mark_release(&host, &vm, request_id);
                }
                self.flush_native_releases();
                if auth_failed {
                    self.removable.stop_host(&host);
                    self.flush_native_releases();
                    self.mark_logged_out(&host);
                    let username = self
                        .accounts
                        .get(&host)
                        .map(|account| account.username.clone())
                        .unwrap_or_else(|| self.config.username_for(&host));
                    self.prompt_login(host, username);
                }
                return;
            }
            NetEvent::NativeReleased {
                vm,
                request_id,
                result,
            } => {
                self.removable
                    .release_result(&host, &vm, request_id, result);
                if let Some(error) = self.removable.take_error() {
                    self.status = error;
                }
                return;
            }
            other => other,
        };
        if !current && !retained_settings_result {
            return;
        }
        if let NetEvent::Ticket { vm, ticket_id, .. } = &event {
            if self.pending_tickets.get(&(host.clone(), vm.clone())) != Some(ticket_id)
                || !self
                    .tab_for(&host, vm)
                    .is_some_and(|i| self.tabs[i].console.state == ConsoleState::WaitingTicket)
            {
                return;
            }
            self.pending_tickets.remove(&(host.clone(), vm.clone()));
        }
        if event.needs_login() && !matches!(event, NetEvent::Login { .. }) {
            self.removable.stop_host(&host);
            self.flush_native_releases();
            if let Some(dialog) = self.settings.as_mut().filter(|s| s.host == host) {
                dialog.saving = false;
                dialog.loading = false;
                dialog.error = "Sign in again before continuing; your changes are kept".into();
            }
            self.mark_logged_out(&host);
            let username = self
                .accounts
                .get(&host)
                .map(|account| account.username.clone())
                .unwrap_or_else(|| self.config.username_for(&host));
            self.prompt_login(host, username);
            self.status = "Session login failed; enter your credentials again".into();
            return;
        }
        match event {
            NetEvent::NativeInfo {
                vm,
                request_id,
                result,
            } => {
                self.removable.on_info(&host, &vm, request_id, result);
            }
            NetEvent::SettingsLoaded {
                vm,
                request_id,
                result,
            } => {
                if let Some(dialog) = self
                    .settings
                    .as_mut()
                    .filter(|s| s.host == host && s.vm == vm && s.request_id == request_id)
                {
                    match result {
                        Ok(settings) => dialog.loaded(settings),
                        Err(e) => {
                            dialog.loading = false;
                            dialog.error = e.to_string();
                        }
                    }
                }
            }
            NetEvent::SettingsTargets {
                vm,
                request_id,
                result,
            } => {
                if let Some(dialog) = self
                    .settings
                    .as_mut()
                    .filter(|s| s.host == host && s.vm == vm && s.request_id == request_id)
                {
                    match result {
                        Ok(targets) => dialog.targets = Some(targets),
                        Err(e) => dialog.error = e.to_string(),
                    }
                }
            }
            NetEvent::SettingsSaved {
                vm,
                request_id,
                result,
            } => {
                let mut reload = false;
                if let Some(dialog) = self
                    .settings
                    .as_mut()
                    .filter(|s| s.host == host && s.vm == vm && s.request_id == request_id)
                {
                    dialog.saving = false;
                    match result {
                        Ok(()) => {
                            dialog.loading = true;
                            dialog.error.clear();
                            reload = true;
                            self.status = "VM configuration applied".into();
                        }
                        Err(e) => dialog.error = e.to_string(),
                    }
                } else {
                    self.status = match &result {
                        Ok(()) => "VM configuration applied".into(),
                        Err(error) => format!("VM configuration failed: {error}"),
                    };
                }
                if reload {
                    self.request(&host, NetRequest::SettingsLoad { vm, request_id });
                    self.refresh_inventory(&host, true);
                }
            }
            NetEvent::IsoFiles {
                request_id,
                vm,
                datastore,
                result,
            } => {
                if let Some(dialog) = self
                    .settings
                    .as_mut()
                    .filter(|s| s.host == host && s.vm == vm && s.request_id == request_id)
                {
                    dialog.iso_result(&datastore, result);
                }
            }
            NetEvent::Datastores { result } => {
                if let Some(dialog) = self.settings.as_mut().filter(|s| s.host == host) {
                    match result {
                        Ok(stores) => dialog.datastores = stores,
                        Err(e) => dialog.error = e.to_string(),
                    }
                }
            }
            NetEvent::Login { result } => {
                match result {
                    Ok(()) => {
                        self.removable.retry_releases(&host);
                        self.flush_native_releases();
                        self.status = format!("Connected to {host}");
                        if !self.hosts.contains(&host) {
                            self.hosts.push(host.clone());
                        }
                        if !self.logged_in.contains(&host) {
                            self.logged_in.push(host.clone());
                        }
                        if let Some(LoginAttempt {
                            username,
                            password,
                            remember_account,
                            ..
                        }) = self.pending_logins.remove(&host)
                        {
                            self.accounts.insert(
                                host.clone(),
                                SessionAccount {
                                    username: username.clone(),
                                    password: Some(zeroize::Zeroizing::new(password.clone())),
                                },
                            );
                            let suppressed = !remember_account;
                            if !suppressed {
                                self.config.note_host(&host, &username);
                            }
                            if self.config.remember_passwords
                                && !suppressed
                                && self.passwords.save(&host, &username, &password).is_err()
                            {
                                self.status = "Connected; password could not be saved in the credential store".into();
                            }
                        }
                        self.persist_config();
                        self.refresh_inventory(&host, true);
                        if let Some(dialog) = self.settings.as_mut().filter(|s| s.host == host) {
                            dialog.error.clear();
                            let request_id = dialog.request_id;
                            let vm = dialog.vm.clone();
                            let load = dialog.draft.is_none();
                            dialog.loading = load;
                            if load {
                                self.request(
                                    &host,
                                    NetRequest::SettingsLoad {
                                        vm: vm.clone(),
                                        request_id,
                                    },
                                );
                            }
                            self.request(&host, NetRequest::SettingsTargets { vm, request_id });
                            self.request(&host, NetRequest::Datastores);
                        }
                        let waiting: Vec<_> = self
                            .tabs
                            .iter()
                            .filter(|t| {
                                t.host == host
                                    && t.console.is_vm_console()
                                    && t.console.state == ConsoleState::WaitingTicket
                            })
                            .map(|t| t.vm.clone())
                            .collect();
                        for vm in waiting {
                            self.request_console_ticket(&host, &vm);
                        }
                    }
                    Err(error) => {
                        self.mark_logged_out(&host);
                        self.status = format!("Login failed for {host}: {error}");
                        if let NetError::Certificate(fp) = error {
                            self.certificates.push_back(CertificatePrompt {
                                host,
                                thumbprint: fp,
                                console: None,
                            });
                        } else {
                            let username = self
                                .pending_logins
                                .remove(&host)
                                .map(|attempt| attempt.username)
                                .unwrap_or_else(|| self.config.username_for(&host));
                            self.prompt_login(host, username);
                        }
                    }
                }
            }
            NetEvent::VmList { result } => {
                if !self.logged_in.iter().any(|owner| owner == &host) {
                    return;
                }
                self.inventory_sync
                    .finish_refresh(&host, std::time::Instant::now());
                match result {
                    Ok(mut vms) => {
                        vms.sort_by_cached_key(|vm| vm.name.to_lowercase());
                        let completed = self.inventory_sync.observe(&host, &vms);
                        for observed in &vms {
                            if matches!(observed.power_state.as_str(), "POWERED_OFF" | "SUSPENDED")
                            {
                                if let Some(index) = self.tab_for(&host, &observed.id) {
                                    let detail = if observed.power_state == "SUSPENDED" {
                                        "VM is suspended"
                                    } else {
                                        "VM is powered off"
                                    };
                                    self.release_mks_owner(&host, &observed.id);
                                    self.tabs[index].console.state =
                                        ConsoleState::Closed(detail.into());
                                }
                            }
                        }
                        self.vms.insert(host.clone(), vms);
                        for (vm, action) in completed {
                            let state = match action {
                                crate::inventory::PowerAction::Start => "powered on",
                                crate::inventory::PowerAction::Suspend => "suspended",
                                _ => "powered off",
                            };
                            self.status = format!("{} is {state}", self.vm_label(&host, &vm));
                            if action == crate::inventory::PowerAction::Start {
                                if let Some(index) = self.tab_for(&host, &vm) {
                                    if matches!(
                                        self.tabs[index].console.state,
                                        ConsoleState::Failed(_) | ConsoleState::Closed(_)
                                    ) {
                                        self.tabs[index].console.state =
                                            ConsoleState::WaitingTicket;
                                        self.request_console_ticket(&host, &vm);
                                    }
                                }
                            }
                        }
                    }
                    Err(e) => self.status = format!("VM list failed: {e}"),
                }
            }
            NetEvent::Ticket { vm, result, .. } => {
                let Some(index) = self.tab_for(&host, &vm) else {
                    return;
                };
                if self.tabs[index].console.state != ConsoleState::WaitingTicket {
                    return;
                }
                match result.and_then(|t| {
                    url::Url::parse(&t.ticket)
                        .map_err(|_| NetError::from("vCenter returned an invalid console URI"))
                }) {
                    Ok(url)
                        if url.scheme() == "wss"
                            && url.host_str().is_some()
                            && url.username().is_empty()
                            && url.password().is_none() =>
                    {
                        let name = self.tabs[index].vm_name.clone();
                        self.open_tab(host, vm, name, url);
                    }
                    result => {
                        let error = result
                            .err()
                            .unwrap_or_else(|| "Ticket URL is not a WebSocket URL".into());
                        self.tabs[index].console.state = ConsoleState::Failed(error.to_string());
                        self.status = format!("Ticket failed: {error}");
                    }
                }
            }
            NetEvent::Power { vm, action, result } => {
                let Some(action) = crate::inventory::PowerAction::parse(&action) else {
                    return;
                };
                if !self.inventory_sync.acknowledge(
                    &host,
                    &vm,
                    action,
                    result.is_ok(),
                    std::time::Instant::now(),
                ) {
                    return;
                }
                match result {
                    Ok(()) => {
                        self.status = "Power request accepted; monitoring VM state".into();
                        self.refresh_inventory(&host, true);
                    }
                    Err(e) => self.status = format!("Power request failed: {e}"),
                }
            }
            NetEvent::Disconnected => {
                self.revoke_host_mks(&host, false);
                self.removable.stop_host(&host);
                self.flush_native_releases();
                self.mark_logged_out(&host);
                self.vms.remove(&host);
                self.status = format!("Disconnected from {host}");
            }
            _ => {}
        }
    }

    fn show_vm_task_overlays(&mut self, ctx: &egui::Context) {
        if !self.removable.dialog_open() && !self.removable.awaiting_prepares().is_empty() {
            egui::Window::new("Local device request is pending")
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Waiting for the VM task to finish");
                    });
                });
        } else if self.removable.has_releases() {
            let failures = self.removable.release_failures();
            let mut retry_host = None;
            egui::Window::new("Restoring local device settings")
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    if failures.is_empty() {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("Waiting for device cleanup to finish");
                        });
                    } else {
                        for (host, vm, id, message) in &failures {
                            ui.push_id((host, vm, id), |ui| {
                                ui.colored_label(
                                    egui::Color32::LIGHT_RED,
                                    format!("{host} · {vm}: {message}"),
                                );
                                if ui.button("Retry cleanup").clicked() {
                                    retry_host = Some(host.clone());
                                }
                            });
                        }
                    }
                });
            if let Some(host) = retry_host {
                self.removable.retry_releases(&host);
                self.flush_native_releases();
            }
        }
        if let Some((host, vm, _)) = self.settings_tasks.iter().find(|(host, vm, id)| {
            !self.settings.as_ref().is_some_and(|dialog| {
                dialog.host == *host && dialog.vm == *vm && dialog.request_id == *id
            })
        }) {
            egui::Window::new("Virtual machine configuration is applying")
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(format!("{host} · {vm}: waiting for the server task"));
                    });
                });
        }
        let mut answer = None;
        if let Some(prompt) = self.vm_questions.first_mut() {
            egui::Window::new("Virtual machine needs an answer")
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    ui.label(format!("{} · {}", prompt.host, prompt.vm));
                    ui.label(&prompt.question.text);
                    if !prompt.error.is_empty() {
                        ui.colored_label(egui::Color32::LIGHT_RED, &prompt.error);
                    }
                    if prompt.submitted {
                        ui.spinner();
                        ui.label("Answer submitted; waiting for the VM task…");
                    } else {
                        for choice in &prompt.question.choices {
                            if ui
                                .button(vmware_question_choice_label(&choice.label))
                                .clicked()
                            {
                                prompt.submitted = true;
                                answer = Some((
                                    prompt.host.clone(),
                                    prompt.generation,
                                    prompt.vm.clone(),
                                    prompt.request_id,
                                    prompt.owner,
                                    prompt.question.id.clone(),
                                    choice.key.clone(),
                                ));
                            }
                        }
                    }
                });
        }
        if let Some((host, generation, vm, request_id, owner, question_id, choice)) = answer {
            let _ = self.net_tx.send(HostRequest {
                host,
                generation,
                request: NetRequest::VmQuestionAnswer {
                    vm,
                    request_id,
                    owner,
                    question_id,
                    choice,
                },
            });
        }
    }
}

impl Default for App {
    fn default() -> Self {
        Self::new()
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if self.restore_pending {
            self.restore_pending = false;
            self.restore_connections();
        }
        if !self.show_connect {
            if let Some((host, username)) = self.login_prompts.pop_front() {
                self.prompt_login(host, username);
            }
        }
        for _ in 0..64 {
            match self.net_rx.try_recv() {
                Ok(event) => self.handle_net_event(event),
                Err(_) => break,
            }
        }
        self.removable.pump();
        self.flush_native_releases();
        self.resume_host_actions();
        self.poll_inventory(std::time::Instant::now());
        if let Some(error) = self.removable.take_error() {
            self.status = error;
        }
        let active = self
            .active_tab
            .and_then(|i| self.tabs.get(i))
            .map(|t| (t.host.clone(), t.vm.clone()));
        if active != self.last_audio_tab {
            self.audio.clear();
            self.last_audio_tab = active;
        }
        for (i, tab) in self.tabs.iter_mut().enumerate() {
            tab.console.pump_events(if Some(i) == self.active_tab {
                Some(&mut self.audio)
            } else {
                None
            });
            tab.console.quality.update(
                self.rt.handle(),
                Some(i) == self.active_tab,
                tab.console.state == ConsoleState::Connected,
                std::time::Instant::now(),
            );
            if let (Some(fp), Some(raw)) = (
                tab.console.cert_prompt.take(),
                tab.console.pending_url.as_ref(),
            ) {
                if let Ok(url) = url::Url::parse(raw) {
                    self.certificates.push_back(CertificatePrompt {
                        host: endpoint(&url),
                        thumbprint: fp,
                        console: Some((tab.host.clone(), tab.vm.clone(), url)),
                    });
                }
            }
        }
        // Background network actors never block or continuously redraw the UI.
        let interval = if !self.tabs.is_empty() || !self.pending_logins.is_empty() {
            33
        } else {
            250
        };
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(interval));
        ui.ctx().set_theme(self.config.theme_mode().preference());
        ui.ctx()
            .send_viewport_cmd(egui::ViewportCommand::Fullscreen(self.fullscreen));
        match self.close_transition(ui.ctx().input(|input| input.viewport().close_requested())) {
            CloseTransition::Cancel => {
                ui.ctx()
                    .send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.status =
                    "A VM task or local device cleanup is still running; resolve it before closing"
                        .into();
            }
            CloseTransition::AutoClose => {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
            }
            CloseTransition::None | CloseTransition::Allow => {}
        }
        if self.fullscreen {
            let exit = self.fullscreen_exit.show(ui.ctx());
            if exit.clicked {
                self.set_fullscreen(false);
                ui.ctx()
                    .send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
                ui.ctx().request_repaint();
                return;
            }
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE.fill(egui::Color32::BLACK))
                .show(ui, |ui| {
                    ConsoleView::show_with_input(self, ui, !exit.blocks_input)
                });
            self.show_vm_task_overlays(ui.ctx());
            super::guest_connections::show_identity(self, ui.ctx());
            return;
        }
        egui::Panel::top("menubar").show(ui, |ui| Menubar::show(self, ui));
        if self.config.show_statusbar {
            egui::Panel::bottom("statusbar").show(ui, |ui| Statusbar::show(self, ui));
        }
        Sidebar::panel(self, ui);
        egui::CentralPanel::default().show(ui, |ui| {
            let mut close = None;
            let mut select = None;
            let mut tab_action = None;
            let mut guest_edit = None;
            ui.horizontal_wrapped(|ui| {
                for (i, tab) in self.tabs.iter().enumerate() {
                    let selected = self.active_tab == Some(i);
                    egui::Frame::new()
                        .fill(if selected {
                            ui.visuals().selection.bg_fill
                        } else {
                            ui.visuals().widgets.inactive.bg_fill
                        })
                        .corner_radius(5.0)
                        .inner_margin(egui::Margin::symmetric(7, 2))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                let response = ui.add(
                                    egui::Label::new(tab.console.tab_title())
                                        .sense(egui::Sense::click()),
                                );
                                if response.clicked() {
                                    select = Some(i);
                                }
                                response.context_menu(|ui| {
                                    if let Some(profile) = &tab.console.guest_profile {
                                        if ui.button("Close connection").clicked() {
                                            close = Some(i);
                                            ui.close();
                                        }
                                        if ui.button("Edit connection or reconnect…").clicked() {
                                            guest_edit = Some((
                                                tab.host.clone(),
                                                tab.vm.clone(),
                                                tab.vm_name.clone(),
                                                profile.id,
                                            ));
                                            ui.close();
                                        }
                                        if profile.protocol == crate::guest_profiles::Protocol::Rdp
                                            && ui.button("Send Ctrl+Alt+Del").clicked()
                                        {
                                            tab.console.send_cad();
                                            ui.close();
                                        }
                                        return;
                                    }
                                    if let Some(action) =
                                        super::actions::vm_menu(self, ui, &tab.host, &tab.vm)
                                    {
                                        tab_action = Some((
                                            tab.host.clone(),
                                            tab.vm.clone(),
                                            tab.vm_name.clone(),
                                            action,
                                        ));
                                    }
                                });
                                if ui.add(egui::Button::new("×").frame(false)).clicked() {
                                    close = Some(i);
                                }
                            });
                        });
                }
            });
            if let Some((host, vm, name, action)) = tab_action {
                self.apply_vm_action(&host, &vm, &name, action);
            }
            if let Some((host, vm, name, id)) = guest_edit {
                self.edit_guest_profile(&host, &vm, &name, id);
            }
            if let Some(i) = select {
                for tab in &mut self.tabs {
                    tab.console.release_input();
                }
                self.active_tab = Some(i);
            }
            if let Some(i) = close {
                self.close_tab(i);
            }
            ConsoleView::show(self, ui);
        });
        super::preferences::show(self, ui.ctx());
        super::vm_settings::show(self, ui.ctx());
        super::guest_connections::show(self, ui.ctx());
        let mut removable = std::mem::take(&mut self.removable);
        removable.show(self, ui.ctx());
        self.removable = removable;
        self.flush_native_releases();
        self.show_vm_task_overlays(ui.ctx());
        if self.show_connect {
            egui::Window::new("New connection")
                .collapsible(false)
                .resizable(false)
                .show(ui.ctx(), |ui| {
                    ui.label("vCenter host:");
                    if ui.text_edit_singleline(&mut self.connect_host).changed() {
                        self.connect_username = self
                            .config
                            .username_for(&self.connect_host.trim().to_ascii_lowercase());
                        self.fill_password();
                    }
                    ui.label("Username:");
                    ui.horizontal(|ui| {
                        if ui
                            .add(
                                egui::TextEdit::singleline(&mut self.connect_username)
                                    .desired_width(240.0),
                            )
                            .changed()
                        {
                            self.fill_password();
                        }
                        ui.menu_button("Saved users", |ui| {
                            for username in self.config.usernames_for(self.connect_host.trim()) {
                                if ui.button(&username).clicked() {
                                    self.connect_username = username;
                                    self.fill_password();
                                    ui.close();
                                }
                            }
                        });
                    });
                    ui.label("Password:");
                    ui.add(egui::TextEdit::singleline(&mut self.connect_password).password(true));
                    let mut remember = self.config.remember_passwords;
                    if ui
                        .checkbox(&mut remember, "Remember successful logins")
                        .changed()
                    {
                        self.set_remember_passwords(remember);
                    }
                    if self
                        .config
                        .usernames_for(&self.connect_host)
                        .contains(&self.connect_username)
                        && ui.small_button("Forget this saved login").clicked()
                    {
                        self.forget_account(
                            &self.connect_host.clone(),
                            &self.connect_username.clone(),
                        );
                    }
                    ui.horizontal(|ui| {
                        if ui.button("Connect").clicked() {
                            self.login();
                        }
                        if ui.button("Cancel").clicked() {
                            self.show_connect = false;
                            self.connect_password.clear();
                        }
                    });
                });
        }
        while self
            .certificates
            .front()
            .is_some_and(|prompt| !self.certificate_is_current(prompt))
        {
            self.certificates.pop_front();
        }
        if let Some(prompt) = self.certificates.front().cloned() {
            egui::Window::new("Certificate not verified")
                .collapsible(false)
                .show(ui.ctx(), |ui| {
                    ui.label(format!("Certificate presented by {}", prompt.host));
                    ui.label(format!("SHA-256: {}", prompt.thumbprint));
                    ui.horizontal(|ui| {
                        if ui.button("Accept and remember").clicked() {
                            self.accept_certificate();
                        }
                        if ui.button("Cancel").clicked() {
                            self.cancel_certificate();
                        }
                    });
                });
        }
    }
    fn on_exit(&mut self) {
        let mut pending: HashSet<_> = self.removable.awaiting_prepares().into_iter().collect();
        self.removable.finish_all(&self.rt);
        self.flush_native_releases();
        let mut retried = HashSet::new();
        let _ = self.rt.block_on(async {
            tokio::time::timeout(std::time::Duration::from_secs(10), async {
                while self.removable.has_releases() || !pending.is_empty() {
                    let Some(event) = self.net_rx.recv().await else {
                        break;
                    };
                    match event.event {
                        NetEvent::NativePrepared {
                            vm,
                            request_id,
                            result,
                        } if pending.remove(&(event.host.clone(), vm.clone(), request_id)) => {
                            let _ = result;
                            self.removable.mark_release(&event.host, &vm, request_id);
                        }
                        NetEvent::NativeReleased {
                            vm,
                            request_id,
                            result,
                        } => {
                            if result.is_err()
                                && retried.insert((event.host.clone(), vm.clone(), request_id))
                            {
                                self.removable.retry_releases(&event.host);
                            }
                            self.removable
                                .release_result(&event.host, &vm, request_id, result);
                        }
                        _ => {}
                    }
                    for (host, vm, request_id) in self.removable.unsent_releases() {
                        let _ = self.net_tx.send(HostRequest {
                            host: host.clone(),
                            generation: self.generations.get(&host).copied().unwrap_or(0),
                            request: NetRequest::NativeRelease { vm, request_id },
                        });
                    }
                }
            })
            .await
        });
        if self.removable.has_releases() || !pending.is_empty() {
            log::warn!("Native device backing cleanup did not finish before application exit");
        }
        self.config.audio_enabled = self.audio.enabled();
        self.persist_config();
        for tab in &mut self.tabs {
            tab.console.disconnect();
        }
    }
    fn raw_input_hook(&mut self, ctx: &egui::Context, event: &mut egui::RawInput) {
        event.events.retain(|e| {
            if let egui::Event::Key {
                key,
                modifiers,
                pressed,
                repeat,
                ..
            } = e
            {
                if self.fullscreen_shortcut == Some(*key) {
                    if !pressed {
                        self.fullscreen_shortcut = None;
                    }
                    return false;
                }
                if *key != egui::Key::F11
                    && !(*key == egui::Key::Escape && self.fullscreen)
                    && !(*key == egui::Key::Enter && modifiers.ctrl && modifiers.alt)
                {
                    return true;
                }
                if *pressed && !*repeat {
                    self.fullscreen_shortcut = Some(*key);
                    self.set_fullscreen(*key != egui::Key::Escape && !self.fullscreen);
                    ctx.request_repaint();
                }
                false
            } else {
                true
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct TestPasswords(Mutex<HashMap<(String, String), String>>);
    impl PasswordStore for TestPasswords {
        fn load(&self, host: &str, username: &str) -> Result<Option<String>, String> {
            Ok(self
                .0
                .lock()
                .unwrap()
                .get(&(host.into(), username.into()))
                .cloned())
        }
        fn save(&self, host: &str, username: &str, password: &str) -> Result<(), String> {
            self.0
                .lock()
                .unwrap()
                .insert((host.into(), username.into()), password.into());
            Ok(())
        }
        fn delete(&self, host: &str, username: &str) -> Result<(), String> {
            self.0
                .lock()
                .unwrap()
                .remove(&(host.into(), username.into()));
            Ok(())
        }
    }
    fn login_result(a: &mut App, host: &str, result: Result<(), NetError>) {
        a.handle_net_event(HostEvent {
            generation: a.generations.get(host).copied().unwrap_or(0),
            host: host.into(),
            event: NetEvent::Login { result },
        });
    }
    #[test]
    fn console_fallback_retains_only_successful_connected_accounts() {
        let mut a = app();
        let passwords = Arc::new(TestPasswords::default());
        a.passwords = passwords.clone();
        let (tx, _requests) = mpsc::unbounded_channel();
        a.net_tx = tx;
        for (host, user, secret) in [
            ("one.test", "first", "fixture-one"),
            ("two.test", "second", "fixture-two"),
        ] {
            a.connect_host = host.into();
            a.connect_username = user.into();
            a.connect_password = secret.into();
            a.login();
            assert!(a.console_account(host).is_none());
            login_result(&mut a, host, Ok(()));
            assert_eq!(a.console_account(host), Some((user, secret)));
        }
        assert!(
            passwords.0.lock().unwrap().is_empty(),
            "session credentials do not require persistence"
        );
        assert_eq!(
            a.console_account("one.test"),
            Some(("first", "fixture-one"))
        );
        assert!(a.console_account("other.test").is_none());
        a.connect_host = "one.test".into();
        a.connect_username = "rejected".into();
        a.connect_password = "rejected-fixture".into();
        a.login();
        assert!(a.console_account("one.test").is_none());
        assert!(a.accounts["one.test"].password.is_none());
        login_result(&mut a, "one.test", Err(NetError::Authentication));
        assert!(a.console_account("one.test").is_none());
        assert_eq!(
            a.console_account("two.test"),
            Some(("second", "fixture-two"))
        );
        a.disconnect_host("two.test");
        assert!(a.console_account("two.test").is_none());
        assert!(a.accounts["two.test"].password.is_none());
        assert!(passwords.0.lock().unwrap().is_empty());
    }
    #[test]
    fn login_results_cannot_consume_an_unsent_replacement_or_create_its_account() {
        for result in [
            Ok(()),
            Err(NetError::Authentication),
            Err(NetError::Certificate("a".repeat(64))),
        ] {
            let mut a = app();
            let (tx, mut requests) = mpsc::unbounded_channel();
            a.net_tx = tx;
            a.connect_host = "host.test".into();
            a.connect_username = "submitted".into();
            a.connect_password = "submitted-fixture".into();
            a.login();
            let generation = requests.try_recv().unwrap().generation;
            a.pending_logins.insert(
                "host.test".into(),
                LoginAttempt::new("queued".into(), "queued-fixture".into()),
            );
            a.handle_net_event(HostEvent {
                host: "host.test".into(),
                generation,
                event: NetEvent::Login { result },
            });
            assert!(a.console_account("host.test").is_none());
            assert_eq!(a.pending_logins["host.test"].username, "queued");
            assert_eq!(a.pending_logins["host.test"].sent_generation, None);
            assert!(a.certificates.is_empty() && requests.try_recv().is_err());
            a.start_login("host.test");
            let submitted = requests.try_recv().unwrap();
            assert!(submitted.generation > generation);
            assert!(
                matches!(submitted.request, NetRequest::Login {username, password, ..} if username == "queued" && password == "queued-fixture")
            );
            login_result(&mut a, "host.test", Ok(()));
            assert_eq!(
                a.console_account("host.test"),
                Some(("queued", "queued-fixture"))
            );
        }
    }
    #[test]
    fn server_disconnect_and_authentication_failure_clear_fallback_before_relogin() {
        for disconnected in [false, true] {
            let mut a = app();
            a.passwords = Arc::new(TestPasswords::default());
            let (tx, mut requests) = mpsc::unbounded_channel();
            a.net_tx = tx;
            a.connect_host = "host.test".into();
            a.connect_username = "first".into();
            a.connect_password = "first-fixture".into();
            a.login();
            let generation = requests.try_recv().unwrap().generation;
            login_result(&mut a, "host.test", Ok(()));
            assert_eq!(
                a.console_account("host.test"),
                Some(("first", "first-fixture"))
            );
            a.handle_net_event(HostEvent {
                host: "host.test".into(),
                generation,
                event: if disconnected {
                    NetEvent::Disconnected
                } else {
                    NetEvent::VmList {
                        result: Err(NetError::Authentication),
                    }
                },
            });
            assert!(a.console_account("host.test").is_none());
            assert!(a.accounts["host.test"].password.is_none());
            a.connect_username = "next".into();
            a.connect_password = "next-fixture".into();
            a.login();
            a.handle_net_event(HostEvent {
                host: "host.test".into(),
                generation,
                event: NetEvent::Login { result: Ok(()) },
            });
            assert!(a.console_account("host.test").is_none());
            assert_eq!(a.pending_logins["host.test"].username, "next");
            login_result(&mut a, "host.test", Ok(()));
            assert_eq!(
                a.console_account("host.test"),
                Some(("next", "next-fixture"))
            );
        }
    }
    #[test]
    fn successful_accounts_autofill_and_restore_without_prompting_and_forget_removes_password() {
        let passwords = Arc::new(TestPasswords::default());
        let mut a = app();
        a.config.remember_passwords = true;
        a.passwords = passwords.clone();
        for (user, pass) in [("first", "fixture-one"), ("second", "fixture-two")] {
            a.connect_host = "host.test".into();
            a.connect_username = user.into();
            a.connect_password = pass.into();
            a.login();
            login_result(&mut a, "host.test", Ok(()));
        }
        assert_eq!(a.config.usernames_for("HOST.test"), ["second", "first"]);
        a.prepare_connection("host.test");
        assert_eq!(a.connect_username, "second");
        assert_eq!(a.connect_password, "fixture-two");
        a.connect_username = "first".into();
        a.fill_password();
        assert_eq!(a.connect_password, "fixture-one");
        a.connect_host = "other.test".into();
        a.fill_password();
        assert!(a.connect_password.is_empty());
        let config = a.config.clone();
        let encoded = toml::to_string(&config).unwrap();
        assert!(!encoded.contains("fixture-one"));
        assert!(!encoded.contains("fixture-two"));
        let mut restored = App::from_config(config, None);
        restored.passwords = passwords.clone();
        let (tx, mut rx) = mpsc::unbounded_channel();
        restored.net_tx = tx;
        restored.restore_connections();
        assert!(!restored.show_connect);
        match rx.try_recv().unwrap().request {
            NetRequest::Login {
                username, password, ..
            } => {
                assert_eq!(username, "second");
                assert_eq!(password, "fixture-two");
            }
            _ => panic!("expected login"),
        }
        assert!(rx.try_recv().is_err());
        restored.forget_account("host.test", "second");
        assert!(passwords.load("host.test", "second").unwrap().is_none());
        assert_eq!(restored.config.usernames_for("host.test"), ["first"]);
        restored.set_remember_passwords(false);
        assert!(passwords.0.lock().unwrap().is_empty());
    }
    #[test]
    fn rejected_accounts_are_not_saved_and_auth_failure_prompts_for_the_correct_account() {
        let passwords = Arc::new(TestPasswords::default());
        let mut a = app();
        a.config.remember_passwords = true;
        a.passwords = passwords.clone();
        a.connect_host = "host.test".into();
        a.connect_username = "rejected".into();
        a.connect_password = "fixture-bad".into();
        a.login();
        login_result(&mut a, "host.test", Err(NetError::Authentication));
        assert!(a.show_connect);
        assert_eq!(a.connect_host, "host.test");
        assert_eq!(a.connect_username, "rejected");
        assert!(a.connect_password.is_empty());
        assert!(a.config.hosts.is_empty());
        assert!(passwords.0.lock().unwrap().is_empty());
        a.connect_username = "accepted".into();
        a.connect_password = "fixture-good".into();
        a.login();
        login_result(&mut a, "host.test", Ok(()));
        a.select_vm("host.test".into(), "vm-1".into(), "VM".into());
        let ticket_id = a.pending_tickets[&("host.test".into(), "vm-1".into())];
        a.handle_net_event(HostEvent {
            generation: a.generations.get("host.test").copied().unwrap_or(0),
            host: "host.test".into(),
            event: NetEvent::Ticket {
                vm: "vm-1".into(),
                ticket_id,
                result: Err(NetError::Authentication),
            },
        });
        assert!(a.show_connect);
        assert_eq!(a.connect_username, "accepted");
        assert!(a.connect_password.is_empty());
        assert!(!a.logged_in.contains(&"host.test".to_string()));
        assert_eq!(a.tabs[0].console.state, ConsoleState::WaitingTicket);
        a.connect_password = "fixture-new".into();
        a.login();
        login_result(&mut a, "host.test", Ok(()));
        assert_eq!(
            passwords.load("host.test", "accepted").unwrap().as_deref(),
            Some("fixture-new")
        );
    }
    #[test]
    fn context_actions_target_the_clicked_vm_and_host() {
        let mut a = app();
        a.logged_in.push("other.test".into());
        let (tx, mut rx) = mpsc::unbounded_channel();
        a.net_tx = tx;
        a.select_vm("active.test".into(), "vm-active".into(), "Active".into());
        rx.try_recv().unwrap();
        a.apply_vm_action(
            "other.test",
            "vm-other",
            "Other",
            super::super::actions::VmAction::Power("start"),
        );
        let request = rx.try_recv().unwrap();
        assert_eq!(request.host, "other.test");
        match request.request {
            NetRequest::Power { vm, action } => {
                assert_eq!(vm, "vm-other");
                assert_eq!(action, "start");
            }
            _ => panic!("wrong action"),
        }
        assert_eq!(a.tabs.len(), 1);
    }
    #[test]
    fn forget_during_login_cannot_be_undone_by_its_late_success() {
        let passwords = Arc::new(TestPasswords::default());
        let mut a = app();
        a.passwords = passwords.clone();
        a.config.remember_passwords = true;
        a.connect_host = "host.test".into();
        a.connect_username = "user".into();
        a.connect_password = "fixture".into();
        a.login();
        a.forget_account("host.test", "user");
        login_result(&mut a, "host.test", Ok(()));
        assert!(a.config.hosts.is_empty());
        assert!(passwords.0.lock().unwrap().is_empty());
    }
    #[test]
    fn forgotten_attempt_does_not_suppress_a_later_login_after_failure_or_certificate_cancel() {
        for certificate in [false, true] {
            let passwords = Arc::new(TestPasswords::default());
            let mut a = app();
            a.passwords = passwords.clone();
            a.config.remember_passwords = true;
            a.connect_host = "host.test".into();
            a.connect_username = "user".into();
            a.connect_password = "fixture".into();
            a.login();
            a.forget_account("host.test", "user");
            if certificate {
                login_result(
                    &mut a,
                    "host.test",
                    Err(NetError::Certificate("a".repeat(64))),
                );
                a.cancel_certificate();
            } else {
                login_result(&mut a, "host.test", Err(NetError::Authentication));
            }
            a.connect_password = "fixture-new".into();
            a.login();
            login_result(&mut a, "host.test", Ok(()));
            assert_eq!(a.config.usernames_for("host.test"), ["user"]);
            assert!(passwords.load("host.test", "user").unwrap().is_some());
        }
    }
    #[test]
    fn old_account_inventory_and_ticket_results_are_discarded_after_identity_changes() {
        let mut a = app();
        a.select_vm("host.test".into(), "vm-1".into(), "VM".into());
        a.connect_host = "host.test".into();
        a.connect_username = "new-user".into();
        a.connect_password = "fixture".into();
        a.login();
        a.handle_net_event(HostEvent {
            host: "host.test".into(),
            generation: 0,
            event: NetEvent::VmList {
                result: Ok(Vec::new()),
            },
        });
        a.handle_net_event(HostEvent {
            host: "host.test".into(),
            generation: 0,
            event: NetEvent::Ticket {
                vm: "vm-1".into(),
                ticket_id: 0,
                result: Ok(vcenter::ConsoleTicket {
                    ticket: "wss://old.test/ticket/old".into(),
                }),
            },
        });
        assert!(!a.vms.contains_key("host.test"));
        assert_eq!(a.tabs[0].console.state, ConsoleState::WaitingTicket);
        login_result(&mut a, "host.test", Ok(()));
        a.handle_net_event(HostEvent {
            host: "host.test".into(),
            generation: 0,
            event: NetEvent::Ticket {
                vm: "vm-1".into(),
                ticket_id: 0,
                result: Ok(vcenter::ConsoleTicket {
                    ticket: "wss://old.test/ticket/old".into(),
                }),
            },
        });
        assert_eq!(a.tabs[0].console.state, ConsoleState::WaitingTicket);
    }
    #[test]
    fn account_switch_disables_old_inventory_and_does_not_queue_actions_under_new_identity() {
        let mut a = app();
        let (tx, mut rx) = mpsc::unbounded_channel();
        a.net_tx = tx;
        a.logged_in.push("host.test".into());
        a.vms.insert("host.test".into(), Vec::new());
        a.connect_host = "host.test".into();
        a.connect_username = "new-user".into();
        a.connect_password = "fixture".into();
        a.login();
        assert!(a.logged_in.is_empty());
        assert!(!a.vms.contains_key("host.test"));
        assert!(matches!(
            rx.try_recv().unwrap().request,
            NetRequest::Login { .. }
        ));
        a.apply_vm_action(
            "host.test",
            "vm-1",
            "VM",
            super::super::actions::VmAction::Power("start"),
        );
        assert!(rx.try_recv().is_err());
    }
    #[test]
    fn simultaneous_account_failures_are_queued_by_host_and_username() {
        let mut a = app();
        a.prompt_login("host.test".into(), "first".into());
        a.prompt_login("host.test".into(), "second".into());
        a.prompt_login("host.test".into(), "second".into());
        assert_eq!(a.connect_username, "first");
        assert_eq!(a.login_prompts.len(), 1);
        assert_eq!(
            a.login_prompts.front().unwrap(),
            &("host.test".into(), "second".into())
        );
    }
    #[test]
    fn opt_out_stops_saving_and_attempts_every_deletion_even_after_failure() {
        #[derive(Default)]
        struct RefusingDeletes(Mutex<Vec<String>>);
        impl PasswordStore for RefusingDeletes {
            fn load(&self, _: &str, _: &str) -> Result<Option<String>, String> {
                Ok(None)
            }
            fn save(&self, _: &str, _: &str, _: &str) -> Result<(), String> {
                panic!("saving after opt-out")
            }
            fn delete(&self, _: &str, user: &str) -> Result<(), String> {
                self.0.lock().unwrap().push(user.into());
                if user == "first" {
                    Err("fixture failure".into())
                } else {
                    Ok(())
                }
            }
        }
        let passwords = Arc::new(RefusingDeletes::default());
        let mut a = app();
        a.passwords = passwords.clone();
        a.config.remember_passwords = true;
        a.config.note_host("host.test", "second");
        a.config.note_host("host.test", "first");
        a.set_remember_passwords(false);
        assert!(!a.config.remember_passwords);
        assert_eq!(*passwords.0.lock().unwrap(), ["first", "second"]);
        assert!(a.status.contains("1 saved passwords"));
    }
    fn app() -> App {
        App::from_config(
            Config {
                remember_passwords: false,
                ..Config::default()
            },
            None,
        )
    }
    #[test]
    fn provider_login_disconnect_and_guest_close_keep_other_transport_lifetimes() {
        let mut a = app();
        a.select_vm("vc".into(), "vm".into(), "VM".into());
        a.tabs[0].console.state = ConsoleState::Connected;
        let mut guest = ConsoleTab::new("vm".into(), "VM".into(), "vc".into());
        guest.guest_profile = Some(crate::guest_profiles::GuestProfile {
            id: 1,
            connection: "vc".into(),
            vm: "vm".into(),
            protocol: crate::guest_profiles::Protocol::Rdp,
            ..Default::default()
        });
        guest.state = ConsoleState::Connected;
        a.tabs.push(Tab {
            host: "vc".into(),
            vm: "vm".into(),
            vm_name: "VM".into(),
            console: guest,
        });
        a.start_login("vc");
        assert!(matches!(a.tabs[0].console.state, ConsoleState::Closed(_)));
        assert_eq!(a.tabs[1].console.state, ConsoleState::Connected);
        a.handle_net_event(HostEvent {
            host: "vc".into(),
            generation: a.generation("vc"),
            event: NetEvent::Disconnected,
        });
        assert_eq!(a.tabs[1].console.state, ConsoleState::Connected);
        a.pending_tickets.insert(("vc".into(), "vm".into()), 100);
        a.close_tab(1);
        assert_eq!(a.tabs.len(), 1);
        assert_eq!(
            a.pending_tickets.get(&("vc".into(), "vm".into())),
            Some(&100)
        );
        assert_eq!(a.tab_for("vc", "vm"), Some(0));
    }
    #[test]
    fn vmware_question_buttons_show_known_labels_and_preserve_unknown_ones() {
        for (server, display) in [
            ("button.yes", "Yes"),
            ("button.no", "No"),
            ("button.ok", "OK"),
            ("button.cancel", "Cancel"),
            ("button.retry", "Retry"),
            ("custom.choice", "custom.choice"),
        ] {
            assert_eq!(vmware_question_choice_label(server), display);
        }
    }
    #[test]
    fn close_stops_active_native_session_before_window_exit() {
        let mut a = app();
        let (tx, mut requests) = mpsc::unbounded_channel();
        a.net_tx = tx;
        a.removable.open(
            &a.rt,
            "vc.test",
            "vm-1",
            "VM",
            super::super::removable::DevicePage::Usb,
        );
        let _events = a
            .removable
            .inject_active_usb_for_test("vc.test", "vm-1", 91);
        assert!(a.has_blocking_task());
        assert_eq!(a.close_transition(true), CloseTransition::Cancel);
        assert!(a.removable.has_local_sessions());
        assert_eq!(a.close_transition(false), CloseTransition::None);
        let handle = a.rt.handle().clone();
        let release = handle.block_on(async {
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    a.removable.pump();
                    a.flush_native_releases();
                    if let Ok(release) = requests.try_recv() {
                        break release;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(2)).await;
                }
            })
            .await
            .expect("lease restoration was not dispatched before the deadline")
        });
        assert!(matches!(
            release.request,
            NetRequest::NativeRelease { request_id: 91, .. }
        ));
        assert_eq!(a.close_transition(false), CloseTransition::None);
        a.handle_net_event(HostEvent {
            host: "vc.test".into(),
            generation: release.generation,
            event: NetEvent::NativeReleased {
                vm: "vm-1".into(),
                request_id: 91,
                result: Ok(crate::net::NativeReleaseOutcome::Restored),
            },
        });
        assert_eq!(a.close_transition(false), CloseTransition::AutoClose);
        assert_eq!(a.close_transition(false), CloseTransition::None);
        assert_eq!(a.close_transition(true), CloseTransition::Allow);
    }
    #[test]
    fn native_cleanup_ack_precedes_deferred_login_and_disconnect() {
        let mut a = app();
        let (tx, mut rx) = mpsc::unbounded_channel();
        a.net_tx = tx;
        a.removable.mark_release("host.test", "vm-1", 17);
        a.connect_host = "host.test".into();
        a.connect_username = "fixture-user".into();
        a.connect_password = "fixture-password".into();
        a.login();
        assert!(matches!(
            rx.try_recv().unwrap().request,
            NetRequest::NativeRelease { request_id: 17, .. }
        ));
        assert!(rx.try_recv().is_err());
        assert_eq!(a.generations.get("host.test"), None);
        a.removable.release_result(
            "host.test",
            "vm-1",
            17,
            Ok(crate::net::NativeReleaseOutcome::Restored),
        );
        a.resume_host_actions();
        assert!(matches!(
            rx.try_recv().unwrap().request,
            NetRequest::Login { .. }
        ));
        a.removable.mark_release("host.test", "vm-1", 18);
        a.disconnect_host("host.test");
        assert!(matches!(
            rx.try_recv().unwrap().request,
            NetRequest::NativeRelease { request_id: 18, .. }
        ));
        assert!(rx.try_recv().is_err());
        a.removable.release_result(
            "host.test",
            "vm-1",
            18,
            Ok(crate::net::NativeReleaseOutcome::Restored),
        );
        a.resume_host_actions();
        assert!(matches!(
            rx.try_recv().unwrap().request,
            NetRequest::Disconnect
        ));
    }
    #[test]
    fn authentication_failed_release_allows_login_recovery_after_helper_cleanup() {
        let mut a = app();
        let (tx, mut rx) = mpsc::unbounded_channel();
        a.net_tx = tx;
        a.removable.mark_release("host.test", "vm-1", 19);
        a.connect_host = "host.test".into();
        a.connect_username = "fixture-user".into();
        a.connect_password = "fixture-password".into();
        a.login();
        assert!(matches!(
            rx.try_recv().unwrap().request,
            NetRequest::NativeRelease { request_id: 19, .. }
        ));
        assert!(rx.try_recv().is_err());
        a.removable
            .release_result("host.test", "vm-1", 19, Err(NetError::Authentication));
        assert!(a.removable.host_busy("host.test"));
        assert!(!a.removable.host_login_busy("host.test"));
        a.resume_host_actions();
        assert!(matches!(
            rx.try_recv().unwrap().request,
            NetRequest::Login { .. }
        ));
    }
    #[test]
    fn paused_task_login_reaches_actor_and_stale_question_cannot_reopen() {
        let mut a = app();
        let (tx, mut rx) = mpsc::unbounded_channel();
        a.net_tx = tx;
        a.generations.insert("host.test".into(), 1);
        a.removable.mark_release("host.test", "vm-1", 91);
        a.handle_net_event(HostEvent {
            host: "host.test".into(),
            generation: 1,
            event: NetEvent::VmTaskAuthenticationRequired {
                vm: "vm-1".into(),
                request_id: 91,
                owner: VmTaskOwner::NativeRelease,
            },
        });
        assert!(a.show_connect);
        a.connect_host = "host.test".into();
        a.connect_username = "fixture-user".into();
        a.connect_password = "fixture-password".into();
        a.login();
        let sent = rx.try_recv().expect("login must bypass pending release");
        assert_eq!(sent.generation, 2);
        assert!(matches!(sent.request, NetRequest::Login { .. }));
        assert!(rx.try_recv().is_err());
        assert_eq!(a.generations["host.test"], 2);
        a.removable.release_result(
            "host.test",
            "vm-1",
            91,
            Ok(crate::net::NativeReleaseOutcome::Restored),
        );
        a.handle_net_event(HostEvent {
            host: "host.test".into(),
            generation: 1,
            event: NetEvent::NativeReleased {
                vm: "vm-1".into(),
                request_id: 91,
                result: Ok(crate::net::NativeReleaseOutcome::Restored),
            },
        });
        a.handle_net_event(HostEvent {
            host: "host.test".into(),
            generation: 1,
            event: NetEvent::VmTaskQuestion {
                vm: "vm-1".into(),
                request_id: 91,
                owner: VmTaskOwner::NativeRelease,
                question: vcenter::settings::VmQuestion {
                    id: "late".into(),
                    text: "Late question".into(),
                    choices: Vec::new(),
                    message_id: None,
                },
            },
        });
        assert!(a.vm_questions.is_empty());
        assert!(a.task_auth_paused.is_empty());
    }
    #[test]
    fn second_task_auth_pause_can_supersede_unfinished_login_attempt() {
        let mut a = app();
        let (tx, mut rx) = mpsc::unbounded_channel();
        a.net_tx = tx;
        a.generations.insert("host.test".into(), 1);
        a.removable.mark_release("host.test", "vm-1", 94);
        for generation in [1, 2] {
            a.handle_net_event(HostEvent {
                host: "host.test".into(),
                generation,
                event: NetEvent::VmTaskAuthenticationRequired {
                    vm: "vm-1".into(),
                    request_id: 94,
                    owner: VmTaskOwner::NativeRelease,
                },
            });
            a.connect_host = "host.test".into();
            a.connect_username = "fixture-user".into();
            a.connect_password = "fixture-password".into();
            a.login();
            let sent = rx
                .try_recv()
                .expect("fresh login must reach task coordinator");
            assert_eq!(sent.generation, generation + 1);
            assert!(matches!(sent.request, NetRequest::Login { .. }));
        }
        assert_eq!(a.generations["host.test"], 3);
        assert!(a.task_auth_needs_login.is_empty());
    }
    #[test]
    fn manual_login_reaches_retained_task_without_auth_prompt() {
        let mut a = app();
        let (tx, mut rx) = mpsc::unbounded_channel();
        a.net_tx = tx;
        a.generations.insert("host.test".into(), 1);
        assert!(a.track_settings_save("host.test", "vm-1", 95));
        a.connect_host = "host.test".into();
        a.connect_username = "corrected".into();
        a.connect_password = "corrected".into();
        a.login();
        let sent = rx
            .try_recv()
            .expect("manual Login must bypass retained task");
        assert_eq!(sent.generation, 2);
        assert!(
            matches!(sent.request, NetRequest::Login { username, .. } if username == "corrected")
        );
        assert!(rx.try_recv().is_err());
        assert!(a.owns_vm_task("host.test", "vm-1", 95, VmTaskOwner::SettingsSave));
        assert!(a.has_blocking_task());
        assert!(!a.show_connect);
    }
    #[test]
    fn manual_login_reaches_sent_release_without_queuing_duplicate_cleanup() {
        let mut a = app();
        let (tx, mut rx) = mpsc::unbounded_channel();
        a.net_tx = tx;
        a.generations.insert("host.test".into(), 1);
        a.removable.mark_release("host.test", "vm-1", 97);
        assert_eq!(a.removable.unsent_releases().len(), 1);
        a.connect_host = "host.test".into();
        a.connect_username = "corrected".into();
        a.connect_password = "corrected".into();
        a.login();
        let sent = rx
            .try_recv()
            .expect("manual Login remained behind sent release");
        assert_eq!(sent.generation, 2);
        assert!(matches!(sent.request, NetRequest::Login { .. }));
        assert!(rx.try_recv().is_err());
        assert!(a.removable.has_releases());
    }
    #[test]
    fn deferred_manual_login_resumes_when_only_server_task_is_busy() {
        let mut a = app();
        let (tx, mut rx) = mpsc::unbounded_channel();
        a.net_tx = tx;
        a.generations.insert("host.test".into(), 1);
        assert!(a.track_settings_save("host.test", "vm-1", 96));
        a.pending_logins.insert(
            "host.test".into(),
            LoginAttempt::new("corrected".into(), "corrected".into()),
        );
        a.deferred_host_actions
            .insert("host.test".into(), DeferredHostAction::FreshLogin);
        a.resume_host_actions();
        let sent = rx.try_recv().expect("deferred Login remained behind task");
        assert_eq!(sent.generation, 2);
        assert!(
            matches!(sent.request, NetRequest::Login { username, .. } if username == "corrected")
        );
        assert!(a.deferred_host_actions.is_empty());
    }
    #[test]
    fn settings_task_result_from_pre_login_generation_finishes_save() {
        let mut a = app();
        let (tx, mut rx) = mpsc::unbounded_channel();
        a.net_tx = tx;
        a.generations.insert("host.test".into(), 1);
        let mut dialog = crate::ui::vm_settings::SettingsDialog::new(
            "host.test".into(),
            "vm-1".into(),
            "VM".into(),
        );
        dialog.request_id = 92;
        dialog.saving = true;
        a.settings = Some(dialog);
        assert!(a.track_settings_save("host.test", "vm-1", 92));
        a.handle_net_event(HostEvent {
            host: "host.test".into(),
            generation: 1,
            event: NetEvent::VmTaskAuthenticationRequired {
                vm: "vm-1".into(),
                request_id: 92,
                owner: VmTaskOwner::SettingsSave,
            },
        });
        a.connect_host = "host.test".into();
        a.connect_username = "fixture-user".into();
        a.connect_password = "fixture-password".into();
        a.login();
        assert!(matches!(
            rx.try_recv().unwrap().request,
            NetRequest::Login { .. }
        ));
        a.handle_net_event(HostEvent {
            host: "host.test".into(),
            generation: 2,
            event: NetEvent::Login { result: Ok(()) },
        });
        while rx.try_recv().is_ok() {}
        a.handle_net_event(HostEvent {
            host: "host.test".into(),
            generation: 1,
            event: NetEvent::SettingsSaved {
                vm: "vm-1".into(),
                request_id: 92,
                result: Ok(()),
            },
        });
        assert!(!a.settings.as_ref().unwrap().saving);
        assert!(a.settings.as_ref().unwrap().loading);
        assert!(matches!(
            rx.try_recv().unwrap().request,
            NetRequest::SettingsLoad { request_id: 92, .. }
        ));
        assert!(a.task_auth_paused.is_empty());
    }
    #[test]
    fn settings_task_survives_dialog_replacement_and_account_change() {
        let mut a = app();
        let (tx, mut rx) = mpsc::unbounded_channel();
        a.net_tx = tx;
        a.generations.insert("host.test".into(), 1);
        a.accounts.insert(
            "host.test".into(),
            SessionAccount {
                username: "old-user".into(),
                password: None,
            },
        );
        let mut dialog = crate::ui::vm_settings::SettingsDialog::new(
            "host.test".into(),
            "vm-1".into(),
            "VM".into(),
        );
        dialog.request_id = 93;
        dialog.saving = true;
        a.settings = Some(dialog);
        a.track_settings_save("host.test", "vm-1", 93);
        a.open_settings("host.test", "vm-2", "Other VM");
        assert!(a.has_blocking_task());
        assert!(a.owns_vm_task("host.test", "vm-1", 93, VmTaskOwner::SettingsSave));
        while rx.try_recv().is_ok() {}
        a.handle_net_event(HostEvent {
            host: "host.test".into(),
            generation: 1,
            event: NetEvent::VmTaskQuestion {
                vm: "vm-1".into(),
                request_id: 93,
                owner: VmTaskOwner::SettingsSave,
                question: vcenter::settings::VmQuestion {
                    id: "q-1".into(),
                    text: "Please choose".into(),
                    choices: vec![vcenter::settings::VmQuestionChoice {
                        key: "no".into(),
                        label: "No".into(),
                    }],
                    message_id: None,
                },
            },
        });
        assert_eq!(a.vm_questions.len(), 1);
        assert!(!a.guest_input_allowed());
        a.handle_net_event(HostEvent {
            host: "host.test".into(),
            generation: 1,
            event: NetEvent::VmTaskQuestionCleared {
                vm: "vm-1".into(),
                request_id: 93,
                owner: VmTaskOwner::SettingsSave,
            },
        });
        a.connect_host = "host.test".into();
        a.connect_username = "new-user".into();
        a.connect_password = "fixture-password".into();
        a.login();
        assert!(a.settings.is_none());
        assert!(a.has_blocking_task());
        assert!(a.owns_vm_task("host.test", "vm-1", 93, VmTaskOwner::SettingsSave));
        a.handle_net_event(HostEvent {
            host: "host.test".into(),
            generation: 1,
            event: NetEvent::SettingsSaved {
                vm: "vm-1".into(),
                request_id: 93,
                result: Ok(()),
            },
        });
        assert!(!a.has_blocking_task());
        assert_eq!(a.status, "VM configuration applied");
    }
    #[test]
    fn stale_preparation_releases_lease_before_generation_filter() {
        let mut a = app();
        let (tx, mut rx) = mpsc::unbounded_channel();
        a.net_tx = tx;
        a.generations.insert("host.test".into(), 2);
        a.pending_logins.insert(
            "host.test".into(),
            LoginAttempt::new("user".into(), "password".into()),
        );
        a.handle_net_event(HostEvent {
            host: "host.test".into(),
            generation: 1,
            event: NetEvent::NativePrepared {
                vm: "vm-1".into(),
                request_id: 33,
                result: Err(NetError::Authentication),
            },
        });
        assert!(matches!(
            rx.try_recv().unwrap().request,
            NetRequest::NativeRelease { request_id: 33, .. }
        ));
    }
    #[test]
    fn preference_drafts_merge_only_changed_fields_and_reject_a_stale_proxy_context() {
        let mut a = app();
        let passwords = Arc::new(TestPasswords::default());
        a.passwords = passwords.clone();
        let temp = tempfile::tempdir().unwrap();
        a.config_path = Some(temp.path().join("config.toml"));
        let baseline = a.config.clone();
        let mut draft = baseline.clone();
        draft.display_mode = crate::config::DisplayMode::Stretch;
        a.config.theme = Some(crate::config::ThemeMode::Light);
        a.config.swap_red_blue = true;
        a.config.audio_enabled = false;
        a.save_preferences(&draft, &baseline, "", None).unwrap();
        assert_eq!(a.config.theme, Some(crate::config::ThemeMode::Light));
        assert!(a.config.swap_red_blue);
        assert!(!a.config.audio_enabled);
        assert_eq!(a.config.display_mode, crate::config::DisplayMode::Stretch);
        let baseline = a.config.clone();
        let mut draft = baseline.clone();
        draft.theme = Some(crate::config::ThemeMode::System);
        a.save_preferences(&draft, &baseline, "", None).unwrap();
        assert_eq!(a.config.theme, Some(crate::config::ThemeMode::System));
        let baseline = a.config.clone();
        a.config.proxy.host = "new-proxy.test".into();
        assert!(a
            .save_preferences(&baseline, &baseline, "", None)
            .unwrap_err()
            .contains("Proxy settings changed"));
        assert_eq!(a.config.proxy.host, "new-proxy.test");
    }

    #[test]
    fn standalone_rename_has_one_title_in_tabs_status_and_closed_placeholders() {
        let mut a = app();
        let mut console = ConsoleTab::new(String::new(), "Old copied name".into(), String::new());
        console.guest_profile = Some(crate::guest_profiles::GuestProfile {
            scope: crate::guest_profiles::ProfileScope::Standalone,
            id: 1,
            name: "Before".into(),
            protocol: crate::guest_profiles::Protocol::Ssh,
            ..Default::default()
        });
        console.state = ConsoleState::Closed("fixture closed".into());
        a.tabs.push(Tab {
            host: String::new(),
            vm: String::new(),
            vm_name: "Old copied name".into(),
            console,
        });
        a.active_tab = Some(0);
        let ctx = egui::Context::default();
        for name in ["Before", "After"] {
            a.tabs[0].console.guest_profile.as_mut().unwrap().name = name.into();
            let output = ctx.run_ui(egui::RawInput::default(), |ui| {
                ui.label(a.tabs[0].console.tab_title());
                super::super::statusbar::Statusbar::show(&mut a, ui);
                super::super::console_view::ConsoleView::show(&mut a, ui);
            });
            let texts: Vec<_> = output
                .shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) => Some(text.galley.text().to_owned()),
                    _ => None,
                })
                .collect();
            assert!(texts.contains(&format!("{name} · SSH")));
            assert!(texts.contains(&format!("Server: {name}")));
            assert!(texts.contains(&format!("{name}: closed")));
            assert!(!texts.iter().any(|text| text.contains("Old copied name")));
            output.drop_without_applying_deltas();
        }
    }

    #[test]
    fn preference_transaction_restores_credentials_when_metadata_cannot_be_saved() {
        let mut a = app();
        let passwords = Arc::new(TestPasswords::default());
        a.passwords = passwords.clone();
        let mut draft = a.config.clone();
        draft.proxy = crate::config::ProxyPreferences {
            enabled: true,
            host: "proxy.test".into(),
            username: "user".into(),
            ..Default::default()
        };
        let key = draft.proxy.credential_host();
        passwords.save(&key, "user", "previous").unwrap();
        let temp = tempfile::tempdir().unwrap();
        let blocker = temp.path().join("not-a-directory");
        std::fs::write(&blocker, "preserve").unwrap();
        a.config_path = Some(blocker.join("config.toml"));
        assert!(a
            .save_preferences(&draft, &a.config.clone(), "replacement", None)
            .is_err());
        assert_eq!(
            passwords.load(&key, "user").unwrap().as_deref(),
            Some("previous")
        );
        assert!(!a.config.proxy.enabled);
        let forgotten = draft.proxy.clone();
        draft.proxy.username.clear();
        assert!(a
            .save_preferences(&draft, &a.config.clone(), "", Some(&forgotten))
            .is_err());
        assert_eq!(
            passwords.load(&key, "user").unwrap().as_deref(),
            Some("previous")
        );
        assert_eq!(std::fs::read_to_string(blocker).unwrap(), "preserve");
    }
    #[test]
    fn preference_save_keeps_concurrent_accounts_and_omits_passwords_from_metadata() {
        let mut a = app();
        let passwords = Arc::new(TestPasswords::default());
        a.passwords = passwords.clone();
        let mut draft = a.config.clone();
        draft.proxy = crate::config::ProxyPreferences {
            enabled: true,
            host: "proxy.test".into(),
            username: "user".into(),
            ..Default::default()
        };
        draft.display_mode = crate::config::DisplayMode::Stretch;
        a.config.note_host("new-host.test", "new-user");
        let temp = tempfile::tempdir().unwrap();
        a.config_path = Some(temp.path().join("config.toml"));
        a.save_preferences(
            &draft,
            &a.config.clone(),
            "sensitive-fixture-password",
            None,
        )
        .unwrap();
        let saved = std::fs::read_to_string(a.config_path.as_ref().unwrap()).unwrap();
        assert!(!saved.contains("sensitive-fixture-password"));
        let loaded: Config = toml::from_str(&saved).unwrap();
        assert_eq!(loaded.username_for("new-host.test"), "new-user");
        assert_eq!(loaded.display_mode, crate::config::DisplayMode::Stretch);
        assert_eq!(
            passwords
                .load(&draft.proxy.credential_host(), "user")
                .unwrap()
                .as_deref(),
            Some("sensitive-fixture-password")
        );
        let forgotten = draft.proxy.clone();
        draft.proxy.username.clear();
        a.save_preferences(&draft, &a.config.clone(), "", Some(&forgotten))
            .unwrap();
        assert!(passwords
            .load(&forgotten.credential_host(), "user")
            .unwrap()
            .is_none());
        assert!(a.config.proxy.username.is_empty());
    }
    #[test]
    fn preference_transaction_rolls_back_both_identities_after_second_keyring_write_fails() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        #[derive(Default)]
        struct FailingStore {
            values: TestPasswords,
            writes: AtomicUsize,
        }
        impl PasswordStore for FailingStore {
            fn load(&self, host: &str, username: &str) -> Result<Option<String>, String> {
                self.values.load(host, username)
            }
            fn save(&self, host: &str, username: &str, password: &str) -> Result<(), String> {
                if self.writes.fetch_add(1, Ordering::SeqCst) == 1 {
                    return Err("fixture write failure".into());
                }
                self.values.save(host, username, password)
            }
            fn delete(&self, host: &str, username: &str) -> Result<(), String> {
                if self.writes.fetch_add(1, Ordering::SeqCst) == 1 {
                    return Err("fixture delete failure".into());
                }
                self.values.delete(host, username)
            }
        }
        let mut a = app();
        let store = Arc::new(FailingStore::default());
        a.passwords = store.clone();
        let mut draft = a.config.clone();
        draft.proxy = crate::config::ProxyPreferences {
            enabled: true,
            host: "new-proxy.test".into(),
            username: "new-user".into(),
            ..Default::default()
        };
        let forgotten = crate::config::ProxyPreferences {
            enabled: true,
            host: "old-proxy.test".into(),
            username: "old-user".into(),
            ..Default::default()
        };
        store
            .values
            .save(&draft.proxy.credential_host(), "new-user", "previous-new")
            .unwrap();
        store
            .values
            .save(&forgotten.credential_host(), "old-user", "previous-old")
            .unwrap();
        let temp = tempfile::tempdir().unwrap();
        a.config_path = Some(temp.path().join("config.toml"));
        assert!(a
            .save_preferences(&draft, &a.config.clone(), "replacement", Some(&forgotten))
            .is_err());
        assert_eq!(
            store
                .load(&draft.proxy.credential_host(), "new-user")
                .unwrap()
                .as_deref(),
            Some("previous-new")
        );
        assert_eq!(
            store
                .load(&forgotten.credential_host(), "old-user")
                .unwrap()
                .as_deref(),
            Some("previous-old")
        );
        assert!(!a.config.proxy.enabled);
        assert!(!a.config_path.as_ref().unwrap().exists());
    }
    #[test]
    fn fullscreen_shortcuts_release_guest_input_and_consume_until_key_up() {
        use eframe::App as _;
        let mut a = app();
        a.select_vm("host".into(), "vm".into(), "VM".into());
        let (tx, mut rx) = mpsc::unbounded_channel();
        a.tabs[0].console.cmd_tx = tx;
        a.tabs[0].console.grabbed = true;
        a.tabs[0].console.pressed_keys.insert(42);
        let key = |key, pressed, repeat, modifiers| egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed,
            repeat,
            modifiers,
        };
        let ctx = egui::Context::default();
        let mut input = egui::RawInput {
            events: vec![key(
                egui::Key::Enter,
                true,
                false,
                egui::Modifiers {
                    ctrl: true,
                    alt: true,
                    ..Default::default()
                },
            )],
            ..Default::default()
        };
        a.raw_input_hook(&ctx, &mut input);
        assert!(a.fullscreen && input.events.is_empty());
        assert!(!a.tabs[0].console.grabbed);
        assert!(matches!(
            rx.try_recv().unwrap(),
            mks::client::Command::KeyVScan {
                vscan: 42,
                down: false
            }
        ));
        input.events = vec![
            key(egui::Key::Enter, true, true, Default::default()),
            key(egui::Key::Enter, false, false, Default::default()),
        ];
        a.raw_input_hook(&ctx, &mut input);
        assert!(a.fullscreen && input.events.is_empty());
        input.events = vec![
            key(egui::Key::F11, true, false, Default::default()),
            key(egui::Key::F11, true, true, Default::default()),
            key(egui::Key::F11, false, false, Default::default()),
        ];
        a.raw_input_hook(&ctx, &mut input);
        assert!(!a.fullscreen && input.events.is_empty());
        a.set_fullscreen(true);
        input.events = vec![
            key(egui::Key::Escape, true, false, Default::default()),
            key(egui::Key::Escape, false, false, Default::default()),
        ];
        a.raw_input_hook(&ctx, &mut input);
        assert!(!a.fullscreen && input.events.is_empty());
    }
    #[test]
    fn reopened_settings_ignore_an_earlier_dialog_result() {
        let mut a = app();
        a.open_settings("host", "vm", "first");
        let old = a.settings.as_ref().unwrap().request_id;
        a.open_settings("host", "vm", "second");
        a.handle_net_event(HostEvent {
            host: "host".into(),
            generation: 0,
            event: NetEvent::SettingsSaved {
                vm: "vm".into(),
                request_id: old,
                result: Ok(()),
            },
        });
        assert!(a.settings.as_ref().unwrap().loading);
        assert_eq!(a.settings.as_ref().unwrap().name, "second");
        assert_ne!(a.settings.as_ref().unwrap().request_id, old);
    }
    #[test]
    fn host_dialogs_and_fullscreen_controls_do_not_forward_guest_input() {
        let mut a = app();
        a.select_vm("host".into(), "vm".into(), "VM".into());
        a.tabs[0].console.state = ConsoleState::Connected;
        a.tabs[0].console.fb.lock().unwrap().resize(2, 2).unwrap();
        let (tx, mut rx) = mpsc::unbounded_channel();
        a.tabs[0].console.cmd_tx = tx;
        let ctx = egui::Context::default();
        for host_dialog in [false, true] {
            a.show_preferences = host_dialog;
            a.tabs[0].console.grabbed = true;
            a.tabs[0].console.pressed_keys.insert(42);
            let input = egui::RawInput {
                events: vec![
                    egui::Event::Text("private-dialog-text".into()),
                    egui::Event::Key {
                        key: egui::Key::A,
                        physical_key: Some(egui::Key::A),
                        pressed: true,
                        repeat: false,
                        modifiers: Default::default(),
                    },
                    egui::Event::PointerMoved(egui::pos2(10.0, 10.0)),
                    egui::Event::PointerButton {
                        pos: egui::pos2(10.0, 10.0),
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: Default::default(),
                    },
                ],
                ..Default::default()
            };
            ctx.run_ui(input, |ui| {
                ConsoleView::show_with_input(&mut a, ui, host_dialog)
            })
            .drop_without_applying_deltas();
            assert!(!a.tabs[0].console.grabbed);
            let commands: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
            assert!(!commands.is_empty());
            for command in commands {
                assert!(matches!(
                    command,
                    mks::client::Command::KeyVScan { down: false, .. }
                        | mks::client::Command::Pointer { buttons: 0, .. }
                ));
            }
        }
    }
    #[test]
    fn closing_earlier_tab_preserves_selected_vm() {
        let mut a = app();
        for n in 0..3 {
            a.select_vm("host".into(), format!("vm-{n}"), format!("VM {n}"));
        }
        a.close_tab(0);
        assert_eq!(a.active_tab, Some(1));
        assert_eq!(a.tabs[1].vm, "vm-2");
        a.close_tab(99);
    }
    #[test]
    fn sidebar_divider_resizes_and_collapse_preserves_expanded_width() {
        let mut a = app();
        let ctx = egui::Context::default();
        let mut draw = |events| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1000.0, 700.0),
                )),
                events,
                ..Default::default()
            };
            ctx.run_ui(input, |ui| {
                Sidebar::panel(&mut a, ui);
                egui::CentralPanel::default().show(ui, |ui| {
                    ui.label("console");
                });
            })
            .drop_without_applying_deltas();
            a.config.sidebar_width
        };
        let initial = draw(vec![]);
        let start = egui::pos2(initial, 350.0);
        let end = egui::pos2(400.0, 350.0);
        draw(vec![egui::Event::PointerMoved(start)]);
        draw(vec![egui::Event::PointerButton {
            pos: start,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        }]);
        draw(vec![egui::Event::PointerMoved(end)]);
        let width = draw(vec![egui::Event::PointerButton {
            pos: end,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        }]);
        assert!(width > 350.0, "divider did not expand: {width}");
        a.config.show_sidebar = false;
        ctx.run_ui(egui::RawInput::default(), |ui| Sidebar::panel(&mut a, ui))
            .drop_without_applying_deltas();
        assert_eq!(a.config.sidebar_width, width);
        a.config.show_sidebar = true;
        ctx.run_ui(egui::RawInput::default(), |ui| Sidebar::panel(&mut a, ui))
            .drop_without_applying_deltas();
        assert_eq!(a.config.sidebar_width, width);
    }
    #[test]
    fn late_ticket_does_not_reopen_closed_tab_and_bad_url_does_not_panic() {
        let mut a = app();
        a.select_vm("host".into(), "vm-1".into(), "VM".into());
        let ticket_id = a.pending_tickets[&("host".into(), "vm-1".into())];
        a.handle_net_event(HostEvent {
            generation: 0,
            host: "host".into(),
            event: NetEvent::Ticket {
                vm: "vm-1".into(),
                ticket_id,
                result: Ok(vcenter::ConsoleTicket {
                    ticket: "invalid".into(),
                }),
            },
        });
        assert!(matches!(a.tabs[0].console.state, ConsoleState::Failed(_)));
        a.close_tab(0);
        a.handle_net_event(HostEvent {
            generation: 0,
            host: "host".into(),
            event: NetEvent::Ticket {
                vm: "vm-1".into(),
                ticket_id,
                result: Err("closed".into()),
            },
        });
        assert!(a.tabs.is_empty());
    }
    #[test]
    fn closed_and_reopened_vm_ignores_old_ticket_error_and_url() {
        let mut a = app();
        a.select_vm("host".into(), "vm-1".into(), "VM".into());
        let old_id = a.pending_tickets[&("host".into(), "vm-1".into())];
        a.close_tab(0);
        a.select_vm("host".into(), "vm-1".into(), "VM".into());
        let new_id = a.pending_tickets[&("host".into(), "vm-1".into())];
        assert_ne!(old_id, new_id);
        for result in [
            Err(NetError::Authentication),
            Ok(vcenter::ConsoleTicket {
                ticket: "wss://old.test/ticket".into(),
            }),
        ] {
            a.handle_net_event(HostEvent {
                host: "host".into(),
                generation: 0,
                event: NetEvent::Ticket {
                    vm: "vm-1".into(),
                    ticket_id: old_id,
                    result,
                },
            });
            assert_eq!(a.tabs[0].console.state, ConsoleState::WaitingTicket);
            assert!(!a.show_connect);
        }
        a.handle_net_event(HostEvent {
            host: "host".into(),
            generation: 0,
            event: NetEvent::Ticket {
                vm: "vm-1".into(),
                ticket_id: new_id,
                result: Err("newest ticket".into()),
            },
        });
        assert!(matches!(a.tabs[0].console.state, ConsoleState::Failed(_)));
        assert!(!a
            .pending_tickets
            .contains_key(&("host".into(), "vm-1".into())));
        let status = a.status.clone();
        a.handle_net_event(HostEvent {
            host: "host".into(),
            generation: 0,
            event: NetEvent::Ticket {
                vm: "vm-1".into(),
                ticket_id: new_id,
                result: Err("duplicate".into()),
            },
        });
        assert_eq!(a.status, status);
    }
    #[test]
    fn inventory_results_keep_their_source_host() {
        let mut a = app();
        a.logged_in.push("original-host".into());
        a.connect_host = "different-host".into();
        a.handle_net_event(HostEvent {
            generation: 0,
            host: "original-host".into(),
            event: NetEvent::VmList {
                result: Ok(Vec::new()),
            },
        });
        assert!(a.vms.contains_key("original-host"));
        assert!(!a.vms.contains_key("different-host"));
    }

    fn power_app(state: &str) -> (App, mpsc::UnboundedReceiver<HostRequest>) {
        let mut a = app();
        let (tx, rx) = mpsc::unbounded_channel();
        a.net_tx = tx;
        a.logged_in.push("vc".into());
        a.vms.insert(
            "vc".into(),
            vec![VmSummary {
                id: "vm".into(),
                name: "VM".into(),
                power_state: state.into(),
                cpu_count: None,
                memory_size_mib: None,
                guest_os: None,
            }],
        );
        let mut console = ConsoleTab::new("vm".into(), "VM".into(), "vc".into());
        console.state = if state == "POWERED_ON" {
            ConsoleState::Connected
        } else {
            ConsoleState::Closed("fixture".into())
        };
        a.tabs.push(Tab {
            host: "vc".into(),
            vm: "vm".into(),
            vm_name: "VM".into(),
            console,
        });
        a.active_tab = Some(0);
        (a, rx)
    }
    fn observe_power(a: &mut App, state: &str) {
        let mut vm = a.vms["vc"][0].clone();
        vm.power_state = state.into();
        a.handle_net_event(HostEvent {
            host: "vc".into(),
            generation: a.generation("vc"),
            event: NetEvent::VmList {
                result: Ok(vec![vm]),
            },
        });
    }
    fn accept_power(a: &mut App, action: &str) {
        a.handle_net_event(HostEvent {
            host: "vc".into(),
            generation: a.generation("vc"),
            event: NetEvent::Power {
                vm: "vm".into(),
                action: action.into(),
                result: Ok(()),
            },
        });
    }
    fn console_certificate(a: &mut App) -> CertificatePrompt {
        let url = url::Url::parse("wss://127.0.0.1:9/fixture").unwrap();
        let console = &mut a.tabs[0].console;
        console.state = ConsoleState::Failed("certificate".into());
        console.pending_url = Some(url.to_string());
        console.pressed_keys.insert(42);
        console.pointer_buttons = 1;
        console.grabbed = true;
        let prompt = CertificatePrompt {
            host: endpoint(&url),
            thumbprint: "a".repeat(64),
            console: Some(("vc".into(), "vm".into(), url)),
        };
        a.certificates.push_back(prompt.clone());
        prompt
    }
    #[test]
    fn revoked_console_intent_cannot_be_restarted_by_an_old_certificate() {
        for teardown in [
            "off",
            "suspended",
            "close",
            "disconnect",
            "server",
            "login",
            "ticket",
            "logout",
            "expiry",
        ] {
            let (mut a, _rx) = power_app("POWERED_ON");
            let prompt = console_certificate(&mut a);
            match teardown {
                "off" => observe_power(&mut a, "POWERED_OFF"),
                "suspended" => observe_power(&mut a, "SUSPENDED"),
                "close" => {
                    a.close_tab(0);
                    a.select_vm("vc".into(), "vm".into(), "VM".into());
                }
                "disconnect" => a.disconnect_host("vc"),
                "server" => a.handle_net_event(HostEvent {
                    host: "vc".into(),
                    generation: 0,
                    event: NetEvent::Disconnected,
                }),
                "login" => a.start_login("vc"),
                "ticket" => a.request_console_ticket("vc", "vm"),
                "logout" => a.mark_logged_out("vc"),
                "expiry" => a.handle_net_event(HostEvent {
                    host: "vc".into(),
                    generation: 0,
                    event: NetEvent::VmList {
                        result: Err(NetError::Authentication),
                    },
                }),
                _ => unreachable!(),
            }
            assert!(a.certificates.is_empty(), "{teardown}");
            let console = &a.tabs[0].console;
            assert!(console.pending_url.is_none(), "{teardown}");
            assert!(console.pressed_keys.is_empty() && console.pointer_buttons == 0);
            assert!(!console.grabbed);
            let state = console.state.clone();
            // The acceptance boundary also rejects delayed delivery after revocation.
            a.certificates.push_back(prompt);
            a.accept_certificate();
            assert!(a.tabs[0].console.session.is_none(), "{teardown}");
            assert_eq!(a.tabs[0].console.state, state, "{teardown}");
            assert!(a.config.pin_for("127.0.0.1:9").is_none());
        }
    }
    #[test]
    fn certificate_acceptance_requires_current_url_state_and_available_power() {
        for invalid in ["url", "state", "off", "pending", "authority"] {
            let (mut a, _rx) = power_app("POWERED_ON");
            console_certificate(&mut a);
            match invalid {
                "url" => a.tabs[0].console.pending_url = Some("wss://127.0.0.1:9/new".into()),
                "state" => a.tabs[0].console.state = ConsoleState::Closed("closed".into()),
                "off" => a.vms.get_mut("vc").unwrap()[0].power_state = "POWERED_OFF".into(),
                "authority" => a.logged_in.clear(),
                "pending" => {
                    assert!(a.begin_power("vc", "vm", "shutdown"));
                }
                _ => unreachable!(),
            }
            a.accept_certificate();
            assert!(a.tabs[0].console.session.is_none(), "{invalid}");
            assert!(a.config.pin_for("127.0.0.1:9").is_none());
        }
        let (mut a, _rx) = power_app("POWERED_ON");
        let prompt = console_certificate(&mut a);
        a.accept_certificate();
        assert_eq!(
            a.config.pin_for(&prompt.host).as_deref(),
            Some(prompt.thumbprint.as_str())
        );
        assert_eq!(a.tabs[0].console.state, ConsoleState::Connecting);
        assert!(a.tabs[0].console.session.is_some());
        a.close_tab(0);
    }
    #[test]
    fn revocation_preserves_other_hosts_and_other_vms_certificate_intent() {
        let (mut a, _rx) = power_app("POWERED_ON");
        let prompt = console_certificate(&mut a);
        for (host, vm) in [("other", "vm"), ("vc", "other")] {
            let mut other = prompt.clone();
            let owner = other.console.as_mut().unwrap();
            owner.0 = host.into();
            owner.1 = vm.into();
            a.certificates.push_back(other);
        }
        a.revoke_mks_session("vc", "vm");
        let owners: Vec<_> = a
            .certificates
            .iter()
            .map(|prompt| {
                let (host, vm, _) = prompt.console.as_ref().unwrap();
                (host.as_str(), vm.as_str())
            })
            .collect();
        assert_eq!(owners, vec![("other", "vm"), ("vc", "other")]);
    }
    #[test]
    fn delayed_guest_shutdown_and_suspend_follow_observed_state_without_reopening_console() {
        for (action, target, detail) in [
            ("shutdown", "POWERED_OFF", "VM is powered off"),
            ("stop", "POWERED_OFF", "VM is powered off"),
            ("suspend", "SUSPENDED", "VM is suspended"),
        ] {
            let (mut a, mut rx) = power_app("POWERED_ON");
            assert!(a.begin_power("vc", "vm", action));
            assert!(matches!(
                rx.try_recv().unwrap().request,
                NetRequest::Power { .. }
            ));
            accept_power(&mut a, action);
            assert!(matches!(
                rx.try_recv().unwrap().request,
                NetRequest::ListVms
            ));
            observe_power(&mut a, "POWERED_ON");
            assert!(a.inventory_sync.pending("vc", "vm"));
            assert_eq!(a.tabs[0].console.state, ConsoleState::Connected);
            assert!(
                rx.try_recv().is_err(),
                "acceptance and an old On observation must not request a ticket"
            );
            observe_power(&mut a, target);
            assert_eq!(a.vms["vc"][0].power_state, target);
            assert_eq!(a.tabs[0].console.state, ConsoleState::Closed(detail.into()));
            assert!(!a.inventory_sync.pending("vc", "vm"));
            assert!(rx.try_recv().is_err());
            assert!(
                a.begin_power("vc", "vm", "start"),
                "power on becomes available after observed shutdown or suspend"
            );
        }
    }
    #[test]
    fn context_connection_actions_follow_transport_state_and_profile_ownership() {
        use crate::{
            guest_profiles::{GuestProfile, Protocol},
            ui::actions::{vm_menu, VmAction},
        };
        let (mut a, _rx) = power_app("POWERED_ON");
        let profile = GuestProfile {
            id: 7,
            connection: "vc".into(),
            vm: "vm".into(),
            protocol: Protocol::Rdp,
            ..Default::default()
        };
        a.config.guest_profiles = vec![
            profile.clone(),
            GuestProfile {
                id: 8,
                protocol: Protocol::Ssh,
                ..profile.clone()
            },
            GuestProfile {
                id: 9,
                connection: "other".into(),
                ..profile.clone()
            },
        ];
        let mut console = ConsoleTab::new("vm".into(), "VM".into(), "vc".into());
        console.guest_profile = Some(profile);
        console.state = ConsoleState::Connecting;
        a.tabs.push(Tab {
            host: "vc".into(),
            vm: "vm".into(),
            vm_name: "VM".into(),
            console,
        });
        let ctx = egui::Context::default();
        let mut labels = Vec::new();
        for _ in 0..2 {
            let output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(800.0, 900.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    vm_menu(&a, ui, "vc", "vm");
                },
            );
            labels = output
                .shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) => Some(text.galley.text().to_owned()),
                    _ => None,
                })
                .collect();
            output.drop_without_applying_deltas();
        }
        assert!(labels.iter().any(|label| label == "Close console"));
        assert!(!labels.iter().any(|label| label == "Open console"));
        assert!(labels.iter().any(|label| label == "Close RDP"));
        assert!(!labels.iter().any(|label| label == "Open RDP"));
        assert!(labels.iter().any(|label| label == "Open SSH"));
        assert!(
            labels
                .iter()
                .position(|label| label == "Guest connections…")
                .unwrap()
                < labels
                    .iter()
                    .position(|label| label == "Virtual Machine Settings…")
                    .unwrap()
        );
        a.apply_vm_action("other", "wrong", "VM", VmAction::CloseGuest(7));
        assert_eq!(a.tabs.len(), 2);
        a.apply_vm_action("vc", "vm", "VM", VmAction::CloseGuest(7));
        assert_eq!(a.tabs.len(), 1);
        assert!(a.tabs[0].console.is_vm_console());
        a.tabs[0].console.state = ConsoleState::Closed("off".into());
        a.apply_vm_action("vc", "vm", "VM", VmAction::Open);
        assert_eq!(a.tabs[0].console.state, ConsoleState::WaitingTicket);
    }
    #[test]
    fn power_on_waits_for_observed_on_before_reacquiring_one_console_ticket() {
        for initial in ["POWERED_OFF", "SUSPENDED"] {
            let (mut a, mut rx) = power_app(initial);
            a.select_vm("vc".into(), "vm".into(), "VM".into());
            assert!(
                rx.try_recv().is_err(),
                "opening an off VM must not request a ticket"
            );
            a.send_power("start");
            assert!(matches!(
                rx.try_recv().unwrap().request,
                NetRequest::Power { .. }
            ));
            assert!(
                !a.begin_power("vc", "vm", "start"),
                "duplicate power actions coalesce"
            );
            accept_power(&mut a, "start");
            assert!(matches!(
                rx.try_recv().unwrap().request,
                NetRequest::ListVms
            ));
            observe_power(&mut a, initial);
            assert!(rx.try_recv().is_err());
            observe_power(&mut a, "POWERED_ON");
            assert!(
                matches!(rx.try_recv().unwrap().request,NetRequest::Ticket {vm,..} if vm=="vm")
            );
            assert_eq!(a.tabs[0].console.state, ConsoleState::WaitingTicket);
            observe_power(&mut a, "POWERED_ON");
            assert!(
                rx.try_recv().is_err(),
                "one confirmed start acquires one ticket"
            );
        }
    }
    #[test]
    fn passive_power_observations_close_only_mks_and_logout_discards_observation_ownership() {
        let (mut a, mut rx) = power_app("POWERED_ON");
        let mut native = ConsoleTab::new("vm".into(), "VM".into(), "vc".into());
        native.guest_profile = Some(crate::guest_profiles::GuestProfile {
            protocol: crate::guest_profiles::Protocol::Rdp,
            ..Default::default()
        });
        native.state = ConsoleState::Connected;
        a.tabs.push(Tab {
            host: "vc".into(),
            vm: "vm".into(),
            vm_name: "VM".into(),
            console: native,
        });
        a.request_console_ticket("vc", "vm");
        rx.try_recv().unwrap();
        a.status = "Retained diagnostic".into();
        observe_power(&mut a, "POWERED_OFF");
        assert_eq!(
            a.tabs[0].console.state,
            ConsoleState::Closed("VM is powered off".into())
        );
        assert_eq!(a.tabs[1].console.state, ConsoleState::Connected);
        assert!(!a.pending_tickets.contains_key(&("vc".into(), "vm".into())));
        assert_eq!(
            a.status, "Retained diagnostic",
            "background success must preserve diagnostic status"
        );
        a.begin_power("vc", "vm", "start");
        rx.try_recv().unwrap();
        a.mark_logged_out("vc");
        assert!(!a.inventory_sync.pending("vc", "vm"));
        observe_power(&mut a, "POWERED_ON");
        assert_eq!(a.vms["vc"][0].power_state, "POWERED_OFF");
        a.poll_inventory(std::time::Instant::now() + std::time::Duration::from_secs(500));
        assert!(rx.try_recv().is_err());
    }
    #[test]
    fn periodic_inventory_refresh_is_deduplicated_and_recovers_from_read_failure() {
        let (mut a, mut rx) = power_app("POWERED_ON");
        let now = std::time::Instant::now();
        a.poll_inventory(now);
        assert!(matches!(
            rx.try_recv().unwrap().request,
            NetRequest::ListVms
        ));
        a.refresh_inventory("vc", true);
        a.poll_inventory(now + std::time::Duration::from_secs(100));
        assert!(
            rx.try_recv().is_err(),
            "an outstanding read must not accumulate queued refreshes"
        );
        a.handle_net_event(HostEvent {
            host: "vc".into(),
            generation: 0,
            event: NetEvent::VmList {
                result: Err("fixture failure".into()),
            },
        });
        a.poll_inventory(std::time::Instant::now() + std::time::Duration::from_secs(6));
        assert!(matches!(
            rx.try_recv().unwrap().request,
            NetRequest::ListVms
        ));
        observe_power(&mut a, "POWERED_OFF");
        assert_eq!(a.vms["vc"][0].power_state, "POWERED_OFF");
    }
    #[test]
    fn failed_or_unconfirmed_power_requests_release_controls_without_guessing_state() {
        let (mut a, mut rx) = power_app("POWERED_OFF");
        assert!(!a.begin_power("vc", "vm", "unknown"));
        assert!(!a.begin_power("other", "vm", "start"));
        assert!(rx.try_recv().is_err());
        a.begin_power("vc", "vm", "start");
        rx.try_recv().unwrap();
        a.handle_net_event(HostEvent {
            host: "vc".into(),
            generation: 0,
            event: NetEvent::Power {
                vm: "vm".into(),
                action: "start".into(),
                result: Err("fixture refusal".into()),
            },
        });
        assert!(!a.inventory_sync.pending("vc", "vm"));
        assert_eq!(a.vms["vc"][0].power_state, "POWERED_OFF");
        assert!(rx.try_recv().is_err());
        a.begin_power("vc", "vm", "start");
        rx.try_recv().unwrap();
        accept_power(&mut a, "start");
        rx.try_recv().unwrap();
        a.poll_inventory(std::time::Instant::now() + std::time::Duration::from_secs(121));
        assert!(!a.inventory_sync.pending("vc", "vm"));
        assert!(a.status.contains("not confirmed"));
        assert_eq!(a.vms["vc"][0].power_state, "POWERED_OFF");
    }

    #[test]
    fn failed_console_retries_once_without_duplicating_inflight_ticket() {
        let mut a = app();
        let (tx, mut rx) = mpsc::unbounded_channel();
        a.net_tx = tx;
        a.select_vm("host".into(), "vm-1".into(), "VM".into());
        rx.try_recv().unwrap();
        a.tabs[0].console.state = ConsoleState::Closed("network".into());
        a.select_vm("host".into(), "vm-1".into(), "VM".into());
        assert!(matches!(
            rx.try_recv().unwrap().request,
            NetRequest::Ticket { .. }
        ));
        a.select_vm("host".into(), "vm-1".into(), "VM".into());
        assert!(rx.try_recv().is_err());
        assert_eq!(a.tabs.len(), 1);
    }

    #[test]
    fn concurrent_certificate_prompts_preserve_each_login_context() {
        let mut a = app();
        let (tx, mut rx) = mpsc::unbounded_channel();
        a.net_tx = tx;
        for (host, fp) in [
            ("first.test", "a".repeat(64)),
            ("second.test", "b".repeat(64)),
        ] {
            a.pending_logins.insert(
                host.into(),
                LoginAttempt::new("fixture-user".into(), "fixture-pass".into()),
            );
            a.send_login(host);
            let sent = rx.try_recv().unwrap();
            assert!(matches!(
                sent.request,
                NetRequest::Login {
                    thumbprint: None,
                    ..
                }
            ));
            a.handle_net_event(HostEvent {
                generation: 0,
                host: host.into(),
                event: NetEvent::Login {
                    result: Err(NetError::Certificate(fp)),
                },
            });
        }
        assert_eq!(a.certificates.len(), 2);
        a.accept_certificate();
        let request = rx.try_recv().unwrap();
        assert_eq!(request.host, "first.test");
        match request.request {
            NetRequest::Login { thumbprint, .. } => assert_eq!(thumbprint, Some("a".repeat(64))),
            _ => panic!("wrong retry"),
        }
        assert_eq!(a.certificates.front().unwrap().host, "second.test");
        a.cancel_certificate();
        assert!(!a.pending_logins.contains_key("second.test"));
        assert!(a.pending_logins.contains_key("first.test"));
    }

    #[test]
    fn console_paints_the_selected_display_rectangle_in_each_layout() {
        for fullscreen in [false, true] {
            for viewport in [egui::vec2(1000.0, 600.0), egui::vec2(540.0, 1080.0)] {
                for mode in [
                    crate::config::DisplayMode::Fit,
                    crate::config::DisplayMode::ResizeGuest,
                    crate::config::DisplayMode::Stretch,
                ] {
                    let mut a = app();
                    a.select_vm("host".into(), "vm-1".into(), "VM".into());
                    a.tabs[0].console.state = ConsoleState::Connected;
                    a.tabs[0].console.fb.lock().unwrap().resize(80, 60).unwrap();
                    a.config.display_mode = mode;
                    a.fullscreen = fullscreen;
                    let ctx = egui::Context::default();
                    let input = egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, viewport)),
                        ..Default::default()
                    };
                    let mut expected = egui::Vec2::ZERO;
                    let output = ctx.run_ui(input, |ui| {
                        expected = crate::display::canvas_size(mode, ui.available_size(), [80, 60]);
                        ConsoleView::show(&mut a, ui);
                    });
                    let texture = a.tabs[0].console.texture.as_ref().unwrap().id();
                    let painted = output.shapes.iter().find_map(|shape| match &shape.shape {
                        egui::epaint::Shape::Rect(rect)
                            if rect
                                .brush
                                .as_ref()
                                .is_some_and(|brush| brush.fill_texture_id == texture) =>
                        {
                            Some(rect.rect.size())
                        }
                        _ => None,
                    });
                    output.drop_without_applying_deltas();
                    let painted = painted.expect("guest image must be painted");
                    assert!((painted - expected).length() < 0.01,
                        "mode {mode:?}, fullscreen {fullscreen}: painted {painted:?}, expected {expected:?}");
                }
            }
        }
    }

    #[test]
    fn console_texture_is_retained_and_idle_frames_do_not_upload_pixels() {
        let mut a = app();
        a.select_vm("host".into(), "vm-1".into(), "VM".into());
        a.tabs[0].console.state = ConsoleState::Connected;
        a.tabs[0].console.fb.lock().unwrap().resize(2, 2).unwrap();
        let ctx = egui::Context::default();
        let draw =
            |a: &mut App| ctx.run_ui(egui::RawInput::default(), |ui| ConsoleView::show(a, ui));
        let first = draw(&mut a);
        let id = a.tabs[0].console.texture.as_ref().unwrap().id();
        assert!(first
            .textures_delta
            .set
            .iter()
            .any(|(texture, _)| *texture == id));
        first.drop_without_applying_deltas();
        let (tx, rx) = mpsc::channel(mks::client::EVENT_CAPACITY);
        a.tabs[0].console.evt_rx = rx;
        tx.try_send(mks::client::Event::Heartbeat(1)).unwrap();
        assert!(!a.tabs[0].console.pump_events(None));
        let second = draw(&mut a);
        assert!(!second
            .textures_delta
            .set
            .iter()
            .any(|(texture, _)| *texture == id));
        second.drop_without_applying_deltas();
        a.tabs[0].console.fb.lock().unwrap().resize(3, 2).unwrap();
        for _ in 0..mks::client::EVENT_CAPACITY {
            tx.try_send(mks::client::Event::Heartbeat(1)).unwrap();
        }
        assert!(tx.try_send(mks::client::Event::Update).is_err());
        a.tabs[0].console.pump_events(None);
        let third = draw(&mut a);
        assert_eq!(a.tabs[0].console.texture.as_ref().unwrap().id(), id);
        assert!(third
            .textures_delta
            .set
            .iter()
            .any(|(texture, _)| *texture == id));
        third.drop_without_applying_deltas();
    }

    #[test]
    fn login_context_cannot_change_while_its_certificate_prompt_is_pending() {
        let mut a = app();
        let (tx, mut rx) = mpsc::unbounded_channel();
        a.net_tx = tx;
        a.connect_host = "host.test".into();
        a.connect_username = "first-user".into();
        a.connect_password = "first-fixture".into();
        a.login();
        rx.try_recv().unwrap();
        a.handle_net_event(HostEvent {
            generation: a.generations.get("host.test").copied().unwrap_or(0),
            host: "host.test".into(),
            event: NetEvent::Login {
                result: Err(NetError::Certificate("a".repeat(64))),
            },
        });
        a.connect_username = "second-user".into();
        a.connect_password = "second-fixture".into();
        a.login();
        assert!(rx.try_recv().is_err());
        a.accept_certificate();
        match rx.try_recv().unwrap().request {
            NetRequest::Login {
                username,
                password,
                thumbprint,
                ..
            } => {
                assert_eq!(username, "first-user");
                assert_eq!(password, "first-fixture");
                assert_eq!(thumbprint, Some("a".repeat(64)));
            }
            _ => panic!("wrong retry"),
        }
    }
}
