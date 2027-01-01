//! Configuration in `%APPDATA%\vm-remote-console\config.toml` and password
//! storage in the Windows credential store.

use std::path::PathBuf;
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub dark: bool,
    pub theme: Option<ThemeMode>,
    pub swap_red_blue: bool,
    pub show_sidebar: bool,
    pub sidebar_width: f32,
    pub show_statusbar: bool,
    pub audio_enabled: bool,
    pub remember_passwords: bool,
    pub display_mode: DisplayMode,
    pub hardware_acceleration: bool,
    pub proxy: ProxyPreferences,
    pub vm_groups: Vec<VmGroup>,
    pub hosts: Vec<SavedHost>,
    pub pinned_certificates: Vec<CertificatePin>,
    pub recent: Vec<RecentConnection>,
    pub guest_profiles: Vec<crate::guest_profiles::GuestProfile>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            dark: true,
            theme: None,
            swap_red_blue: false,
            show_sidebar: true,
            sidebar_width: 260.0,
            show_statusbar: true,
            audio_enabled: true,
            remember_passwords: true,
            display_mode: DisplayMode::Fit,
            hardware_acceleration: true,
            proxy: ProxyPreferences::default(),
            vm_groups: Vec::new(),
            hosts: Vec::new(),
            pinned_certificates: Vec::new(),
            recent: Vec::new(),
            guest_profiles: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThemeMode {
    System,
    Dark,
    Light,
}
impl ThemeMode {
    pub const ALL: [Self; 3] = [Self::System, Self::Dark, Self::Light];
    pub fn label(self) -> &'static str {
        match self {
            Self::System => "System default",
            Self::Dark => "Dark",
            Self::Light => "Light",
        }
    }
    pub fn preference(self) -> egui::ThemePreference {
        match self {
            Self::System => egui::ThemePreference::System,
            Self::Dark => egui::ThemePreference::Dark,
            Self::Light => egui::ThemePreference::Light,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum DisplayMode {
    #[default]
    Fit,
    Stretch,
    ResizeGuest,
}
impl DisplayMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Fit => "Fit in window (keep aspect ratio)",
            Self::Stretch => "Stretch the virtual machine in the window",
            Self::ResizeGuest => "Resize the virtual machine and the window",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProxyType {
    #[default]
    HttpConnect,
    Socks5,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProxyPreferences {
    pub enabled: bool,
    pub kind: ProxyType,
    pub host: String,
    pub port: u16,
    pub username: String,
}
impl Default for ProxyPreferences {
    fn default() -> Self {
        Self {
            enabled: false,
            kind: ProxyType::HttpConnect,
            host: String::new(),
            port: 8080,
            username: String::new(),
        }
    }
}
impl ProxyPreferences {
    pub fn credential_host(&self) -> String {
        let kind = match self.kind {
            ProxyType::HttpConnect => "http",
            ProxyType::Socks5 => "socks5",
        };
        format!(
            "proxy:{kind}://{}:{}",
            self.host.trim().to_ascii_lowercase(),
            self.port
        )
    }
    pub fn runtime(&self, password: Option<String>) -> Option<mks::proxy::ProxyConfig> {
        self.enabled.then(|| mks::proxy::ProxyConfig {
            kind: match self.kind {
                ProxyType::HttpConnect => mks::proxy::ProxyKind::HttpConnect,
                ProxyType::Socks5 => mks::proxy::ProxyKind::Socks5,
            },
            host: self.host.trim().to_ascii_lowercase(),
            port: self.port,
            username: (!self.username.is_empty()).then(|| self.username.clone()),
            password: (!self.username.is_empty()).then(|| password.unwrap_or_default()),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedHost {
    pub host: String,
    pub username: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CertificatePin {
    pub host: String,
    pub thumbprint: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentConnection {
    pub host: String,
    pub vm: String,
    pub vm_name: String,
}

/// Local inventory organization. VM IDs remain associated with their vCenter
/// even when that host is disconnected or a VM is absent from an inventory read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VmGroup {
    pub id: u64,
    pub host: String,
    pub name: String,
    pub expanded: bool,
    pub members: Vec<String>,
}

impl Config {
    pub fn theme_mode(&self) -> ThemeMode {
        self.theme.unwrap_or(if self.dark {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        })
    }
    pub fn groups_for<'a>(&'a self, host: &'a str) -> impl Iterator<Item = &'a VmGroup> + 'a {
        self.vm_groups
            .iter()
            .filter(move |group| group.host.eq_ignore_ascii_case(host))
    }

    pub fn group_for_vm(&self, host: &str, vm: &str) -> Option<u64> {
        self.groups_for(host)
            .find(|group| group.members.iter().any(|member| member == vm))
            .map(|group| group.id)
    }

    pub fn create_group(&mut self, host: &str, name: &str) -> Result<u64, String> {
        let name = valid_group_name(name)?;
        if host.trim().is_empty() {
            return Err("A group needs a vCenter host".into());
        }
        if self
            .groups_for(host)
            .any(|group| group.name.eq_ignore_ascii_case(name))
        {
            return Err("A group with that name already exists for this vCenter".into());
        }
        let id = self
            .vm_groups
            .iter()
            .map(|group| group.id)
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or("No group IDs remain available")?;
        self.vm_groups.push(VmGroup {
            id,
            host: host.to_ascii_lowercase(),
            name: name.into(),
            expanded: true,
            members: Vec::new(),
        });
        Ok(id)
    }

    pub fn rename_group(&mut self, host: &str, id: u64, name: &str) -> Result<(), String> {
        let name = valid_group_name(name)?;
        if self
            .groups_for(host)
            .any(|group| group.id != id && group.name.eq_ignore_ascii_case(name))
        {
            return Err("A group with that name already exists for this vCenter".into());
        }
        let group = self
            .vm_groups
            .iter_mut()
            .find(|group| group.id == id && group.host.eq_ignore_ascii_case(host))
            .ok_or("Group does not belong to this vCenter")?;
        group.name = name.into();
        Ok(())
    }

    pub fn delete_group(&mut self, host: &str, id: u64) -> Result<(), String> {
        let index = self
            .vm_groups
            .iter()
            .position(|group| group.id == id && group.host.eq_ignore_ascii_case(host))
            .ok_or("Group does not belong to this vCenter")?;
        self.vm_groups.remove(index);
        Ok(())
    }

    pub fn set_group_expanded(
        &mut self,
        host: &str,
        id: u64,
        expanded: bool,
    ) -> Result<(), String> {
        let group = self
            .vm_groups
            .iter_mut()
            .find(|group| group.id == id && group.host.eq_ignore_ascii_case(host))
            .ok_or("Group does not belong to this vCenter")?;
        group.expanded = expanded;
        Ok(())
    }

    pub fn move_vm_to_group(
        &mut self,
        host: &str,
        vm: &str,
        target: Option<u64>,
    ) -> Result<(), String> {
        if vm.is_empty() || host.is_empty() {
            return Err("A group move needs a host and VM ID".into());
        }
        if let Some(id) = target {
            if !self.groups_for(host).any(|group| group.id == id) {
                return Err("Destination group does not belong to this vCenter".into());
            }
        }
        for group in self
            .vm_groups
            .iter_mut()
            .filter(|group| group.host.eq_ignore_ascii_case(host))
        {
            group.members.retain(|member| member != vm);
        }
        if let Some(id) = target {
            self.vm_groups
                .iter_mut()
                .find(|group| group.id == id && group.host.eq_ignore_ascii_case(host))
                .expect("target checked above")
                .members
                .push(vm.into());
        }
        Ok(())
    }
}

fn valid_group_name(name: &str) -> Result<&str, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.len() > 80 || trimmed.chars().any(char::is_control) {
        return Err("Group name must contain 1 to 80 printable bytes".into());
    }
    Ok(trimmed)
}

pub fn config_path() -> Option<PathBuf> {
    dirs::config_dir().map(|p| p.join("vm-remote-console").join("config.toml"))
}

pub fn load() -> (Config, Option<PathBuf>) {
    Config::load()
}

pub fn save(config: &Config, path: &Option<PathBuf>) -> Result<(), String> {
    config.save(path)
}

impl Config {
    pub fn load() -> (Config, Option<PathBuf>) {
        let Some(path) = config_path() else {
            return (Config::default(), None);
        };
        let config = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| toml::from_str(&s).ok())
            .unwrap_or_default();
        (config, Some(path))
    }

    pub fn save(&self, path: &Option<PathBuf>) -> Result<(), String> {
        use std::io::Write;
        let path = path
            .as_ref()
            .ok_or("No configuration location is available")?;
        let dir = path
            .parent()
            .ok_or("Configuration path has no parent directory")?;
        let write = || -> Result<(), Box<dyn std::error::Error>> {
            let contents = toml::to_string_pretty(self)?;
            std::fs::create_dir_all(dir)?;
            let mut file = tempfile::NamedTempFile::new_in(dir)?;
            file.write_all(contents.as_bytes())?;
            file.as_file().sync_all()?;
            file.persist(path)?;
            Ok(())
        };
        write().map_err(|e| format!("Configuration could not be saved: {e}"))
    }
    pub fn pin_for(&self, host: &str) -> Option<String> {
        self.pinned_certificates
            .iter()
            .find(|p| p.host.eq_ignore_ascii_case(host))
            .map(|p| p.thumbprint.clone())
    }

    pub fn pin_certificate(&mut self, host: &str, thumbprint: &str) {
        if let Some(pin) = self
            .pinned_certificates
            .iter_mut()
            .find(|p| p.host.eq_ignore_ascii_case(host))
        {
            pin.thumbprint = thumbprint.to_string();
        } else {
            self.pinned_certificates.push(CertificatePin {
                host: host.to_string(),
                thumbprint: thumbprint.to_string(),
            });
        }
    }

    pub fn note_host(&mut self, host: &str, username: &str) {
        self.forget_host_account(host, username);
        self.hosts.insert(
            0,
            SavedHost {
                host: host.to_ascii_lowercase(),
                username: username.to_string(),
            },
        );
    }

    pub fn forget_host_account(&mut self, host: &str, username: &str) {
        self.hosts
            .retain(|h| !(h.host.eq_ignore_ascii_case(host) && h.username == username));
    }

    pub fn usernames_for(&self, host: &str) -> Vec<String> {
        self.hosts
            .iter()
            .filter(|h| h.host.eq_ignore_ascii_case(host))
            .map(|h| h.username.clone())
            .collect()
    }

    pub fn note_recent(&mut self, host: &str, vm: &str, vm_name: &str) {
        self.recent
            .retain(|r| !(r.host.eq_ignore_ascii_case(host) && r.vm == vm));
        self.recent.insert(
            0,
            RecentConnection {
                host: host.to_string(),
                vm: vm.to_string(),
                vm_name: vm_name.to_string(),
            },
        );
        self.recent.truncate(20);
    }

    pub fn username_for(&self, host: &str) -> String {
        self.hosts
            .iter()
            .find(|h| h.host.eq_ignore_ascii_case(host))
            .map(|h| h.username.clone())
            .unwrap_or_default()
    }
}

const SERVICE: &str = "vm-remote-console";

/// Makes the operating system's credential store the one entries use, once per process.
fn use_native_store() -> Result<(), String> {
    static STORE: LazyLock<Result<(), String>> = LazyLock::new(|| {
        #[cfg(target_os = "linux")]
        let store = zbus_secret_service_keyring_store::Store::new();
        #[cfg(windows)]
        let store = windows_native_keyring_store::Store::new();
        #[cfg(not(any(target_os = "linux", windows)))]
        let store = Err::<std::sync::Arc<keyring_core::CredentialStore>, _>(
            keyring_core::Error::NoDefaultStore,
        );
        keyring_core::set_default_store(store.map_err(|e| e.to_string())?);
        Ok(())
    });
    STORE.clone()
}

fn entry_for(host: &str, username: &str) -> Result<keyring_core::Entry, String> {
    use_native_store()?;
    keyring_core::Entry::new(
        SERVICE,
        &format!("{}/{username}", host.to_ascii_lowercase()),
    )
    .map_err(|e| e.to_string())
}

// The Windows keyring backend documents unreliable ordering when concurrent
// threads access the same entry. Keep native operations serialized in-process,
// including the delete/readback pair.
#[cfg(windows)]
static WINDOWS_CREDENTIAL_IO: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(windows)]
fn lock_windows_credential_io() -> Result<std::sync::MutexGuard<'static, ()>, String> {
    WINDOWS_CREDENTIAL_IO
        .lock()
        .map_err(|_| "Windows credential store operation interrupted".to_owned())
}

pub fn save_password(host: &str, username: &str, password: &str) -> Result<(), String> {
    #[cfg(windows)]
    let _io = lock_windows_credential_io()?;
    let entry = entry_for(host, username)?;
    entry.set_password(password).map_err(|e| e.to_string())
}

pub fn load_password(host: &str, username: &str) -> Result<Option<String>, String> {
    #[cfg(windows)]
    let _io = lock_windows_credential_io()?;
    let entry = entry_for(host, username)?;
    match entry.get_password() {
        Ok(p) => Ok(Some(p)),
        Err(keyring_core::Error::NoEntry) => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

// A successful native delete is not enough: hosted Windows tests have read
// back a still-present entry after it returned Ok. Verify existence without
// requesting its password. Only retry the same entry while it remains visible;
// never let an unverified deletion commit the caller's configuration change.
#[cfg(any(windows, test))]
fn delete_and_verify(
    mut delete: impl FnMut() -> keyring_core::Result<()>,
    mut absent: impl FnMut() -> keyring_core::Result<bool>,
) -> Result<(), String> {
    for attempt in 0..3 {
        match delete() {
            Ok(()) | Err(keyring_core::Error::NoEntry) => (),
            Err(e) => return Err(e.to_string()),
        }
        if absent().map_err(|e| e.to_string())? {
            return Ok(());
        }
        if attempt < 2 {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    Err("Credential store could not verify deletion".to_owned())
}

pub fn delete_password(host: &str, username: &str) -> Result<(), String> {
    #[cfg(windows)]
    {
        let _io = lock_windows_credential_io()?;
        let entry = entry_for(host, username)?;
        delete_and_verify(
            || entry.delete_credential(),
            || match entry.get_attributes() {
                Ok(_) => Ok(false),
                Err(keyring_core::Error::NoEntry) => Ok(true),
                Err(e) => Err(e),
            },
        )
    }
    #[cfg(not(windows))]
    match entry_for(host, username)?.delete_credential() {
        Ok(()) | Err(keyring_core::Error::NoEntry) => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

// Serialize the full native round-trip fixtures (not other workspace tests).
// Cleanup guards are dropped before this fixture lock is released.
#[cfg(all(windows, test))]
pub(crate) static NATIVE_CREDENTIAL_FIXTURE: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub trait PasswordStore: Send + Sync {
    fn load(&self, host: &str, username: &str) -> Result<Option<String>, String>;
    fn save(&self, host: &str, username: &str, password: &str) -> Result<(), String>;
    fn delete(&self, host: &str, username: &str) -> Result<(), String>;
}

pub struct NativePasswords;
impl PasswordStore for NativePasswords {
    fn load(&self, host: &str, username: &str) -> Result<Option<String>, String> {
        load_password(host, username)
    }
    fn save(&self, host: &str, username: &str, password: &str) -> Result<(), String> {
        save_password(host, username, password)
    }
    fn delete(&self, host: &str, username: &str) -> Result<(), String> {
        delete_password(host, username)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_theme_follows_host_changes_and_legacy_preferences_survive_reload() {
        for (dark, expected) in [(true, ThemeMode::Dark), (false, ThemeMode::Light)] {
            let config: Config = toml::from_str(&format!("dark = {dark}")).unwrap();
            assert_eq!(config.theme_mode(), expected);
        }
        let config = Config {
            theme: Some(ThemeMode::System),
            ..Default::default()
        };
        let restored: Config = toml::from_str(&toml::to_string(&config).unwrap()).unwrap();
        assert_eq!(restored.theme_mode(), ThemeMode::System);
        let ctx = egui::Context::default();
        ctx.set_theme(restored.theme_mode().preference());
        for theme in [egui::Theme::Light, egui::Theme::Dark, egui::Theme::Light] {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    system_theme: Some(theme),
                    ..Default::default()
                },
                |ui| {
                    assert_eq!(ui.visuals().dark_mode, theme == egui::Theme::Dark);
                },
            );
            output.textures_delta.clear();
        }
    }

    #[test]
    fn local_groups_round_trip_with_expansion_and_unknown_members() {
        let mut config = Config::default();
        let id = config.create_group("vc-a.test", "Production").unwrap();
        config
            .move_vm_to_group("vc-a.test", "vm-42", Some(id))
            .unwrap();
        config.set_group_expanded("vc-a.test", id, false).unwrap();
        let restored: Config = toml::from_str(&toml::to_string(&config).unwrap()).unwrap();
        let group = restored.groups_for("VC-A.TEST").next().unwrap();
        assert_eq!(group.name, "Production");
        assert!(!group.expanded);
        assert_eq!(group.members, ["vm-42"]);
        assert_eq!(restored.group_for_vm("vc-a.test", "vm-42"), Some(id));
    }

    #[test]
    fn moves_are_host_scoped_and_deleting_group_restores_ungrouped_members() {
        let mut config = Config::default();
        let first = config.create_group("a.test", "First").unwrap();
        let second = config.create_group("a.test", "Second").unwrap();
        let other = config.create_group("b.test", "First").unwrap();
        config
            .move_vm_to_group("a.test", "vm-1", Some(first))
            .unwrap();
        assert!(config
            .move_vm_to_group("a.test", "vm-1", Some(other))
            .is_err());
        assert_eq!(config.group_for_vm("a.test", "vm-1"), Some(first));
        config
            .move_vm_to_group("a.test", "vm-1", Some(second))
            .unwrap();
        assert_eq!(
            config
                .vm_groups
                .iter()
                .find(|g| g.id == first)
                .unwrap()
                .members
                .len(),
            0
        );
        assert_eq!(config.group_for_vm("a.test", "vm-1"), Some(second));
        config.delete_group("a.test", second).unwrap();
        assert_eq!(config.group_for_vm("a.test", "vm-1"), None);
        assert!(config.groups_for("b.test").next().is_some());
    }
    #[test]
    fn native_delete_requires_absence_even_after_success_or_no_entry() {
        for first_delete_missing in [false, true] {
            let mut deletes = 0;
            let mut reads = 0;
            delete_and_verify(
                || {
                    deletes += 1;
                    if first_delete_missing && deletes == 1 {
                        Err(keyring_core::Error::NoEntry)
                    } else {
                        Ok(())
                    }
                },
                || {
                    reads += 1;
                    Ok(reads == 2)
                },
            )
            .unwrap();
            assert_eq!((deletes, reads), (2, 2));
        }
        let mut attempts = 0;
        let error = delete_and_verify(
            || {
                attempts += 1;
                Ok(())
            },
            || Ok(false),
        )
        .unwrap_err();
        assert_eq!(attempts, 3);
        assert_eq!(error, "Credential store could not verify deletion");
    }

    #[cfg(windows)]
    #[test]
    fn native_password_store_round_trip_is_persistent_and_removable() {
        let _fixture = NATIVE_CREDENTIAL_FIXTURE.lock().unwrap();
        let username = format!(
            "fixture-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let host = "vmrc-credential-fixture.test";
        struct Cleanup(String);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = delete_password("vmrc-credential-fixture.test", &self.0);
            }
        }
        let _cleanup = Cleanup(username.clone());
        let password = format!("throwaway-{}", username);
        assert!(save_password(host, &username, &password).is_ok());
        let loaded = load_password(host, &username).unwrap();
        assert!(loaded.as_deref() == Some(password.as_str()));
        assert!(delete_password(host, &username).is_ok());
        assert!(load_password(host, &username).unwrap().is_none());
    }
    #[test]
    fn accepted_pin_and_account_replace_existing_entry() {
        let mut c = Config::default();
        c.pin_certificate("Host", "old");
        c.pin_certificate("HOST", "new");
        assert_eq!(c.pinned_certificates.len(), 1);
        assert_eq!(c.pin_for("host"), Some("new".into()));
        c.note_host("Host", "first");
        c.note_host("host", "second");
        assert_eq!(c.hosts.len(), 2);
        assert_eq!(c.username_for("HOST"), "second");
        c.note_host("HOST", "first");
        assert_eq!(c.usernames_for("host"), ["first", "second"]);
        c.forget_host_account("Host", "first");
        assert_eq!(c.usernames_for("host"), ["second"]);
        let encoded = toml::to_string(&c).unwrap();
        assert!(encoded.contains("username = \"second\""));
    }
}
