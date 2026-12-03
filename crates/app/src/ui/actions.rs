use super::App;
use crate::console::ConsoleState;
use crate::guest_profiles::{GuestProfile, Protocol};
use eframe::egui;

#[derive(Clone, Copy)]
pub enum VmAction {
    Open,
    Close,
    OpenGuest(u64),
    CloseGuest(u64),
    Power(&'static str),
    Cad,
    Screenshot,
    Fullscreen,
    Settings,
    GuestConnections,
    LocalIso,
    LocalUsb,
}

pub fn vm_menu(app: &App, ui: &mut egui::Ui, host: &str, vm: &str) -> Option<VmAction> {
    let mut action = None;
    let online = app.logged_in.iter().any(|h| h == host);
    let tab = app.tab_for(host, vm).map(|i| &app.tabs[i]);
    let connected = tab.is_some_and(|t| t.console.state == ConsoleState::Connected);
    let state = app
        .vms
        .get(host)
        .and_then(|vms| vms.iter().find(|v| v.id == vm))
        .map(|v| v.power_state.as_str());
    let running = state == Some("POWERED_ON");
    let power_ready = online && !app.inventory_sync.pending(host, vm);
    let mut item = |ui: &mut egui::Ui, enabled, label: &str, selected| {
        if ui.add_enabled(enabled, egui::Button::new(label)).clicked() {
            action = Some(selected);
            ui.close();
        }
    };
    if tab.is_some_and(|tab| connection_open(&tab.console.state)) {
        item(ui, true, "Close console", VmAction::Close);
    } else {
        item(ui, power_ready && running, "Open console", VmAction::Open);
    }
    for profile in app
        .config
        .guest_profiles
        .iter()
        .filter(|profile| profile.belongs_to(host, vm) && profile.protocol != Protocol::Console)
    {
        let open = app
            .guest_tab_for(profile)
            .is_some_and(|index| connection_open(&app.tabs[index].console.state));
        let label = format!(
            "{} {}{}",
            if open { "Close" } else { "Open" },
            profile.protocol.label(),
            if profile.name.is_empty() {
                String::new()
            } else {
                format!(" — {}", profile.name)
            }
        );
        item(
            ui,
            true,
            &label,
            if open {
                VmAction::CloseGuest(profile.id)
            } else {
                VmAction::OpenGuest(profile.id)
            },
        );
    }
    item(ui, true, "Guest connections…", VmAction::GuestConnections);
    item(ui, online, "Virtual Machine Settings…", VmAction::Settings);
    ui.menu_button("Removable Devices", |ui| {
        item(ui, connected, "Local ISO image…", VmAction::LocalIso);
        item(ui, connected, "Local USB devices…", VmAction::LocalUsb);
        item(ui, online, "CD/DVD and ESXi devices…", VmAction::Settings);
    });
    ui.separator();
    ui.menu_button("Power", |ui| {
        item(
            ui,
            power_ready && matches!(state, Some("POWERED_OFF" | "SUSPENDED")),
            if state == Some("SUSPENDED") {
                "Resume"
            } else {
                "Power on"
            },
            VmAction::Power("start"),
        );
        item(
            ui,
            power_ready && running,
            "Shut down guest",
            VmAction::Power("shutdown"),
        );
        item(
            ui,
            power_ready && running,
            "Restart guest",
            VmAction::Power("reboot"),
        );
        item(
            ui,
            power_ready && running,
            "Suspend",
            VmAction::Power("suspend"),
        );
        if !power_ready && online {
            ui.weak("Waiting for the power operation to finish");
        }
        ui.separator();
        item(
            ui,
            power_ready && running,
            "Power off (hard)",
            VmAction::Power("stop"),
        );
        item(
            ui,
            power_ready && running,
            "Reset (hard)",
            VmAction::Power("reset"),
        );
    });
    ui.separator();
    item(ui, connected, "Send Ctrl+Alt+Del", VmAction::Cad);
    item(ui, connected, "Save screenshot…", VmAction::Screenshot);
    item(ui, true, "Toggle fullscreen (F11)", VmAction::Fullscreen);
    action
}

fn connection_open(state: &ConsoleState) -> bool {
    matches!(
        state,
        ConsoleState::WaitingTicket | ConsoleState::Connecting | ConsoleState::Connected
    )
}

impl App {
    fn guest_tab_for(&self, profile: &GuestProfile) -> Option<usize> {
        self.tabs.iter().position(|tab| {
            tab.console
                .guest_profile
                .as_ref()
                .is_some_and(|target| target.id == profile.id && target.same_target(profile))
        })
    }
    pub fn apply_vm_action(&mut self, host: &str, vm: &str, name: &str, action: VmAction) {
        match action {
            VmAction::Open => self.select_vm(host.into(), vm.into(), name.into()),
            VmAction::Close => {
                if let Some(i) = self.tab_for(host, vm) {
                    self.close_tab(i);
                }
            }
            VmAction::OpenGuest(id) | VmAction::CloseGuest(id) => {
                if let Some(profile) = self
                    .config
                    .guest_profiles
                    .iter()
                    .find(|profile| {
                        profile.id == id
                            && profile.belongs_to(host, vm)
                            && profile.protocol != Protocol::Console
                    })
                    .cloned()
                {
                    if matches!(action, VmAction::CloseGuest(_)) {
                        if let Some(index) = self.guest_tab_for(&profile) {
                            self.close_tab(index);
                        }
                    } else {
                        self.open_saved_guest(profile);
                    }
                }
            }
            VmAction::Power(action) => {
                self.begin_power(host, vm, action);
            }
            VmAction::Cad => {
                if let Some(i) = self.tab_for(host, vm) {
                    self.tabs[i].console.send_cad();
                }
            }
            VmAction::Screenshot => {
                if let Some(i) = self.tab_for(host, vm) {
                    self.active_tab = Some(i);
                    self.take_screenshot();
                }
            }
            VmAction::Fullscreen => self.set_fullscreen(!self.fullscreen),
            VmAction::Settings => self.open_settings(host, vm, name),
            VmAction::GuestConnections => self.open_guest_connections(host, vm, name),
            VmAction::LocalIso => {
                self.open_removable(host, vm, name, super::removable::DevicePage::Iso)
            }
            VmAction::LocalUsb => {
                self.open_removable(host, vm, name, super::removable::DevicePage::Usb)
            }
        }
    }
}
