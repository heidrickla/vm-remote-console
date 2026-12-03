//! Local removable devices are owned by their console tab, not by this dialog.

use super::App;
use crate::{
    local_devices::{self, DeviceEvent, NativeSession},
    net::{
        HostRequest, NativeDeviceKind, NativePreparation, NativeReleaseOutcome, NetError,
        NetRequest, VmTaskOwner,
    },
};
use eframe::egui;
use native_device::{Event, RemoteTicket, Request, UsbDevice};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    time::Duration,
};
use vcenter::settings::VmSettings;

#[derive(Clone, Hash, PartialEq, Eq)]
pub struct DeviceKey {
    pub host: String,
    pub vm: String,
    pub device: String,
}

struct Active {
    session: NativeSession,
    request_id: u64,
    source: Source,
    label: String,
    status: String,
    terminal: Option<String>,
    end_reason: Option<&'static str>,
}

struct Terminal {
    source: Source,
    label: String,
    message: String,
}

struct Dialog {
    host: String,
    vm: String,
    name: String,
    info_request: u64,
    settings: Option<VmSettings>,
    selected_cdrom: Option<i64>,
    iso: Option<PathBuf>,
    usb: Vec<UsbDevice>,
    selected_usb: Option<String>,
    enumeration: Option<NativeSession>,
    enumerate_on_open: bool,
    error: String,
    page: DevicePage,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DevicePage {
    Iso,
    Usb,
}

#[derive(Clone)]
enum Source {
    Iso { path: PathBuf, cdrom: i64 },
    Usb { key: String, label: String },
}

fn same_device(a: &Source, b: &Source) -> bool {
    match (a, b) {
        (Source::Iso { cdrom: a, .. }, Source::Iso { cdrom: b, .. }) => a == b,
        (Source::Usb { .. }, Source::Usb { .. }) => true,
        _ => false,
    }
}

struct Pending {
    host: String,
    vm: String,
    request_id: u64,
    generation: u64,
    source: Source,
}

struct Cleanup {
    owner: Option<(DeviceKey, u64, Source)>,
    task: tokio::task::JoinHandle<()>,
}

#[derive(Default)]
pub struct RemovableUi {
    dialog: Option<Dialog>,
    pending: Option<Pending>,
    active: HashMap<DeviceKey, Active>,
    terminal: HashMap<DeviceKey, Terminal>,
    cleanup: Vec<Cleanup>,
    next_request: u64,
    handle: Option<tokio::runtime::Handle>,
    releases: HashMap<(String, String, u64), bool>,
    release_failures: HashMap<(String, String, u64), String>,
    auth_failed_releases: HashSet<(String, String, u64)>,
    awaiting_prepares: HashSet<(String, String, u64)>,
    last_error: Option<String>,
}

fn safe_release_failure(error: &NetError) -> String {
    const GENERIC: &str =
        "Native device backing cleanup failed; the lease is retained. Retry cleanup after checking the VM device.";
    match error {
        NetError::Authentication =>
            "Native device backing cleanup needs a successful vCenter login; the lease is retained."
                .into(),
        NetError::Certificate(_) =>
            "Native device backing cleanup needs certificate verification; the lease is retained."
                .into(),
        NetError::Message(message)
            if message
                == "The local CD/DVD drive is still connected in vSphere; retry cleanup after it disconnects" =>
        {
            format!("{message}. The lease is retained.")
        }
        NetError::Message(message) => {
            let kind = message
                .strip_prefix("api error 409: VI task failed (")
                .and_then(|kind| kind.strip_suffix(')'));
            if let Some(kind) = kind.filter(|kind| {
                !kind.is_empty()
                    && kind.len() <= 64
                    && kind
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
            }) {
                format!("vSphere rejected CD/DVD restoration ({kind}); the lease is retained. Check the original backing, then retry cleanup.")
            } else {
                GENERIC.into()
            }
        }
    }
}

impl RemovableUi {
    fn next_id(&mut self) -> u64 {
        self.next_request = self.next_request.wrapping_add(1).max(1);
        self.next_request
    }

    pub fn dialog_open(&self) -> bool {
        self.dialog.is_some()
    }

    pub fn take_error(&mut self) -> Option<String> {
        self.last_error.take()
    }

    pub fn mark_release(&mut self, host: &str, vm: &str, request_id: u64) {
        self.releases
            .entry((host.into(), vm.into(), request_id))
            .or_insert(false);
    }

    pub fn unsent_releases(&mut self) -> Vec<(String, String, u64)> {
        self.releases
            .iter_mut()
            .filter_map(|(key, sent)| {
                if *sent {
                    None
                } else {
                    *sent = true;
                    Some(key.clone())
                }
            })
            .collect()
    }

    pub fn release_result(
        &mut self,
        host: &str,
        vm: &str,
        id: u64,
        result: Result<NativeReleaseOutcome, NetError>,
    ) {
        let key = (host.into(), vm.into(), id);
        if matches!(result, Ok(NativeReleaseOutcome::Superseded)) {
            self.last_error = Some(
                "Native device backing changed elsewhere; the app left the newer setting intact"
                    .into(),
            );
        }
        if result.is_ok() {
            self.releases.remove(&key);
            self.release_failures.remove(&key);
            self.auth_failed_releases.remove(&key);
        } else if self.releases.contains_key(&key) {
            let error = result.as_ref().expect_err("failed release");
            if matches!(error, NetError::Authentication) {
                self.auth_failed_releases.insert(key.clone());
            }
            let message = safe_release_failure(error);
            self.release_failures.insert(key, message.clone());
            self.last_error = Some(message);
        }
    }

    pub fn release_failures(&self) -> Vec<(String, String, u64, String)> {
        let mut failures = self
            .release_failures
            .iter()
            .map(|((host, vm, id), message)| (host.clone(), vm.clone(), *id, message.clone()))
            .collect::<Vec<_>>();
        failures.sort();
        failures
    }

    pub fn retry_releases(&mut self, host: &str) {
        for ((owner, _, _), sent) in &mut self.releases {
            if owner == host {
                *sent = false;
            }
        }
        self.release_failures
            .retain(|(owner, _, _), _| owner != host);
    }

    pub fn has_releases(&self) -> bool {
        !self.releases.is_empty()
    }

    pub fn has_local_sessions(&self) -> bool {
        !self.active.is_empty()
            || !self.cleanup.is_empty()
            || self
                .dialog
                .as_ref()
                .is_some_and(|dialog| dialog.enumeration.is_some())
    }

    #[cfg(test)]
    pub(crate) fn inject_active_usb_for_test(
        &mut self,
        host: &str,
        vm: &str,
        id: u64,
    ) -> tokio::sync::mpsc::Sender<DeviceEvent> {
        let (session, sender) = NativeSession::injected();
        self.active.insert(
            DeviceKey {
                host: host.into(),
                vm: vm.into(),
                device: "USB".into(),
            },
            Active {
                session,
                request_id: id,
                source: Source::Usb {
                    key: "fixture-key".into(),
                    label: "SanDisk Ultra".into(),
                },
                label: "SanDisk Ultra".into(),
                status: "Connecting".into(),
                terminal: None,
                end_reason: None,
            },
        );
        sender
    }

    pub fn begin_close_cleanup(&mut self) {
        self.close_dialog();
        let keys: Vec<_> = self.active.keys().cloned().collect();
        for key in keys {
            self.stop_key(&key);
        }
    }

    pub fn owns_task(&self, host: &str, vm: &str, id: u64, preparing: bool) -> bool {
        let key = (host.to_owned(), vm.to_owned(), id);
        if preparing {
            self.awaiting_prepares.contains(&key)
        } else {
            self.releases.contains_key(&key)
        }
    }

    pub fn host_busy(&self, host: &str) -> bool {
        self.active.keys().any(|key| key.host == host)
            || self.cleanup.iter().any(|item| {
                item.owner
                    .as_ref()
                    .is_some_and(|(key, _, _)| key.host == host)
            })
            || self
                .awaiting_prepares
                .iter()
                .any(|(owner, _, _)| owner == host)
            || self.releases.keys().any(|(owner, _, _)| owner == host)
    }

    pub fn host_login_busy(&self, host: &str) -> bool {
        self.active.keys().any(|key| key.host == host)
            || self.cleanup.iter().any(|item| {
                item.owner
                    .as_ref()
                    .is_some_and(|(key, _, _)| key.host == host)
            })
            || self
                .awaiting_prepares
                .iter()
                .any(|(owner, _, _)| owner == host)
            || self
                .releases
                .keys()
                .any(|key| key.0 == host && !self.auth_failed_releases.contains(key))
    }

    pub fn host_operation_pending(&self, host: &str) -> bool {
        self.awaiting_prepares
            .iter()
            .any(|(owner, _, _)| owner == host)
            || self
                .releases
                .iter()
                .any(|((owner, _, _), sent)| owner == host && *sent)
    }

    pub fn host_helper_busy(&self, host: &str) -> bool {
        self.active.keys().any(|key| key.host == host)
            || self.cleanup.iter().any(|item| {
                item.owner
                    .as_ref()
                    .is_some_and(|(key, _, _)| key.host == host)
            })
    }

    pub fn prepared_finished(&mut self, host: &str, vm: &str, id: u64) {
        self.awaiting_prepares.remove(&(host.into(), vm.into(), id));
    }

    pub fn awaiting_prepares(&self) -> Vec<(String, String, u64)> {
        self.awaiting_prepares.iter().cloned().collect()
    }

    pub fn open(
        &mut self,
        rt: &tokio::runtime::Runtime,
        host: &str,
        vm: &str,
        name: &str,
        page: DevicePage,
    ) -> u64 {
        self.close_dialog();
        self.handle = Some(rt.handle().clone());
        let id = self.next_id();
        self.dialog = Some(Dialog {
            host: host.into(),
            vm: vm.into(),
            name: name.into(),
            info_request: id,
            settings: None,
            selected_cdrom: None,
            iso: None,
            usb: Vec::new(),
            selected_usb: None,
            enumeration: None,
            enumerate_on_open: true,
            error: String::new(),
            page,
        });
        id
    }

    pub fn close_dialog(&mut self) {
        self.pending = None;
        if let Some(mut dialog) = self.dialog.take() {
            if let Some(session) = dialog.enumeration.take() {
                self.queue_cleanup(session, None);
            }
        }
    }

    pub fn on_info(&mut self, host: &str, vm: &str, id: u64, result: Result<VmSettings, NetError>) {
        let Some(dialog) = self
            .dialog
            .as_mut()
            .filter(|d| d.host == host && d.vm == vm && d.info_request == id)
        else {
            return;
        };
        match result {
            Ok(settings) => {
                dialog.selected_cdrom = settings
                    .devices
                    .iter()
                    .find(|d| d.type_name == "VirtualCdrom")
                    .map(|d| d.key);
                dialog.settings = Some(settings);
                dialog.error.clear();
            }
            Err(error) => dialog.error = error.to_string(),
        }
    }

    fn begin_prepare(
        &mut self,
        host: &str,
        vm: &str,
        source: Source,
    ) -> Result<(u64, NativeDeviceKind), &'static str> {
        if self.pending.is_some() {
            return Err("A native device request is already pending");
        }
        if self
            .awaiting_prepares
            .iter()
            .any(|(owner, machine, _)| owner == host && machine == vm)
        {
            return Err("A native device request is already pending");
        }
        if self.active.iter().any(|(key, active)| {
            key.host == host && key.vm == vm && same_device(&source, &active.source)
        }) || self.cleanup.iter().any(|cleanup| {
            cleanup.owner.as_ref().is_some_and(|(key, _, old)| {
                key.host == host && key.vm == vm && same_device(&source, old)
            })
        }) {
            return Err("That VM device already has an active local connection");
        }
        let Some(dialog) = self
            .dialog
            .as_ref()
            .filter(|d| d.host == host && d.vm == vm)
        else {
            return Err("The native device dialog is closed");
        };
        if dialog.settings.is_none() {
            return Err("VM device information is still loading");
        }
        let kind = match &source {
            Source::Iso { cdrom, .. } => NativeDeviceKind::Iso { cdrom: *cdrom },
            Source::Usb { .. } => NativeDeviceKind::Usb,
        };
        self.terminal.retain(|key, terminal| {
            key.host != host || key.vm != vm || !same_device(&source, &terminal.source)
        });
        let id = self.next_id();
        self.pending = Some(Pending {
            host: host.into(),
            vm: vm.into(),
            request_id: id,
            generation: 0,
            source,
        });
        self.awaiting_prepares.insert((host.into(), vm.into(), id));
        Ok((id, kind))
    }

    pub fn on_prepared(
        &mut self,
        rt: &tokio::runtime::Runtime,
        host: &str,
        vm: &str,
        id: u64,
        result: Result<NativePreparation, NetError>,
        proxy_enabled: bool,
    ) {
        self.prepared_finished(host, vm, id);
        if !self
            .pending
            .as_ref()
            .is_some_and(|p| p.host == host && p.vm == vm && p.request_id == id)
            || !self
                .dialog
                .as_ref()
                .is_some_and(|d| d.host == host && d.vm == vm)
        {
            self.mark_release(host, vm, id);
            return;
        }
        let pending = self.pending.take().expect("matching pending request");
        let outcome = result.map_err(|e| e.to_string()).and_then(|prepared| {
            if proxy_enabled {
                return Err("Native redirection cannot use the configured connection proxy".into());
            }
            let device = prepared.device_id.clone();
            let key = DeviceKey {
                host: host.into(),
                vm: vm.into(),
                device,
            };
            self.terminal.remove(&key);
            if self.active.contains_key(&key) {
                return Err("That VM device already has an active local connection".into());
            }
            let ticket = ticket_for(prepared.ticket)?;
            let source = pending.source;
            let (request, label) = match &source {
                Source::Iso { path, .. } => {
                    if !path.is_file()
                        || !path
                            .extension()
                            .is_some_and(|e| e.eq_ignore_ascii_case("iso"))
                    {
                        return Err("Select an existing local ISO image".into());
                    }
                    let path = path
                        .to_str()
                        .ok_or("The ISO path cannot be represented by the native helper")?
                        .to_owned();
                    (
                        Request::OpenIso {
                            request_id: id,
                            path,
                            device_id: key.device.clone(),
                            ticket,
                        },
                        "Local ISO image".into(),
                    )
                }
                Source::Usb {
                    key: device_key,
                    label,
                } => (
                    Request::OpenUsb {
                        request_id: id,
                        device_key: device_key.clone(),
                        device_id: key.device.clone(),
                        ticket,
                    },
                    label.clone(),
                ),
            };
            let session = NativeSession::start(rt, request)?;
            self.active.insert(
                key,
                Active {
                    session,
                    request_id: id,
                    source,
                    label,
                    status: "Connecting".into(),
                    terminal: None,
                    end_reason: None,
                },
            );
            Ok(())
        });
        if let Some(dialog) = self.dialog.as_mut() {
            dialog.error = outcome.as_ref().err().cloned().unwrap_or_default();
        }
        if outcome.is_err() {
            self.mark_release(host, vm, id);
        }
    }

    pub fn pump(&mut self) {
        if let Some(dialog) = self.dialog.as_mut() {
            let mut finished = false;
            if let Some(session) = dialog.enumeration.as_mut() {
                for _ in 0..16 {
                    match session.events.try_recv() {
                        Ok(DeviceEvent::Native(Event::UsbDevices { devices, .. })) => {
                            dialog.usb = devices;
                            finished = true;
                        }
                        Ok(DeviceEvent::Native(Event::Error { code, .. })) => {
                            dialog.error = local_devices::error_message(&code).into();
                            finished = true;
                        }
                        Ok(DeviceEvent::Failed(message)) => {
                            dialog.error = message.into();
                            finished = true;
                        }
                        Ok(DeviceEvent::Exited) => {
                            finished = true;
                        }
                        Ok(_) => {}
                        Err(_) => break,
                    }
                }
            }
            if finished {
                if let Some(session) = dialog.enumeration.take() {
                    self.queue_cleanup(session, None);
                }
            }
        }
        let mut finished = Vec::new();
        for (key, active) in &mut self.active {
            for _ in 0..16 {
                match active.session.events.try_recv() {
                    Ok(DeviceEvent::Native(Event::Connected { .. })) => {
                        active.status = "Connected".into()
                    }
                    Ok(DeviceEvent::Native(Event::Connecting { .. } | Event::Opened { .. })) => {
                        active.status = "Connecting".into()
                    }
                    Ok(DeviceEvent::Native(Event::Error { code, .. })) => {
                        active
                            .terminal
                            .get_or_insert_with(|| local_devices::error_message(&code).into());
                        finished.push(key.clone());
                    }
                    Ok(DeviceEvent::Failed(message)) => {
                        active.terminal.get_or_insert_with(|| message.into());
                        finished.push(key.clone());
                    }
                    Ok(DeviceEvent::Native(Event::Disconnected {
                        reason, subreason, ..
                    })) => {
                        active.terminal.get_or_insert_with(|| format!("Native device disconnected (reason {reason}, subreason {subreason})"));
                        finished.push(key.clone());
                    }
                    Ok(DeviceEvent::Native(Event::Stopped { .. })) => {
                        active
                            .end_reason
                            .get_or_insert("Native device helper stopped unexpectedly");
                        finished.push(key.clone());
                    }
                    Ok(DeviceEvent::Exited) => {
                        active
                            .end_reason
                            .get_or_insert("Native device helper exited unexpectedly");
                        finished.push(key.clone());
                    }
                    Ok(_) => {}
                    Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                        active
                            .end_reason
                            .get_or_insert("Native device helper exited unexpectedly");
                        finished.push(key.clone());
                        break;
                    }
                    Err(tokio::sync::mpsc::error::TryRecvError::Empty) => break,
                }
            }
        }
        finished.sort_by(|a, b| (&a.host, &a.vm, &a.device).cmp(&(&b.host, &b.vm, &b.device)));
        finished.dedup();
        for key in finished {
            self.finish_key(&key);
        }
        let mut finished_cleanup = Vec::new();
        self.cleanup.retain(|cleanup| {
            if cleanup.task.is_finished() {
                finished_cleanup.push(cleanup.owner.clone());
                false
            } else {
                true
            }
        });
        for (key, request_id, _) in finished_cleanup.into_iter().flatten() {
            self.mark_release(&key.host, &key.vm, request_id);
        }
    }

    fn queue_cleanup(&mut self, session: NativeSession, owner: Option<(DeviceKey, u64, Source)>) {
        session.disconnect();
        let task = self
            .handle
            .as_ref()
            .expect("runtime bound on open")
            .spawn(async move {
                session.finish().await;
            });
        self.cleanup.push(Cleanup { owner, task });
    }

    pub fn stop_key(&mut self, key: &DeviceKey) {
        self.terminal.remove(key);
        if let Some(active) = self.active.remove(key) {
            self.queue_cleanup(
                active.session,
                Some((key.clone(), active.request_id, active.source)),
            );
        }
    }

    fn finish_key(&mut self, key: &DeviceKey) {
        if let Some(active) = self.active.remove(key) {
            let message = active.terminal.unwrap_or_else(|| {
                active
                    .end_reason
                    .unwrap_or("Native device helper ended unexpectedly")
                    .into()
            });
            self.last_error = Some(message.clone());
            self.terminal.insert(
                key.clone(),
                Terminal {
                    source: active.source.clone(),
                    label: active.label,
                    message,
                },
            );
            self.queue_cleanup(
                active.session,
                Some((key.clone(), active.request_id, active.source)),
            );
        }
    }

    pub fn stop_owner(&mut self, host: &str, vm: &str) {
        self.terminal
            .retain(|key, _| key.host != host || key.vm != vm);
        if self
            .dialog
            .as_ref()
            .is_some_and(|d| d.host == host && d.vm == vm)
        {
            self.close_dialog();
        }
        if self
            .pending
            .as_ref()
            .is_some_and(|p| p.host == host && p.vm == vm)
        {
            self.pending = None;
        }
        let keys: Vec<_> = self
            .active
            .keys()
            .filter(|k| k.host == host && k.vm == vm)
            .cloned()
            .collect();
        for key in keys {
            self.stop_key(&key);
        }
    }

    pub fn stop_host(&mut self, host: &str) {
        self.terminal.retain(|key, _| key.host != host);
        if self.dialog.as_ref().is_some_and(|d| d.host == host) {
            self.close_dialog();
        }
        if self.pending.as_ref().is_some_and(|p| p.host == host) {
            self.pending = None;
        }
        let keys: Vec<_> = self
            .active
            .keys()
            .filter(|k| k.host == host)
            .cloned()
            .collect();
        for key in keys {
            self.stop_key(&key);
        }
    }

    pub fn stop_local_sessions_for_login(&mut self, host: &str) {
        let keys: Vec<_> = self
            .active
            .keys()
            .filter(|key| key.host == host)
            .cloned()
            .collect();
        for key in keys {
            self.stop_key(&key);
        }
    }

    pub fn finish_all(&mut self, rt: &tokio::runtime::Runtime) {
        self.terminal.clear();
        self.close_dialog();
        self.pending = None;
        let active: Vec<_> = self.active.drain().collect();
        for (key, active) in active {
            self.queue_cleanup(
                active.session,
                Some((key, active.request_id, active.source)),
            );
        }
        let mut tasks = std::mem::take(&mut self.cleanup);
        rt.block_on(async {
            let _ = tokio::time::timeout(Duration::from_millis(4500), async {
                for cleanup in &mut tasks {
                    let _ = (&mut cleanup.task).await;
                }
            })
            .await;
        });
        for cleanup in tasks {
            if !cleanup.task.is_finished() {
                cleanup.task.abort();
            }
            if let Some((key, request_id, _)) = cleanup.owner {
                self.mark_release(&key.host, &key.vm, request_id);
            }
        }
    }

    pub fn show(&mut self, app: &mut App, ctx: &egui::Context) {
        let Some(mut dialog) = self.dialog.take() else {
            return;
        };
        let mut open = true;
        let mut enumerate = std::mem::take(&mut dialog.enumerate_on_open);
        let mut connect_iso = false;
        let mut connect_usb = false;
        let mut disconnect = None;
        let host = dialog.host.clone();
        let vm = dialog.vm.clone();
        let proxy_enabled = app.config.proxy.enabled;
        let preparing = self
            .awaiting_prepares
            .iter()
            .any(|(owner, machine, _)| owner == &host && machine == &vm);
        egui::Window::new(format!("Removable Devices — {}", dialog.name))
            .open(&mut open)
            .collapsible(false)
            .show(ctx, |ui| {
                ui.label("Local devices connect through the application to this VM.");
                if proxy_enabled {
                    ui.colored_label(
                        egui::Color32::LIGHT_RED,
                        "Native device redirection cannot use the configured connection proxy.",
                    );
                }
                if dialog.settings.is_none() {
                    ui.spinner();
                    ui.label("Loading VM devices…");
                }
                if preparing {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Preparing local device; waiting for the VM task…");
                    });
                }
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut dialog.page, DevicePage::Iso, "Local ISO image");
                    ui.selectable_value(&mut dialog.page, DevicePage::Usb, "Local USB devices");
                });
                if let Some(settings) = &dialog.settings {
                    ui.separator();
                    if dialog.page == DevicePage::Iso {
                        ui.strong("Local ISO image");
                        let drives: Vec<_> = settings
                            .devices
                            .iter()
                            .filter(|d| d.type_name == "VirtualCdrom")
                            .collect();
                        if drives.is_empty() {
                            ui.weak("Add a CD/DVD drive in Virtual Machine Settings first.");
                        }
                        for drive in drives {
                            ui.radio_value(
                                &mut dialog.selected_cdrom,
                                Some(drive.key),
                                drive.label.as_deref().unwrap_or("CD/DVD drive"),
                            );
                        }
                        ui.horizontal(|ui| {
                            if ui
                                .add_enabled(
                                    !proxy_enabled && !preparing && dialog.selected_cdrom.is_some(),
                                    egui::Button::new("Choose ISO…"),
                                )
                                .clicked()
                            {
                                if let Some(path) = rfd::FileDialog::new()
                                    .add_filter("ISO image", &["iso"])
                                    .pick_file()
                                {
                                    dialog.iso = Some(path);
                                    connect_iso = true;
                                }
                            }
                            if let Some(path) = &dialog.iso {
                                ui.label(
                                    path.file_name()
                                        .and_then(|n| n.to_str())
                                        .unwrap_or("Selected ISO"),
                                );
                            }
                        });
                    } else {
                        ui.strong("Local USB devices");
                        enumerate |= ui
                            .add_enabled(
                                dialog.enumeration.is_none(),
                                egui::Button::new("Refresh local USB devices"),
                            )
                            .clicked();
                        if dialog.enumeration.is_some() {
                            ui.spinner();
                            ui.label("Loading local USB devices…");
                        }
                        for device in &dialog.usb {
                            ui.radio_value(
                                &mut dialog.selected_usb,
                                Some(device.key.clone()),
                                &device.label,
                            );
                        }
                        connect_usb = ui
                            .add_enabled(
                                !proxy_enabled && !preparing && dialog.selected_usb.is_some(),
                                egui::Button::new("Connect local USB"),
                            )
                            .clicked();
                    }
                }
                if !dialog.error.is_empty() {
                    ui.colored_label(egui::Color32::LIGHT_RED, &dialog.error);
                }
                ui.separator();
                ui.strong("Local connections");
                for (key, active) in self
                    .active
                    .iter()
                    .filter(|(k, _)| k.host == host && k.vm == vm)
                {
                    ui.horizontal(|ui| {
                        ui.label(format!(
                            "{} ({}) — {}",
                            active.label, key.device, active.status
                        ));
                        if ui.button("Disconnect").clicked() {
                            disconnect = Some(key.clone());
                        }
                    });
                }
                for (key, terminal) in self
                    .terminal
                    .iter()
                    .filter(|(key, _)| key.host == host && key.vm == vm)
                {
                    ui.colored_label(
                        egui::Color32::LIGHT_RED,
                        format!("{} ({}) — {}", terminal.label, key.device, terminal.message),
                    );
                }
            });
        if enumerate && open {
            let id = self.next_id();
            match NativeSession::start(&app.rt, Request::ListUsb { request_id: id }) {
                Ok(session) => {
                    if let Some(old) = dialog.enumeration.replace(session) {
                        self.queue_cleanup(old, None);
                    }
                    dialog.error.clear();
                }
                Err(error) => dialog.error = error,
            }
        }
        let source = if connect_iso {
            dialog
                .selected_cdrom
                .zip(dialog.iso.clone())
                .map(|(cdrom, path)| Source::Iso { path, cdrom })
        } else if connect_usb {
            dialog
                .selected_usb
                .as_ref()
                .and_then(|key| dialog.usb.iter().find(|d| &d.key == key))
                .map(|device| Source::Usb {
                    key: device.key.clone(),
                    label: device.label.clone(),
                })
        } else {
            None
        };
        if open {
            self.dialog = Some(dialog);
        } else {
            if let Some(pending) = self.pending.take() {
                let _ = app.net_tx.send(HostRequest {
                    host: pending.host,
                    generation: pending.generation,
                    request: NetRequest::VmTaskCancel {
                        vm: pending.vm,
                        request_id: pending.request_id,
                        owner: VmTaskOwner::NativePrepare,
                    },
                });
            }
            if let Some(session) = dialog.enumeration.take() {
                self.queue_cleanup(session, None);
            }
        }
        if let Some(key) = disconnect {
            self.stop_key(&key);
        }
        if let Some(source) = source.filter(|_| open) {
            if proxy_enabled {
                if let Some(dialog) = self.dialog.as_mut() {
                    dialog.error =
                        "Native device redirection cannot use the configured connection proxy"
                            .into();
                }
            } else {
                match self.begin_prepare(&host, &vm, source) {
                    Ok((request_id, kind)) => {
                        if let Some(pending) = self.pending.as_mut() {
                            pending.generation = app.generation(&host);
                        }
                        app.request(
                            &host,
                            NetRequest::NativePrepare {
                                vm: vm.clone(),
                                request_id,
                                kind,
                            },
                        );
                    }
                    Err(error) => {
                        if let Some(dialog) = self.dialog.as_mut() {
                            dialog.error = error.into();
                        }
                    }
                }
            }
        }
    }
}

fn ticket_for(ticket: vcenter::settings::RemoteDeviceTicket) -> Result<RemoteTicket, String> {
    let url = ticket
        .url
        .or_else(|| ticket.ticket.starts_with("wss://").then_some(ticket.ticket))
        .ok_or("vCenter did not return a secure native-device URL")?;
    let parsed =
        url::Url::parse(&url).map_err(|_| "vCenter returned an invalid native-device URL")?;
    let host = ticket
        .host
        .or_else(|| parsed.host_str().map(str::to_owned))
        .ok_or("vCenter did not identify the native-device host")?;
    let ssl_thumbprint = ticket
        .ssl_thumbprint
        .ok_or("vCenter did not return a native-device certificate thumbprint")?;
    let remote = RemoteTicket {
        url,
        host,
        ssl_thumbprint,
        proxy: None,
    };
    remote
        .validate()
        .map_err(|_| String::from("vCenter returned an invalid native-device ticket"))?;
    log::info!(
        "native device target host: {}",
        parsed.host_str().unwrap_or_default()
    );
    Ok(remote)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    fn settings() -> VmSettings {
        VmSettings {
            name: "fixture".into(),
            guest_id: "otherGuest".into(),
            change_version: "1".into(),
            cpu_count: 1,
            cores_per_socket: None,
            memory_mb: 1024,
            power_state: "poweredOn".into(),
            cpu_hot_add_enabled: false,
            memory_hot_add_enabled: false,
            tools_sync_time_with_host: None,
            devices: Vec::new(),
        }
    }

    fn prepared() -> NativePreparation {
        NativePreparation {
            ticket: vcenter::settings::RemoteDeviceTicket {
                ticket: "wss://fixture.test/ticket".into(),
                host: Some("fixture.test".into()),
                port: None,
                ssl_thumbprint: None,
                ssl_certificate: None,
                url: None,
            },
            device_id: "USB".into(),
        }
    }

    fn injected_usb(ui: &mut RemovableUi, id: u64) -> tokio::sync::mpsc::Sender<DeviceEvent> {
        ui.inject_active_usb_for_test("vc.test", "vm-1", id)
    }

    #[test]
    fn disconnected_reason_survives_cleanup_and_dialog_reopen() {
        let mut app = App::from_config(crate::config::Config::default(), None);
        let mut ui = RemovableUi::default();
        ui.open(&app.rt, "vc.test", "vm-1", "VM", DevicePage::Usb);
        let events = injected_usb(&mut ui, 7);
        events
            .try_send(DeviceEvent::Native(Event::Disconnected {
                request_id: 7,
                reason: 12,
                subreason: 34,
            }))
            .unwrap();
        events
            .try_send(DeviceEvent::Native(Event::Stopped { request_id: 7 }))
            .unwrap();
        events.try_send(DeviceEvent::Exited).unwrap();
        ui.pump();
        let key = DeviceKey {
            host: "vc.test".into(),
            vm: "vm-1".into(),
            device: "USB".into(),
        };
        assert!(ui.active.is_empty());
        assert_eq!(
            ui.terminal[&key].message,
            "Native device disconnected (reason 12, subreason 34)"
        );
        ui.close_dialog();
        ui.open(&app.rt, "vc.test", "vm-1", "VM", DevicePage::Usb);
        let ctx = egui::Context::default();
        let output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(800.0, 600.0),
                )),
                ..Default::default()
            },
            |_root| ui.show(&mut app, &ctx),
        );
        output.drop_without_applying_deltas();
        let output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(800.0, 600.0),
                )),
                ..Default::default()
            },
            |_root| ui.show(&mut app, &ctx),
        );
        let visible = output.shapes.iter().any(|shape| match &shape.shape {
            egui::Shape::Text(text) => text.galley.text().contains("reason 12, subreason 34"),
            _ => false,
        });
        output.drop_without_applying_deltas();
        assert!(visible);
    }

    #[test]
    fn mapped_error_wins_over_trailing_eof_and_retry_clears_status() {
        let rt = runtime();
        let mut ui = RemovableUi::default();
        let info = ui.open(&rt, "vc.test", "vm-1", "VM", DevicePage::Usb);
        ui.on_info("vc.test", "vm-1", info, Ok(settings()));
        let events = injected_usb(&mut ui, 8);
        events
            .try_send(DeviceEvent::Native(Event::Error {
                request_id: 8,
                code: "usb_device_not_present".into(),
            }))
            .unwrap();
        events.try_send(DeviceEvent::Exited).unwrap();
        ui.pump();
        let key = DeviceKey {
            host: "vc.test".into(),
            vm: "vm-1".into(),
            device: "USB".into(),
        };
        assert_eq!(
            ui.terminal[&key].message,
            "The selected USB device is no longer available"
        );
        rt.block_on(async { tokio::task::yield_now().await });
        ui.pump();
        ui.begin_prepare(
            "vc.test",
            "vm-1",
            Source::Usb {
                key: "fixture-key".into(),
                label: "SanDisk Ultra".into(),
            },
        )
        .unwrap();
        assert!(!ui.terminal.contains_key(&key));
    }

    #[test]
    fn unexpected_exit_is_visible_but_explicit_disconnect_clears_diagnostic() {
        let rt = runtime();
        let mut ui = RemovableUi::default();
        ui.open(&rt, "vc.test", "vm-1", "VM", DevicePage::Usb);
        let events = injected_usb(&mut ui, 9);
        events.try_send(DeviceEvent::Exited).unwrap();
        ui.pump();
        let key = DeviceKey {
            host: "vc.test".into(),
            vm: "vm-1".into(),
            device: "USB".into(),
        };
        assert_eq!(
            ui.terminal[&key].message,
            "Native device helper exited unexpectedly"
        );
        ui.stop_key(&key);
        assert!(!ui.terminal.contains_key(&key));
        let events = injected_usb(&mut ui, 10);
        events
            .try_send(DeviceEvent::Failed("Native device connection timed out"))
            .unwrap();
        events
            .try_send(DeviceEvent::Native(Event::Stopped { request_id: 10 }))
            .unwrap();
        ui.pump();
        assert_eq!(
            ui.terminal[&key].message,
            "Native device connection timed out"
        );
        ui.stop_owner("vc.test", "vm-1");
        assert!(!ui.terminal.contains_key(&key));
        ui.open(&rt, "vc.test", "vm-1", "VM", DevicePage::Usb);
        let sender = injected_usb(&mut ui, 12);
        sender
            .try_send(DeviceEvent::Native(Event::Stopped { request_id: 12 }))
            .unwrap();
        ui.pump();
        assert_eq!(
            ui.terminal[&key].message,
            "Native device helper stopped unexpectedly"
        );
    }

    #[test]
    fn closed_event_channel_is_reported_as_unexpected_exit() {
        let rt = runtime();
        let mut ui = RemovableUi::default();
        ui.open(&rt, "vc.test", "vm-1", "VM", DevicePage::Usb);
        let sender = injected_usb(&mut ui, 11);
        drop(sender);
        ui.pump();
        let key = DeviceKey {
            host: "vc.test".into(),
            vm: "vm-1".into(),
            device: "USB".into(),
        };
        assert_eq!(
            ui.terminal[&key].message,
            "Native device helper exited unexpectedly"
        );
    }

    #[test]
    fn usb_connect_button_dispatches_the_selected_device() {
        let mut app = App::from_config(crate::config::Config::default(), None);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        app.net_tx = tx;
        let mut devices = RemovableUi::default();
        let info = devices.open(&app.rt, "vc.test", "vm-1", "VM", DevicePage::Usb);
        devices.on_info("vc.test", "vm-1", info, Ok(settings()));
        let dialog = devices.dialog.as_mut().unwrap();
        dialog.usb = vec![UsbDevice {
            key: "fixture-key".into(),
            label: "Fixture USB".into(),
        }];
        dialog.selected_usb = Some("fixture-key".into());
        let ctx = egui::Context::default();
        let render = |devices: &mut RemovableUi, app: &mut App, events| {
            let output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(800.0, 600.0),
                    )),
                    events,
                    ..Default::default()
                },
                |_ui| devices.show(app, &ctx),
            );
            let position = output.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.text() == "Connect local USB" => {
                    Some(text.pos + text.galley.size() / 2.0)
                }
                _ => None,
            });
            output.drop_without_applying_deltas();
            position
        };
        render(&mut devices, &mut app, vec![]);
        let position = render(&mut devices, &mut app, vec![]).expect("USB action must be visible");
        let button = |pressed| egui::Event::PointerButton {
            pos: position,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        render(
            &mut devices,
            &mut app,
            vec![egui::Event::PointerMoved(position), button(true)],
        );
        render(&mut devices, &mut app, vec![button(false)]);
        let request = rx.try_recv().expect("USB action must dispatch a request");
        assert_eq!(request.host, "vc.test");
        assert!(
            matches!(request.request, NetRequest::NativePrepare { vm, kind: NativeDeviceKind::Usb, .. } if vm == "vm-1")
        );
        assert!(
            matches!(&devices.pending.as_ref().unwrap().source, Source::Usb { key, .. } if key == "fixture-key")
        );
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn canceled_preparation_releases_lease_without_starting_helper() {
        let rt = runtime();
        let mut ui = RemovableUi::default();
        let info = ui.open(&rt, "vc.test", "vm-1", "VM", DevicePage::Usb);
        ui.on_info("vc.test", "vm-1", info, Ok(settings()));
        let source = Source::Usb {
            key: "fixture-usb".into(),
            label: "Fixture".into(),
        };
        let (request_id, _) = ui.begin_prepare("vc.test", "vm-1", source.clone()).unwrap();
        assert!(ui.begin_prepare("vc.test", "vm-1", source).is_err());
        assert!(ui.host_busy("vc.test"));
        ui.close_dialog();
        assert!(!ui.dialog_open());
        assert_eq!(ui.awaiting_prepares().len(), 1);
        ui.on_prepared(&rt, "vc.test", "vm-1", request_id, Ok(prepared()), false);
        assert!(ui.awaiting_prepares().is_empty());
        assert_eq!(
            ui.unsent_releases(),
            [("vc.test".into(), "vm-1".into(), request_id)]
        );
        assert!(ui.active.is_empty());
    }

    #[test]
    fn manual_login_keeps_pending_server_operation_owned() {
        let rt = runtime();
        let mut ui = RemovableUi::default();
        let info = ui.open(&rt, "vc.test", "vm-1", "VM", DevicePage::Usb);
        ui.on_info("vc.test", "vm-1", info, Ok(settings()));
        let (id, _) = ui
            .begin_prepare(
                "vc.test",
                "vm-1",
                Source::Usb {
                    key: "fixture".into(),
                    label: "USB".into(),
                },
            )
            .unwrap();
        ui.stop_local_sessions_for_login("vc.test");
        assert!(ui.dialog_open());
        assert_eq!(ui.pending.as_ref().unwrap().request_id, id);
        assert!(ui.host_operation_pending("vc.test"));
        assert!(!ui.host_helper_busy("vc.test"));
    }

    #[test]
    fn failed_preparation_still_retries_possible_rollback_lease() {
        let rt = runtime();
        let mut ui = RemovableUi::default();
        let info = ui.open(&rt, "vc.test", "vm-1", "VM", DevicePage::Usb);
        ui.on_info("vc.test", "vm-1", info, Ok(settings()));
        let (id, _) = ui
            .begin_prepare(
                "vc.test",
                "vm-1",
                Source::Usb {
                    key: "fixture".into(),
                    label: "USB".into(),
                },
            )
            .unwrap();
        ui.on_prepared(
            &rt,
            "vc.test",
            "vm-1",
            id,
            Err(NetError::Authentication),
            false,
        );
        assert_eq!(
            ui.unsent_releases(),
            [("vc.test".into(), "vm-1".into(), id)]
        );
    }

    #[test]
    fn stale_generation_preparation_is_released_by_owner() {
        let mut ui = RemovableUi::default();
        ui.mark_release("vc.test", "vm-1", 9);
        assert_eq!(ui.unsent_releases().len(), 1);
        ui.release_result("vc.test", "vm-1", 9, Err(NetError::Authentication));
        assert!(ui.has_releases());
        ui.retry_releases("vc.test");
        assert_eq!(ui.unsent_releases().len(), 1);
        ui.release_result("vc.test", "vm-1", 9, Ok(NativeReleaseOutcome::Restored));
        assert!(!ui.has_releases());
    }

    #[test]
    fn failed_release_shows_safe_reason_and_retry_queues_same_lease() {
        let mut ui = RemovableUi::default();
        ui.mark_release("vc.test", "vm-1", 12);
        assert_eq!(ui.unsent_releases().len(), 1);
        ui.release_result(
            "vc.test",
            "vm-1",
            12,
            Err(NetError::Message(
                "api error 409: VI task failed (InvalidDeviceSpec)".into(),
            )),
        );
        assert!(ui.release_failures()[0].3.contains("InvalidDeviceSpec"));
        ui.retry_releases("vc.test");
        assert!(ui.release_failures().is_empty());
        assert_eq!(
            ui.unsent_releases(),
            [("vc.test".into(), "vm-1".into(), 12)]
        );
        ui.release_result(
            "vc.test",
            "vm-1",
            12,
            Err(NetError::Message("ticket://private-value".into())),
        );
        assert!(!ui.release_failures()[0].3.contains("private-value"));
        ui.retry_releases("vc.test");
        assert_eq!(ui.unsent_releases().len(), 1);
        ui.release_result("vc.test", "vm-1", 12, Ok(NativeReleaseOutcome::Restored));
        assert!(!ui.has_releases());
    }

    #[test]
    fn invalid_ticket_sets_error_and_releases_prepared_lease() {
        let rt = runtime();
        let mut ui = RemovableUi::default();
        let info = ui.open(&rt, "vc.test", "vm-1", "VM", DevicePage::Usb);
        ui.on_info("vc.test", "vm-1", info, Ok(settings()));
        let (request_id, _) = ui
            .begin_prepare(
                "vc.test",
                "vm-1",
                Source::Usb {
                    key: "fixture".into(),
                    label: "USB".into(),
                },
            )
            .unwrap();
        ui.on_prepared(&rt, "vc.test", "vm-1", request_id, Ok(prepared()), false);
        assert!(ui.dialog.as_ref().unwrap().error.contains("thumbprint"));
        assert_eq!(ui.unsent_releases().len(), 1);
        assert!(ui.active.is_empty());
    }
}
