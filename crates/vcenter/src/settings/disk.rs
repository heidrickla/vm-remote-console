//! Existing-disk edits preserve backing identity and only expand capacity.
use super::{invalid, DeviceChange, DeviceOperation, VmDevice, VmSettings};
use crate::VcError;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoragePolicy {
    pub policy: String,
    pub name: String,
    #[serde(default)]
    pub compatible_datastores: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DiskOptions {
    pub error: Option<String>,
    pub has_snapshots: bool,
    pub policies: Vec<StoragePolicy>,
    pub current_policies: BTreeMap<i64, String>,
    pub policy_error: Option<String>,
}

pub fn capacity_bytes(raw: &Value) -> Option<i64> {
    raw.get("capacityInBytes")
        .and_then(Value::as_i64)
        .or_else(|| raw.get("capacityInKB")?.as_i64()?.checked_mul(1024))
        .filter(|value| *value > 0)
}

pub fn controller_slots(controller: &VmDevice) -> Vec<i64> {
    let (count, reserved) = match controller.type_name.as_str() {
        "VirtualIDEController" => (2, None),
        "VirtualAHCIController" | "VirtualSATAController" => (30, None),
        "VirtualNVMEController" => (15, None),
        "VirtualLsiLogicController"
        | "VirtualLsiLogicSASController"
        | "ParaVirtualSCSIController"
        | "VirtualBusLogicController" => (
            16,
            Some(
                controller
                    .raw
                    .get("scsiCtlrUnitNumber")
                    .and_then(Value::as_i64)
                    .unwrap_or(7),
            ),
        ),
        _ => return Vec::new(),
    };
    (0..count).filter(|slot| Some(*slot) != reserved).collect()
}

pub fn slot_available(devices: &[VmDevice], disk_key: i64, controller: i64, unit: i64) -> bool {
    devices
        .iter()
        .any(|device| device.key == controller && controller_slots(device).contains(&unit))
        && !devices.iter().any(|device| {
            device.key != disk_key
                && device.raw.get("controllerKey").and_then(Value::as_i64) == Some(controller)
                && device.raw.get("unitNumber").and_then(Value::as_i64) == Some(unit)
        })
}

fn without_editable_fields(raw: &Value) -> Value {
    let mut immutable = raw.clone();
    if let Some(map) = immutable.as_object_mut() {
        for field in [
            "capacityInKB",
            "capacityInBytes",
            "controllerKey",
            "unitNumber",
        ] {
            map.remove(field);
        }
    }
    if let Some(backing) = immutable.get_mut("backing").and_then(Value::as_object_mut) {
        backing.remove("diskMode");
        backing.remove("sharing");
    }
    immutable
}

pub fn grows(old: &Value, new: &Value) -> bool {
    capacity_bytes(new) > capacity_bytes(old)
}

pub fn validate_edit(change: &DeviceChange, current: &VmSettings) -> Result<(), VcError> {
    if !matches!(change.operation, DeviceOperation::Edit) {
        return Err(invalid(
            "Existing disks can be edited, not added or removed here",
        ));
    }
    let new = &change.device;
    let old = current
        .devices
        .iter()
        .find(|device| {
            device.type_name == "VirtualDisk"
                && new.get("key").and_then(Value::as_i64) == Some(device.key)
        })
        .ok_or_else(|| invalid("Disk is no longer in the VM configuration"))?;
    if without_editable_fields(new) != without_editable_fields(&old.raw) {
        return Err(invalid(
            "Disk backing, provisioning and identity must be preserved",
        ));
    }
    let before =
        capacity_bytes(&old.raw).ok_or_else(|| invalid("Current disk capacity is unavailable"))?;
    let after = capacity_bytes(new).ok_or_else(|| invalid("Disk capacity must be positive"))?;
    if new.get("capacityInKB").and_then(Value::as_i64).is_none()
        || new
            .get("capacityInBytes")
            .is_some_and(|bytes| bytes.as_i64().is_none())
    {
        return Err(invalid("Disk capacities must be integers"));
    }
    if after < before {
        return Err(invalid(
            "Disk shrinking is not supported; retain or increase capacity",
        ));
    }
    if (new.get("capacityInKB") != old.raw.get("capacityInKB")
        || new.get("capacityInBytes") != old.raw.get("capacityInBytes"))
        && (after % 1024 != 0
            || new.get("capacityInKB").and_then(Value::as_i64) != Some(after / 1024))
    {
        return Err(invalid(
            "Disk capacity fields must agree in whole kilobytes",
        ));
    }
    let mode_changed = new.pointer("/backing/diskMode") != old.raw.pointer("/backing/diskMode");
    let sharing_changed = new.pointer("/backing/sharing") != old.raw.pointer("/backing/sharing");
    let node_changed = new.get("controllerKey") != old.raw.get("controllerKey")
        || new.get("unitNumber") != old.raw.get("unitNumber");
    let flat = new.pointer("/backing/_typeName").and_then(Value::as_str)
        == Some("VirtualDiskFlatVer2BackingInfo");
    if (after > before || mode_changed || sharing_changed) && !flat {
        return Err(invalid(
            "Capacity, mode and sharing edits require a flat VMDK backing",
        ));
    }
    if (mode_changed || sharing_changed || node_changed) && current.power_state != "poweredOff" {
        return Err(invalid(
            "Power off the VM before changing disk mode, sharing or device node",
        ));
    }
    if mode_changed
        && !matches!(
            new.pointer("/backing/diskMode").and_then(Value::as_str),
            Some("persistent" | "independent_persistent" | "independent_nonpersistent")
        )
    {
        return Err(invalid("Unsupported disk mode"));
    }
    let sharing = new
        .pointer("/backing/sharing")
        .and_then(Value::as_str)
        .unwrap_or("sharingNone");
    if sharing_changed && !matches!(sharing, "sharingNone" | "sharingMultiWriter") {
        return Err(invalid("Unsupported disk sharing mode"));
    }
    if sharing_changed
        && sharing == "sharingMultiWriter"
        && (new
            .pointer("/backing/thinProvisioned")
            .and_then(Value::as_bool)
            != Some(false)
            || new
                .pointer("/backing/eagerlyScrub")
                .and_then(Value::as_bool)
                != Some(true))
    {
        return Err(invalid("Multi-writer requires an eager-zeroed thick disk"));
    }
    if after > before
        && (sharing != "sharingNone"
            || new
                .pointer("/backing/parent")
                .is_some_and(|parent| !parent.is_null())
            || new
                .get("nativeUnmanagedLinkedClone")
                .and_then(Value::as_bool)
                == Some(true))
    {
        return Err(invalid(
            "Expand an unshared base disk without snapshots or linked-clone backing",
        ));
    }
    Ok(())
}
