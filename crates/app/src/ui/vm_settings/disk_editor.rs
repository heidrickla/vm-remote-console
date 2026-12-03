use super::{egui, json, SettingsDialog, Value, VmDevice};
use vcenter::settings::disk::{capacity_bytes, controller_slots, slot_available};

const GIB: i64 = 1024 * 1024 * 1024;

fn backing_text<'a>(device: &'a VmDevice, field: &str) -> Option<&'a str> {
    device.raw.get("backing")?.get(field)?.as_str()
}

fn controller_label(controller: &VmDevice) -> String {
    controller.label.clone().unwrap_or_else(|| {
        format!(
            "{} {}",
            controller.type_name,
            controller
                .raw
                .get("busNumber")
                .and_then(Value::as_i64)
                .unwrap_or(0)
        )
    })
}

fn slot_label(devices: &[VmDevice], disk_key: i64, controller: i64, slot: i64) -> String {
    match devices.iter().find(|device| {
        device.raw.get("controllerKey").and_then(Value::as_i64) == Some(controller)
            && device.raw.get("unitNumber").and_then(Value::as_i64) == Some(slot)
    }) {
        Some(device) if device.key == disk_key => format!("Slot {slot} (current)"),
        Some(device) => format!(
            "Slot {slot} (in use: {})",
            device.label.as_deref().unwrap_or(&device.type_name)
        ),
        None => format!("Slot {slot}"),
    }
}

impl SettingsDialog {
    pub(super) fn edit_disk(
        &mut self,
        ui: &mut egui::Ui,
        device: &mut VmDevice,
        devices: &[VmDevice],
        power: &str,
    ) {
        ui.heading(device.label.as_deref().unwrap_or("Hard disk"));
        let old = self
            .original
            .as_ref()
            .and_then(|vm| vm.devices.iter().find(|old| old.key == device.key));
        let minimum = old.and_then(|old| capacity_bytes(&old.raw));
        let capacity = capacity_bytes(&device.raw);
        let flat = backing_text(device, "_typeName") == Some("VirtualDiskFlatVer2BackingInfo");
        let options = self.targets.as_ref().map(|targets| &targets.disks);
        let has_snapshots =
            options.is_none_or(|options| options.has_snapshots || options.error.is_some());
        let datastore = backing_text(device, "fileName")
            .unwrap_or("Unavailable")
            .to_owned();
        let datastore_id_owned = device
            .raw
            .pointer("/backing/datastore/value")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let datastore_id = datastore_id_owned.as_deref();
        let free_space = datastore_id
            .and_then(|id| {
                self.datastores
                    .iter()
                    .find(|ds| ds.datastore == id)
                    .and_then(|ds| ds.free_space)
            })
            .or_else(|| {
                self.targets.as_ref()?.datastore.iter().find_map(|target| {
                    (target
                        .pointer("/datastore/datastore/value")
                        .and_then(Value::as_str)
                        == datastore_id)
                        .then(|| {
                            target
                                .pointer("/datastore/freeSpace")
                                .and_then(Value::as_i64)
                        })
                        .flatten()
                })
            });
        let host_limit = self
            .targets
            .as_ref()
            .and_then(|targets| targets.disk_max_bytes);
        let space_limit = minimum
            .zip(free_space)
            .and_then(|(size, free)| size.checked_add(free));
        let maximum = match (space_limit, host_limit) {
            (Some(space), Some(host)) => Some(space.min(host)),
            (space, host) => space.or(host),
        };
        let expand = flat
            && !has_snapshots
            && backing_text(device, "sharing").is_none_or(|sharing| sharing == "sharingNone")
            && device
                .raw
                .pointer("/backing/parent")
                .is_none_or(Value::is_null)
            && device
                .raw
                .get("nativeUnmanagedLinkedClone")
                .and_then(Value::as_bool)
                != Some(true);
        ui.horizontal(|ui| {
            ui.label("Capacity");
            let tb = self.disk_units_tb.entry(device.key).or_default();
            let unit = if *tb { GIB * 1024 } else { GIB };
            if let (Some(capacity), Some(minimum)) = (capacity, minimum) {
                let mut value = capacity as f64 / unit as f64;
                let max = maximum.unwrap_or(i64::MAX - 1024).max(minimum);
                if ui
                    .add_enabled(
                        expand,
                        egui::DragValue::new(&mut value)
                            .range(minimum as f64 / unit as f64..=max as f64 / unit as f64)
                            .clamp_existing_to_range(false)
                            .max_decimals(3)
                            .speed(1.0),
                    )
                    .changed()
                {
                    let bytes = ((value * unit as f64 / 1048576.0).round() as i64)
                        .saturating_mul(1048576)
                        .max(minimum)
                        .min(max / 1024 * 1024);
                    device.raw["capacityInBytes"] = json!(bytes);
                    device.raw["capacityInKB"] = json!(bytes / 1024);
                }
            } else {
                ui.label("Unavailable");
            }
            egui::ComboBox::from_id_salt(("disk_units", device.key))
                .selected_text(if *tb { "TB" } else { "GB" })
                .show_ui(ui, |ui| {
                    ui.selectable_value(tb, false, "GB");
                    ui.selectable_value(tb, true, "TB");
                });
        });
        if let Some(maximum) = maximum {
            ui.label(format!(
                "Maximum size: {:.3} TB",
                maximum as f64 / (GIB * 1024) as f64
            ));
        }
        if self.targets.is_none() {
            ui.small("Loading disk capabilities…");
        } else if let Some(error) = options.and_then(|options| options.error.as_ref()) {
            ui.small(format!("Disk capabilities could not be loaded: {error}"));
        } else if has_snapshots {
            ui.small("Consolidate VM snapshots before expanding the disk.");
        } else if !expand {
            ui.small("Expansion requires an unshared base VMDK without linked-clone backing.");
        }
        ui.small(
            "Expansion adds virtual capacity. Extend the partition inside the guest separately.",
        );
        ui.separator();
        ui.label("VM storage policy");
        if let Some(options) = options {
            if let Some(error) = options.error.as_ref().or(options.policy_error.as_ref()) {
                ui.label(error);
            } else {
                let original = options
                    .current_policies
                    .get(&device.key)
                    .cloned()
                    .unwrap_or_default();
                let mut selected = self
                    .disk_policy_changes
                    .get(&device.key)
                    .cloned()
                    .unwrap_or_else(|| original.clone());
                let label = if selected.is_empty() {
                    "Datastore Default".to_owned()
                } else {
                    options
                        .policies
                        .iter()
                        .find(|policy| policy.policy == selected)
                        .map(|policy| policy.name.clone())
                        .unwrap_or_else(|| selected.clone())
                };
                egui::ComboBox::from_id_salt(("disk_policy", device.key))
                    .selected_text(label)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut selected, String::new(), "Datastore Default");
                        for policy in &options.policies {
                            if datastore_id.is_some_and(|id| {
                                policy
                                    .compatible_datastores
                                    .iter()
                                    .any(|compatible| compatible == id)
                            }) {
                                ui.selectable_value(
                                    &mut selected,
                                    policy.policy.clone(),
                                    &policy.name,
                                );
                            }
                        }
                    });
                if selected != original {
                    self.disk_policy_changes.insert(device.key, selected);
                } else {
                    self.disk_policy_changes.remove(&device.key);
                }
            }
        } else {
            ui.label("Loading storage policies…");
        }
        let provisioning = if !flat {
            backing_text(device, "_typeName").unwrap_or("Unknown")
        } else if device
            .raw
            .pointer("/backing/thinProvisioned")
            .and_then(Value::as_bool)
            == Some(true)
        {
            "Thin provision"
        } else if device
            .raw
            .pointer("/backing/eagerlyScrub")
            .and_then(Value::as_bool)
            == Some(true)
        {
            "Thick provision eager zeroed"
        } else {
            "Thick provision lazy zeroed"
        };
        ui.label(format!("Type: {provisioning}"));
        ui.label(format!("Disk file: {datastore}"));
        let offline = power == "poweredOff" && !has_snapshots;
        ui.add_enabled_ui(offline && flat,|ui| {
            ui.label("Sharing");
            let mut sharing=backing_text(device,"sharing").unwrap_or("sharingNone").to_owned();
            let before=sharing.clone();
            egui::ComboBox::from_id_salt(("disk_sharing",device.key)).selected_text(if sharing=="sharingNone" {"No sharing"} else if sharing=="sharingMultiWriter" {"Multi-writer"} else {&sharing}).show_ui(ui,|ui| {
                ui.selectable_value(&mut sharing,"sharingNone".into(),"No sharing");
                let eligible=device.raw.pointer("/backing/thinProvisioned").and_then(Value::as_bool)==Some(false)
                    && device.raw.pointer("/backing/eagerlyScrub").and_then(Value::as_bool)==Some(true);
                ui.add_enabled_ui(eligible,|ui| {ui.selectable_value(&mut sharing,"sharingMultiWriter".into(),"Multi-writer");});
            });
            if sharing!=before {device.raw["backing"]["sharing"]=json!(sharing);}
            ui.label("Disk mode");
            let mut mode=backing_text(device,"diskMode").unwrap_or("").to_owned();
            let before=mode.clone();
            let modes=[("persistent","Dependent"),("independent_persistent","Independent - Persistent"),("independent_nonpersistent","Independent - Nonpersistent")];
            egui::ComboBox::from_id_salt(("disk_mode",device.key)).selected_text(modes.iter().find(|(value,_)|*value==mode).map(|(_,label)|*label).unwrap_or(&mode)).show_ui(ui,|ui| {
                for (value,label) in modes {ui.selectable_value(&mut mode,value.into(),label);}
            });
            if mode!=before {device.raw["backing"]["diskMode"]=json!(mode);}
            if mode=="independent_nonpersistent" {ui.small("Nonpersistent mode discards guest disk writes when the VM powers off or resets.");}
        });
        ui.add_enabled_ui(offline, |ui| {
            ui.label("Virtual device node");
            let mut controller = device
                .raw
                .get("controllerKey")
                .and_then(Value::as_i64)
                .unwrap_or(-1);
            let mut unit = device
                .raw
                .get("unitNumber")
                .and_then(Value::as_i64)
                .unwrap_or(-1);
            let before = (controller, unit);
            egui::ComboBox::from_id_salt(("disk_controller", device.key))
                .selected_text(
                    devices
                        .iter()
                        .find(|item| item.key == controller)
                        .map(controller_label)
                        .unwrap_or_else(|| format!("Controller {controller}")),
                )
                .show_ui(ui, |ui| {
                    for item in devices
                        .iter()
                        .filter(|item| !controller_slots(item).is_empty())
                    {
                        if let Some(slot) = controller_slots(item)
                            .into_iter()
                            .find(|slot| slot_available(devices, device.key, item.key, *slot))
                        {
                            if ui
                                .selectable_label(item.key == controller, controller_label(item))
                                .clicked()
                            {
                                controller = item.key;
                                unit = slot;
                            }
                        }
                    }
                });
            egui::ComboBox::from_id_salt(("disk_unit", device.key))
                .selected_text(format!("Slot {unit}"))
                .show_ui(ui, |ui| {
                    if let Some(item) = devices.iter().find(|item| item.key == controller) {
                        for slot in controller_slots(item) {
                            let label = slot_label(devices, device.key, controller, slot);
                            ui.add_enabled_ui(
                                slot_available(devices, device.key, controller, slot),
                                |ui| {
                                    ui.selectable_value(&mut unit, slot, label);
                                },
                            );
                        }
                    }
                });
            if before != (controller, unit) {
                device.raw["controllerKey"] = json!(controller);
                device.raw["unitNumber"] = json!(unit);
            }
        });
        if power != "poweredOff" {
            ui.small("Power off the VM to change disk mode, sharing or device node.");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn occupied_and_current_slots_show_their_ownership() {
        let devices = vec![
            VmDevice {
                key: 2000,
                type_name: "VirtualDisk".into(),
                label: Some("Hard disk 1".into()),
                raw: json!({"controllerKey":1000,"unitNumber":0}),
            },
            VmDevice {
                key: 2002,
                type_name: "VirtualDisk".into(),
                label: Some("Hard disk 2".into()),
                raw: json!({"controllerKey":1000,"unitNumber":2}),
            },
        ];
        assert_eq!(
            slot_label(&devices, 2002, 1000, 0),
            "Slot 0 (in use: Hard disk 1)"
        );
        assert_eq!(slot_label(&devices, 2002, 1000, 2), "Slot 2 (current)");
        assert_eq!(slot_label(&devices, 2002, 1000, 1), "Slot 1");
    }
}
