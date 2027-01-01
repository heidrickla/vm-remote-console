//! Guest identity and transactional profile persistence, separate from provider login.
use crate::config::{Config, PasswordStore};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Protocol {
    #[default]
    Console,
    Ssh,
    Rdp,
}
impl Protocol {
    pub fn label(self) -> &'static str {
        match self {
            Self::Console => "VM console",
            Self::Ssh => "SSH",
            Self::Rdp => "RDP",
        }
    }
    pub fn port(self) -> u16 {
        match self {
            Self::Console => 0,
            Self::Ssh => 22,
            Self::Rdp => 3389,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GuestProfile {
    pub scope: ProfileScope,
    pub id: u64,
    pub connection: String,
    pub vm: String,
    pub name: String,
    pub protocol: Protocol,
    pub hostname: String,
    pub port: u16,
    pub username: String,
    pub domain: String,
    pub private_key: String,
    pub remember_password: bool,
    pub fingerprint: String,
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProfileScope {
    #[default]
    VirtualMachine,
    Standalone,
}
impl Default for GuestProfile {
    fn default() -> Self {
        Self {
            scope: ProfileScope::VirtualMachine,
            id: 0,
            connection: String::new(),
            vm: String::new(),
            name: String::new(),
            protocol: Protocol::Console,
            hostname: String::new(),
            port: 0,
            username: String::new(),
            domain: String::new(),
            private_key: String::new(),
            remember_password: true,
            fingerprint: String::new(),
        }
    }
}
impl GuestProfile {
    pub fn credential_scope(&self) -> String {
        if self.scope == ProfileScope::Standalone {
            let identity = serde_json::to_vec(&(
                self.id,
                self.protocol,
                self.hostname.to_ascii_lowercase(),
                self.port,
                &self.username,
                &self.domain,
                &self.private_key,
            ))
            .expect("string identity");
            let encoded: String = identity.iter().map(|b| format!("{b:02x}")).collect();
            return format!("standalone-profile:{encoded}");
        }
        // Length-delimited serialization prevents endpoint/user separators aliasing identities.
        let identity = serde_json::to_vec(&(
            &self.connection.to_ascii_lowercase(),
            &self.vm,
            self.id,
            self.protocol,
            &self.hostname.to_ascii_lowercase(),
            self.port,
            &self.username,
            &self.domain,
            &self.private_key,
        ))
        .expect("string identity");
        let encoded: String = identity.iter().map(|b| format!("{b:02x}")).collect();
        format!("guest-profile:{encoded}")
    }
    pub fn validate(&self) -> Result<(), String> {
        if self.id == 0 {
            return Err("A profile needs an available ID".into());
        }
        if self.scope == ProfileScope::VirtualMachine
            && (self.connection.trim().is_empty() || self.vm.trim().is_empty())
        {
            return Err("A profile needs a VM and connection".into());
        }
        if self.scope == ProfileScope::Standalone
            && (!self.connection.is_empty()
                || !self.vm.is_empty()
                || self.protocol == Protocol::Console)
        {
            return Err(
                "A standalone server uses SSH or RDP without a management connection".into(),
            );
        }
        if self.name.trim().is_empty()
            || (self.protocol != Protocol::Console && self.username.trim().is_empty())
        {
            return Err("Enter a profile name and username".into());
        }
        if self.protocol != Protocol::Console {
            mks::proxy::destination_host(&self.hostname)
                .map_err(|_| "Enter a server hostname or IP address without a port or path")?;
            if self.port == 0 {
                return Err("Enter a server port".into());
            }
            if self.protocol == Protocol::Rdp {
                crate::guest_session::rdp::rustls_server_name(&self.hostname)
                    .map_err(|_| "Enter a DNS hostname or IP address supported by RDP TLS")?;
            }
        }
        Ok(())
    }
    pub fn belongs_to(&self, connection: &str, vm: &str) -> bool {
        self.scope == ProfileScope::VirtualMachine
            && self.connection.eq_ignore_ascii_case(connection)
            && self.vm == vm
    }
    pub fn same_target(&self, other: &Self) -> bool {
        self.scope == other.scope
            && (self.scope == ProfileScope::Standalone
                || self.belongs_to(&other.connection, &other.vm))
    }
}

pub fn save_profile(
    config: &mut Config,
    path: &Option<PathBuf>,
    store: &dyn PasswordStore,
    mut profile: GuestProfile,
    password: Option<&str>,
) -> Result<(), String> {
    profile.validate()?;
    let old = config.guest_profiles.iter().find(|p| p.id == profile.id);
    if old.is_some_and(|p| !p.same_target(&profile)) {
        return Err("Profile belongs to another VM".into());
    }
    if old.is_some_and(|p| {
        p.protocol != profile.protocol
            || !p.hostname.eq_ignore_ascii_case(&profile.hostname)
            || p.port != profile.port
    }) {
        profile.fingerprint.clear();
    }
    let mut next = config.clone();
    next.guest_profiles.retain(|p| p.id != profile.id);
    next.guest_profiles.push(profile.clone());
    let old_scope = old.map(GuestProfile::credential_scope);
    let new_scope = profile.credential_scope();
    let mut changes = vec![(
        new_scope.clone(),
        if profile.remember_password {
            password.map(str::to_owned)
        } else {
            None
        },
    )];
    if let Some(scope) = old_scope.filter(|s| s != &new_scope) {
        changes.push((scope, None));
    }
    persist_transaction(config, next, path, store, changes)
}

pub fn delete_profile(
    config: &mut Config,
    path: &Option<PathBuf>,
    store: &dyn PasswordStore,
    id: u64,
) -> Result<(), String> {
    let profile = config
        .guest_profiles
        .iter()
        .find(|p| p.id == id)
        .ok_or("Profile no longer exists")?;
    let mut next = config.clone();
    next.guest_profiles.retain(|p| p.id != id);
    persist_transaction(
        config,
        next,
        path,
        store,
        vec![(profile.credential_scope(), None)],
    )
}

fn persist_transaction(
    config: &mut Config,
    next: Config,
    path: &Option<PathBuf>,
    store: &dyn PasswordStore,
    changes: Vec<(String, Option<String>)>,
) -> Result<(), String> {
    use zeroize::Zeroizing;
    let mut backups = Vec::new();
    for (scope, _) in &changes {
        backups.push((
            scope.clone(),
            store.load(scope, "secret")?.map(Zeroizing::new),
        ));
    }
    let apply = || -> Result<(), String> {
        for (scope, value) in &changes {
            match value {
                Some(value) => store.save(scope, "secret", value)?,
                None => store.delete(scope, "secret")?,
            }
        }
        next.save(path)
    };
    if let Err(error) = apply() {
        let mut rollback_failed = false;
        for (scope, value) in backups.iter().rev() {
            rollback_failed |= match value {
                Some(value) => store.save(scope, "secret", value),
                None => store.delete(scope, "secret"),
            }
            .is_err();
        }
        return Err(if rollback_failed {
            format!("{error}; credential rollback needs attention")
        } else {
            error
        });
    }
    *config = next;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::BTreeMap, sync::Mutex};
    #[derive(Default)]
    struct Store(Mutex<BTreeMap<String, String>>);
    impl PasswordStore for Store {
        fn load(&self, scope: &str, _: &str) -> Result<Option<String>, String> {
            Ok(self.0.lock().unwrap().get(scope).cloned())
        }
        fn save(&self, scope: &str, _: &str, value: &str) -> Result<(), String> {
            self.0.lock().unwrap().insert(scope.into(), value.into());
            Ok(())
        }
        fn delete(&self, scope: &str, _: &str) -> Result<(), String> {
            self.0.lock().unwrap().remove(scope);
            Ok(())
        }
    }
    fn profile() -> GuestProfile {
        GuestProfile {
            id: 1,
            connection: "vc-a".into(),
            vm: "vm-7".into(),
            name: "Admin".into(),
            protocol: Protocol::Ssh,
            hostname: "guest.test".into(),
            port: 22,
            username: "test-user".into(),
            fingerprint: "test-fingerprint".into(),
            ..Default::default()
        }
    }

    #[test]
    fn standalone_profiles_persist_separately_without_migrating_vm_secrets() {
        let original = profile();
        let mut legacy = serde_json::to_value(&original).unwrap();
        legacy.as_object_mut().unwrap().remove("scope");
        let restored: GuestProfile = serde_json::from_value(legacy).unwrap();
        assert_eq!(restored.scope, ProfileScope::VirtualMachine);
        let tuple = serde_json::to_vec(&(
            "vc-a",
            "vm-7",
            1u64,
            Protocol::Ssh,
            "guest.test",
            22u16,
            "test-user",
            "",
            "",
        ))
        .unwrap();
        let encoded: String = tuple.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            restored.credential_scope(),
            format!("guest-profile:{encoded}")
        );
        let mut standalone = original.clone();
        standalone.scope = ProfileScope::Standalone;
        standalone.connection.clear();
        standalone.vm.clear();
        assert!(standalone.validate().is_ok());
        assert!(!standalone.belongs_to("", ""));
        assert!(!standalone.same_target(&original));
        assert_ne!(standalone.credential_scope(), original.credential_scope());
        for field in 0..7 {
            let mut changed = standalone.clone();
            match field {
                0 => changed.id += 1,
                1 => changed.protocol = Protocol::Rdp,
                2 => changed.hostname.push('x'),
                3 => changed.port += 1,
                4 => changed.username.push('x'),
                5 => changed.domain.push('x'),
                _ => changed.private_key.push('x'),
            }
            assert_ne!(
                standalone.credential_scope(),
                changed.credential_scope(),
                "standalone identity {field}"
            );
        }
        let dir = tempfile::tempdir().unwrap();
        let path = Some(dir.path().join("profiles.toml"));
        let store = Store::default();
        let mut config = Config::default();
        save_profile(
            &mut config,
            &path,
            &store,
            original.clone(),
            Some("vm-fixture-secret"),
        )
        .unwrap();
        let before = store.0.lock().unwrap().clone();
        assert!(save_profile(
            &mut config,
            &path,
            &store,
            standalone.clone(),
            Some("standalone-fixture-secret")
        )
        .is_err());
        assert_eq!(*store.0.lock().unwrap(), before);
        standalone.id = 2;
        save_profile(
            &mut config,
            &path,
            &store,
            standalone.clone(),
            Some("standalone-fixture-secret"),
        )
        .unwrap();
        let restored: Config =
            toml::from_str(&std::fs::read_to_string(path.as_ref().unwrap()).unwrap()).unwrap();
        assert_eq!(
            restored.guest_profiles,
            vec![original.clone(), standalone.clone()]
        );
        assert_eq!(
            store
                .load(&standalone.credential_scope(), "secret")
                .unwrap()
                .as_deref(),
            Some("standalone-fixture-secret")
        );
        delete_profile(&mut config, &path, &store, 2).unwrap();
        assert_eq!(*store.0.lock().unwrap(), before);
        assert_eq!(config.guest_profiles, vec![original]);
        for field in 0..3 {
            let mut invalid = standalone.clone();
            match field {
                0 => invalid.protocol = Protocol::Console,
                1 => invalid.connection = "vc".into(),
                _ => invalid.vm = "vm".into(),
            }
            assert!(invalid.validate().is_err());
        }
    }

    #[test]
    fn saved_hosts_use_the_transport_grammar_and_rdp_accepts_bracketed_ipv6() {
        for host in ["server.test", "127.0.0.1", "::1", "[::1]"] {
            for protocol in [Protocol::Ssh, Protocol::Rdp] {
                let p = GuestProfile {
                    protocol,
                    hostname: host.into(),
                    ..profile()
                };
                assert!(p.validate().is_ok(), "{protocol:?} {host}");
            }
        }
        for host in [
            "server:3389",
            "[server]",
            "[::1",
            "::1]",
            "server/path",
            "user@server",
            "server\u{2003}name",
            "",
        ] {
            assert!(mks::proxy::destination_host(host).is_err(), "{host:?}");
            for protocol in [Protocol::Ssh, Protocol::Rdp] {
                assert!(GuestProfile {
                    protocol,
                    hostname: host.into(),
                    ..profile()
                }
                .validate()
                .is_err());
            }
        }
        let mut p = profile();
        p.hostname = "a".repeat(254);
        assert!(p.validate().is_err());
        assert!(matches!(
            crate::guest_session::rdp::rustls_server_name("[::1]").unwrap(),
            tokio_rustls::rustls::pki_types::ServerName::IpAddress(_)
        ));
    }
    #[cfg(windows)]
    #[test]
    fn native_guest_profile_credential_survives_reload_and_is_removed_with_profile() {
        let _fixture = crate::config::NATIVE_CREDENTIAL_FIXTURE.lock().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = Some(dir.path().join("config.toml"));
        let mut config = Config::default();
        let mut p = profile();
        p.id = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64;
        p.connection = format!("vmrc-guest-credential-fixture-{}.test", std::process::id());
        let scope = p.credential_scope();
        struct Cleanup(String);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = crate::config::delete_password(&self.0, "secret");
            }
        }
        let _cleanup = Cleanup(scope.clone());
        save_profile(
            &mut config,
            &path,
            &crate::config::NativePasswords,
            p.clone(),
            Some("throwaway-native-profile"),
        )
        .unwrap();
        let restored: Config =
            toml::from_str(&std::fs::read_to_string(path.as_ref().unwrap()).unwrap()).unwrap();
        assert_eq!(restored.guest_profiles[0].credential_scope(), scope);
        assert!(
            crate::config::load_password(&scope, "secret")
                .unwrap()
                .as_deref()
                == Some("throwaway-native-profile")
        );
        delete_profile(&mut config, &path, &crate::config::NativePasswords, p.id).unwrap();
        assert!(crate::config::load_password(&scope, "secret")
            .unwrap()
            .is_none());
    }
    #[test]
    fn guest_credentials_include_every_authentication_boundary() {
        let original = profile();
        let scope = original.credential_scope();
        for field in 0..9 {
            let mut changed = original.clone();
            match field {
                0 => changed.connection.push('x'),
                1 => changed.vm.push('x'),
                2 => changed.id += 1,
                3 => changed.protocol = Protocol::Rdp,
                4 => changed.hostname.push('x'),
                5 => changed.port += 1,
                6 => changed.username.push('x'),
                7 => changed.domain.push('x'),
                _ => changed.private_key.push('x'),
            }
            assert_ne!(scope, changed.credential_scope(), "identity field {field}");
        }
        let mut same = original.clone();
        same.connection.make_ascii_uppercase();
        same.hostname.make_ascii_uppercase();
        assert_eq!(scope, same.credential_scope());
        same = original.clone();
        same.name = "Renamed".into();
        same.fingerprint.clear();
        same.remember_password = false;
        assert_eq!(scope, same.credential_scope());
        let mut a = original.clone();
        a.vm = "a/b".into();
        a.username = "c".into();
        let mut b = original;
        b.vm = "a".into();
        b.username = "b/c".into();
        assert_ne!(a.credential_scope(), b.credential_scope());
    }
    #[test]
    fn profiles_persist_without_secrets_and_remove_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let path = Some(dir.path().join("config.toml"));
        let mut config = Config::default();
        let store = Store::default();
        let p = profile();
        save_profile(
            &mut config,
            &path,
            &store,
            p.clone(),
            Some("throwaway-profile-value"),
        )
        .unwrap();
        let text = std::fs::read_to_string(path.as_ref().unwrap()).unwrap();
        assert!(!text.contains("throwaway-profile-value"));
        let restored: Config = toml::from_str(&text).unwrap();
        assert_eq!(restored.guest_profiles, vec![p.clone()]);
        assert!(store
            .load(&p.credential_scope(), "secret")
            .unwrap()
            .is_some());
        delete_profile(&mut config, &path, &store, p.id).unwrap();
        assert!(config.guest_profiles.is_empty());
        assert!(store.0.lock().unwrap().is_empty());
    }
    #[test]
    fn profile_changes_rollback_both_credential_identities_when_config_write_fails() {
        let dir = tempfile::tempdir().unwrap();
        let path = Some(dir.path().join("config.toml"));
        let mut config = Config::default();
        let store = Store::default();
        let p = profile();
        save_profile(
            &mut config,
            &path,
            &store,
            p.clone(),
            Some("original-fixture-value"),
        )
        .unwrap();
        let before = store.0.lock().unwrap().clone();
        let mut changed = p.clone();
        changed.hostname = "another.test".into();
        assert!(save_profile(
            &mut config,
            &Some(dir.path().to_owned()),
            &store,
            changed.clone(),
            Some("replacement-fixture-value")
        )
        .is_err());
        assert_eq!(config.guest_profiles, vec![p.clone()]);
        assert_eq!(*store.0.lock().unwrap(), before);
        assert!(delete_profile(&mut config, &None, &store, 1).is_err());
        assert_eq!(config.guest_profiles, vec![p]);
        assert_eq!(*store.0.lock().unwrap(), before);
        save_profile(
            &mut config,
            &path,
            &store,
            changed.clone(),
            Some("replacement-fixture-value"),
        )
        .unwrap();
        assert!(config.guest_profiles[0].fingerprint.is_empty());
        assert_eq!(store.0.lock().unwrap().len(), 1);
        changed.remember_password = false;
        save_profile(
            &mut config,
            &path,
            &store,
            changed,
            Some("one-use-fixture-value"),
        )
        .unwrap();
        assert!(store.0.lock().unwrap().is_empty());
    }
    #[test]
    fn endpoint_edits_invalidate_trust_and_metadata_edits_preserve_it() {
        for field in 0..9 {
            let dir = tempfile::tempdir().unwrap();
            let path = Some(dir.path().join("config.toml"));
            let store = Store::default();
            let mut config = Config::default();
            let original = profile();
            save_profile(
                &mut config,
                &path,
                &store,
                original.clone(),
                Some("fixture-value"),
            )
            .unwrap();
            let mut changed = original.clone();
            match field {
                0 => changed.name.push('x'),
                1 => changed.username.push('x'),
                2 => changed.domain.push('x'),
                3 => changed.private_key.push('x'),
                4 => changed.hostname.make_ascii_uppercase(),
                5 => changed.connection.make_ascii_uppercase(),
                6 => changed.protocol = Protocol::Rdp,
                7 => changed.hostname.push('x'),
                _ => changed.port += 1,
            }
            save_profile(
                &mut config,
                &path,
                &store,
                changed.clone(),
                Some("fixture-value"),
            )
            .unwrap();
            assert_eq!(
                config.guest_profiles[0].fingerprint.is_empty(),
                field >= 6,
                "identity field {field}"
            );
            assert_eq!(store.0.lock().unwrap().len(), 1);
            assert_eq!(
                store
                    .load(&changed.credential_scope(), "secret")
                    .unwrap()
                    .as_deref(),
                Some("fixture-value")
            );
            if original.credential_scope() != changed.credential_scope() {
                assert!(store
                    .load(&original.credential_scope(), "secret")
                    .unwrap()
                    .is_none());
            }
        }
    }

    #[test]
    fn credential_write_failures_restore_every_identity_and_report_failed_restores() {
        struct Faults {
            values: Store,
            calls: Mutex<usize>,
            fail_at: usize,
            persistent: bool,
        }
        impl Faults {
            fn write(&self) -> Result<(), String> {
                let mut calls = self.calls.lock().unwrap();
                *calls += 1;
                if *calls == self.fail_at || (self.persistent && *calls >= self.fail_at) {
                    Err("fixture store write failure".into())
                } else {
                    Ok(())
                }
            }
        }
        impl PasswordStore for Faults {
            fn load(&self, scope: &str, user: &str) -> Result<Option<String>, String> {
                self.values.load(scope, user)
            }
            fn save(&self, scope: &str, user: &str, value: &str) -> Result<(), String> {
                self.write()?;
                self.values.save(scope, user, value)
            }
            fn delete(&self, scope: &str, user: &str) -> Result<(), String> {
                self.write()?;
                self.values.delete(scope, user)
            }
        }
        for fail_at in 1..=2 {
            for persistent in [false, true] {
                let original = profile();
                let mut config = Config::default();
                config.guest_profiles.push(original.clone());
                let store = Faults {
                    values: Store::default(),
                    calls: Mutex::new(0),
                    fail_at,
                    persistent,
                };
                store
                    .values
                    .save(
                        &original.credential_scope(),
                        "secret",
                        "original-fixture-value",
                    )
                    .unwrap();
                let before = store.values.0.lock().unwrap().clone();
                let mut changed = original.clone();
                changed.hostname.push('x');
                let error = save_profile(
                    &mut config,
                    &None,
                    &store,
                    changed,
                    Some("replacement-fixture-value"),
                )
                .unwrap_err();
                assert!(error.contains("fixture store write failure"));
                assert_eq!(error.contains("rollback needs attention"), persistent);
                assert_eq!(
                    *store.calls.lock().unwrap(),
                    fail_at + 2,
                    "every backup must be attempted"
                );
                assert_eq!(config.guest_profiles, vec![original]);
                if !persistent {
                    assert_eq!(*store.values.0.lock().unwrap(), before);
                }
            }
        }
    }

    #[test]
    fn profiles_reject_cross_vm_updates_and_invalid_endpoints() {
        let original = profile();
        for field in 0..7 {
            let mut p = original.clone();
            match field {
                0 => p.id = 0,
                1 => p.connection.clear(),
                2 => p.vm.clear(),
                3 => p.name.clear(),
                4 => p.username.clear(),
                5 => p.hostname = "guest.test/other".into(),
                _ => p.port = 0,
            }
            assert!(p.validate().is_err(), "validation field {field}");
        }
        let mut console = original.clone();
        console.protocol = Protocol::Console;
        console.port = 0;
        console.hostname.clear();
        assert!(console.validate().is_ok());
        for hostname in [
            "",
            " ",
            "guest test",
            "guest\ntest",
            "guest\u{7}test",
            "guest/test",
            "guest@test",
            "guest\\test",
        ] {
            let mut native = original.clone();
            native.hostname = hostname.into();
            assert!(
                native.validate().is_err(),
                "invalid native hostname {hostname:?}"
            );
        }
        for hostname in ["guest.test", "127.0.0.1", "::1"] {
            let mut native = original.clone();
            native.hostname = hostname.into();
            assert!(native.validate().is_ok());
        }
        let mut config = Config::default();
        config.guest_profiles.push(original.clone());
        let mut other = original;
        other.vm = "another-vm".into();
        assert!(
            save_profile(&mut config, &None, &Store::default(), other, None)
                .unwrap_err()
                .contains("another VM")
        );
        assert!(!profile().belongs_to("other-vcenter", "vm-7"));
        assert!(!profile().belongs_to("vc-a", "vm-8"));
        assert!(profile().belongs_to("VC-A", "vm-7"));
    }
}
