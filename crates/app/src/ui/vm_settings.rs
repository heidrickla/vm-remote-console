use super::App;
use crate::net::NetRequest;
use eframe::egui;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
mod disk_editor;
use vcenter::{
    settings::{
        DeviceChange, DeviceOperation, DeviceTargets, IsoFile, VmDevice, VmSettings,
        VmSettingsChange,
    },
    DatastoreInfo,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Memory,
    Processors,
    Device(i64),
    General,
    Tools,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CdromSource {
    Iso,
    Host,
    Client,
    Other,
}

impl CdromSource {
    fn from_device(device: &VmDevice) -> Self {
        match device
            .raw
            .pointer("/backing/_typeName")
            .and_then(Value::as_str)
        {
            Some("VirtualCdromIsoBackingInfo") => Self::Iso,
            Some("VirtualCdromAtapiBackingInfo" | "VirtualCdromPassthroughBackingInfo") => {
                Self::Host
            }
            Some(
                "VirtualCdromRemoteAtapiBackingInfo" | "VirtualCdromRemotePassthroughBackingInfo",
            ) => Self::Client,
            _ => Self::Other,
        }
    }
}
pub struct SettingsDialog {
    pub host: String,
    pub vm: String,
    pub request_id: u64,
    pub name: String,
    pub original: Option<VmSettings>,
    pub draft: Option<VmSettings>,
    pub targets: Option<DeviceTargets>,
    pub datastores: Vec<DatastoreInfo>,
    pub iso_files: Vec<IsoFile>,
    pub error: String,
    pub loading: bool,
    pub saving: bool,
    page: Page,
    options: bool,
    datastore: String,
    browsing: Option<String>,
    cdrom_source: HashMap<i64, CdromSource>,
    disk_policy_changes: BTreeMap<i64, String>,
    disk_units_tb: HashMap<i64, bool>,
}
impl SettingsDialog {
    fn select_cdrom_source(&mut self, device: &mut VmDevice, source: CdromSource) {
        let previous = self
            .cdrom_source
            .get(&device.key)
            .copied()
            .unwrap_or_else(|| CdromSource::from_device(device));
        if source != previous {
            self.cdrom_source.insert(device.key, source);
            if source == CdromSource::Client && CdromSource::from_device(device) != source {
                set_client_cdrom(device);
            }
        }
    }

    pub fn new(host: String, vm: String, name: String) -> Self {
        Self {
            host,
            vm,
            request_id: 0,
            name,
            original: None,
            draft: None,
            targets: None,
            datastores: Vec::new(),
            iso_files: Vec::new(),
            error: String::new(),
            loading: true,
            saving: false,
            page: Page::Memory,
            options: false,
            datastore: String::new(),
            browsing: None,
            cdrom_source: HashMap::new(),
            disk_policy_changes: BTreeMap::new(),
            disk_units_tb: HashMap::new(),
        }
    }
    pub fn loaded(&mut self, settings: VmSettings) {
        self.name = settings.name.clone();
        self.original = Some(settings.clone());
        self.draft = Some(settings);
        self.loading = false;
        self.cdrom_source.clear();
        self.disk_policy_changes.clear();
        self.iso_files.clear();
        self.browsing = None;
    }
    pub fn change(&self) -> Option<VmSettingsChange> {
        let (old, new) = (self.original.as_ref()?, self.draft.as_ref()?);
        let mut change = VmSettingsChange {
            change_version: old.change_version.clone(),
            disk_policies: self.disk_policy_changes.clone(),
            ..Default::default()
        };
        change.name = (old.name != new.name).then(|| new.name.clone());
        change.guest_id = (old.guest_id != new.guest_id).then(|| new.guest_id.clone());
        change.num_cpus = (old.cpu_count != new.cpu_count).then_some(new.cpu_count);
        change.num_cores_per_socket = (old.cores_per_socket != new.cores_per_socket)
            .then_some(new.cores_per_socket)
            .flatten();
        change.memory_mb = (old.memory_mb != new.memory_mb).then_some(new.memory_mb);
        change.cpu_hot_add_enabled =
            (old.cpu_hot_add_enabled != new.cpu_hot_add_enabled).then_some(new.cpu_hot_add_enabled);
        change.memory_hot_add_enabled = (old.memory_hot_add_enabled != new.memory_hot_add_enabled)
            .then_some(new.memory_hot_add_enabled);
        change.tools_sync_time_with_host = (old.tools_sync_time_with_host
            != new.tools_sync_time_with_host)
            .then_some(new.tools_sync_time_with_host)
            .flatten();
        for device in &new.devices {
            match old.devices.iter().find(|d| d.key == device.key) {
                None => change.device_changes.push(DeviceChange {
                    operation: DeviceOperation::Add,
                    device: device.raw.clone(),
                }),
                Some(previous) if previous.raw != device.raw => {
                    change.device_changes.push(DeviceChange {
                        operation: DeviceOperation::Edit,
                        device: device.raw.clone(),
                    })
                }
                _ => {}
            }
        }
        for device in &old.devices {
            if !new.devices.iter().any(|d| d.key == device.key) {
                change.device_changes.push(DeviceChange {
                    operation: DeviceOperation::Remove,
                    device: device.raw.clone(),
                });
            }
        }
        (change.name.is_some()
            || change.guest_id.is_some()
            || change.num_cpus.is_some()
            || change.num_cores_per_socket.is_some()
            || change.memory_mb.is_some()
            || change.cpu_hot_add_enabled.is_some()
            || change.memory_hot_add_enabled.is_some()
            || change.tools_sync_time_with_host.is_some()
            || !change.device_changes.is_empty()
            || !change.disk_policies.is_empty())
        .then_some(change)
    }
    fn draft_error(&self) -> Option<&'static str> {
        let (old, draft) = (self.original.as_ref()?, self.draft.as_ref()?);
        draft.devices.iter().find_map(|device| {
            (device.type_name == "VirtualCdrom"
                && old
                    .devices
                    .iter()
                    .find(|original| original.key == device.key)
                    .is_none_or(|original| {
                        original.raw.get("backing") != device.raw.get("backing")
                    })
                && device
                    .raw
                    .pointer("/backing/_typeName")
                    .and_then(Value::as_str)
                    == Some("VirtualCdromIsoBackingInfo")
                && device
                    .raw
                    .pointer("/backing/fileName")
                    .and_then(Value::as_str)
                    .is_none_or(str::is_empty))
            .then_some("Select an ISO image or an ESXi CD/DVD drive before applying.")
        })
    }
    fn body(&mut self, ui: &mut egui::Ui) -> Vec<NetRequest> {
        let mut requests = Vec::new();
        let Some(mut vm) = self.draft.take() else {
            ui.label(if self.loading {
                "Loading virtual machine settings…"
            } else {
                "Settings could not be loaded"
            });
            return requests;
        };
        let powered_off = vm.power_state == "poweredOff";
        let power_state = vm.power_state.clone();
        ui.horizontal(|ui| {
            if ui.selectable_label(!self.options, "Hardware").clicked() {
                self.options = false;
                self.page = Page::Memory;
            }
            if ui.selectable_label(self.options, "Options").clicked() {
                self.options = true;
                self.page = Page::General;
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.weak(match vm.power_state.as_str() {
                    "poweredOn" => "Powered on",
                    "poweredOff" => "Powered off",
                    "suspended" => "Suspended",
                    _ => "Power state unknown",
                });
            });
        });
        ui.separator();
        ui.add_enabled_ui(!self.loading && !self.saving, |ui| {
            // Leave room for Add, Apply and diagnostic rows below the panes.
            let pane_height = (ui.available_height()
                - 3.0 * ui.spacing().interact_size.y
                - 4.0 * ui.spacing().item_spacing.y)
                .max(160.0);
            ui.allocate_ui(egui::vec2(ui.available_width(), pane_height), |ui| {
                ui.set_min_height(pane_height);
                egui::Panel::left("settings_navigation")
                    .default_size(210.0)
                    .size_range(140.0..=320.0)
                    .resizable(true)
                    .frame(egui::Frame::NONE)
                    .show(ui, |ui| {
                        egui::ScrollArea::vertical()
                            .id_salt("hardware_list")
                            .max_height(pane_height)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                if self.options {
                                    ui.selectable_value(&mut self.page, Page::General, "General");
                                    ui.selectable_value(
                                        &mut self.page,
                                        Page::Tools,
                                        "VMware Tools",
                                    );
                                } else {
                                    ui.selectable_value(
                                        &mut self.page,
                                        Page::Memory,
                                        format!("Memory  ·  {} MB", vm.memory_mb),
                                    );
                                    ui.selectable_value(
                                        &mut self.page,
                                        Page::Processors,
                                        format!("Processors  ·  {}", vm.cpu_count),
                                    );
                                    for device in &vm.devices {
                                        ui.selectable_value(
                                            &mut self.page,
                                            Page::Device(device.key),
                                            device.label.as_deref().unwrap_or(&device.type_name),
                                        );
                                    }
                                }
                            });
                    });
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ui, |ui| {
                        egui::ScrollArea::vertical().id_salt("settings_details").show(ui, |ui| {
                match self.page {
                    Page::Memory => {
                        ui.heading("Memory");
                        ui.label("Memory for this virtual machine (MB)");
                        ui.add_enabled(
                            powered_off || vm.memory_hot_add_enabled,
                            egui::DragValue::new(&mut vm.memory_mb)
                                .range(1..=16_777_216)
                                .speed(4),
                        );
                        ui.add_enabled_ui(powered_off, |ui| {
                            ui.checkbox(&mut vm.memory_hot_add_enabled, "Enable memory hot add");
                        });
                        if !powered_off && !vm.memory_hot_add_enabled {
                            ui.small("Power off the virtual machine to change its memory.");
                        }
                    }
                    Page::Processors => {
                        ui.heading("Processors");
                        ui.label("Virtual processors");
                        ui.add_enabled(
                            powered_off || vm.cpu_hot_add_enabled,
                            egui::DragValue::new(&mut vm.cpu_count).range(1..=2048),
                        );
                        ui.label("Cores per socket");
                        let mut cores = vm.cores_per_socket.unwrap_or(1);
                        if ui
                            .add_enabled(
                                powered_off,
                                egui::DragValue::new(&mut cores).range(1..=vm.cpu_count),
                            )
                            .changed()
                        {
                            vm.cores_per_socket = Some(cores);
                        }
                        ui.add_enabled_ui(powered_off, |ui| {
                            ui.checkbox(&mut vm.cpu_hot_add_enabled, "Enable CPU hot add");
                        });
                        if !powered_off && !vm.cpu_hot_add_enabled {
                            ui.small("Power off the virtual machine to change its processors.");
                        }
                    }
                    Page::General => {
                        ui.heading("General");
                        ui.label("Virtual machine name");
                        ui.text_edit_singleline(&mut vm.name);
                        ui.label("Guest operating system");
                        ui.add_enabled_ui(powered_off, |ui| {
                            let choices = self
                                .targets
                                .as_ref()
                                .map(|t| t.guest_os.as_slice())
                                .unwrap_or(&[]);
                            let selected = choices
                                .iter()
                                .find(|c| c.id == vm.guest_id)
                                .map(|c| c.full_name.as_str())
                                .unwrap_or(&vm.guest_id);
                            egui::ComboBox::from_id_salt("guest_os")
                                .selected_text(selected)
                                .show_ui(ui, |ui| {
                                    for choice in choices {
                                        ui.selectable_value(
                                            &mut vm.guest_id,
                                            choice.id.clone(),
                                            &choice.full_name,
                                        );
                                    }
                                });
                        });
                    }
                    Page::Tools => {
                        ui.heading("VMware Tools");
                        let mut sync = vm.tools_sync_time_with_host.unwrap_or(false);
                        if ui
                            .checkbox(&mut sync, "Synchronize guest time with the host")
                            .changed()
                        {
                            vm.tools_sync_time_with_host = Some(sync);
                        }
                    }
                    Page::Device(key) => {
                        let devices = vm.devices.clone();
                        if let Some(device) = vm.devices.iter_mut().find(|d| d.key == key) {
                            if device.type_name == "VirtualDisk" {
                                self.edit_disk(ui, device, &devices, &power_state);
                            } else {
                                self.device_editor(ui, device, &power_state, &mut requests);
                            }
                        }
                    }
                }
                    });
                    });
            });
            if !self.options {
                ui.separator();
                let mut add = None;
                ui.horizontal(|ui| {
                    ui.menu_button("Add…", |ui| {
                        if ui.button("CD/DVD drive").clicked() {
                            add = Some(0);
                            ui.close();
                        }
                        if ui.button("Network adapter").clicked() {
                            add = Some(1);
                            ui.close();
                        }
                        if ui.button("USB controller").clicked() {
                            add = Some(2);
                            ui.close();
                        }
                        ui.menu_button("ESXi USB device", |ui| {
                            if let Some(targets) = &self.targets {
                                for (index, target) in targets.usb.iter().enumerate() {
                                    if ui.button(usb_target_label(target)).clicked() {
                                        add = Some(index + 10);
                                        ui.close();
                                    }
                                }
                            }
                        });
                    });
                    if let Page::Device(key) = self.page {
                        let removable = can_remove_device(&vm, key);
                        if ui
                            .add_enabled(removable, egui::Button::new("Remove device"))
                            .clicked()
                        {
                            remove_device(&mut vm, key, self.original.as_ref());
                            self.cdrom_source.remove(&key);
                            self.page = Page::Memory;
                        }
                    }
                });
                if let Some(kind) = add {
                    match add_device(&mut vm, kind, self.targets.as_ref()) {
                        Ok(key) => self.page = Page::Device(key),
                        Err(error) => self.error = error,
                    }
                }
            }
        });
        self.draft = Some(vm);
        requests
    }
    fn device_editor(
        &mut self,
        ui: &mut egui::Ui,
        device: &mut VmDevice,
        power_state: &str,
        requests: &mut Vec<NetRequest>,
    ) {
        let powered_off = power_state == "poweredOff";
        ui.heading(device.label.as_deref().unwrap_or(&device.type_name));
        if device.type_name == "VirtualCdrom" {
            connectable(ui, &mut device.raw);
            let can_change = powered_off
                || !self
                    .original
                    .as_ref()
                    .and_then(|s| s.devices.iter().find(|d| d.key == device.key))
                    .is_some_and(|d| {
                        d.raw
                            .pointer("/connectable/connected")
                            .and_then(Value::as_bool)
                            == Some(true)
                    });
            if !can_change {
                ui.small("Disconnect this drive and apply before changing its media.");
            }
            ui.add_enabled_ui(can_change, |ui| {
                let mut source = self
                    .cdrom_source
                    .get(&device.key)
                    .copied()
                    .unwrap_or_else(|| CdromSource::from_device(device));
                egui::ComboBox::from_id_salt(("cd_source", device.key))
                    .selected_text(match source {
                        CdromSource::Iso => "Datastore ISO",
                        CdromSource::Host => "ESXi CD/DVD drive",
                        CdromSource::Client => "Local client CD/DVD",
                        CdromSource::Other => "Other CD/DVD backing",
                    })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut source, CdromSource::Iso, "Datastore ISO");
                        ui.selectable_value(&mut source, CdromSource::Host, "ESXi CD/DVD drive");
                        ui.selectable_value(
                            &mut source,
                            CdromSource::Client,
                            "Local client CD/DVD",
                        );
                    });
                self.select_cdrom_source(device, source);
                match source {
                    CdromSource::Iso => {
                        let mut path = if CdromSource::from_device(device) == CdromSource::Iso {
                            device
                                .raw
                                .pointer("/backing/fileName")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string()
                        } else {
                            String::new()
                        };
                        ui.label("ISO image");
                        if ui.text_edit_singleline(&mut path).changed() {
                            device.raw["backing"] = iso_backing(&path);
                        }
                        let previous_datastore = self.datastore.clone();
                        egui::ComboBox::from_id_salt("iso_datastore")
                            .selected_text(
                                self.datastores
                                    .iter()
                                    .find(|d| d.datastore == self.datastore)
                                    .map(|d| d.name.as_str())
                                    .unwrap_or("Select datastore"),
                            )
                            .show_ui(ui, |ui| {
                                for ds in &self.datastores {
                                    ui.selectable_value(
                                        &mut self.datastore,
                                        ds.datastore.clone(),
                                        &ds.name,
                                    );
                                }
                            });
                        if self.datastore != previous_datastore {
                            self.iso_files.clear();
                        }
                        if ui
                            .add_enabled(
                                !self.datastore.is_empty() && self.browsing.is_none(),
                                egui::Button::new("Browse ISO images…"),
                            )
                            .clicked()
                        {
                            self.browsing = Some(self.datastore.clone());
                            requests.push(NetRequest::IsoFiles {
                                vm: self.vm.clone(),
                                request_id: self.request_id,
                                datastore: self.datastore.clone(),
                            });
                        }
                        egui::ScrollArea::vertical()
                            .id_salt("iso_files")
                            .max_height(140.0)
                            .show(ui, |ui| {
                                for file in &self.iso_files {
                                    if ui.selectable_label(path == file.path, &file.path).clicked()
                                    {
                                        device.raw["backing"] = iso_backing(&file.path);
                                    }
                                }
                            });
                    }
                    CdromSource::Host => {
                        let selected = if CdromSource::from_device(device) == CdromSource::Host {
                            device
                                .raw
                                .pointer("/backing/deviceName")
                                .and_then(Value::as_str)
                                .unwrap_or("Select host drive")
                        } else {
                            "Select host drive"
                        };
                        egui::ComboBox::from_id_salt(("host_cdrom", device.key))
                            .selected_text(selected)
                            .show_ui(ui, |ui| {
                                if let Some(targets) = &self.targets {
                                    for drive in &targets.cdrom {
                                        if let Some(name) =
                                            drive.get("name").and_then(Value::as_str)
                                        {
                                            if ui.button(name).clicked() {
                                                device.raw["backing"] = host_cdrom_backing(name);
                                                ui.close();
                                            }
                                        }
                                    }
                                }
                            });
                    }
                    CdromSource::Client => {
                        ui.label("Local client media can be connected from Removable Devices.");
                    }
                    CdromSource::Other => {
                        ui.label("This CD/DVD backing is preserved until you choose a source.");
                    }
                }
            });
        } else if device.type_name.contains("VirtualEthernet")
            || device.type_name.contains("Vmxnet")
            || device.type_name.contains("E1000")
        {
            connectable(ui, &mut device.raw);
            ui.label("Network");
            let current = device
                .raw
                .pointer("/backing/deviceName")
                .and_then(Value::as_str)
                .unwrap_or("Current network")
                .to_string();
            egui::ComboBox::from_id_salt(("vm_network", device.key))
                .selected_text(current)
                .show_ui(ui, |ui| {
                    if let Some(targets) = &self.targets {
                        for network in &targets.network {
                            let name = target_name(network);
                            if ui.button(&name).clicked() {
                                if let Some(backing) = network_backing(network) {
                                    device.raw["backing"] = backing;
                                }
                                ui.close();
                            }
                        }
                    }
                });
            if let Some(mac) = device.raw.get("macAddress").and_then(Value::as_str) {
                ui.label(format!("MAC address: {mac}"));
            }
        } else if device.type_name == "VirtualMachineVideoCard" {
            ui.add_enabled_ui(powered_off, |ui| {
                let mut memory_mb = device
                    .raw
                    .get("videoRamSizeInKB")
                    .and_then(Value::as_i64)
                    .unwrap_or(32768)
                    / 1024;
                ui.label("Video memory (MB)");
                if ui
                    .add(
                        egui::DragValue::new(&mut memory_mb)
                            .range(32..=256)
                            .clamp_existing_to_range(false),
                    )
                    .changed()
                {
                    device.raw["videoRamSizeInKB"] = json!(memory_mb * 1024);
                    device.raw["useAutoDetect"] = json!(false);
                }
                let mut displays = device
                    .raw
                    .get("numDisplays")
                    .and_then(Value::as_i64)
                    .unwrap_or(1);
                ui.label("Displays");
                if ui
                    .add(egui::DragValue::new(&mut displays).range(1..=16))
                    .changed()
                {
                    device.raw["numDisplays"] = json!(displays);
                }
                let mut accelerate = device
                    .raw
                    .get("enable3DSupport")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if ui
                    .checkbox(&mut accelerate, "Accelerate guest 3D graphics")
                    .changed()
                {
                    device.raw["enable3DSupport"] = json!(accelerate);
                }
            });
        } else if device.type_name == "VirtualUSB" {
            if let Some(summary) = device
                .raw
                .pointer("/deviceInfo/summary")
                .and_then(Value::as_str)
                .filter(|summary| !summary.is_empty())
            {
                ui.label(summary);
            }
            if let Some(path) = device
                .raw
                .pointer("/backing/deviceName")
                .and_then(Value::as_str)
            {
                ui.small(format!("Host path: {path}"));
            }
            ui.label(usb_connection_status(&device.raw, power_state));
            ui.small(
                "Remove device to detach it from this VM. Use Add… to attach a host USB device.",
            );
        } else {
            if let Some(bytes) = device.raw.get("capacityInBytes").and_then(Value::as_i64) {
                ui.label(format!("Capacity: {:.1} GiB", bytes as f64 / 1073741824.0));
            }
            if let Some(path) = device
                .raw
                .pointer("/backing/fileName")
                .and_then(Value::as_str)
            {
                ui.label(path);
            }
            if let Some(summary) = device
                .raw
                .pointer("/deviceInfo/summary")
                .and_then(Value::as_str)
            {
                ui.label(summary);
            }
        }
    }
    pub fn iso_result(
        &mut self,
        datastore: &str,
        result: Result<Vec<IsoFile>, crate::net::NetError>,
    ) {
        if self.browsing.as_deref() != Some(datastore) {
            return;
        }
        self.browsing = None;
        if self.datastore == datastore {
            match result {
                Ok(files) => self.iso_files = files,
                Err(e) => self.error = e.to_string(),
            }
        }
    }
}
fn iso_backing(path: &str) -> Value {
    json!({"_typeName":"VirtualCdromIsoBackingInfo","fileName":path})
}
fn host_cdrom_backing(name: &str) -> Value {
    json!({"_typeName":"VirtualCdromAtapiBackingInfo","deviceName":name,"useAutoDetect":false})
}
fn client_cdrom_backing() -> Value {
    json!({"_typeName":"VirtualCdromRemoteAtapiBackingInfo","deviceName":"","useAutoDetect":false})
}
fn set_client_cdrom(device: &mut VmDevice) {
    device.raw["backing"] = client_cdrom_backing();
    if let Some(connectable) = device
        .raw
        .get_mut("connectable")
        .and_then(Value::as_object_mut)
    {
        connectable.insert("connected".into(), json!(false));
        connectable.insert("startConnected".into(), json!(false));
    } else {
        device.raw["connectable"] = json!({"_typeName":"VirtualDeviceConnectInfo","connected":false,"startConnected":false});
    }
}
fn connectable(ui: &mut egui::Ui, raw: &mut Value) {
    for (field, label) in [
        ("connected", "Connected"),
        ("startConnected", "Connect at power on"),
        ("allowGuestControl", "Allow guest control"),
    ] {
        let mut value = raw
            .get("connectable")
            .and_then(|v| v.get(field))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if ui.checkbox(&mut value, label).changed() {
            if !raw["connectable"].is_object() {
                raw["connectable"] = json!({"_typeName":"VirtualDeviceConnectInfo"});
            }
            raw["connectable"][field] = json!(value);
        }
    }
}
fn target_name(target: &Value) -> String {
    target
        .get("name")
        .or_else(|| target.get("product"))
        .and_then(Value::as_str)
        .unwrap_or("Host device")
        .into()
}
fn usb_target_label(target: &Value) -> String {
    let description = target
        .get("description")
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty());
    let topology = target
        .get("physicalPath")
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty());
    match (description, topology) {
        (Some(description), Some(topology)) => format!("{description} · {topology}"),
        (Some(description), None) => description.into(),
        (None, Some(topology)) => format!("USB device · {topology}"),
        (None, None) => target_name(target),
    }
}
fn usb_connection_status(raw: &Value, power_state: &str) -> &'static str {
    if power_state == "poweredOn" {
        match raw.get("connected").and_then(Value::as_bool) {
            Some(true) => "Connected to the VM",
            Some(false) => "Not connected to the VM",
            None => "USB connection state is unavailable",
        }
    } else if power_state == "poweredOff" {
        "VM is powered off; USB connection state is unavailable"
    } else {
        "VM is not running; USB connection state is unavailable"
    }
}
fn network_backing(target: &Value) -> Option<Value> {
    Some(
        json!({"_typeName":"VirtualEthernetCardNetworkBackingInfo","deviceName":target.get("name")?.as_str()?,"network":target.get("network")?,"useAutoDetect":false}),
    )
}
fn controller_capacity(type_name: &str) -> Option<i64> {
    match type_name {
        "VirtualIDEController" => Some(2),
        "VirtualAHCIController" | "VirtualSATAController" => Some(30),
        _ => None,
    }
}
fn can_remove_device(vm: &VmSettings, key: i64) -> bool {
    vm.devices
        .iter()
        .find(|device| device.key == key)
        .is_some_and(|device| !device.type_name.contains("VirtualDisk"))
        && !vm
            .devices
            .iter()
            .any(|device| device.raw.get("controllerKey").and_then(Value::as_i64) == Some(key))
}
fn remove_device(vm: &mut VmSettings, key: i64, original: Option<&VmSettings>) -> bool {
    if !can_remove_device(vm, key) {
        return false;
    }
    let controller = vm
        .devices
        .iter()
        .find(|device| device.key == key)
        .and_then(|device| device.raw.get("controllerKey"))
        .and_then(Value::as_i64);
    vm.devices.retain(|device| device.key != key);
    if let Some(controller) = controller {
        let is_new = original.is_some_and(|settings| {
            !settings
                .devices
                .iter()
                .any(|device| device.key == controller)
        });
        if is_new
            && !vm.devices.iter().any(|device| {
                device.raw.get("controllerKey").and_then(Value::as_i64) == Some(controller)
            })
        {
            vm.devices.retain(|device| device.key != controller);
        }
    }
    true
}
fn free_controller_slot(vm: &VmSettings) -> Option<(i64, i64)> {
    vm.devices.iter().find_map(|controller| {
        let capacity = controller_capacity(&controller.type_name)?;
        (0..capacity).find_map(|unit| {
            (!vm.devices.iter().any(|device| {
                device.raw.get("controllerKey").and_then(Value::as_i64) == Some(controller.key)
                    && device.raw.get("unitNumber").and_then(Value::as_i64) == Some(unit)
            }))
            .then_some((controller.key, unit))
        })
    })
}
fn add_device(
    vm: &mut VmSettings,
    kind: usize,
    targets: Option<&DeviceTargets>,
) -> Result<i64, String> {
    let mut next = vm
        .devices
        .iter()
        .map(|d| d.key)
        .min()
        .unwrap_or(0)
        .min(0)
        .checked_sub(1)
        .ok_or("No device keys are available")?;
    let connect = json!({"_typeName":"VirtualDeviceConnectInfo","connected":false,"startConnected":true,"allowGuestControl":true});
    let mut additions = Vec::new();
    let mut raw = match kind {
        0 => {
            let (controller, unit) = if let Some(slot) = free_controller_slot(vm) {
                slot
            } else if vm
                .devices
                .iter()
                .any(|device| controller_capacity(&device.type_name).is_some())
            {
                return Err("No CD-ROM slot is free on the existing controllers".into());
            } else {
                let key = next;
                next = next.checked_sub(1).ok_or("No device keys are available")?;
                additions.push(VmDevice {
                    key,
                    type_name: "VirtualAHCIController".into(),
                    label: Some("SATA controller".into()),
                    raw: json!({"_typeName":"VirtualAHCIController","key":key,"busNumber":0}),
                });
                (key, 0)
            };
            json!({"_typeName":"VirtualCdrom","key":next,"controllerKey":controller,"unitNumber":unit,"connectable":{"_typeName":"VirtualDeviceConnectInfo","connected":false,"startConnected":false,"allowGuestControl":true},"backing":client_cdrom_backing()})
        }
        1 => {
            let backing = targets
                .and_then(|t| t.network.first())
                .and_then(network_backing)
                .ok_or("No host network is available")?;
            json!({"_typeName":"VirtualVmxnet3","key":next,"addressType":"generated","connectable":connect,"backing":backing})
        }
        2 => {
            if vm.devices.iter().any(|device| {
                device.type_name == "VirtualUSBXHCIController"
                    || device.type_name == "VirtualUSBController"
            }) {
                return Err("This virtual machine already has a USB controller".into());
            }
            json!({"_typeName":"VirtualUSBXHCIController","key":next,"busNumber":0})
        }
        index if index >= 10 => {
            let target = targets
                .and_then(|t| t.usb.get(index - 10))
                .ok_or("Select a host USB device")?;
            let path = target
                .get("physicalPath")
                .and_then(Value::as_str)
                .filter(|path| !path.is_empty())
                .ok_or("The host did not supply the USB device path")?;
            let device_name = if path.starts_with("path:") {
                path.to_owned()
            } else {
                format!("path:{path}")
            };
            let controller = vm
                .devices
                .iter()
                .find(|d| {
                    d.type_name == "VirtualUSBXHCIController"
                        || d.type_name == "VirtualUSBController"
                })
                .ok_or("Add a USB controller first")?;
            json!({"_typeName":"VirtualUSB","key":next,"controllerKey":controller.key,"backing":{"_typeName":"VirtualUSBUSBBackingInfo","deviceName":device_name,"useAutoDetect":false}})
        }
        _ => return Err("Unknown hardware device".into()),
    };
    let label = match kind {
        0 => "CD/DVD drive",
        1 => "Network adapter",
        2 => "USB controller",
        _ => "USB device",
    };
    raw["deviceInfo"] = json!({"_typeName":"Description","label":label,"summary":""});
    additions.push(VmDevice {
        key: next,
        type_name: raw["_typeName"].as_str().unwrap().into(),
        label: Some(label.into()),
        raw,
    });
    vm.devices.extend(additions);
    Ok(next)
}
pub fn show(app: &mut App, ctx: &egui::Context) {
    let Some(mut dialog) = app.settings.take() else {
        return;
    };
    let mut open = true;
    let mut close = false;
    let mut requests = Vec::new();
    egui::Window::new(format!("Virtual Machine Settings — {}", dialog.name))
        .id(egui::Id::unique("vm_settings"))
        .open(&mut open)
        .default_width(800.0)
        .min_width(640.0)
        .default_height(600.0)
        .min_height(360.0)
        .resizable(true)
        .show(ctx, |ui| {
            ui.set_min_size(ui.available_size());
            requests.extend(dialog.body(ui));
            if !dialog.error.is_empty() {
                ui.colored_label(egui::Color32::LIGHT_RED, &dialog.error);
            }
            let draft_error = dialog.draft_error();
            if let Some(error) = draft_error {
                ui.colored_label(egui::Color32::LIGHT_RED, error);
            }
            ui.separator();
            ui.horizontal(|ui| {
                let changed = dialog.change();
                if ui
                    .add_enabled(
                        !dialog.loading
                            && !dialog.saving
                            && changed.is_some()
                            && draft_error.is_none(),
                        egui::Button::new("Apply"),
                    )
                    .clicked()
                {
                    dialog.saving = true;
                    dialog.error.clear();
                    requests.push(NetRequest::SettingsSave {
                        vm: dialog.vm.clone(),
                        request_id: dialog.request_id,
                        change: changed.unwrap(),
                    });
                }
                if ui
                    .add_enabled(
                        !dialog.loading && !dialog.saving,
                        egui::Button::new("Reload"),
                    )
                    .on_hover_text("Discard unsaved changes and reload")
                    .clicked()
                {
                    dialog.loading = true;
                    requests.push(NetRequest::SettingsLoad {
                        vm: dialog.vm.clone(),
                        request_id: dialog.request_id,
                    });
                }
                if ui
                    .add_enabled(!dialog.saving, egui::Button::new("Close"))
                    .clicked()
                {
                    close = true;
                }
                if dialog.saving {
                    ui.spinner();
                    ui.label("Applying configuration…");
                }
            });
        });
    for request in requests {
        let save = if let NetRequest::SettingsSave { vm, request_id, .. } = &request {
            Some((vm.clone(), *request_id))
        } else {
            None
        };
        if let Some((vm, request_id)) = &save {
            if !app.track_settings_save(&dialog.host, vm, *request_id) {
                dialog.saving = false;
                dialog.error = "A VM settings task is already running or a login is pending".into();
                continue;
            }
        }
        if !app.request_checked(&dialog.host, request) {
            if let Some((vm, request_id)) = save {
                app.untrack_settings_save(&dialog.host, &vm, request_id);
                dialog.saving = false;
                dialog.error = "The network worker stopped before applying configuration".into();
            }
        }
    }
    if dialog.saving || (open && !close) {
        app.settings = Some(dialog);
    }
}

#[cfg(test)]
mod settings_tests {
    use super::*;

    fn vm(devices: Vec<VmDevice>) -> VmSettings {
        VmSettings {
            name: "test-vm".into(),
            guest_id: "otherGuest".into(),
            change_version: "42".into(),
            cpu_count: 4,
            cores_per_socket: None,
            memory_mb: 4096,
            power_state: "poweredOff".into(),
            cpu_hot_add_enabled: false,
            memory_hot_add_enabled: false,
            tools_sync_time_with_host: None,
            devices,
        }
    }

    fn device(key: i64, type_name: &str, raw: Value) -> VmDevice {
        VmDevice {
            key,
            type_name: type_name.into(),
            label: None,
            raw,
        }
    }

    fn dialog(settings: VmSettings) -> SettingsDialog {
        let mut dialog = SettingsDialog::new("host".into(), "vm-1".into(), "test-vm".into());
        dialog.loaded(settings);
        dialog
    }

    #[test]
    fn settings_rendering_does_not_change_optional_values_or_device_json() {
        let cdrom = device(
            3000,
            "VirtualCdrom",
            json!({"_typeName":"VirtualCdrom","key":3000,
                "backing":{"_typeName":"VirtualCdromIsoBackingInfo","fileName":"[ds] os.iso","unknownBacking":17},
                "connectable":{"_typeName":"VirtualDeviceConnectInfo","connected":false,"startConnected":true,"unknownPolicy":"keep"},
                "unknownDevice":{"nested":true}}),
        );
        let mut dialog = dialog(vm(vec![cdrom]));
        let original = serde_json::to_value(dialog.draft.as_ref().unwrap()).unwrap();
        let ctx = egui::Context::default();
        for page in [Page::Processors, Page::Tools, Page::Device(3000)] {
            dialog.page = page;
            ctx.run_ui(egui::RawInput::default(), |ui| {
                assert!(dialog.body(ui).is_empty());
            })
            .drop_without_applying_deltas();
            assert_eq!(
                serde_json::to_value(dialog.draft.as_ref().unwrap()).unwrap(),
                original
            );
            assert!(dialog.change().is_none());
        }
    }

    #[test]
    fn hardware_and_options_windows_accept_vertical_resize_gestures() {
        for options in [false, true] {
            let mut app = App::from_config(
                crate::config::Config {
                    remember_passwords: false,
                    audio_enabled: false,
                    ..Default::default()
                },
                None,
            );
            let mut settings = dialog(vm(vec![]));
            settings.options = options;
            app.settings = Some(settings);
            let ctx = egui::Context::default();
            let mut time = 0.0;
            let mut frame = |events: Vec<egui::Event>| {
                time += 0.1;
                ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(1200.0, 1000.0),
                        )),
                        time: Some(time),
                        events,
                        ..Default::default()
                    },
                    |ui| super::show(&mut app, ui.ctx()),
                )
                .drop_without_applying_deltas();
            };
            for _ in 0..3 {
                frame(vec![]);
            }
            let id = egui::Id::unique("vm_settings");
            let before = ctx.memory(|memory| memory.area_rect(id)).unwrap();
            let start = egui::pos2(before.center().x, before.bottom() - 1.0);
            let end = start + egui::vec2(0.0, 100.0);
            frame(vec![egui::Event::PointerMoved(start)]);
            frame(vec![egui::Event::PointerButton {
                pos: start,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: Default::default(),
            }]);
            frame(vec![egui::Event::PointerMoved(end)]);
            frame(vec![egui::Event::PointerButton {
                pos: end,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: Default::default(),
            }]);
            for _ in 0..3 {
                frame(vec![]);
            }
            let after = ctx.memory(|memory| memory.area_rect(id)).unwrap();
            assert!(
                after.height() > before.height() + 75.0,
                "options={options}, before={before:?}, after={after:?}"
            );
        }
    }

    #[test]
    fn disk_page_preserves_raw_configuration_and_policy_edits_are_explicit() {
        let disk = device(
            2000,
            "VirtualDisk",
            json!({"_typeName":"VirtualDisk","key":2000,
            "capacityInBytes":80_i64*1073741824,"capacityInKB":80*1048576,"controllerKey":15000,"unitNumber":2,
            "backing":{"_typeName":"VirtualDiskFlatVer2BackingInfo","fileName":"[ds] keep.vmdk","diskMode":"persistent","thinProvisioned":true,"opaque":17}}),
        );
        let video = device(
            500,
            "VirtualMachineVideoCard",
            json!({"_typeName":"VirtualMachineVideoCard","key":500,"videoRamSizeInKB":4096,"opaque":true}),
        );
        let mut dialog = dialog(vm(vec![disk, video]));
        let original = serde_json::to_value(dialog.draft.as_ref().unwrap()).unwrap();
        let ctx = egui::Context::default();
        for page in [Page::Device(2000), Page::Device(500)] {
            dialog.page = page;
            ctx.run_ui(egui::RawInput::default(), |ui| {
                dialog.body(ui);
            })
            .drop_without_applying_deltas();
            assert_eq!(
                serde_json::to_value(dialog.draft.as_ref().unwrap()).unwrap(),
                original
            );
            assert!(dialog.change().is_none());
        }
        dialog.disk_policy_changes.insert(2000, "policy-new".into());
        let change = dialog.change().unwrap();
        assert_eq!(change.disk_policies.get(&2000).unwrap(), "policy-new");
        assert!(change.device_changes.is_empty());
        dialog.loaded(dialog.original.clone().unwrap());
        assert!(dialog.change().is_none());
    }

    #[test]
    fn cdrom_source_choice_does_not_replace_backing_until_media_is_selected() {
        let original = json!({"_typeName":"VirtualCdrom","key":3000,
            "backing":{"_typeName":"VirtualCdromAtapiBackingInfo","deviceName":"/dev/cdrom","vendorField":"preserve"}});
        let mut dialog = dialog(vm(vec![device(3000, "VirtualCdrom", original.clone())]));
        dialog.cdrom_source.insert(3000, CdromSource::Iso);
        dialog.page = Page::Device(3000);
        let ctx = egui::Context::default();
        ctx.run_ui(egui::RawInput::default(), |ui| {
            assert!(dialog.body(ui).is_empty());
        })
        .drop_without_applying_deltas();
        assert_eq!(dialog.draft.as_ref().unwrap().devices[0].raw, original);
        assert!(dialog.change().is_none());
        assert_eq!(dialog.cdrom_source.get(&3000), Some(&CdromSource::Iso));
    }

    #[test]
    fn cdrom_source_classifies_client_host_iso_and_unknown_without_editing() {
        for (backing, source) in [
            ("VirtualCdromIsoBackingInfo", CdromSource::Iso),
            ("VirtualCdromAtapiBackingInfo", CdromSource::Host),
            ("VirtualCdromPassthroughBackingInfo", CdromSource::Host),
            ("VirtualCdromRemoteAtapiBackingInfo", CdromSource::Client),
            (
                "VirtualCdromRemotePassthroughBackingInfo",
                CdromSource::Client,
            ),
            ("FutureCdromBackingInfo", CdromSource::Other),
        ] {
            let raw = json!({"_typeName":"VirtualCdrom","key":3000,
                "backing":{"_typeName":backing,"vendorField":"preserve"},
                "connectable":{"connected":false,"startConnected":false}});
            let mut dialog = dialog(vm(vec![device(3000, "VirtualCdrom", raw.clone())]));
            assert_eq!(
                CdromSource::from_device(&dialog.draft.as_ref().unwrap().devices[0]),
                source
            );
            dialog.page = Page::Device(3000);
            egui::Context::default()
                .run_ui(egui::RawInput::default(), |ui| {
                    assert!(dialog.body(ui).is_empty());
                })
                .drop_without_applying_deltas();
            assert_eq!(dialog.draft.as_ref().unwrap().devices[0].raw, raw);
            assert!(dialog.change().is_none());
            if source == CdromSource::Client {
                let mut draft = dialog.draft.take().unwrap();
                dialog.select_cdrom_source(&mut draft.devices[0], CdromSource::Host);
                dialog.select_cdrom_source(&mut draft.devices[0], CdromSource::Client);
                assert_eq!(draft.devices[0].raw, raw);
            }
        }
    }

    #[test]
    fn choosing_client_source_changes_only_backing_and_connection_state() {
        let raw = json!({"_typeName":"VirtualCdrom","key":3000,
            "backing":{"_typeName":"VirtualCdromAtapiBackingInfo","deviceName":"/dev/cdrom"},
            "connectable":{"connected":true,"startConnected":true,"allowGuestControl":true,"vendorPolicy":17},
            "futureDeviceField":{"keep":true}});
        let mut dialog = dialog(vm(vec![device(3000, "VirtualCdrom", raw)]));
        let mut draft = dialog.draft.take().unwrap();
        dialog.select_cdrom_source(&mut draft.devices[0], CdromSource::Client);
        dialog.draft = Some(draft);
        let changed = &dialog.draft.as_ref().unwrap().devices[0].raw;
        assert_eq!(changed["backing"], client_cdrom_backing());
        assert_eq!(changed["connectable"]["connected"], false);
        assert_eq!(changed["connectable"]["startConnected"], false);
        assert_eq!(changed["connectable"]["vendorPolicy"], 17);
        assert_eq!(changed["futureDeviceField"]["keep"], true);
        assert_eq!(dialog.change().unwrap().device_changes.len(), 1);
    }

    #[test]
    fn ide_slots_stop_at_two_and_failed_add_does_not_mutate_draft() {
        let controller = device(
            200,
            "VirtualIDEController",
            json!({"_typeName":"VirtualIDEController","key":200,"busNumber":0}),
        );
        let drive = |key, unit| {
            device(
                key,
                "VirtualCdrom",
                json!({"_typeName":"VirtualCdrom","key":key,"controllerKey":200,"unitNumber":unit}),
            )
        };
        let mut settings = vm(vec![controller, drive(201, 0)]);
        let new_key = add_device(&mut settings, 0, None).unwrap();
        assert_eq!(settings.devices.last().unwrap().raw["unitNumber"], json!(1));
        assert_eq!(
            settings.devices.last().unwrap().raw["controllerKey"],
            json!(200)
        );
        assert_eq!(settings.devices.last().unwrap().key, new_key);
        let before = serde_json::to_value(&settings).unwrap();
        assert!(add_device(&mut settings, 0, None).is_err());
        assert_eq!(serde_json::to_value(&settings).unwrap(), before);
    }

    #[test]
    fn new_controller_and_drive_are_committed_together() {
        let mut settings = vm(vec![]);
        let drive_key = add_device(&mut settings, 0, None).unwrap();
        assert_eq!(settings.devices.len(), 2);
        assert_eq!(settings.devices[0].type_name, "VirtualAHCIController");
        assert_eq!(settings.devices[1].key, drive_key);
        assert_eq!(
            settings.devices[1].raw["controllerKey"],
            json!(settings.devices[0].key)
        );
        assert_eq!(settings.devices[1].raw["unitNumber"], json!(0));
        assert_eq!(settings.devices[1].raw["backing"], client_cdrom_backing());
        assert_eq!(settings.devices[1].raw["connectable"]["connected"], false);
        assert_eq!(
            settings.devices[1].raw["connectable"]["startConnected"],
            false
        );
    }

    #[test]
    fn removing_new_drive_prunes_only_its_new_unused_controller() {
        let mut dialog = dialog(vm(vec![]));
        let drive_key = add_device(dialog.draft.as_mut().unwrap(), 0, None).unwrap();
        assert!(dialog.draft_error().is_none());
        assert!(remove_device(
            dialog.draft.as_mut().unwrap(),
            drive_key,
            dialog.original.as_ref()
        ));
        assert!(dialog.draft.as_ref().unwrap().devices.is_empty());
        assert!(dialog.change().is_none());
        assert!(dialog.draft_error().is_none());
    }

    #[test]
    fn clearing_an_existing_iso_path_disables_apply_until_media_is_chosen() {
        let cdrom = device(
            3000,
            "VirtualCdrom",
            json!({"_typeName":"VirtualCdrom","key":3000,
                "backing":{"_typeName":"VirtualCdromIsoBackingInfo","fileName":"[ds] install.iso"}}),
        );
        let mut dialog = dialog(vm(vec![cdrom]));
        dialog.draft.as_mut().unwrap().devices[0].raw["backing"]["fileName"] = json!("");
        assert!(dialog.change().is_some());
        assert!(dialog.draft_error().is_some());
        dialog.draft.as_mut().unwrap().devices[0].raw["backing"]["fileName"] =
            json!("[ds] other.iso");
        assert!(dialog.draft_error().is_none());
    }

    #[test]
    fn sata_capacity_uses_thirty_slots_without_adding_another_controller() {
        let controller = device(
            200,
            "VirtualAHCIController",
            json!({"_typeName":"VirtualAHCIController","key":200,"busNumber":0}),
        );
        let mut devices = vec![controller];
        for unit in 0..29 {
            devices.push(device(
                201 + unit,
                "VirtualCdrom",
                json!({"_typeName":"VirtualCdrom","key":201+unit,"controllerKey":200,"unitNumber":unit}),
            ));
        }
        let mut settings = vm(devices);
        let key = add_device(&mut settings, 0, None).unwrap();
        assert_eq!(settings.devices.last().unwrap().key, key);
        assert_eq!(
            settings.devices.last().unwrap().raw["unitNumber"],
            json!(29)
        );
        let before = serde_json::to_value(&settings).unwrap();
        assert!(add_device(&mut settings, 0, None).is_err());
        assert_eq!(serde_json::to_value(&settings).unwrap(), before);
    }

    #[test]
    fn host_usb_backing_preserves_server_path_prefix() {
        for path in ["0/1/25", "path:0/1/25"] {
            let mut settings = vm(vec![device(
                300,
                "VirtualUSBXHCIController",
                json!({"_typeName":"VirtualUSBXHCIController","key":300,"busNumber":0}),
            )]);
            let targets = DeviceTargets {
                usb: vec![
                    json!({"name":"path:0/1/25 version:5","description":"SanDisk Ultra","physicalPath":path}),
                ],
                cdrom: vec![],
                network: vec![],
                distributed_virtual_portgroup: vec![],
                datastore: vec![],
                guest_os: vec![],
                disk_max_bytes: None,
                disks: Default::default(),
            };
            assert_eq!(
                usb_target_label(&targets.usb[0]),
                format!("SanDisk Ultra · {path}")
            );
            let key = add_device(&mut settings, 10, Some(&targets)).unwrap();
            let added = settings
                .devices
                .iter()
                .find(|device| device.key == key)
                .unwrap();
            assert_eq!(added.raw["backing"]["deviceName"], "path:0/1/25");
            assert_eq!(added.raw["controllerKey"], 300);
            assert!(added.raw.get("connectable").is_none());
            assert!(added.raw.get("connected").is_none());
        }
    }

    #[test]
    fn attached_virtual_usb_shows_runtime_state_without_draft_policy() {
        let raw = json!({"_typeName":"VirtualUSB","key":41000,"controllerKey":14000,
            "connected":true,
            "deviceInfo":{"_typeName":"Description","label":"USB device 1","summary":"SanDisk Ultra"},
            "backing":{"_typeName":"VirtualUSBUSBBackingInfo","deviceName":"path:0/1/25","useAutoDetect":false},
            "vendorExtension":{"keep":true}});
        let mut dialog = dialog(vm(vec![device(41000, "VirtualUSB", raw.clone())]));
        dialog.page = Page::Device(41000);
        assert_eq!(
            usb_connection_status(&raw, "poweredOn"),
            "Connected to the VM"
        );
        assert_eq!(
            usb_connection_status(&raw, "poweredOff"),
            "VM is powered off; USB connection state is unavailable"
        );
        assert_eq!(
            usb_connection_status(&raw, "suspended"),
            "VM is not running; USB connection state is unavailable"
        );
        let ctx = egui::Context::default();
        ctx.run_ui(egui::RawInput::default(), |ui| {
            assert!(dialog.body(ui).is_empty());
        })
        .drop_without_applying_deltas();
        assert_eq!(dialog.draft.as_ref().unwrap().devices[0].raw, raw);
        assert!(dialog.change().is_none());
        assert!(dialog.draft.as_ref().unwrap().devices[0]
            .raw
            .get("connectable")
            .is_none());
    }

    #[test]
    fn duplicate_usb_controller_and_unusable_target_leave_draft_untouched() {
        let controller = device(
            300,
            "VirtualUSBXHCIController",
            json!({"_typeName":"VirtualUSBXHCIController","key":300,"busNumber":0}),
        );
        let mut settings = vm(vec![controller]);
        let before = serde_json::to_value(&settings).unwrap();
        assert!(add_device(&mut settings, 2, None).is_err());
        assert!(add_device(&mut settings, 10, None).is_err());
        assert_eq!(serde_json::to_value(&settings).unwrap(), before);
    }

    #[test]
    fn device_diff_preserves_unknown_fields_and_only_reports_actual_changes() {
        let disk = device(
            1,
            "VirtualDisk",
            json!({"_typeName":"VirtualDisk","key":1,"backing":{"fileName":"[ds] disk.vmdk","opaque":5}}),
        );
        let nic = device(
            2,
            "VirtualVmxnet3",
            json!({"_typeName":"VirtualVmxnet3","key":2,"backing":{"deviceName":"old","opaque":7},"unknown":true}),
        );
        let cdrom = device(
            3,
            "VirtualCdrom",
            json!({"_typeName":"VirtualCdrom","key":3}),
        );
        let mut dialog = dialog(vm(vec![disk.clone(), nic, cdrom]));
        let draft = dialog.draft.as_mut().unwrap();
        draft.devices[1].raw["backing"]["deviceName"] = json!("new");
        draft.devices.retain(|d| d.key != 3);
        draft.devices.push(device(
            -1,
            "VirtualUSBXHCIController",
            json!({"_typeName":"VirtualUSBXHCIController","key":-1,"busNumber":0}),
        ));
        let changes = dialog.change().unwrap().device_changes;
        assert_eq!(changes.len(), 3);
        assert!(changes.iter().any(|change| {
            matches!(change.operation, DeviceOperation::Edit)
                && change.device["key"] == json!(2)
                && change.device["backing"]["opaque"] == json!(7)
                && change.device["unknown"] == json!(true)
        }));
        assert!(changes.iter().any(|change| {
            matches!(change.operation, DeviceOperation::Remove) && change.device["key"] == json!(3)
        }));
        assert!(changes.iter().any(|change| {
            matches!(change.operation, DeviceOperation::Add) && change.device["key"] == json!(-1)
        }));
        assert!(!changes
            .iter()
            .any(|change| change.device["key"] == disk.raw["key"]));
    }

    #[test]
    fn late_iso_result_cannot_replace_current_datastore_listing() {
        let mut dialog = dialog(vm(vec![]));
        dialog.datastore = "datastore-2".into();
        dialog.browsing = Some("datastore-2".into());
        dialog.iso_result(
            "datastore-1",
            Ok(vec![IsoFile {
                path: "[old] stale.iso".into(),
                size: None,
            }]),
        );
        assert_eq!(dialog.browsing.as_deref(), Some("datastore-2"));
        assert!(dialog.iso_files.is_empty());
        dialog.iso_result(
            "datastore-2",
            Ok(vec![IsoFile {
                path: "[new] current.iso".into(),
                size: Some(42),
            }]),
        );
        assert_eq!(dialog.browsing, None);
        assert_eq!(dialog.iso_files[0].path, "[new] current.iso");
    }
}
