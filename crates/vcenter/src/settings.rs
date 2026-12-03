//! VM configuration through the Virtual Infrastructure JSON API.
//!
//! VI JSON has its own session, separate from the vCenter `/api` session.
//! Device values retain their polymorphic fields so callers can clone an
//! existing device and change only the backing or connectable policy.

use super::{VCenterClient, VcError};
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Bytes;
use hyper::header::HeaderValue;
use hyper::{Method, Request, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fmt;
use std::time::{Duration, Instant};

pub mod disk;

const VI_PREFIX: &str = "/sdk/vim25/8.0.1.0";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VmDevice {
    pub key: i64,
    pub type_name: String,
    pub label: Option<String>,
    pub raw: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VmSettings {
    pub name: String,
    pub guest_id: String,
    pub change_version: String,
    pub cpu_count: i64,
    pub cores_per_socket: Option<i64>,
    pub memory_mb: i64,
    pub power_state: String,
    pub cpu_hot_add_enabled: bool,
    pub memory_hot_add_enabled: bool,
    pub tools_sync_time_with_host: Option<bool>,
    pub devices: Vec<VmDevice>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VmSettingsChange {
    pub change_version: String,
    pub name: Option<String>,
    pub guest_id: Option<String>,
    pub num_cpus: Option<i64>,
    pub num_cores_per_socket: Option<i64>,
    pub memory_mb: Option<i64>,
    pub cpu_hot_add_enabled: Option<bool>,
    pub memory_hot_add_enabled: Option<bool>,
    pub tools_sync_time_with_host: Option<bool>,
    pub device_changes: Vec<DeviceChange>,
    #[serde(default)]
    pub disk_policies: std::collections::BTreeMap<i64, String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DeviceOperation {
    Add,
    Edit,
    Remove,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceChange {
    pub operation: DeviceOperation,
    pub device: Value,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DeviceTargets {
    /// Host USB candidates. `physicalPath` can form the `path:<physicalPath>`
    /// autoconnect pattern in `VirtualUSBUSBBackingInfo.deviceName`.
    pub usb: Vec<Value>,
    /// Host optical drives. `name` is used as the physical CD-ROM backing
    /// `deviceName` with `VirtualCdromAtapiBackingInfo` or passthrough backing.
    pub cdrom: Vec<Value>,
    pub network: Vec<Value>,
    pub distributed_virtual_portgroup: Vec<Value>,
    pub datastore: Vec<Value>,
    pub guest_os: Vec<GuestOsChoice>,
    #[serde(default)]
    pub disk_max_bytes: Option<i64>,
    #[serde(default)]
    pub disks: disk::DiskOptions,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GuestOsChoice {
    pub id: String,
    #[serde(rename = "fullName")]
    pub full_name: String,
}

/// A one-time credential for the native WebSocket remote-device protocol.
#[derive(Clone, Serialize, Deserialize)]
pub struct RemoteDeviceTicket {
    pub ticket: String,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(rename = "sslThumbprint", default)]
    pub ssl_thumbprint: Option<String>,
    #[serde(rename = "sslCertificate", default)]
    pub ssl_certificate: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
}

impl fmt::Debug for RemoteDeviceTicket {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RemoteDeviceTicket")
            .field("ticket", &"[redacted]")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("ssl_thumbprint", &self.ssl_thumbprint)
            .field(
                "ssl_certificate",
                &self.ssl_certificate.as_ref().map(|_| "[redacted]"),
            )
            .field("url", &self.url.as_ref().map(|_| "[redacted]"))
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IsoFile {
    /// Complete datastore path suitable for VirtualCdromIsoBackingInfo.fileName.
    pub path: String,
    pub size: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmQuestionChoice {
    pub key: String,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmQuestion {
    pub id: String,
    pub text: String,
    pub choices: Vec<VmQuestionChoice>,
    pub message_id: Option<String>,
}

#[derive(Debug)]
pub enum VmTaskState {
    Queued,
    Running,
    Success,
    Error(VcError),
}

fn safe_task_error(info: &Value) -> VcError {
    let error = info.get("error");
    let fault = error.and_then(|value| value.get("fault")).or(error);
    let kind = fault
        .and_then(|value| value.get("_typeName"))
        .and_then(Value::as_str)
        .filter(|kind| {
            !kind.is_empty()
                && kind.len() <= 64
                && kind
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        });
    let message = error
        .and_then(|value| value.get("localizedMessage"))
        .and_then(Value::as_str)
        .or_else(|| {
            fault
                .and_then(|value| value.pointer("/faultMessage/0/message"))
                .and_then(Value::as_str)
        });
    let body = if kind == Some("GenericVmConfigFault") {
        message
            .and_then(|message| {
                message.strip_prefix("Connection control operation failed for disk ")
            })
            .map(|node| node.trim_end_matches('.').trim())
            .map(|node| {
                node.strip_prefix('\'')
                    .and_then(|node| node.strip_suffix('\''))
                    .unwrap_or(node)
            })
            .filter(|node| {
                !node.is_empty()
                    && node.len() <= 32
                    && node
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b":._-".contains(&byte))
            })
            .map(|node| format!("CD/DVD connection control failed for disk {node}"))
            .unwrap_or_else(|| "VM configuration failed (GenericVmConfigFault)".into())
    } else {
        kind.map(|kind| format!("VI task failed ({kind})"))
            .unwrap_or_else(|| "VI task failed".into())
    };
    VcError::Api { status: 409, body }
}

fn sensitive_vm_text(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    ["://", "ticket", "password", "bearer"]
        .iter()
        .any(|marker| lower.contains(marker))
}

fn parse_question(value: &Value) -> Result<Option<VmQuestion>, VcError> {
    let Some(question) = value.get("question").filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    let id = question
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty() && id.len() <= 256 && !id.chars().any(char::is_control))
        .ok_or_else(|| invalid("invalid VM question ID"))?;
    let text = question
        .get("text")
        .and_then(Value::as_str)
        .filter(|text| {
            !text.is_empty()
                && text.len() <= 4096
                && !text
                    .chars()
                    .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
        })
        .ok_or_else(|| invalid("invalid VM question text"))?;
    let normalized_text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized_text.is_empty() {
        return Err(invalid("invalid VM question text"));
    }
    let text = normalized_text.as_str();
    let choices = question
        .pointer("/choice/choiceInfo")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("invalid VM question choices"))?;
    let text = if sensitive_vm_text(text) {
        "The virtual machine needs an answer before this task can continue."
    } else {
        text
    };
    let choices: Vec<_> = choices
        .iter()
        .filter_map(|choice| {
            let key = choice.get("key")?.as_str()?;
            let label = choice.get("label")?.as_str()?;
            (key.len() <= 256
                && !key.is_empty()
                && !key.chars().any(char::is_control)
                && label.len() <= 256
                && !label.is_empty()
                && !label.chars().any(char::is_control))
            .then(|| VmQuestionChoice {
                key: key.into(),
                label: if sensitive_vm_text(label) {
                    "Choice".into()
                } else {
                    label.into()
                },
            })
        })
        .collect();
    if choices.is_empty()
        || choices.len()
            != question
                .pointer("/choice/choiceInfo")
                .and_then(Value::as_array)
                .map_or(0, Vec::len)
    {
        return Err(invalid("invalid VM question choices"));
    }
    let message_id = question
        .pointer("/message/0/id")
        .and_then(Value::as_str)
        .filter(|id| {
            id.len() <= 128
                && id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
        })
        .map(str::to_owned);
    Ok(Some(VmQuestion {
        id: id.into(),
        text: text.into(),
        choices,
        message_id,
    }))
}

fn invalid(message: &str) -> VcError {
    VcError::Body(message.into())
}

fn segment(id: &str) -> Result<String, VcError> {
    if id.is_empty() || id.chars().any(char::is_control) {
        return Err(invalid("invalid managed object ID"));
    }
    Ok(id
        .bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'[' | b']' => {
                (byte as char).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect())
}

fn object_ref(value: &Value, expected: &str) -> Result<String, VcError> {
    let kind = value.get("type").and_then(Value::as_str);
    let id = value.get("value").and_then(Value::as_str);
    if kind != Some(expected) {
        return Err(invalid("unexpected managed object type"));
    }
    id.filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| invalid("missing managed object ID"))
}

fn required_str<'a>(value: &'a Value, field: &str) -> Result<&'a str, VcError> {
    value
        .get(field)
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("required VM configuration field missing"))
}

fn required_i64(value: &Value, field: &str) -> Result<i64, VcError> {
    value
        .get(field)
        .and_then(Value::as_i64)
        .ok_or_else(|| invalid("required VM configuration field missing"))
}

fn array_field(value: &Value, field: &str) -> Vec<Value> {
    value
        .get(field)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn iso_files(result: &Value, datastore_name: &str) -> Result<Vec<IsoFile>, VcError> {
    let folders: Vec<&Value> = match result {
        Value::Array(items) => items.iter().collect(),
        Value::Object(_)
            if result.get("_typeName").and_then(Value::as_str)
                == Some("ArrayOfHostDatastoreBrowserSearchResults") =>
        {
            result
                .get("_value")
                .and_then(Value::as_array)
                .ok_or_else(|| invalid("invalid datastore browser result"))?
                .iter()
                .collect()
        }
        Value::Object(_) if result.get("folderPath").is_some() || result.get("file").is_some() => {
            vec![result]
        }
        _ => return Err(invalid("invalid datastore browser result")),
    };
    let mut files = Vec::new();
    for folder in folders {
        let folder_path = folder
            .get("folderPath")
            .and_then(Value::as_str)
            .unwrap_or("");
        let prefix = if folder_path.starts_with('[') {
            folder_path.to_owned()
        } else {
            format!("[{datastore_name}] {folder_path}")
        };
        for file in array_field(folder, "file") {
            let name = required_str(&file, "path")?;
            if file.get("_typeName").and_then(Value::as_str) != Some("IsoImageFileInfo")
                || !name.to_ascii_lowercase().ends_with(".iso")
            {
                continue;
            }
            let separator = if prefix.ends_with(' ') || prefix.ends_with('/') {
                ""
            } else {
                "/"
            };
            files.push(IsoFile {
                path: format!("{prefix}{separator}{name}"),
                size: file.get("fileSize").and_then(Value::as_i64),
            });
        }
    }
    Ok(files)
}

fn parse_settings(config: &Value, runtime: &Value) -> Result<VmSettings, VcError> {
    let hardware = config
        .get("hardware")
        .ok_or_else(|| invalid("VM hardware configuration missing"))?;
    let devices = array_field(hardware, "device")
        .into_iter()
        .map(|raw| {
            Ok(VmDevice {
                key: required_i64(&raw, "key")?,
                type_name: required_str(&raw, "_typeName")?.to_owned(),
                label: raw
                    .pointer("/deviceInfo/label")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                raw,
            })
        })
        .collect::<Result<Vec<_>, VcError>>()?;
    Ok(VmSettings {
        name: required_str(config, "name")?.to_owned(),
        guest_id: required_str(config, "guestId")?.to_owned(),
        change_version: required_str(config, "changeVersion")?.to_owned(),
        cpu_count: required_i64(hardware, "numCPU")?,
        cores_per_socket: hardware.get("numCoresPerSocket").and_then(Value::as_i64),
        memory_mb: required_i64(hardware, "memoryMB")?,
        power_state: required_str(runtime, "powerState")?.to_owned(),
        cpu_hot_add_enabled: config
            .get("cpuHotAddEnabled")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        memory_hot_add_enabled: config
            .get("memoryHotAddEnabled")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        tools_sync_time_with_host: config
            .pointer("/tools/syncTimeWithHost")
            .and_then(Value::as_bool),
        devices,
    })
}

fn build_spec(change: &VmSettingsChange, current: &VmSettings) -> Result<Value, VcError> {
    if change.change_version.is_empty() || change.change_version != current.change_version {
        return Err(invalid(
            "VM configuration changed; reload settings before applying",
        ));
    }
    if change.num_cpus.is_some_and(|v| v < 1)
        || change.num_cores_per_socket.is_some_and(|v| v < 1)
        || change.memory_mb.is_some_and(|v| v < 1)
    {
        return Err(invalid("CPU and memory values must be positive"));
    }
    let mut spec = json!({
        "_typeName": "VirtualMachineConfigSpec",
        "changeVersion": change.change_version,
    });
    let map = spec.as_object_mut().expect("JSON object");
    for (key, value) in [
        ("name", change.name.as_ref().map(|s| json!(s))),
        ("guestId", change.guest_id.as_ref().map(|s| json!(s))),
        ("numCPUs", change.num_cpus.map(|v| json!(v))),
        (
            "numCoresPerSocket",
            change.num_cores_per_socket.map(|v| json!(v)),
        ),
        ("memoryMB", change.memory_mb.map(|v| json!(v))),
        (
            "cpuHotAddEnabled",
            change.cpu_hot_add_enabled.map(|v| json!(v)),
        ),
        (
            "memoryHotAddEnabled",
            change.memory_hot_add_enabled.map(|v| json!(v)),
        ),
    ] {
        if let Some(value) = value {
            map.insert(key.to_owned(), value);
        }
    }
    if let Some(sync) = change.tools_sync_time_with_host {
        map.insert(
            "tools".into(),
            json!({"_typeName":"ToolsConfigInfo","syncTimeWithHost":sync}),
        );
    }
    let mut changes = change.device_changes.clone();
    for key in change.disk_policies.keys() {
        let disk = current
            .devices
            .iter()
            .find(|device| device.key == *key && device.type_name == "VirtualDisk")
            .ok_or_else(|| invalid("Storage policy must refer to an existing disk"))?;
        if !changes
            .iter()
            .any(|item| item.device.get("key").and_then(Value::as_i64) == Some(*key))
        {
            changes.push(DeviceChange {
                operation: DeviceOperation::Edit,
                device: disk.raw.clone(),
            });
        }
    }
    let mut effective = current.devices.clone();
    let mut seen = std::collections::BTreeSet::new();
    let mut device_changes = Vec::new();
    for item in &changes {
        let kind = required_str(&item.device, "_typeName")?;
        if kind.contains("VirtualDisk") {
            disk::validate_edit(item, current)?;
        }
        let key = required_i64(&item.device, "key")?;
        if !seen.insert(key) {
            return Err(invalid("A device may be changed only once per task"));
        }
        if !matches!(item.operation, DeviceOperation::Add)
            && !current
                .devices
                .iter()
                .any(|device| device.key == key && device.type_name == kind)
        {
            return Err(invalid("device is no longer in VM configuration"));
        }
        let mut entry = json!({
            "_typeName": "VirtualDeviceConfigSpec",
            "operation": item.operation,
            "device": item.device,
        });
        if let Some(policy) = change.disk_policies.get(&key) {
            entry["profile"] = if policy.is_empty() {
                json!([{"_typeName":"VirtualMachineDefaultProfileSpec"}])
            } else {
                json!([{"_typeName":"VirtualMachineDefinedProfileSpec","profileId":policy}])
            };
        }
        match item.operation {
            DeviceOperation::Remove => effective.retain(|device| device.key != key),
            DeviceOperation::Edit => {
                if let Some(device) = effective.iter_mut().find(|device| device.key == key) {
                    device.raw = item.device.clone();
                }
            }
            DeviceOperation::Add => effective.push(VmDevice {
                key,
                type_name: kind.into(),
                label: None,
                raw: item.device.clone(),
            }),
        }
        device_changes.push(entry);
    }
    for item in &changes {
        if item.device.get("_typeName").and_then(Value::as_str) != Some("VirtualDisk") {
            continue;
        }
        let key = required_i64(&item.device, "key")?;
        let old = current
            .devices
            .iter()
            .find(|device| device.key == key)
            .expect("validated disk");
        if item.device.get("controllerKey") != old.raw.get("controllerKey")
            || item.device.get("unitNumber") != old.raw.get("unitNumber")
        {
            let controller = required_i64(&item.device, "controllerKey")?;
            let unit = required_i64(&item.device, "unitNumber")?;
            if !disk::slot_available(&effective, key, controller, unit) {
                return Err(invalid(
                    "Choose an available slot on an existing disk controller",
                ));
            }
        }
    }
    if !device_changes.is_empty() {
        map.insert("deviceChange".into(), json!(device_changes));
    }
    Ok(spec)
}

impl VCenterClient {
    async fn vi_send(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
        session: Option<&str>,
    ) -> Result<(StatusCode, Option<String>, Value), VcError> {
        let url = self.api_url(path)?;
        let mut request = Request::builder().method(method).uri(url.as_str());
        let headers = request.headers_mut().expect("headers available");
        headers.insert("accept", HeaderValue::from_static("application/json"));
        headers.insert("content-type", HeaderValue::from_static("application/json"));
        if let Some(token) = session {
            let mut token =
                HeaderValue::from_str(token).map_err(|_| invalid("invalid VI session token"))?;
            token.set_sensitive(true);
            headers.insert("vmware-api-session-id", token);
        }
        let request = request
            .body(Full::new(Bytes::from(
                body.map(|v| v.to_string()).unwrap_or_default(),
            )))
            .map_err(|_| invalid("invalid VI request"))?;
        let response = tokio::time::timeout(Duration::from_secs(30), self.http.request(request))
            .await
            .map_err(|_| VcError::Request("VI request timed out after 30 seconds".into()))?
            .map_err(|e| {
                if let Some(fp) = mks::tls::unverified_thumbprint(&e) {
                    VcError::UnverifiedCert(fp)
                } else {
                    VcError::Request("VI transport request failed".into())
                }
            })?;
        let status = response.status();
        let token = response
            .headers()
            .get("vmware-api-session-id")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let bytes = Limited::new(response.into_body(), 16 * 1024 * 1024)
            .collect()
            .await
            .map_err(|_| VcError::Request("VI response could not be read".into()))?
            .to_bytes();
        if !status.is_success() {
            return Err(crate::api_error(status, &bytes));
        }
        let value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).map_err(|_| invalid("invalid VI JSON response"))?
        };
        Ok((status, token, value))
    }

    async fn vi_login(&mut self) -> Result<(), VcError> {
        let (_, _, content) = self
            .vi_send(
                Method::GET,
                &format!("{VI_PREFIX}/ServiceInstance/ServiceInstance/content"),
                None,
                None,
            )
            .await?;
        let manager = object_ref(
            content
                .get("sessionManager")
                .ok_or_else(|| invalid("VI session manager missing"))?,
            "SessionManager",
        )?;
        let body = json!({"userName":self.username,"password":self.password});
        let (_, token, _) = self
            .vi_send(
                Method::POST,
                &format!("{VI_PREFIX}/SessionManager/{}/Login", segment(&manager)?),
                Some(body),
                None,
            )
            .await?;
        self.vi_session_id = Some(
            token
                .filter(|v| !v.is_empty())
                .ok_or_else(|| invalid("VI login did not return a session header"))?,
        );
        self.vi_session_manager = Some(manager);
        Ok(())
    }

    /// End the VI JSON session, independently of the REST session.
    pub async fn logout_vi(&mut self) {
        let session = self.vi_session_id.take();
        let manager = self.vi_session_manager.take();
        if let (Some(session), Some(manager)) = (session, manager) {
            if let Ok(manager) = segment(&manager) {
                let _ = self
                    .vi_send(
                        Method::POST,
                        &format!("{VI_PREFIX}/SessionManager/{manager}/Logout"),
                        None,
                        Some(&session),
                    )
                    .await;
            }
        }
    }

    async fn vi_json(
        &mut self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, VcError> {
        if self.vi_session_id.is_none() {
            self.vi_login().await?;
        }
        let session = self.vi_session_id.as_deref();
        match self
            .vi_send(method.clone(), path, body.clone(), session)
            .await
        {
            Err(error) if error.is_authentication_error() => {
                self.vi_session_id = None;
                self.vi_login().await?;
                let result = self
                    .vi_send(method, path, body, self.vi_session_id.as_deref())
                    .await;
                if result.as_ref().is_err_and(VcError::is_authentication_error) {
                    self.vi_session_id = None;
                }
                Ok(result?.2)
            }
            result => Ok(result?.2),
        }
    }

    /// Read the VM configuration and runtime through VI JSON.
    pub async fn load_vm_settings(&mut self, vm: &str) -> Result<VmSettings, VcError> {
        let vm = segment(vm)?;
        let config = self
            .vi_json(
                Method::GET,
                &format!("{VI_PREFIX}/VirtualMachine/{vm}/config"),
                None,
            )
            .await?;
        let runtime = self
            .vi_json(
                Method::GET,
                &format!("{VI_PREFIX}/VirtualMachine/{vm}/runtime"),
                None,
            )
            .await?;
        parse_settings(&config, &runtime)
    }

    /// Discover physical host USB and CD-ROM devices and eligible backings.
    pub async fn config_targets(&mut self, vm: &str) -> Result<DeviceTargets, VcError> {
        let vm = segment(vm)?;
        let browser = self
            .vi_json(
                Method::GET,
                &format!("{VI_PREFIX}/VirtualMachine/{vm}/environmentBrowser"),
                None,
            )
            .await?;
        let id = object_ref(&browser, "EnvironmentBrowser")?;
        let target = self
            .vi_json(
                Method::POST,
                &format!(
                    "{VI_PREFIX}/EnvironmentBrowser/{}/QueryConfigTarget",
                    segment(&id)?
                ),
                Some(json!({})),
            )
            .await?;
        if !target.is_object() {
            return Err(invalid("VM device targets unavailable"));
        }
        // A VM-owned EnvironmentBrowser must receive neither key nor host.
        let option = self
            .vi_json(
                Method::POST,
                &format!(
                    "{VI_PREFIX}/EnvironmentBrowser/{}/QueryConfigOption",
                    segment(&id)?
                ),
                Some(json!({})),
            )
            .await?;
        let choices = option
            .get("guestOSDescriptor")
            .ok_or_else(|| invalid("guest OS choices unavailable"))?;
        let guest_os: Vec<GuestOsChoice> = serde_json::from_value(choices.clone())
            .map_err(|_| invalid("invalid guest OS choices"))?;
        Ok(DeviceTargets {
            usb: array_field(&target, "usb"),
            cdrom: array_field(&target, "cdRom"),
            network: array_field(&target, "network"),
            distributed_virtual_portgroup: array_field(&target, "distributedVirtualPortgroup"),
            datastore: array_field(&target, "datastore"),
            guest_os,
            disk_max_bytes: array_field(&option["hardwareOptions"], "virtualDeviceOption")
                .iter()
                .find(|device| {
                    device.get("_typeName").and_then(Value::as_str) == Some("VirtualDiskOption")
                })
                .and_then(|device| device.pointer("/capacityInKB/max"))
                .and_then(Value::as_i64)
                .and_then(|value| value.checked_mul(1024)),
            disks: disk::DiskOptions::default(),
        })
    }

    pub async fn disk_options(&mut self, vm: &str) -> Result<disk::DiskOptions, VcError> {
        let snapshot = self
            .vi_json(
                Method::GET,
                &format!("{VI_PREFIX}/VirtualMachine/{}/snapshot", segment(vm)?),
                None,
            )
            .await?;
        let mut options = disk::DiskOptions {
            has_snapshots: !snapshot.is_null(),
            ..Default::default()
        };
        let policies: Result<_, VcError> = async {
            self.ensure_session().await?;
            let value = self
                .send_json(Method::GET, "/api/vcenter/storage/policies", None)
                .await?;
            let mut policies: Vec<disk::StoragePolicy> = serde_json::from_value(value)
                .map_err(|_| invalid("Storage-policy list is unavailable"))?;
            let vm_id = segment(vm)?;
            let value = self
                .send_json(
                    Method::GET,
                    &format!("/api/vcenter/vm/{vm_id}/storage/policy"),
                    None,
                )
                .await?;
            let associations = value
                .get("disks")
                .and_then(Value::as_object)
                .ok_or_else(|| invalid("Disk storage-policy assignments are unavailable"))?;
            let current = associations
                .iter()
                .map(|(key, value)| {
                    let key = key
                        .parse::<i64>()
                        .map_err(|_| invalid("Invalid disk storage-policy assignment"))?;
                    let policy = value
                        .as_str()
                        .ok_or_else(|| invalid("Invalid disk storage-policy identifier"))?
                        .to_string();
                    Ok((key, policy))
                })
                .collect::<Result<std::collections::BTreeMap<_, _>, VcError>>()?;
            let settings = self.load_vm_settings(vm).await?;
            let datastores: std::collections::BTreeSet<_> = settings
                .devices
                .iter()
                .filter(|device| device.type_name == "VirtualDisk")
                .filter_map(|device| {
                    device
                        .raw
                        .pointer("/backing/datastore/value")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .collect();
            if !datastores.is_empty() {
                for policy in &mut policies {
                    let value = self
                        .send_json(
                            Method::POST,
                            &format!(
                                "/api/vcenter/storage/policies/{}?action=check-compatibility",
                                segment(&policy.policy)?
                            ),
                            Some(json!({"datastores":datastores})),
                        )
                        .await?;
                    policy.compatible_datastores = array_field(&value, "compatible_datastores")
                        .iter()
                        .filter_map(|item| {
                            item.get("datastore")
                                .and_then(Value::as_str)
                                .map(str::to_string)
                        })
                        .collect();
                }
            }
            policies.sort_by(|a, b| a.name.cmp(&b.name));
            Ok((policies, current))
        }
        .await;
        match policies {
            Ok((policies, current)) => {
                options.policies = policies;
                options.current_policies = current;
            }
            Err(error) => options.policy_error = Some(error.to_string()),
        }
        Ok(options)
    }

    /// Acquire a one-time ticket for the native WebSocket remote-device protocol.
    pub async fn acquire_remote_device_ticket(
        &mut self,
        vm: &str,
    ) -> Result<RemoteDeviceTicket, VcError> {
        let vm = segment(vm)?;
        let value = self
            .vi_json(
                Method::POST,
                &format!("{VI_PREFIX}/VirtualMachine/{vm}/AcquireTicket"),
                Some(json!({"ticketType":"webRemoteDevice"})),
            )
            .await?;
        let ticket: RemoteDeviceTicket = serde_json::from_value(value)
            .map_err(|_| invalid("invalid remote-device ticket response"))?;
        if ticket.ticket.is_empty() {
            return Err(invalid("empty remote-device ticket"));
        }
        Ok(ticket)
    }

    /// Browse a datastore for ISO images using the VI JSON datastore browser.
    pub async fn list_iso_files(&mut self, datastore: &str) -> Result<Vec<IsoFile>, VcError> {
        let datastore = segment(datastore)?;
        let name = self
            .vi_json(
                Method::GET,
                &format!("{VI_PREFIX}/Datastore/{datastore}/name"),
                None,
            )
            .await?;
        let name = name
            .as_str()
            .filter(|name| {
                !name.is_empty()
                    && !name.contains(['[', ']'])
                    && !name.chars().any(char::is_control)
            })
            .ok_or_else(|| invalid("invalid datastore name"))?
            .to_owned();
        let browser = self
            .vi_json(
                Method::GET,
                &format!("{VI_PREFIX}/Datastore/{datastore}/browser"),
                None,
            )
            .await?;
        let browser = object_ref(&browser, "HostDatastoreBrowser")?;
        let task = self
            .vi_json(
                Method::POST,
                &format!(
                    "{VI_PREFIX}/HostDatastoreBrowser/{}/SearchDatastoreSubFolders_Task",
                    segment(&browser)?
                ),
                Some(json!({
                    "datastorePath": format!("[{name}]"),
                    "searchSpec": {
                        "_typeName":"HostDatastoreBrowserSearchSpec",
                        "query":[{"_typeName":"IsoImageFileQuery"}],
                        "details":{"_typeName":"FileQueryFlags","fileSize":true,"fileType":true},
                        "searchCaseInsensitive":true,
                        "matchPattern":["*.iso"]
                    }
                })),
            )
            .await?;
        let task = object_ref(&task, "Task")?;
        let info = self.wait_vi_task(&task).await?;
        iso_files(
            info.get("result")
                .ok_or_else(|| invalid("datastore browser result missing"))?,
            &name,
        )
    }

    async fn wait_vi_task(&mut self, task: &str) -> Result<Value, VcError> {
        let path = format!("{VI_PREFIX}/Task/{}/info", segment(task)?);
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            let info = self.vi_json(Method::GET, &path, None).await?;
            match info.get("state").and_then(Value::as_str) {
                Some("success") => return Ok(info),
                Some("error") => return Err(safe_task_error(&info)),
                Some("queued" | "running") => {}
                _ => return Err(invalid("invalid VI task state")),
            }
            if Instant::now() >= deadline {
                return Err(VcError::Request(
                    "VI task did not finish within 120 seconds".into(),
                ));
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }

    /// Start an atomic VM reconfiguration and return its Task MOR. The caller
    /// must retain ownership of this task until it reaches a terminal state.
    pub async fn start_reconfigure_vm(
        &mut self,
        vm: &str,
        change: &VmSettingsChange,
    ) -> Result<String, VcError> {
        let current = self.load_vm_settings(vm).await?;
        let spec = build_spec(change, &current)?;
        let disk_changes = spec
            .get("deviceChange")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|item| {
                item.pointer("/device/_typeName").and_then(Value::as_str) == Some("VirtualDisk")
            })
            .collect::<Vec<_>>();
        if !disk_changes.is_empty() {
            let snapshot = self
                .vi_json(
                    Method::GET,
                    &format!("{VI_PREFIX}/VirtualMachine/{}/snapshot", segment(vm)?),
                    None,
                )
                .await?;
            for item in disk_changes {
                let device = &item["device"];
                let old = current
                    .devices
                    .iter()
                    .find(|old| device.get("key").and_then(Value::as_i64) == Some(old.key))
                    .expect("validated disk");
                let snapshot_sensitive = disk::grows(&old.raw, device)
                    || old.raw.pointer("/backing/diskMode") != device.pointer("/backing/diskMode")
                    || old.raw.pointer("/backing/sharing") != device.pointer("/backing/sharing");
                if snapshot_sensitive && !snapshot.is_null() {
                    return Err(invalid(
                        "Consolidate VM snapshots before changing disk capacity, mode or sharing",
                    ));
                }
                if let Some(policy) = change
                    .disk_policies
                    .get(&old.key)
                    .filter(|policy| !policy.is_empty())
                {
                    let datastore = device
                        .pointer("/backing/datastore/value")
                        .and_then(Value::as_str)
                        .ok_or_else(|| {
                            invalid("Disk datastore is unavailable for storage-policy validation")
                        })?;
                    self.ensure_session().await?;
                    let compatible = self
                        .send_json(
                            Method::POST,
                            &format!(
                                "/api/vcenter/storage/policies/{}?action=check-compatibility",
                                segment(policy)?
                            ),
                            Some(json!({"datastores":[datastore]})),
                        )
                        .await?;
                    if !array_field(&compatible, "compatible_datastores")
                        .iter()
                        .any(|item| {
                            item.get("datastore").and_then(Value::as_str) == Some(datastore)
                        })
                    {
                        return Err(invalid(
                            "Storage policy is incompatible with this disk's datastore",
                        ));
                    }
                }
            }
        }
        let vm = segment(vm)?;
        let task = self
            .vi_json(
                Method::POST,
                &format!("{VI_PREFIX}/VirtualMachine/{vm}/ReconfigVM_Task"),
                Some(json!({"spec":spec})),
            )
            .await?;
        object_ref(&task, "Task")
    }

    pub async fn vm_task_state(&mut self, task: &str) -> Result<VmTaskState, VcError> {
        let task = segment(task)?;
        let info = self
            .vi_json(Method::GET, &format!("{VI_PREFIX}/Task/{task}/info"), None)
            .await?;
        match info.get("state").and_then(Value::as_str) {
            Some("queued") => Ok(VmTaskState::Queued),
            Some("running") => Ok(VmTaskState::Running),
            Some("success") => Ok(VmTaskState::Success),
            Some("error") => Ok(VmTaskState::Error(safe_task_error(&info))),
            _ => Err(invalid("invalid VI task state")),
        }
    }

    pub async fn vm_question(&mut self, vm: &str) -> Result<Option<VmQuestion>, VcError> {
        let vm = segment(vm)?;
        let runtime = self
            .vi_json(
                Method::GET,
                &format!("{VI_PREFIX}/VirtualMachine/{vm}/runtime"),
                None,
            )
            .await?;
        parse_question(&runtime)
    }

    pub async fn answer_vm_question(
        &mut self,
        vm: &str,
        question_id: &str,
        answer_choice: &str,
    ) -> Result<(), VcError> {
        if question_id.is_empty()
            || answer_choice.is_empty()
            || question_id.len() > 256
            || answer_choice.len() > 256
            || question_id.chars().any(char::is_control)
            || answer_choice.chars().any(char::is_control)
        {
            return Err(invalid("invalid VM question answer"));
        }
        let vm = segment(vm)?;
        self.vi_json(
            Method::POST,
            &format!("{VI_PREFIX}/VirtualMachine/{vm}/AnswerVM"),
            Some(json!({"questionId":question_id,"answerChoice":answer_choice})),
        )
        .await?;
        Ok(())
    }

    /// Apply one atomic configuration spec and wait for the vSphere Task result.
    pub async fn reconfigure_vm(
        &mut self,
        vm: &str,
        change: &VmSettingsChange,
    ) -> Result<(), VcError> {
        let task = self.start_reconfigure_vm(vm, change).await?;
        loop {
            match self.vm_task_state(&task).await? {
                VmTaskState::Queued | VmTaskState::Running => {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
                VmTaskState::Success => return Ok(()),
                VmTaskState::Error(error) => return Err(error),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mks::tls::TlsPolicy;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use url::Url;

    fn fixture_config() -> Value {
        json!({
            "name":"Example", "guestId":"otherGuest64", "changeVersion":"version-1",
            "cpuHotAddEnabled":true, "memoryHotAddEnabled":false,
            "tools":{"syncTimeWithHost":true},
            "hardware":{"numCPU":4,"numCoresPerSocket":2,"memoryMB":8192,"device":[
                {"_typeName":"VirtualCdrom","key":3000,"deviceInfo":{"label":"CD/DVD drive 1"},"backing":{"_typeName":"VirtualCdromIsoBackingInfo","fileName":"[store] boot.iso"},"connectable":{"startConnected":false},"futureField":"preserved"},
                {"_typeName":"VirtualDisk","key":2000,"capacityInKB":1048576}
            ]}
        })
    }

    async fn read_request(socket: &mut tokio::net::TcpStream) -> String {
        let mut data = Vec::new();
        loop {
            let mut buf = [0; 4096];
            let n = socket.read(&mut buf).await.unwrap();
            assert!(n > 0);
            data.extend_from_slice(&buf[..n]);
            if let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                let header = String::from_utf8_lossy(&data[..end]);
                let len = header
                    .lines()
                    .find_map(|line| {
                        line.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .and_then(|value| value.trim().parse::<usize>().ok())
                    })
                    .unwrap_or(0);
                if data.len() >= end + 4 + len {
                    return String::from_utf8(data).unwrap();
                }
            }
        }
    }

    async fn fixture_server(
        responses: Vec<(u16, Value, bool)>,
    ) -> (VCenterClient, tokio::task::JoinHandle<Vec<String>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        let task = tokio::spawn(async move {
            let mut requests = Vec::new();
            for (status, body, session_header) in responses {
                let (mut socket, _) =
                    tokio::time::timeout(Duration::from_secs(2), listener.accept())
                        .await
                        .expect("fixture expected another HTTP request")
                        .unwrap();
                requests.push(read_request(&mut socket).await);
                let body = body.to_string();
                let header = if session_header {
                    "vmware-api-session-id: vi-fixture-token\r\n"
                } else {
                    ""
                };
                let response = format!("HTTP/1.1 {status} Fixture\r\nContent-Type: application/json\r\n{header}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                socket.write_all(response.as_bytes()).await.unwrap();
            }
            requests
        });
        (
            VCenterClient::new(
                base,
                TlsPolicy::System,
                "fixture-user".into(),
                "fixture-password".into(),
            ),
            task,
        )
    }

    fn login_responses() -> Vec<(u16, Value, bool)> {
        vec![
            (
                200,
                json!({"sessionManager":{"type":"SessionManager","value":"SessionManager"}}),
                false,
            ),
            (200, json!({"key":"body-token-must-not-be-used"}), true),
        ]
    }

    #[tokio::test]
    async fn vi_login_is_separate_and_settings_keep_device_fields() {
        let mut responses = login_responses();
        responses.push((200, fixture_config(), false));
        responses.push((200, json!({"powerState":"poweredOff"}), false));
        responses.push((
            200,
            json!({"type":"EnvironmentBrowser","value":"browser/one"}),
            false,
        ));
        responses.push((200, json!({"usb":[{"name":"USB stick","physicalPath":"1/2"}],"cdRom":[{"name":"vmhba0:C0:T0:L0"}],"network":[],"datastore":[]}), false));
        responses.push((200, json!({"guestOSDescriptor":[
            {"_typeName":"GuestOsDescriptor","id":"otherGuest64","fullName":"Other 64-bit"},
            {"_typeName":"GuestOsDescriptor","id":"ubuntu64Guest","fullName":"Ubuntu Linux 64-bit"}
        ]}), false));
        let (mut client, server) = fixture_server(responses).await;
        let settings = client.load_vm_settings("vm/1?x").await.unwrap();
        assert_eq!(settings.cpu_count, 4);
        assert_eq!(settings.cores_per_socket, Some(2));
        assert_eq!(settings.memory_mb, 8192);
        assert_eq!(settings.devices[0].raw["futureField"], "preserved");
        assert_eq!(settings.tools_sync_time_with_host, Some(true));
        let targets = client.config_targets("vm/1?x").await.unwrap();
        assert_eq!(targets.usb.len(), 1);
        assert_eq!(targets.guest_os.len(), 2);
        assert_eq!(targets.guest_os[1].id, "ubuntu64Guest");
        assert_eq!(targets.guest_os[1].full_name, "Ubuntu Linux 64-bit");
        let requests = server.await.unwrap();
        assert!(requests[0]
            .starts_with("GET /sdk/vim25/8.0.1.0/ServiceInstance/ServiceInstance/content "));
        assert!(
            requests[1].starts_with("POST /sdk/vim25/8.0.1.0/SessionManager/SessionManager/Login ")
        );
        assert!(requests[1].contains("fixture-password"));
        assert!(!requests[2].contains("fixture-password"));
        assert!(requests[2].contains("vmware-api-session-id: vi-fixture-token"));
        assert!(!requests[2].contains("body-token-must-not-be-used"));
        assert!(requests[2].starts_with("GET /sdk/vim25/8.0.1.0/VirtualMachine/vm%2F1%3Fx/config "));
        assert!(requests[5].starts_with(
            "POST /sdk/vim25/8.0.1.0/EnvironmentBrowser/browser%2Fone/QueryConfigTarget "
        ));
        assert!(requests[6].starts_with(
            "POST /sdk/vim25/8.0.1.0/EnvironmentBrowser/browser%2Fone/QueryConfigOption "
        ));
        assert!(requests[6].ends_with("{}"));
        assert!(!requests
            .iter()
            .any(|request| request.contains("/api/session")));
    }

    #[tokio::test]
    async fn vi_typed_403_reauthenticates_once_and_replays_settings_read() {
        let mut responses = login_responses();
        responses.push((403, json!({"_typeName":"NotAuthenticated"}), false));
        responses.extend(login_responses());
        responses.push((200, fixture_config(), false));
        responses.push((200, json!({"powerState":"poweredOn"}), false));
        let (mut client, server) = fixture_server(responses).await;
        let settings = client.load_vm_settings("vm-1").await.unwrap();
        assert_eq!(settings.power_state, "poweredOn");
        let requests = server.await.unwrap();
        assert_eq!(requests.len(), 7);
        assert!(requests[2].starts_with("GET /sdk/vim25/8.0.1.0/VirtualMachine/vm-1/config "));
        assert!(requests[3]
            .starts_with("GET /sdk/vim25/8.0.1.0/ServiceInstance/ServiceInstance/content "));
        assert!(requests[5].starts_with("GET /sdk/vim25/8.0.1.0/VirtualMachine/vm-1/config "));
    }

    #[tokio::test]
    async fn vi_typed_403_rejection_stops_after_one_replay_and_redacts_fault() {
        let fault = json!({"_typeName":"NotAuthenticated","faultMessage":[{"message":"private-ticket-value"}]});
        let mut responses = login_responses();
        responses.push((403, fault.clone(), false));
        responses.extend(login_responses());
        responses.push((403, fault, false));
        let (mut client, server) = fixture_server(responses).await;
        let error = client.load_vm_settings("vm-1").await.unwrap_err();
        assert!(matches!(error, VcError::Api { status: 403, .. }));
        assert!(error.is_authentication_error());
        assert!(!error.to_string().contains("private-ticket-value"));
        assert!(client.vi_session_id.is_none());
        assert_eq!(server.await.unwrap().len(), 6);
    }

    #[tokio::test]
    async fn vi_permission_403_and_login_rejection_have_distinct_categories() {
        let mut responses = login_responses();
        responses.push((
            403,
            json!({"_typeName":"NoPermission","faultMessage":[{"message":"private-ticket-value"}]}),
            false,
        ));
        let (mut client, server) = fixture_server(responses).await;
        let error = client.load_vm_settings("vm-1").await.unwrap_err();
        assert!(matches!(error, VcError::Api { status: 403, .. }));
        assert!(!error.is_authentication_error());
        assert!(!error.to_string().contains("private-ticket-value"));
        assert!(client.vi_session_id.is_some());
        assert_eq!(server.await.unwrap().len(), 3);

        let responses = vec![
            (
                200,
                json!({"sessionManager":{"type":"SessionManager","value":"SessionManager"}}),
                false,
            ),
            (
                403,
                json!({"_typeName":"NotAuthenticated","faultMessage":[{"message":"private-password-value"}]}),
                false,
            ),
        ];
        let (mut client, server) = fixture_server(responses).await;
        let error = client.load_vm_settings("vm-1").await.unwrap_err();
        assert!(error.is_authentication_error());
        assert!(!error.to_string().contains("private-password-value"));
        assert_eq!(server.await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn reconfigure_waits_for_success_and_preserves_device_fields() {
        let mut responses = login_responses();
        responses.push((200, fixture_config(), false));
        responses.push((200, json!({"powerState":"poweredOff"}), false));
        responses.push((200, json!({"type":"Task","value":"task/1"}), false));
        responses.push((200, json!({"state":"success"}), false));
        let (mut client, server) = fixture_server(responses).await;
        let mut cdrom = fixture_config()["hardware"]["device"][0].clone();
        cdrom["connectable"]["startConnected"] = json!(true);
        let change = VmSettingsChange {
            change_version: "version-1".into(),
            name: Some("Renamed".into()),
            num_cpus: Some(6),
            device_changes: vec![DeviceChange {
                operation: DeviceOperation::Edit,
                device: cdrom,
            }],
            ..Default::default()
        };
        client.reconfigure_vm("vm-1", &change).await.unwrap();
        let requests = server.await.unwrap();
        let body: Value =
            serde_json::from_str(requests[4].split("\r\n\r\n").nth(1).unwrap()).unwrap();
        assert_eq!(body["spec"]["changeVersion"], "version-1");
        assert_eq!(body["spec"]["numCPUs"], 6);
        assert_eq!(
            body["spec"]["deviceChange"][0]["device"]["futureField"],
            "preserved"
        );
        assert!(body["spec"]["deviceChange"][0]
            .get("fileOperation")
            .is_none());
        assert!(requests[5].starts_with("GET /sdk/vim25/8.0.1.0/Task/task%2F1/info "));
    }

    #[tokio::test]
    async fn retained_task_mor_keeps_brackets_but_escapes_path_and_query_delimiters() {
        let mut responses = login_responses();
        responses.push((200, json!({"state":"running"}), false));
        responses.push((200, json!({"state":"success"}), false));
        let (mut client, server) = fixture_server(responses).await;
        assert!(matches!(
            client
                .vm_task_state("session[fixture]task-1")
                .await
                .unwrap(),
            VmTaskState::Running
        ));
        assert!(matches!(
            client
                .vm_task_state("session[fixture]task/child?query#fragment%")
                .await
                .unwrap(),
            VmTaskState::Success
        ));
        assert!(segment("session[fixture]bad\nid").is_err());
        let requests = server.await.unwrap();
        assert!(requests[2].starts_with("GET /sdk/vim25/8.0.1.0/Task/session[fixture]task-1/info "));
        assert!(requests[3].starts_with(
            "GET /sdk/vim25/8.0.1.0/Task/session[fixture]task%2Fchild%3Fquery%23fragment%25/info "
        ));
    }

    #[tokio::test]
    async fn stale_change_and_disk_removal_are_rejected_before_post() {
        let current =
            parse_settings(&fixture_config(), &json!({"powerState":"poweredOff"})).unwrap();
        let stale = VmSettingsChange {
            change_version: "old".into(),
            ..Default::default()
        };
        assert!(build_spec(&stale, &current).is_err());
        let disk = VmSettingsChange {
            change_version: "version-1".into(),
            device_changes: vec![DeviceChange {
                operation: DeviceOperation::Remove,
                device: fixture_config()["hardware"]["device"][1].clone(),
            }],
            ..Default::default()
        };
        assert!(build_spec(&disk, &current).is_err());
    }

    fn disk_settings() -> VmSettings {
        let mut config = fixture_config();
        config["hardware"]["device"] = json!([
            {"_typeName":"VirtualAHCIController","key":15000,"busNumber":0},
            {"_typeName":"VirtualDisk","key":2000,"controllerKey":15000,"unitNumber":0,
             "capacityInKB":1048576,"capacityInBytes":1073741824,
             "backing":{"_typeName":"VirtualDiskFlatVer2BackingInfo","fileName":"[ds] preserve.vmdk",
                "diskMode":"persistent","sharing":"sharingNone","thinProvisioned":true,"eagerlyScrub":false,
                "uuid":"fixture-identity","futureBacking":12},"futureDevice":{"keep":true}}
        ]);
        parse_settings(&config, &json!({"powerState":"poweredOff"})).unwrap()
    }

    fn disk_change(current: &VmSettings) -> VmSettingsChange {
        VmSettingsChange {
            change_version: current.change_version.clone(),
            device_changes: vec![DeviceChange {
                operation: DeviceOperation::Edit,
                device: current.devices[1].raw.clone(),
            }],
            ..Default::default()
        }
    }

    #[test]
    fn disk_expansion_preserves_backing_and_emits_matching_capacity_fields() {
        let current = disk_settings();
        let mut change = disk_change(&current);
        change.device_changes[0].device["capacityInBytes"] = json!(2_i64 * 1073741824);
        change.device_changes[0].device["capacityInKB"] = json!(2 * 1048576);
        let spec = build_spec(&change, &current).unwrap();
        assert_eq!(
            spec["deviceChange"][0]["device"],
            change.device_changes[0].device
        );
        assert_eq!(
            spec["deviceChange"][0]["device"]["backing"],
            current.devices[1].raw["backing"]
        );
        assert!(spec["deviceChange"][0].get("fileOperation").is_none());
        assert!(spec["deviceChange"][0].get("profile").is_none());
    }

    #[test]
    fn disk_changes_reject_shrink_replacement_and_unsupported_operations() {
        let current = disk_settings();
        for raw in [
            json!({"capacityInBytes":536870912,"capacityInKB":524288}),
            json!({"capacityInBytes":2147483648_i64,"capacityInKB":1048576}),
            json!({"capacityInBytes":0,"capacityInKB":0}),
            json!({"capacityInBytes":2147483649_i64,"capacityInKB":2097152}),
            json!({"backing":{"fileName":"[ds] replacement.vmdk"}}),
            json!({"backing":{"uuid":"replacement"}}),
            json!({"backing":{"thinProvisioned":false}}),
            json!({"futureDevice":{"keep":false}}),
        ] {
            let mut change = disk_change(&current);
            for (key, value) in raw.as_object().unwrap() {
                if key == "backing" {
                    for (field, value) in value.as_object().unwrap() {
                        change.device_changes[0].device[key][field] = value.clone();
                    }
                } else {
                    change.device_changes[0].device[key] = value.clone();
                }
            }
            assert!(build_spec(&change, &current).is_err(), "accepted {raw}");
        }
        for operation in [DeviceOperation::Add, DeviceOperation::Remove] {
            let mut change = disk_change(&current);
            change.device_changes[0].operation = operation;
            assert!(build_spec(&change, &current).is_err());
        }
    }

    #[test]
    fn disk_topology_and_modes_require_valid_free_slots_and_offline_vm() {
        let mut current = disk_settings();
        let mut change = disk_change(&current);
        change.device_changes[0].device["unitNumber"] = json!(1);
        assert!(build_spec(&change, &current).is_ok());
        current.power_state = "poweredOn".into();
        assert!(build_spec(&change, &current).is_err());
        current.power_state = "poweredOff".into();
        for (controller, unit) in [(999, 0), (15000, 30), (15000, -1)] {
            let mut change = disk_change(&current);
            change.device_changes[0].device["controllerKey"] = json!(controller);
            change.device_changes[0].device["unitNumber"] = json!(unit);
            assert!(build_spec(&change, &current).is_err());
        }
        let mut other = current.devices[1].clone();
        other.key = 2001;
        other.raw["key"] = json!(2001);
        other.raw["unitNumber"] = json!(1);
        current.devices.push(other);
        assert!(build_spec(&change, &current).is_err());
        let mut change = disk_change(&current);
        change.device_changes[0].device["backing"]["diskMode"] = json!("independent_persistent");
        assert!(build_spec(&change, &current).is_ok());
        current.power_state = "poweredOn".into();
        assert!(build_spec(&change, &current).is_err());
    }

    #[test]
    fn disk_profiles_are_separate_from_backing_and_only_change_when_requested() {
        let current = disk_settings();
        for (id, kind) in [
            ("", "VirtualMachineDefaultProfileSpec"),
            ("policy-a", "VirtualMachineDefinedProfileSpec"),
        ] {
            let change = VmSettingsChange {
                change_version: current.change_version.clone(),
                disk_policies: [(2000, id.into())].into(),
                ..Default::default()
            };
            let spec = build_spec(&change, &current).unwrap();
            assert_eq!(spec["deviceChange"][0]["profile"][0]["_typeName"], kind);
            assert_eq!(spec["deviceChange"][0]["device"], current.devices[1].raw);
        }
        let mut change = disk_change(&current);
        change.disk_policies.insert(999, "policy-a".into());
        assert!(build_spec(&change, &current).is_err());
        let mut change = disk_change(&current);
        change.device_changes.push(change.device_changes[0].clone());
        assert!(build_spec(&change, &current).is_err());
    }

    #[test]
    fn disk_growth_and_multiwriter_restrictions_preserve_existing_state() {
        let current = disk_settings();
        let mut change = disk_change(&current);
        change.device_changes[0].device["backing"]["sharing"] = json!("sharingMultiWriter");
        assert!(build_spec(&change, &current).is_err());
        let mut current = current.clone();
        current.devices[1].raw["backing"]["thinProvisioned"] = json!(false);
        current.devices[1].raw["backing"]["eagerlyScrub"] = json!(true);
        let mut change = disk_change(&current);
        change.device_changes[0].device["backing"]["sharing"] = json!("sharingMultiWriter");
        assert!(build_spec(&change, &current).is_ok());
        for blocked in ["parent", "shared", "clone"] {
            let mut current = disk_settings();
            match blocked {
                "parent" => {
                    current.devices[1].raw["backing"]["parent"] = json!({"fileName":"base.vmdk"})
                }
                "shared" => {
                    current.devices[1].raw["backing"]["sharing"] = json!("sharingMultiWriter")
                }
                _ => current.devices[1].raw["nativeUnmanagedLinkedClone"] = json!(true),
            }
            let mut change = disk_change(&current);
            change.device_changes[0].device["capacityInBytes"] = json!(2_i64 * 1073741824);
            change.device_changes[0].device["capacityInKB"] = json!(2 * 1048576);
            assert!(build_spec(&change, &current).is_err(), "accepted {blocked}");
        }
    }

    #[tokio::test]
    async fn disk_expansion_with_snapshots_stops_before_reconfigure_post() {
        let mut config = fixture_config();
        config["hardware"]["device"] = json!(disk_settings()
            .devices
            .iter()
            .map(|device| device.raw.clone())
            .collect::<Vec<_>>());
        let mut responses = login_responses();
        responses.extend([
            (200, config, false),
            (200, json!({"powerState":"poweredOff"}), false),
            (200, json!({"rootSnapshotList":[{}]}), false),
        ]);
        let (mut client, server) = fixture_server(responses).await;
        let mut change = disk_change(&disk_settings());
        change.device_changes[0].device["capacityInBytes"] = json!(2_i64 * 1073741824);
        change.device_changes[0].device["capacityInKB"] = json!(2 * 1048576);
        assert!(client
            .start_reconfigure_vm("vm-1", &change)
            .await
            .unwrap_err()
            .to_string()
            .contains("Consolidate VM snapshots before"));
        let requests = server.await.unwrap();
        assert!(requests
            .last()
            .unwrap()
            .starts_with("GET /sdk/vim25/8.0.1.0/VirtualMachine/vm-1/snapshot "));
        assert!(!requests
            .iter()
            .any(|request| request.contains("ReconfigVM_Task")));
    }

    #[tokio::test]
    async fn disk_options_read_nonempty_policy_assignments_and_datastore_compatibility() {
        let mut settings = disk_settings();
        settings.devices[1].raw["backing"]["datastore"] =
            json!({"type":"Datastore","value":"ds-1"});
        let mut config = fixture_config();
        config["hardware"]["device"] = json!(settings
            .devices
            .iter()
            .map(|device| device.raw.clone())
            .collect::<Vec<_>>());
        let mut responses = login_responses();
        responses.extend([
            (200, Value::Null, false),
            (
                200,
                json!([{"policy":"policy-a","name":"Compatible policy"}]),
                false,
            ),
            (200, json!({"disks":{"2000":"policy-a"}}), false),
            (200, config, false),
            (200, json!({"powerState":"poweredOff"}), false),
            (
                200,
                json!({"compatible_datastores":[{"datastore":"ds-1"}]}),
                false,
            ),
        ]);
        let (mut client, server) = fixture_server(responses).await;
        client.session_id = Some("fixture-rest".into());
        let options = client.disk_options("vm-1").await.unwrap();
        assert!(options.policy_error.is_none());
        assert!(!options.has_snapshots);
        assert_eq!(options.current_policies.get(&2000).unwrap(), "policy-a");
        assert_eq!(options.policies[0].compatible_datastores, ["ds-1"]);
        let requests = server.await.unwrap();
        assert!(requests[4].starts_with("GET /api/vcenter/vm/vm-1/storage/policy "));
        let (_, body) = requests.last().unwrap().split_once("\r\n\r\n").unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(body).unwrap(),
            json!({"datastores":["ds-1"]})
        );
    }

    #[tokio::test]
    async fn disk_policy_discovery_failure_does_not_hide_snapshot_status() {
        let mut responses = login_responses();
        responses.extend([(200, Value::Null, false), (403, json!({}), false)]);
        let (mut client, server) = fixture_server(responses).await;
        client.session_id = Some("fixture-rest".into());
        let options = client.disk_options("vm-1").await.unwrap();
        assert!(!options.has_snapshots);
        assert!(options.policy_error.is_some());
        assert!(options.current_policies.is_empty());
        assert_eq!(server.await.unwrap().len(), 4);
    }

    #[tokio::test]
    async fn disk_expansion_posts_preserved_device_and_returns_the_owned_task() {
        let mut config = fixture_config();
        config["hardware"]["device"] = json!(disk_settings()
            .devices
            .iter()
            .map(|device| device.raw.clone())
            .collect::<Vec<_>>());
        let mut responses = login_responses();
        responses.extend([
            (200, config, false),
            (200, json!({"powerState":"poweredOn"}), false),
            (200, Value::Null, false),
            (200, json!({"type":"Task","value":"expand-task"}), false),
        ]);
        let (mut client, server) = fixture_server(responses).await;
        let mut change = disk_change(&disk_settings());
        change.device_changes[0].device["capacityInBytes"] = json!(2_i64 * 1073741824);
        change.device_changes[0].device["capacityInKB"] = json!(2 * 1048576);
        assert_eq!(
            client.start_reconfigure_vm("vm-1", &change).await.unwrap(),
            "expand-task"
        );
        let requests = server.await.unwrap();
        let (header, body) = requests.last().unwrap().split_once("\r\n\r\n").unwrap();
        assert!(header.starts_with("POST /sdk/vim25/8.0.1.0/VirtualMachine/vm-1/ReconfigVM_Task "));
        let body: Value = serde_json::from_str(body).unwrap();
        assert_eq!(
            body["spec"]["deviceChange"][0]["device"],
            change.device_changes[0].device
        );
    }

    #[test]
    fn disk_guard_inputs_isolate_each_capacity_backing_and_sharing_constraint() {
        for raw in [
            json!({"capacityInBytes":0}),
            json!({"capacityInBytes":-1}),
            json!({}),
            json!({"capacityInKB":i64::MAX}),
        ] {
            assert_eq!(disk::capacity_bytes(&raw), None);
        }
        assert_eq!(
            disk::capacity_bytes(&json!({"capacityInKB":1024})),
            Some(1048576)
        );
        for raw in [
            json!({"capacityInKB":2097152}),
            json!({"capacityInBytes":"invalid"}),
            json!({"capacityInBytes":null}),
        ] {
            let current = disk_settings();
            let mut change = disk_change(&current);
            for (key, value) in raw.as_object().unwrap() {
                change.device_changes[0].device[key] = value.clone();
            }
            assert!(build_spec(&change, &current).is_err(), "accepted {raw}");
        }
        for property in ["capacity", "mode", "sharing"] {
            let mut current = disk_settings();
            current.devices[1].raw["backing"]["_typeName"] =
                json!("VirtualDiskRawDiskMappingVer1BackingInfo");
            current.devices[1].raw["backing"]["thinProvisioned"] = json!(false);
            current.devices[1].raw["backing"]["eagerlyScrub"] = json!(true);
            let mut change = disk_change(&current);
            match property {
                "capacity" => {
                    change.device_changes[0].device["capacityInBytes"] = json!(2_i64 * 1073741824);
                    change.device_changes[0].device["capacityInKB"] = json!(2 * 1048576);
                }
                "mode" => {
                    change.device_changes[0].device["backing"]["diskMode"] =
                        json!("independent_persistent")
                }
                _ => {
                    change.device_changes[0].device["backing"]["sharing"] =
                        json!("sharingMultiWriter")
                }
            }
            assert!(build_spec(&change, &current)
                .unwrap_err()
                .to_string()
                .contains("flat VMDK"));
        }
        for (thin, eager) in [(true, true), (false, false)] {
            let mut current = disk_settings();
            current.devices[1].raw["backing"]["thinProvisioned"] = json!(thin);
            current.devices[1].raw["backing"]["eagerlyScrub"] = json!(eager);
            let mut change = disk_change(&current);
            change.device_changes[0].device["backing"]["sharing"] = json!("sharingMultiWriter");
            assert!(build_spec(&change, &current)
                .unwrap_err()
                .to_string()
                .contains("eager-zeroed"));
        }
        for key in [999, 15000] {
            let current = disk_settings();
            let change = VmSettingsChange {
                change_version: current.change_version.clone(),
                disk_policies: [(key, "policy-a".into())].into(),
                ..Default::default()
            };
            assert!(build_spec(&change, &current).is_err());
        }
    }

    #[test]
    fn disk_topology_uses_all_final_device_changes_and_preserves_second_disk_identity() {
        let mut current = disk_settings();
        let mut second = current.devices[1].clone();
        second.key = 2001;
        second.raw["key"] = json!(2001);
        second.raw["unitNumber"] = json!(1);
        second.raw["backing"]["fileName"] = json!("[ds] second.vmdk");
        current.devices.push(second.clone());
        let mut change = disk_change(&current);
        change.device_changes[0].device["unitNumber"] = json!(1);
        second.raw["unitNumber"] = json!(0);
        change.device_changes.push(DeviceChange {
            operation: DeviceOperation::Edit,
            device: second.raw,
        });
        let spec = build_spec(&change, &current).unwrap();
        assert_eq!(
            spec["deviceChange"][1]["device"]["backing"]["fileName"],
            "[ds] second.vmdk"
        );
        assert_eq!(spec["deviceChange"][1]["device"]["key"], 2001);
        current.devices.pop();
        let cdrom = VmDevice {
            key: 3000,
            type_name: "VirtualCdrom".into(),
            label: None,
            raw: json!({"_typeName":"VirtualCdrom","key":3000,"controllerKey":15000,"unitNumber":1}),
        };
        current.devices.push(cdrom.clone());
        change.device_changes.pop();
        change.device_changes.push(DeviceChange {
            operation: DeviceOperation::Remove,
            device: cdrom.raw,
        });
        assert!(build_spec(&change, &current).is_ok());
        let controller = VmDevice {
            key: 1000,
            type_name: "ParaVirtualSCSIController".into(),
            label: None,
            raw: json!({"scsiCtlrUnitNumber":7}),
        };
        assert!(!disk::controller_slots(&controller).contains(&7));
        assert!(disk::controller_slots(&controller).contains(&15));
    }

    #[tokio::test]
    async fn disk_snapshot_discovery_keeps_existing_snapshot_status_on_policy_failure() {
        let mut responses = login_responses();
        responses.extend([
            (200, json!({"rootSnapshotList":[{}]}), false),
            (403, json!({}), false),
        ]);
        let (mut client, server) = fixture_server(responses).await;
        client.session_id = Some("fixture-rest".into());
        let options = client.disk_options("vm-1").await.unwrap();
        assert!(options.has_snapshots);
        assert!(options.policy_error.is_some());
        assert_eq!(server.await.unwrap().len(), 4);
    }

    #[test]
    fn disk_policy_and_topology_validation_do_not_depend_on_device_order() {
        let current = disk_settings();
        let mut change = disk_change(&current);
        change.disk_policies.insert(2000, "policy-a".into());
        let spec = build_spec(&change, &current).unwrap();
        assert_eq!(spec["deviceChange"].as_array().unwrap().len(), 1);
        assert_eq!(
            spec["deviceChange"][0]["profile"][0]["profileId"],
            "policy-a"
        );
        let mut current = current.clone();
        let mut second = current.devices[1].clone();
        second.key = 2001;
        second.raw["key"] = json!(2001);
        second.raw["unitNumber"] = json!(1);
        current.devices.push(second.clone());
        current.devices.rotate_left(1);
        second.raw["unitNumber"] = json!(0);
        let change = VmSettingsChange {
            change_version: current.change_version.clone(),
            device_changes: vec![DeviceChange {
                operation: DeviceOperation::Edit,
                device: second.raw,
            }],
            ..Default::default()
        };
        assert!(build_spec(&change, &current)
            .unwrap_err()
            .to_string()
            .contains("available slot"));
        let mut current = disk_settings();
        current.devices[1].raw["backing"]["_typeName"] =
            json!("VirtualDiskRawDiskMappingVer1BackingInfo");
        let mut change = disk_change(&current);
        change.device_changes[0].device["unitNumber"] = json!(1);
        assert!(build_spec(&change, &current).is_ok());
    }

    #[tokio::test]
    async fn task_failure_and_login_rejection_do_not_expose_response_values() {
        let mut responses = login_responses();
        responses.push((200, fixture_config(), false));
        responses.push((200, json!({"powerState":"poweredOff"}), false));
        responses.push((200, json!({"type":"Task","value":"task-1"}), false));
        responses.push((
            200,
            json!({"state":"error","error":{"message":"private fixture value"}}),
            false,
        ));
        let (mut client, server) = fixture_server(responses).await;
        let change = VmSettingsChange {
            change_version: "version-1".into(),
            name: Some("New".into()),
            ..Default::default()
        };
        let error = client
            .reconfigure_vm("vm-1", &change)
            .await
            .unwrap_err()
            .to_string();
        assert!(!error.contains("private fixture value"));
        server.await.unwrap();

        let responses = vec![
            (
                200,
                json!({"sessionManager":{"type":"SessionManager","value":"SessionManager"}}),
                false,
            ),
            (401, json!({"message":"private login value"}), false),
        ];
        let (mut client, server) = fixture_server(responses).await;
        let error = client
            .load_vm_settings("vm-1")
            .await
            .unwrap_err()
            .to_string();
        assert!(!error.contains("private login value"));
        server.await.unwrap();
    }

    #[test]
    fn vm_question_requires_complete_nonempty_choices() {
        let valid = json!({
            "question": {
                "id": "question-1",
                "text": "Disconnect this device?",
                "choice": {"choiceInfo": [
                    {"key": "yes", "label": "Yes"},
                    {"key": "no", "label": "No"}
                ]}
            }
        });
        let question = parse_question(&valid).unwrap().unwrap();
        assert_eq!(question.id, "question-1");
        assert_eq!(question.choices.len(), 2);
        assert_eq!(question.choices[0].key, "yes");
        assert_eq!(question.choices[1].key, "no");

        let mut empty = valid.clone();
        empty["question"]["choice"]["choiceInfo"] = json!([]);
        assert!(
            parse_question(&empty).is_err(),
            "empty choices must not prompt"
        );

        let mut partial = valid;
        partial["question"]["choice"]["choiceInfo"][1] = json!({"label": "No"});
        assert!(
            parse_question(&partial).is_err(),
            "a malformed choice must not leave a partial question"
        );
    }

    #[tokio::test]
    async fn remote_device_ticket_uses_vi_session_and_redacts_debug() {
        let mut responses = login_responses();
        responses.push((
            200,
            json!({
                "ticket":"one-time-secret",
                "host":"esx.example.test",
                "port":443,
                "sslThumbprint":"AA:BB",
                "url":"wss://esx.example.test/ticket/one-time-secret"
            }),
            false,
        ));
        let (mut client, server) = fixture_server(responses).await;
        let ticket = client.acquire_remote_device_ticket("vm/2").await.unwrap();
        assert_eq!(ticket.ticket, "one-time-secret");
        assert_eq!(ticket.port, Some(443));
        let debug = format!("{ticket:?}");
        assert!(!debug.contains("one-time-secret"));
        assert!(!debug.contains("/ticket/"));
        let requests = server.await.unwrap();
        assert!(
            requests[2].starts_with("POST /sdk/vim25/8.0.1.0/VirtualMachine/vm%2F2/AcquireTicket ")
        );
        assert!(requests[2].ends_with("{\"ticketType\":\"webRemoteDevice\"}"));
        assert!(requests[2].contains("vmware-api-session-id: vi-fixture-token"));
    }

    #[tokio::test]
    async fn datastore_browser_returns_only_iso_paths_after_task_success() {
        let mut responses = login_responses();
        responses.push((200, json!("storage one"), false));
        responses.push((
            200,
            json!({"type":"HostDatastoreBrowser","value":"browser/1"}),
            false,
        ));
        responses.push((
            200,
            json!({"type":"Task","value":"session[fixture]task-2"}),
            false,
        ));
        responses.push((
            200,
            json!({"state":"success","result":{"_typeName":"ArrayOfHostDatastoreBrowserSearchResults","_value":[
                {"folderPath":"[storage one] ","file":[
                    {"_typeName":"IsoImageFileInfo","path":"boot.iso","fileSize":10},
                    {"_typeName":"VmDiskFileInfo","path":"disk.iso","fileSize":20}
                ]},
                {"folderPath":"[storage one] images/","file":[
                    {"_typeName":"IsoImageFileInfo","path":"install.ISO","fileSize":30},
                    {"_typeName":"IsoImageFileInfo","path":"readme.txt","fileSize":40}
                ]}
            ]}}),
            false,
        ));
        let (mut client, server) = fixture_server(responses).await;
        let files = client.list_iso_files("datastore/7").await.unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].path, "[storage one] boot.iso");
        assert_eq!(files[1].path, "[storage one] images/install.ISO");
        assert_eq!(files[1].size, Some(30));
        let requests = server.await.unwrap();
        assert!(requests[2].starts_with("GET /sdk/vim25/8.0.1.0/Datastore/datastore%2F7/name "));
        assert!(requests[4].starts_with("POST /sdk/vim25/8.0.1.0/HostDatastoreBrowser/browser%2F1/SearchDatastoreSubFolders_Task "));
        let body: Value =
            serde_json::from_str(requests[4].split("\r\n\r\n").nth(1).unwrap()).unwrap();
        assert_eq!(body["datastorePath"], "[storage one]");
        assert_eq!(
            body["searchSpec"]["query"][0]["_typeName"],
            "IsoImageFileQuery"
        );
        assert_eq!(body["searchSpec"]["matchPattern"][0], "*.iso");
        assert!(requests[5].starts_with("GET /sdk/vim25/8.0.1.0/Task/session[fixture]task-2/info "));
    }

    #[test]
    fn datastore_browser_accepts_existing_result_shapes_and_rejects_invalid_wrapper() {
        let folder = json!({
            "folderPath":"[storage one] ",
            "file":[{"_typeName":"IsoImageFileInfo","path":"boot.iso"}]
        });
        assert_eq!(iso_files(&folder, "storage one").unwrap().len(), 1);
        assert_eq!(iso_files(&json!([folder]), "storage one").unwrap().len(), 1);
        assert!(iso_files(
            &json!({"_typeName":"ArrayOfHostDatastoreBrowserSearchResults","_value":{}}),
            "storage one"
        )
        .is_err());
    }

    #[tokio::test]
    async fn datastore_browser_task_failure_is_not_an_empty_listing() {
        let mut responses = login_responses();
        responses.push((200, json!("storage"), false));
        responses.push((
            200,
            json!({"type":"HostDatastoreBrowser","value":"browser-1"}),
            false,
        ));
        responses.push((200, json!({"type":"Task","value":"task-1"}), false));
        responses.push((
            200,
            json!({"state":"error","error":{"message":"private fixture value"}}),
            false,
        ));
        let (mut client, server) = fixture_server(responses).await;
        let error = client
            .list_iso_files("datastore-1")
            .await
            .unwrap_err()
            .to_string();
        assert!(!error.contains("private fixture value"));
        assert!(error.contains("task failed"));
        server.await.unwrap();
    }
}
