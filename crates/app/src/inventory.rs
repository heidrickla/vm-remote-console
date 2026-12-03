//! Host-scoped observations and accepted VM power transitions.
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};
use vcenter::VmSummary;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerAction {
    Start,
    Stop,
    Shutdown,
    Suspend,
    Reboot,
    Reset,
}
impl PowerAction {
    pub fn parse(action: &str) -> Option<Self> {
        Some(match action {
            "start" => Self::Start,
            "stop" => Self::Stop,
            "shutdown" => Self::Shutdown,
            "suspend" => Self::Suspend,
            "reboot" => Self::Reboot,
            "reset" => Self::Reset,
            _ => return None,
        })
    }
    pub fn target(self) -> Option<&'static str> {
        match self {
            Self::Start => Some("POWERED_ON"),
            Self::Stop | Self::Shutdown => Some("POWERED_OFF"),
            Self::Suspend => Some("SUSPENDED"),
            Self::Reboot | Self::Reset => None,
        }
    }
}
#[derive(Default)]
struct Refresh {
    in_flight: bool,
    due: Option<Instant>,
}
struct PendingPower {
    action: PowerAction,
    deadline: Option<Instant>,
}
#[derive(Default)]
pub struct InventorySync {
    refreshes: HashMap<String, Refresh>,
    powers: HashMap<(String, String), PendingPower>,
}
impl InventorySync {
    pub fn begin_refresh(&mut self, host: &str, now: Instant, force: bool) -> bool {
        let refresh = self.refreshes.entry(host.into()).or_default();
        if refresh.in_flight || (!force && refresh.due.is_some_and(|due| now < due)) {
            return false;
        }
        refresh.in_flight = true;
        true
    }
    pub fn finish_refresh(&mut self, host: &str, now: Instant) {
        let seconds = if self.powers.keys().any(|(owner, _)| owner == host) {
            1
        } else {
            5
        };
        let refresh = self.refreshes.entry(host.into()).or_default();
        refresh.in_flight = false;
        refresh.due = Some(now + Duration::from_secs(seconds));
    }
    pub fn forget_host(&mut self, host: &str) {
        self.refreshes.remove(host);
        self.powers.retain(|(owner, _), _| owner != host);
    }
    pub fn pending(&self, host: &str, vm: &str) -> bool {
        self.powers.contains_key(&(host.into(), vm.into()))
    }
    pub fn begin_power(&mut self, host: &str, vm: &str, action: PowerAction) -> bool {
        let key = (host.into(), vm.into());
        if self.powers.contains_key(&key) {
            return false;
        }
        self.powers.insert(
            key,
            PendingPower {
                action,
                deadline: None,
            },
        );
        true
    }
    pub fn acknowledge(
        &mut self,
        host: &str,
        vm: &str,
        action: PowerAction,
        success: bool,
        now: Instant,
    ) -> bool {
        let key = (host.into(), vm.into());
        let Some(pending) = self
            .powers
            .get_mut(&key)
            .filter(|pending| pending.action == action)
        else {
            return false;
        };
        if success && action.target().is_some() {
            pending.deadline = Some(now + Duration::from_secs(120));
        } else {
            self.powers.remove(&key);
        }
        self.refreshes.entry(host.into()).or_default().due = Some(now);
        true
    }
    pub fn observe(&mut self, host: &str, vms: &[VmSummary]) -> Vec<(String, PowerAction)> {
        let mut completed = Vec::new();
        self.powers.retain(|(owner, vm), pending| {
            let reached = owner == host
                && pending.deadline.is_some()
                && vms.iter().any(|observed| {
                    observed.id == *vm
                        && Some(observed.power_state.as_str()) == pending.action.target()
                });
            if reached {
                completed.push((vm.clone(), pending.action));
            }
            !reached
        });
        completed
    }
    pub fn expire(&mut self, now: Instant) -> Vec<(String, String)> {
        let mut expired = Vec::new();
        self.powers.retain(|key, pending| {
            let elapsed = pending.deadline.is_some_and(|deadline| now >= deadline);
            if elapsed {
                expired.push(key.clone());
            }
            !elapsed
        });
        expired
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn vm(state: &str) -> VmSummary {
        VmSummary {
            id: "vm".into(),
            name: "VM".into(),
            power_state: state.into(),
            cpu_count: None,
            memory_size_mib: None,
            guest_os: None,
        }
    }
    #[test]
    fn refreshes_coalesce_and_use_the_operation_cadence() {
        let now = Instant::now();
        let mut sync = InventorySync::default();
        assert!(sync.begin_refresh("a", now, false));
        assert!(!sync.begin_refresh("a", now, true));
        assert!(sync.begin_refresh("b", now, false));
        sync.finish_refresh("a", now);
        assert!(!sync.begin_refresh("a", now + Duration::from_secs(4), false));
        assert!(sync.begin_refresh("a", now + Duration::from_secs(5), false));
        sync.begin_power("a", "vm", PowerAction::Shutdown);
        sync.finish_refresh("a", now);
        assert!(!sync.begin_refresh("a", now + Duration::from_millis(999), false));
        assert!(sync.begin_refresh("a", now + Duration::from_secs(1), false));
        sync.forget_host("a");
        assert!(!sync.pending("a", "vm"));
        assert!(sync.begin_refresh("a", now, false));
        assert!(!sync.begin_refresh("b", now, true));
    }
    #[test]
    fn accepted_shutdown_waits_for_authoritative_state_and_keeps_hosts_separate() {
        let now = Instant::now();
        let mut sync = InventorySync::default();
        assert!(sync.begin_power("a", "vm", PowerAction::Shutdown));
        assert!(!sync.begin_power("a", "vm", PowerAction::Start));
        assert!(sync.begin_power("b", "vm", PowerAction::Shutdown));
        assert!(sync.acknowledge("b", "vm", PowerAction::Shutdown, true, now));
        assert!(sync.observe("a", &[vm("POWERED_OFF")]).is_empty());
        assert!(!sync.acknowledge("a", "vm", PowerAction::Start, true, now));
        assert!(sync.acknowledge("a", "vm", PowerAction::Shutdown, true, now));
        assert!(sync.observe("a", &[vm("POWERED_ON")]).is_empty());
        assert!(sync.observe("a", &[]).is_empty());
        assert_eq!(
            sync.observe("a", &[vm("POWERED_OFF")]),
            vec![("vm".into(), PowerAction::Shutdown)]
        );
        assert!(!sync.pending("a", "vm") && sync.pending("b", "vm"));
        sync.forget_host("a");
        assert_eq!(
            sync.observe("b", &[vm("POWERED_OFF")]),
            vec![("vm".into(), PowerAction::Shutdown)]
        );
    }
    #[test]
    fn power_targets_failures_and_deadlines_release_owned_operations() {
        let now = Instant::now();
        for (name, expected) in [
            ("start", Some("POWERED_ON")),
            ("stop", Some("POWERED_OFF")),
            ("shutdown", Some("POWERED_OFF")),
            ("suspend", Some("SUSPENDED")),
            ("reboot", None),
            ("reset", None),
        ] {
            let action = PowerAction::parse(name).unwrap();
            assert_eq!(action.target(), expected);
            let mut sync = InventorySync::default();
            sync.begin_power("a", "vm", action);
            assert!(
                sync.expire(now + Duration::from_secs(1000)).is_empty(),
                "request ownership lasts until its network result"
            );
            assert!(sync.acknowledge("a", "vm", action, true, now));
            if let Some(state) = expected {
                assert!(sync.pending("a", "vm"));
                assert!(sync.expire(now + Duration::from_secs(119)).is_empty());
                assert_eq!(sync.observe("a", &[vm(state)]), vec![("vm".into(), action)]);
                sync.begin_power("a", "vm", action);
                sync.acknowledge("a", "vm", action, true, now);
                assert_eq!(
                    sync.expire(now + Duration::from_secs(120)),
                    vec![("a".into(), "vm".into())]
                );
            }
            assert!(!sync.pending("a", "vm"));
            sync.begin_power("a", "vm", action);
            sync.acknowledge("a", "vm", action, false, now);
            assert!(!sync.pending("a", "vm"));
        }
        assert!(PowerAction::parse("erase").is_none());
    }
}
