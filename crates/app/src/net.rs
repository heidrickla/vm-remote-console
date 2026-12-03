//! The vCenter REST actor: owns the `VCenterClient` on the tokio runtime and
//! answers UI requests. Results go back through a single event channel; every
//! error string embeds the `UNVERIFIED_CERT_SHA256:` marker when a certificate
//! was rejected, so the UI can offer an accept-and-remember prompt.

use mks::tls::TlsPolicy;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};
use tokio::sync::mpsc;
use vcenter::{
    CdromBacking, CdromDevice, ConsoleTicket, DatastoreFile, DatastoreInfo, GuestIdentity,
    PowerInfo, SnapshotInfo, VCenterClient, VcError, VmSummary,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VmTaskOwner {
    NativePrepare,
    NativeRelease,
    SettingsSave,
}

#[derive(Clone)]
struct TaskControl {
    generation: u64,
    vm: String,
    request_id: u64,
    owner: VmTaskOwner,
    action: TaskAction,
}

#[derive(Clone)]
enum TaskAction {
    Answer { question_id: String, choice: String },
    Cancel,
    Login(LoginAttempt),
}

#[derive(Clone)]
struct LoginAttempt {
    generation: u64,
    host: String,
    username: String,
    password: String,
    thumbprint: Option<String>,
    proxy: Option<mks::proxy::ProxyConfig>,
}

struct RecoveryCoordinator {
    intent_epoch: Arc<AtomicU64>,
    highest_login_generation: u64,
    latest_successful_login: Option<u64>,
    superseded_clients: Vec<VCenterClient>,
    handled_logins: Vec<u64>,
    pending_login: Option<LoginAttempt>,
    unverified_candidate_task_access: Option<u64>,
}

impl RecoveryCoordinator {
    fn new(generation: u64, intent_epoch: Arc<AtomicU64>) -> Self {
        Self {
            intent_epoch,
            highest_login_generation: generation,
            latest_successful_login: None,
            superseded_clients: Vec::new(),
            handled_logins: Vec::new(),
            pending_login: None,
            unverified_candidate_task_access: None,
        }
    }
}

pub enum NetRequest {
    NativeInfo {
        vm: String,
        request_id: u64,
    },
    NativePrepare {
        vm: String,
        request_id: u64,
        kind: NativeDeviceKind,
    },
    NativeRelease {
        vm: String,
        request_id: u64,
    },
    VmQuestionAnswer {
        vm: String,
        request_id: u64,
        owner: VmTaskOwner,
        question_id: String,
        choice: String,
    },
    VmTaskCancel {
        vm: String,
        request_id: u64,
        owner: VmTaskOwner,
    },
    SettingsLoad {
        request_id: u64,
        vm: String,
    },
    SettingsTargets {
        request_id: u64,
        vm: String,
    },
    SettingsSave {
        request_id: u64,
        vm: String,
        change: vcenter::settings::VmSettingsChange,
    },
    IsoFiles {
        request_id: u64,
        vm: String,
        datastore: String,
    },
    Login {
        host: String,
        username: String,
        password: String,
        thumbprint: Option<String>,
        proxy: Option<mks::proxy::ProxyConfig>,
    },
    ListVms,
    Power {
        vm: String,
        action: String,
    },
    Ticket {
        vm: String,
        ticket_id: u64,
    },
    GuestInfo {
        vm: String,
    },
    Cdroms {
        vm: String,
    },
    SetCdrom {
        vm: String,
        cdrom: String,
        iso: Option<String>,
        connect: bool,
    },
    Datastores,
    DsFiles {
        datastore: String,
        path: Option<String>,
    },
    Snapshots {
        vm: String,
    },
    SnapshotOp {
        vm: String,
        op: String,
        name: String,
        desc: String,
    },
    Disconnect,
}

#[derive(Clone, Copy)]
pub enum NativeDeviceKind {
    Iso { cdrom: i64 },
    Usb,
}
pub struct NativePreparation {
    pub ticket: vcenter::settings::RemoteDeviceTicket,
    pub device_id: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeReleaseOutcome {
    Restored,
    Superseded,
}

struct NativeLease {
    vm: String,
    node: String,
    cdrom: Option<CdromLease>,
}

struct CdromLease {
    key: i64,
    original_backing: Option<Value>,
    original_connected: Option<bool>,
    original_signature: DeviceSignature,
    installed_signatures: Vec<DeviceSignature>,
    changed: bool,
}

#[derive(Clone, PartialEq, Eq)]
struct DeviceSignature {
    backing: Option<Value>,
    controller: Option<Value>,
    unit: Option<Value>,
}

impl DeviceSignature {
    fn of(device: &Value) -> Self {
        Self {
            backing: device.get("backing").cloned(),
            controller: device.get("controllerKey").cloned(),
            unit: device.get("unitNumber").cloned(),
        }
    }
}

#[derive(Debug)]
pub enum NetError {
    Authentication,
    Certificate(String),
    Message(String),
}
impl std::fmt::Display for NetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Authentication => f.write_str("Login was refused; enter your credentials again"),
            Self::Certificate(_) => f.write_str("Certificate not verified"),
            Self::Message(message) => f.write_str(message),
        }
    }
}
impl From<String> for NetError {
    fn from(message: String) -> Self {
        Self::Message(message)
    }
}
impl From<&str> for NetError {
    fn from(message: &str) -> Self {
        Self::Message(message.into())
    }
}

pub enum NetEvent {
    NativeInfo {
        vm: String,
        request_id: u64,
        result: Result<vcenter::settings::VmSettings, NetError>,
    },
    NativePrepared {
        vm: String,
        request_id: u64,
        result: Result<NativePreparation, NetError>,
    },
    NativeReleased {
        vm: String,
        request_id: u64,
        result: Result<NativeReleaseOutcome, NetError>,
    },
    VmTaskQuestion {
        vm: String,
        request_id: u64,
        owner: VmTaskOwner,
        question: vcenter::settings::VmQuestion,
    },
    VmQuestionAnswerFailed {
        vm: String,
        request_id: u64,
        owner: VmTaskOwner,
        message: String,
    },
    VmQuestionAnswered {
        vm: String,
        request_id: u64,
        owner: VmTaskOwner,
    },
    VmTaskQuestionCleared {
        vm: String,
        request_id: u64,
        owner: VmTaskOwner,
    },
    VmTaskAuthenticationRequired {
        vm: String,
        request_id: u64,
        owner: VmTaskOwner,
    },
    SettingsLoaded {
        request_id: u64,
        vm: String,
        result: Result<vcenter::settings::VmSettings, NetError>,
    },
    SettingsTargets {
        request_id: u64,
        vm: String,
        result: Result<vcenter::settings::DeviceTargets, NetError>,
    },
    SettingsSaved {
        request_id: u64,
        vm: String,
        result: Result<(), NetError>,
    },
    IsoFiles {
        request_id: u64,
        vm: String,
        datastore: String,
        result: Result<Vec<vcenter::settings::IsoFile>, NetError>,
    },
    Login {
        result: Result<(), NetError>,
    },
    VmList {
        result: Result<Vec<VmSummary>, NetError>,
    },
    Power {
        vm: String,
        action: String,
        result: Result<(), NetError>,
    },
    Ticket {
        vm: String,
        ticket_id: u64,
        result: Result<ConsoleTicket, NetError>,
    },
    GuestInfo {
        vm: String,
        result: Result<(Option<PowerInfo>, Option<GuestIdentity>), NetError>,
    },
    Cdroms {
        vm: String,
        result: Result<Vec<CdromDevice>, NetError>,
    },
    CdromSet {
        vm: String,
        cdrom: String,
        result: Result<(), NetError>,
    },
    Datastores {
        result: Result<Vec<DatastoreInfo>, NetError>,
    },
    DsFiles {
        datastore: String,
        path: Option<String>,
        result: Result<Vec<DatastoreFile>, NetError>,
    },
    Snapshots {
        vm: String,
        result: Result<Vec<SnapshotInfo>, NetError>,
    },
    SnapshotOp {
        vm: String,
        op: String,
        result: Result<(), NetError>,
    },
    Disconnected,
}

pub struct HostRequest {
    pub generation: u64,
    pub host: String,
    pub request: NetRequest,
}
pub struct HostEvent {
    pub generation: u64,
    pub host: String,
    pub event: NetEvent,
}

pub async fn run(mut rx: mpsc::UnboundedReceiver<HostRequest>, tx: mpsc::Sender<HostEvent>) {
    struct HostChannels {
        requests: mpsc::UnboundedSender<(u64, NetRequest)>,
        controls: mpsc::UnboundedSender<TaskControl>,
        intent_epoch: Arc<AtomicU64>,
    }
    let mut hosts = HashMap::<String, HostChannels>::new();
    let mut workers = tokio::task::JoinSet::new();
    while let Some(request) = rx.recv().await {
        let host = request.host;
        if matches!(&request.request, NetRequest::Login { host: target, .. } if target != &host) {
            let _ = tx
                .send(HostEvent {
                    generation: request.generation,
                    host,
                    event: NetEvent::Login {
                        result: Err("Login target does not match the selected host".into()),
                    },
                })
                .await;
            continue;
        }
        let channels = hosts.entry(host.clone()).or_insert_with(|| {
            let (req_tx, req_rx) = mpsc::unbounded_channel();
            let (control_tx, control_rx) = mpsc::unbounded_channel();
            let intent_epoch = Arc::new(AtomicU64::new(0));
            let (evt_tx, mut evt_rx) = mpsc::channel(8);
            let output = tx.clone();
            let actor_intent = intent_epoch.clone();
            workers.spawn(async move {
                let actor = run_host(req_rx, control_rx, evt_tx, actor_intent);
                let forward = async move {
                    while let Some((generation, event)) = evt_rx.recv().await {
                        if output
                            .send(HostEvent {
                                host: host.clone(),
                                generation,
                                event,
                            })
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                };
                tokio::join!(actor, forward);
            });
            HostChannels {
                requests: req_tx,
                controls: control_tx,
                intent_epoch,
            }
        });
        if matches!(
            &request.request,
            NetRequest::Login { .. } | NetRequest::Disconnect
        ) {
            channels
                .intent_epoch
                .fetch_max(request.generation, Ordering::SeqCst);
        }
        let action = match &request.request {
            NetRequest::VmQuestionAnswer {
                question_id,
                choice,
                ..
            } => Some(TaskAction::Answer {
                question_id: question_id.clone(),
                choice: choice.clone(),
            }),
            NetRequest::VmTaskCancel { .. } => Some(TaskAction::Cancel),
            NetRequest::Login {
                host,
                username,
                password,
                thumbprint,
                proxy,
            } => {
                let _ = channels.controls.send(TaskControl {
                    generation: request.generation,
                    vm: String::new(),
                    request_id: 0,
                    owner: VmTaskOwner::SettingsSave,
                    action: TaskAction::Login(LoginAttempt {
                        generation: request.generation,
                        host: host.clone(),
                        username: username.clone(),
                        password: password.clone(),
                        thumbprint: thumbprint.clone(),
                        proxy: proxy.clone(),
                    }),
                });
                None
            }
            _ => None,
        };
        if let Some(action) = action {
            let (vm, request_id, owner) = match request.request {
                NetRequest::VmQuestionAnswer {
                    vm,
                    request_id,
                    owner,
                    ..
                }
                | NetRequest::VmTaskCancel {
                    vm,
                    request_id,
                    owner,
                } => (vm, request_id, owner),
                _ => unreachable!(),
            };
            let _ = channels.controls.send(TaskControl {
                generation: request.generation,
                vm,
                request_id,
                owner,
                action,
            });
        } else {
            let _ = channels
                .requests
                .send((request.generation, request.request));
        }
    }
    // Dropping senders lets each host actor restore its leases before exit.
    drop(hosts);
    while workers.join_next().await.is_some() {}
}

fn error_string(e: &VcError) -> NetError {
    if e.is_authentication_error() {
        return NetError::Authentication;
    }
    match e.unverified_thumbprint() {
        Some(fp) => NetError::Certificate(fp),
        None => NetError::Message(e.to_string()),
    }
}

impl NetEvent {
    pub fn needs_login(&self) -> bool {
        let error = match self {
            Self::NativeInfo { result, .. } => result.as_ref().err(),
            Self::NativePrepared { result, .. } => result.as_ref().err(),
            Self::NativeReleased { result, .. } => result.as_ref().err(),
            Self::VmTaskQuestion { .. }
            | Self::VmQuestionAnswerFailed { .. }
            | Self::VmQuestionAnswered { .. }
            | Self::VmTaskQuestionCleared { .. }
            | Self::VmTaskAuthenticationRequired { .. } => None,
            Self::SettingsLoaded { result, .. } => result.as_ref().err(),
            Self::SettingsTargets { result, .. } => result.as_ref().err(),
            Self::SettingsSaved { result, .. } => result.as_ref().err(),
            Self::IsoFiles { result, .. } => result.as_ref().err(),
            Self::Login { result }
            | Self::Power { result, .. }
            | Self::CdromSet { result, .. }
            | Self::SnapshotOp { result, .. } => result.as_ref().err(),
            Self::VmList { result } => result.as_ref().err(),
            Self::Ticket { result, .. } => result.as_ref().err(),
            Self::GuestInfo { result, .. } => result.as_ref().err(),
            Self::Cdroms { result, .. } => result.as_ref().err(),
            Self::Datastores { result } => result.as_ref().err(),
            Self::DsFiles { result, .. } => result.as_ref().err(),
            Self::Snapshots { result, .. } => result.as_ref().err(),
            Self::Disconnected => None,
        };
        matches!(error, Some(NetError::Authentication))
    }
}

struct ScopedEvents<'a> {
    generation: u64,
    output: &'a mpsc::Sender<(u64, NetEvent)>,
}
impl ScopedEvents<'_> {
    async fn send(&self, event: NetEvent) -> Result<(), ()> {
        self.output
            .send((self.generation, event))
            .await
            .map_err(|_| ())
    }
}

struct TaskContext<'a> {
    vm: &'a str,
    request_id: u64,
    owner: VmTaskOwner,
    events: &'a ScopedEvents<'a>,
    controls: &'a mut mpsc::UnboundedReceiver<TaskControl>,
    recovery: &'a mut RecoveryCoordinator,
    cancelled: bool,
    pending_answer: Option<(String, String)>,
}

impl TaskContext<'_> {
    fn checked_action(&self, control: TaskControl) -> Option<TaskAction> {
        match &control.action {
            TaskAction::Login(login) => (control.generation == login.generation
                && login.generation == self.recovery.intent_epoch.load(Ordering::SeqCst)
                && login.generation > self.recovery.highest_login_generation)
                .then_some(control.action),
            _ => (control.generation == self.events.generation
                && control.vm == self.vm
                && control.request_id == self.request_id
                && control.owner == self.owner)
                .then_some(control.action),
        }
    }

    fn ingest_control(&mut self, control: TaskControl) {
        let Some(action) = self.checked_action(control) else {
            return;
        };
        match action {
            TaskAction::Cancel => self.cancelled = true,
            TaskAction::Answer {
                question_id,
                choice,
            } => {
                self.pending_answer = Some((question_id, choice));
            }
            TaskAction::Login(login) => {
                if self
                    .recovery
                    .pending_login
                    .as_ref()
                    .is_none_or(|pending| login.generation > pending.generation)
                {
                    if let Some(old) = self.recovery.pending_login.replace(login) {
                        self.recovery.handled_logins.push(old.generation);
                    }
                } else {
                    self.recovery.handled_logins.push(login.generation);
                }
            }
        }
    }

    fn drain_controls(&mut self) {
        while let Ok(control) = self.controls.try_recv() {
            self.ingest_control(control);
        }
    }

    fn take_answer(&mut self, question: Option<&vcenter::settings::VmQuestion>) -> Option<String> {
        self.drain_controls();
        let question = question?;
        let (question_id, choice) = self.pending_answer.take()?;
        (question.id == question_id && question.choices.iter().any(|item| item.key == choice))
            .then_some(choice)
    }
}

async fn apply_explicit_login(client: &mut VCenterClient, context: &mut TaskContext<'_>) -> bool {
    context.drain_controls();
    let Some(login) = context.recovery.pending_login.take() else {
        return false;
    };
    let generation = login.generation;
    if generation <= context.recovery.highest_login_generation
        || generation != context.recovery.intent_epoch.load(Ordering::SeqCst)
    {
        context.recovery.handled_logins.push(generation);
        return false;
    }
    context.recovery.highest_login_generation = generation;
    context.recovery.handled_logins.push(generation);
    match connect(
        login.host,
        login.username,
        login.password,
        login.thumbprint,
        login.proxy,
    )
    .await
    {
        Ok(mut replacement) => {
            if generation != context.recovery.intent_epoch.load(Ordering::SeqCst) {
                replacement.logout().await;
                return false;
            }
            let previous = std::mem::replace(client, replacement);
            context.recovery.superseded_clients.push(previous);
            context.recovery.latest_successful_login = Some(generation);
            context.recovery.unverified_candidate_task_access = Some(generation);
            true
        }
        Err(error) => {
            let _ = context
                .events
                .output
                .send((generation, NetEvent::Login { result: Err(error) }))
                .await;
            false
        }
    }
}

async fn wait_task_step(
    client: &mut VCenterClient,
    context: &mut TaskContext<'_>,
    delay: std::time::Duration,
) -> bool {
    if apply_explicit_login(client, context).await {
        return true;
    }
    tokio::select! {
        control = context.controls.recv() => {
            if let Some(control) = control {
                context.ingest_control(control);
            } else {
                tokio::time::sleep(delay).await;
            }
        }
        _ = tokio::time::sleep(delay) => {}
    }
    apply_explicit_login(client, context).await
}

async fn recover_task_auth(
    client: &mut VCenterClient,
    context: &mut TaskContext<'_>,
) -> Result<(), NetError> {
    let _ = context
        .events
        .send(NetEvent::VmTaskAuthenticationRequired {
            vm: context.vm.into(),
            request_id: context.request_id,
            owner: context.owner,
        })
        .await;
    loop {
        if apply_explicit_login(client, context).await {
            return Ok(());
        }
        let Some(control) = context.controls.recv().await else {
            return Err(NetError::Authentication);
        };
        context.ingest_control(control);
    }
}

async fn report_candidate_permission_denial(context: &mut TaskContext<'_>, error: &VcError) {
    if !matches!(error, VcError::Api { status: 403, body } if body == "Unauthorized") {
        return;
    }
    let Some(generation) = context.recovery.unverified_candidate_task_access.take() else {
        return;
    };
    let _ = context
        .events
        .output
        .send((
            generation,
            NetEvent::Login {
                result: Err(
                    "That account cannot access the running VM task; choose another account".into(),
                ),
            },
        ))
        .await;
}

async fn run_reconfiguration(
    client: &mut VCenterClient,
    vm: &str,
    change: &vcenter::settings::VmSettingsChange,
    context: &mut TaskContext<'_>,
) -> Result<(), NetError> {
    use vcenter::settings::VmTaskState;

    context.take_answer(None);
    if context.cancelled && context.owner == VmTaskOwner::NativePrepare {
        return Err("The local device request was canceled".into());
    }
    let task = client
        .start_reconfigure_vm(vm, change)
        .await
        .map_err(|error| error_string(&error))?;
    let mut shown_question = None::<String>;
    let mut answered_question = None::<String>;
    let mut reported_poll_error = false;
    loop {
        if apply_explicit_login(client, context).await {
            reported_poll_error = false;
        }
        let state = match client.vm_task_state(&task).await {
            Ok(state) => {
                reported_poll_error = false;
                state
            }
            Err(error) => {
                if error.is_authentication_error() {
                    recover_task_auth(client, context).await?;
                    reported_poll_error = false;
                    continue;
                }
                report_candidate_permission_denial(context, &error).await;
                // A transport/authentication error says nothing about the
                // server task. Keep its owner until a terminal state is read.
                if !reported_poll_error {
                    let _ = context
                        .events
                        .send(NetEvent::VmQuestionAnswerFailed {
                            vm: vm.into(),
                            request_id: context.request_id,
                            owner: context.owner,
                            message: format!(
                                "Task status is unavailable: {}",
                                error_string(&error)
                            ),
                        })
                        .await;
                    reported_poll_error = true;
                }
                if wait_task_step(client, context, std::time::Duration::from_secs(2)).await {
                    reported_poll_error = false;
                }
                continue;
            }
        };
        match state {
            VmTaskState::Success => {
                context.recovery.unverified_candidate_task_access = None;
                context.take_answer(None);
                if shown_question.is_some() {
                    let _ = context
                        .events
                        .send(NetEvent::VmTaskQuestionCleared {
                            vm: vm.into(),
                            request_id: context.request_id,
                            owner: context.owner,
                        })
                        .await;
                }
                return if context.cancelled && context.owner == VmTaskOwner::NativePrepare {
                    Err("The local device request was canceled".into())
                } else {
                    Ok(())
                };
            }
            VmTaskState::Error(error) => {
                context.recovery.unverified_candidate_task_access = None;
                if shown_question.is_some() {
                    let _ = context
                        .events
                        .send(NetEvent::VmTaskQuestionCleared {
                            vm: vm.into(),
                            request_id: context.request_id,
                            owner: context.owner,
                        })
                        .await;
                }
                return Err(error_string(&error));
            }
            VmTaskState::Queued | VmTaskState::Running => {}
        }
        if apply_explicit_login(client, context).await {
            continue;
        }
        match client.vm_question(vm).await {
            Ok(Some(question)) => {
                if shown_question.as_deref() != Some(&question.id) {
                    shown_question = Some(question.id.clone());
                    answered_question = None;
                    let _ = context
                        .events
                        .send(NetEvent::VmTaskQuestion {
                            vm: vm.into(),
                            request_id: context.request_id,
                            owner: context.owner,
                            question: question.clone(),
                        })
                        .await;
                }
                if apply_explicit_login(client, context).await {
                    continue;
                }
                let requested_answer = context.take_answer(Some(&question));
                let decline = (context.cancelled
                    && context.owner == VmTaskOwner::NativePrepare
                    && question.message_id.as_deref() == Some("msg.cdromdisconnect.locked"))
                .then(|| {
                    question
                        .choices
                        .iter()
                        .find(|choice| {
                            choice.label.eq_ignore_ascii_case("no")
                                || choice.key.eq_ignore_ascii_case("no")
                        })
                        .map(|choice| choice.key.clone())
                })
                .flatten();
                if let Some(choice) = decline.or(requested_answer) {
                    if answered_question.as_deref() != Some(&question.id) {
                        match client.answer_vm_question(vm, &question.id, &choice).await {
                            Ok(()) => {
                                answered_question = Some(question.id);
                                let _ = context
                                    .events
                                    .send(NetEvent::VmQuestionAnswered {
                                        vm: vm.into(),
                                        request_id: context.request_id,
                                        owner: context.owner,
                                    })
                                    .await;
                            }
                            Err(error) => {
                                if error.is_authentication_error() {
                                    let _ = context.events.send(NetEvent::VmQuestionAnswerFailed {
                                        vm: vm.into(), request_id: context.request_id,
                                        owner: context.owner,
                                        message: "Sign in again, then choose an answer to continue this VM task".into(),
                                    }).await;
                                    recover_task_auth(client, context).await?;
                                    continue;
                                }
                                report_candidate_permission_denial(context, &error).await;
                                let _ = context
                                    .events
                                    .send(NetEvent::VmQuestionAnswerFailed {
                                        vm: vm.into(),
                                        request_id: context.request_id,
                                        owner: context.owner,
                                        message: format!(
                                            "Could not submit VM answer: {}",
                                            error_string(&error)
                                        ),
                                    })
                                    .await;
                            }
                        }
                    }
                }
            }
            Ok(None) => {
                if shown_question.is_some() {
                    let _ = context
                        .events
                        .send(NetEvent::VmTaskQuestionCleared {
                            vm: vm.into(),
                            request_id: context.request_id,
                            owner: context.owner,
                        })
                        .await;
                }
                shown_question = None;
                answered_question = None;
                context.take_answer(None);
            }
            Err(error) => {
                if error.is_authentication_error() {
                    recover_task_auth(client, context).await?;
                    continue;
                }
                report_candidate_permission_denial(context, &error).await;
                let _ = context
                    .events
                    .send(NetEvent::VmQuestionAnswerFailed {
                        vm: vm.into(),
                        request_id: context.request_id,
                        owner: context.owner,
                        message: format!(
                            "VM question status is unavailable: {}",
                            error_string(&error)
                        ),
                    })
                    .await;
            }
        }
        wait_task_step(client, context, std::time::Duration::from_secs(1)).await;
    }
}

async fn run_host(
    mut rx: mpsc::UnboundedReceiver<(u64, NetRequest)>,
    mut controls: mpsc::UnboundedReceiver<TaskControl>,
    output: mpsc::Sender<(u64, NetEvent)>,
    intent_epoch: Arc<AtomicU64>,
) {
    let mut client: Option<VCenterClient> = None;
    let mut client_generation = None::<u64>;
    let mut leases = HashMap::<u64, NativeLease>::new();
    let mut handled_logins = HashSet::<u64>::new();
    while let Some((generation, req)) = rx.recv().await {
        if matches!(req, NetRequest::Login { .. }) && handled_logins.contains(&generation) {
            continue;
        }
        let tx = ScopedEvents {
            generation,
            output: &output,
        };
        let latest_intent = intent_epoch.load(Ordering::SeqCst);
        let stale = match &req {
            NetRequest::NativeRelease { .. } => false,
            NetRequest::Login { .. } | NetRequest::Disconnect => generation != latest_intent,
            _ => generation != latest_intent || client_generation != Some(generation),
        };
        if stale {
            if !matches!(req, NetRequest::Disconnect | NetRequest::Login { .. }) {
                let _ = tx
                    .send(net_error_event(
                        &req,
                        "Request belonged to an earlier login",
                    ))
                    .await;
            }
            continue;
        }
        let me = match &mut client {
            Some(c) => c,
            None => match req {
                NetRequest::Login {
                    host,
                    username,
                    password,
                    thumbprint,
                    proxy,
                } => {
                    let result = connect(host, username, password, thumbprint, proxy).await;
                    match result {
                        Ok(mut c) => {
                            if generation == intent_epoch.load(Ordering::SeqCst) {
                                client = Some(c);
                                client_generation = Some(generation);
                                let _ = tx.send(NetEvent::Login { result: Ok(()) }).await;
                            } else {
                                c.logout().await;
                            }
                        }
                        Err(e) => {
                            let _ = tx.send(NetEvent::Login { result: Err(e) }).await;
                        }
                    }
                    continue;
                }
                NetRequest::NativeRelease { vm, request_id }
                    if !leases.contains_key(&request_id) =>
                {
                    let _ = tx
                        .send(NetEvent::NativeReleased {
                            vm,
                            request_id,
                            result: Ok(NativeReleaseOutcome::Restored),
                        })
                        .await;
                    continue;
                }
                NetRequest::Disconnect => {
                    let _ = tx.send(NetEvent::Disconnected).await;
                    continue;
                }
                _ => {
                    let _ = tx
                        .send(net_error_event(&req, "not connected to vCenter"))
                        .await;
                    continue;
                }
            },
        };
        match req {
            NetRequest::VmQuestionAnswer { .. } | NetRequest::VmTaskCancel { .. } => {
                // The outer dispatcher routes these through the control lane.
            }
            NetRequest::NativeInfo { vm, request_id } => {
                let result = me.load_vm_settings(&vm).await.map_err(|e| error_string(&e));
                let _ = tx
                    .send(NetEvent::NativeInfo {
                        vm,
                        request_id,
                        result,
                    })
                    .await;
            }
            NetRequest::NativePrepare {
                vm,
                request_id,
                kind,
            } => {
                let occupied = leases.contains_key(&request_id)
                    || leases.values().any(|lease| {
                        lease.vm == vm
                            && match kind {
                                NativeDeviceKind::Iso { cdrom } => {
                                    lease.cdrom.as_ref().is_some_and(|drive| drive.key == cdrom)
                                }
                                NativeDeviceKind::Usb => lease.node == "USB",
                            }
                    });
                let result = if occupied {
                    Err(NetError::from(
                        "That VM device already has an active local connection",
                    ))
                } else {
                    let mut recovery = RecoveryCoordinator::new(generation, intent_epoch.clone());
                    let (mut result, lease) = {
                        let mut context = TaskContext {
                            vm: &vm,
                            request_id,
                            owner: VmTaskOwner::NativePrepare,
                            events: &tx,
                            controls: &mut controls,
                            recovery: &mut recovery,
                            cancelled: false,
                            pending_answer: None,
                        };
                        prepare_native(me, &vm, kind, &mut context).await
                    };
                    if let Some(lease) = lease {
                        leases.insert(request_id, lease);
                    }
                    if recovery.latest_successful_login.is_some() {
                        let restored = finalize_operation_recovery(
                            me,
                            &mut leases,
                            &tx,
                            &mut controls,
                            &mut recovery,
                            &mut handled_logins,
                        )
                        .await;
                        if restored {
                            client_generation = recovery.latest_successful_login;
                        }
                        if result.is_ok() {
                            result = Err(if restored {
                                "The account changed while preparing; reconnect the local device"
                            } else {
                                "Account recovery could not restore local devices"
                            }
                            .into());
                        }
                    }
                    handled_logins.extend(recovery.handled_logins.drain(..));
                    result
                };
                let _ = tx
                    .send(NetEvent::NativePrepared {
                        vm,
                        request_id,
                        result,
                    })
                    .await;
            }
            NetRequest::NativeRelease { vm, request_id } => {
                let mut recovery = RecoveryCoordinator::new(generation, intent_epoch.clone());
                let result = {
                    let mut context = TaskContext {
                        vm: &vm,
                        request_id,
                        owner: VmTaskOwner::NativeRelease,
                        events: &tx,
                        controls: &mut controls,
                        recovery: &mut recovery,
                        cancelled: false,
                        pending_answer: None,
                    };
                    match leases.get(&request_id) {
                        Some(lease) if lease.vm == vm => {
                            release_native(me, lease, &mut context).await
                        }
                        Some(_) => Err(NetError::from(
                            "Native device lease belongs to a different VM",
                        )),
                        None => Ok(NativeReleaseOutcome::Restored),
                    }
                };
                if result.is_ok() {
                    leases.remove(&request_id);
                }
                let _ = tx
                    .send(NetEvent::NativeReleased {
                        vm,
                        request_id,
                        result,
                    })
                    .await;
                if recovery.latest_successful_login.is_some()
                    && finalize_operation_recovery(
                        me,
                        &mut leases,
                        &tx,
                        &mut controls,
                        &mut recovery,
                        &mut handled_logins,
                    )
                    .await
                {
                    client_generation = recovery.latest_successful_login;
                }
                handled_logins.extend(recovery.handled_logins.drain(..));
            }
            NetRequest::SettingsLoad { vm, request_id } => {
                let result = me.load_vm_settings(&vm).await.map_err(|e| error_string(&e));
                let _ = tx
                    .send(NetEvent::SettingsLoaded {
                        vm,
                        request_id,
                        result,
                    })
                    .await;
            }
            NetRequest::SettingsTargets { vm, request_id } => {
                let result = match me.config_targets(&vm).await {
                    Ok(mut targets) => {
                        match me.disk_options(&vm).await {
                            Ok(disks) => targets.disks = disks,
                            Err(error) => targets.disks.error = Some(error.to_string()),
                        }
                        Ok(targets)
                    }
                    Err(error) => Err(error_string(&error)),
                };
                let _ = tx
                    .send(NetEvent::SettingsTargets {
                        vm,
                        request_id,
                        result,
                    })
                    .await;
            }
            NetRequest::SettingsSave {
                vm,
                change,
                request_id,
            } => {
                let mut recovery = RecoveryCoordinator::new(generation, intent_epoch.clone());
                let result = {
                    let mut context = TaskContext {
                        vm: &vm,
                        request_id,
                        owner: VmTaskOwner::SettingsSave,
                        events: &tx,
                        controls: &mut controls,
                        recovery: &mut recovery,
                        cancelled: false,
                        pending_answer: None,
                    };
                    run_reconfiguration(me, &vm, &change, &mut context).await
                };
                if recovery.latest_successful_login.is_some()
                    && finalize_operation_recovery(
                        me,
                        &mut leases,
                        &tx,
                        &mut controls,
                        &mut recovery,
                        &mut handled_logins,
                    )
                    .await
                {
                    client_generation = recovery.latest_successful_login;
                }
                handled_logins.extend(recovery.handled_logins.drain(..));
                let _ = tx
                    .send(NetEvent::SettingsSaved {
                        vm,
                        request_id,
                        result,
                    })
                    .await;
            }
            NetRequest::IsoFiles {
                vm,
                datastore,
                request_id,
            } => {
                let result = me
                    .list_iso_files(&datastore)
                    .await
                    .map_err(|e| error_string(&e));
                let _ = tx
                    .send(NetEvent::IsoFiles {
                        request_id,
                        vm,
                        datastore,
                        result,
                    })
                    .await;
            }
            NetRequest::Login {
                host,
                username,
                password,
                thumbprint,
                proxy,
            } => match connect(host, username, password, thumbprint, proxy).await {
                Ok(mut replacement) => {
                    let mut recovery = RecoveryCoordinator::new(generation, intent_epoch.clone());
                    let clean = release_all_native(
                        &mut replacement,
                        &mut leases,
                        &tx,
                        &mut controls,
                        &mut recovery,
                    )
                    .await;
                    handled_logins.extend(recovery.handled_logins.drain(..));
                    let result_generation = recovery.latest_successful_login.unwrap_or(generation);
                    if clean {
                        for mut previous in recovery.superseded_clients.drain(..) {
                            previous.logout().await;
                        }
                        me.logout().await;
                        client = Some(replacement);
                        client_generation = Some(result_generation);
                        if result_generation == intent_epoch.load(Ordering::SeqCst) {
                            let _ = output
                                .send((result_generation, NetEvent::Login { result: Ok(()) }))
                                .await;
                        }
                    } else {
                        replacement.logout().await;
                        for mut previous in recovery.superseded_clients.drain(..) {
                            previous.logout().await;
                        }
                        let _ = output.send((result_generation, NetEvent::Login {
                                result: Err("Local device restoration failed; the previous session is still active".into()),
                            })).await;
                    }
                }
                Err(e) => {
                    let _ = tx.send(NetEvent::Login { result: Err(e) }).await;
                }
            },
            NetRequest::Disconnect => {
                let mut recovery = RecoveryCoordinator::new(generation, intent_epoch.clone());
                let clean =
                    release_all_native(me, &mut leases, &tx, &mut controls, &mut recovery).await;
                handled_logins.extend(recovery.handled_logins.drain(..));
                let result_generation = recovery.latest_successful_login.unwrap_or(generation);
                if !clean {
                    if !recovery.superseded_clients.is_empty() {
                        let original = recovery.superseded_clients.remove(0);
                        let mut candidate = std::mem::replace(me, original);
                        candidate.logout().await;
                        for mut previous in recovery.superseded_clients.drain(..) {
                            previous.logout().await;
                        }
                        let _ = output.send((result_generation, NetEvent::Login {
                            result: Err("Local device restoration failed; the previous session is still active".into()),
                        })).await;
                    }
                    continue;
                }
                if let Some(adopted) = recovery.latest_successful_login {
                    for mut previous in recovery.superseded_clients.drain(..) {
                        previous.logout().await;
                    }
                    client_generation = Some(adopted);
                    if adopted == intent_epoch.load(Ordering::SeqCst) {
                        let _ = output
                            .send((adopted, NetEvent::Login { result: Ok(()) }))
                            .await;
                    }
                } else if generation == intent_epoch.load(Ordering::SeqCst) {
                    me.logout().await;
                    client = None;
                    client_generation = None;
                    let _ = output.send((generation, NetEvent::Disconnected)).await;
                }
            }
            NetRequest::ListVms => {
                let result = me.list_vms().await.map_err(|e| error_string(&e));
                let _ = tx.send(NetEvent::VmList { result }).await;
            }
            NetRequest::Power { vm, action } => {
                let result = me
                    .power_op(&vm, &action)
                    .await
                    .map_err(|e| error_string(&e));
                let _ = tx.send(NetEvent::Power { vm, action, result }).await;
            }
            NetRequest::Ticket { vm, ticket_id } => {
                let result = me.console_ticket(&vm).await.map_err(|e| error_string(&e));
                let _ = tx
                    .send(NetEvent::Ticket {
                        vm,
                        ticket_id,
                        result,
                    })
                    .await;
            }
            NetRequest::GuestInfo { vm } => {
                let power = me.power_info(&vm).await;
                let identity = me.guest_identity(&vm).await;
                let result = match (power, identity) {
                    (Ok(p), Ok(g)) => Ok((Some(p), Some(g))),
                    (Ok(p), Err(VcError::Api { status: 404, .. })) => Ok((Some(p), None)),
                    (Ok(_), Err(e)) => Err(error_string(&e)),
                    (Err(e), _) => Err(error_string(&e)),
                };
                let _ = tx.send(NetEvent::GuestInfo { vm, result }).await;
            }
            NetRequest::Cdroms { vm } => {
                let result = me.list_cdroms(&vm).await.map_err(|e| error_string(&e));
                let _ = tx.send(NetEvent::Cdroms { vm, result }).await;
            }
            NetRequest::SetCdrom {
                vm,
                cdrom,
                iso,
                connect,
            } => {
                let backing = iso.map(|iso_file| CdromBacking {
                    backing_type: "iso_file".to_string(),
                    iso_file: Some(iso_file),
                    auto_detect: None,
                });
                let result = me
                    .update_cdrom(&vm, &cdrom, backing, Some(connect))
                    .await
                    .map_err(|e| error_string(&e));
                let _ = tx.send(NetEvent::CdromSet { vm, cdrom, result }).await;
            }
            NetRequest::Datastores => {
                let result = me.list_datastores().await.map_err(|e| error_string(&e));
                let _ = tx.send(NetEvent::Datastores { result }).await;
            }
            NetRequest::DsFiles { datastore, path } => {
                let result = me
                    .list_datastore_files(&datastore, path.as_deref())
                    .await
                    .map_err(|e| error_string(&e));
                let _ = tx
                    .send(NetEvent::DsFiles {
                        datastore,
                        path,
                        result,
                    })
                    .await;
            }
            NetRequest::Snapshots { vm } => {
                let result = me.list_snapshots(&vm).await.map_err(|e| error_string(&e));
                let _ = tx.send(NetEvent::Snapshots { vm, result }).await;
            }
            NetRequest::SnapshotOp { vm, op, name, desc } => {
                let result = match op.as_str() {
                    "create" => me
                        .create_snapshot(&vm, &name, &desc)
                        .await
                        .map_err(|e| error_string(&e)),
                    "revert" => me
                        .revert_snapshot(&vm, &name)
                        .await
                        .map_err(|e| error_string(&e)),
                    "delete" => me
                        .delete_snapshot(&vm, &name)
                        .await
                        .map_err(|e| error_string(&e)),
                    other => Err(format!("unknown snapshot op {other}").into()),
                };
                let _ = tx.send(NetEvent::SnapshotOp { vm, op, result }).await;
            }
        }
    }
    if let Some(mut client) = client {
        let tx = ScopedEvents {
            generation: 0,
            output: &output,
        };
        let mut recovery = RecoveryCoordinator::new(0, intent_epoch.clone());
        if release_all_native(&mut client, &mut leases, &tx, &mut controls, &mut recovery).await {
            for mut previous in recovery.superseded_clients.drain(..) {
                previous.logout().await;
            }
            client.logout().await;
        } else {
            eprintln!(
                "Native device restoration failed for {} lease(s) during network shutdown",
                leases.len()
            );
        }
    }
}

fn net_error_event(req: &NetRequest, msg: &str) -> NetEvent {
    match req {
        NetRequest::VmQuestionAnswer {
            vm,
            request_id,
            owner,
            ..
        }
        | NetRequest::VmTaskCancel {
            vm,
            request_id,
            owner,
        } => NetEvent::VmQuestionAnswerFailed {
            vm: vm.clone(),
            request_id: *request_id,
            owner: *owner,
            message: msg.into(),
        },
        NetRequest::NativeInfo { vm, request_id } => NetEvent::NativeInfo {
            vm: vm.clone(),
            request_id: *request_id,
            result: Err(msg.into()),
        },
        NetRequest::NativePrepare { vm, request_id, .. } => NetEvent::NativePrepared {
            vm: vm.clone(),
            request_id: *request_id,
            result: Err(msg.into()),
        },
        NetRequest::NativeRelease { vm, request_id } => NetEvent::NativeReleased {
            vm: vm.clone(),
            request_id: *request_id,
            result: Err(msg.into()),
        },
        NetRequest::SettingsLoad { vm, request_id } => NetEvent::SettingsLoaded {
            request_id: *request_id,
            vm: vm.clone(),
            result: Err(msg.into()),
        },
        NetRequest::SettingsTargets { vm, request_id } => NetEvent::SettingsTargets {
            request_id: *request_id,
            vm: vm.clone(),
            result: Err(msg.into()),
        },
        NetRequest::SettingsSave { vm, request_id, .. } => NetEvent::SettingsSaved {
            request_id: *request_id,
            vm: vm.clone(),
            result: Err(msg.into()),
        },
        NetRequest::IsoFiles {
            vm,
            datastore,
            request_id,
        } => NetEvent::IsoFiles {
            request_id: *request_id,
            vm: vm.clone(),
            datastore: datastore.clone(),
            result: Err(msg.into()),
        },
        NetRequest::Login { .. } => NetEvent::Login {
            result: Err(msg.into()),
        },
        NetRequest::ListVms => NetEvent::VmList {
            result: Err(msg.into()),
        },
        NetRequest::Power { vm, action, .. } => NetEvent::Power {
            vm: vm.clone(),
            action: action.clone(),
            result: Err(msg.into()),
        },
        NetRequest::Ticket { vm, ticket_id } => NetEvent::Ticket {
            vm: vm.clone(),
            ticket_id: *ticket_id,
            result: Err(msg.into()),
        },
        NetRequest::GuestInfo { vm } => NetEvent::GuestInfo {
            vm: vm.clone(),
            result: Err(msg.into()),
        },
        NetRequest::Cdroms { vm } => NetEvent::Cdroms {
            vm: vm.clone(),
            result: Err(msg.into()),
        },
        NetRequest::SetCdrom { vm, cdrom, .. } => NetEvent::CdromSet {
            vm: vm.clone(),
            cdrom: cdrom.clone(),
            result: Err(msg.into()),
        },
        NetRequest::Datastores => NetEvent::Datastores {
            result: Err(msg.into()),
        },
        NetRequest::DsFiles {
            datastore, path, ..
        } => NetEvent::DsFiles {
            datastore: datastore.clone(),
            path: path.clone(),
            result: Err(msg.into()),
        },
        NetRequest::Snapshots { vm } => NetEvent::Snapshots {
            vm: vm.clone(),
            result: Err(msg.into()),
        },
        NetRequest::SnapshotOp { vm, op, .. } => NetEvent::SnapshotOp {
            vm: vm.clone(),
            op: op.clone(),
            result: Err(msg.into()),
        },
        NetRequest::Disconnect => NetEvent::Disconnected,
    }
}

fn cdrom_node(settings: &vcenter::settings::VmSettings, key: i64) -> Result<String, NetError> {
    let drive = settings
        .devices
        .iter()
        .find(|device| device.key == key && device.type_name == "VirtualCdrom")
        .ok_or("The selected CD/DVD drive is no longer available")?;
    let controller_key = drive
        .raw
        .get("controllerKey")
        .and_then(serde_json::Value::as_i64)
        .ok_or("The CD/DVD controller is unavailable")?;
    let controller = settings
        .devices
        .iter()
        .find(|device| device.key == controller_key)
        .ok_or("The CD/DVD controller is unavailable")?;
    let prefix = match controller.type_name.as_str() {
        "VirtualIDEController" => "ide",
        "VirtualAHCIController" => "sata",
        "VirtualBusLogicController"
        | "VirtualLsiLogicController"
        | "VirtualLsiLogicSASController"
        | "ParaVirtualSCSIController" => "scsi",
        _ => return Err("This CD/DVD controller is not supported by native redirection".into()),
    };
    let bus = controller
        .raw
        .get("busNumber")
        .and_then(serde_json::Value::as_u64)
        .ok_or("The CD/DVD controller bus number is unavailable")?;
    let unit = drive
        .raw
        .get("unitNumber")
        .and_then(serde_json::Value::as_u64)
        .ok_or("The CD/DVD device number is unavailable")?;
    Ok(format!("{prefix}{bus}:{unit}"))
}

fn set_connected(device: &mut Value, connected: Option<bool>) -> Result<(), NetError> {
    let connectable = device
        .get_mut("connectable")
        .and_then(Value::as_object_mut)
        .ok_or("The CD/DVD connection policy is unavailable")?;
    match connected {
        Some(value) => {
            connectable.insert("connected".into(), json!(value));
        }
        None => {
            connectable.remove("connected");
        }
    }
    Ok(())
}

fn remote_cdrom_backing() -> Value {
    json!({"_typeName":"VirtualCdromRemoteAtapiBackingInfo","deviceName":"","useAutoDetect":false})
}

fn cdrom_restoration_target(original: &Value) -> Result<Value, NetError> {
    if original
        .pointer("/backing/_typeName")
        .and_then(Value::as_str)
        != Some("VirtualCdromIsoBackingInfo")
    {
        return Ok(original.clone());
    }
    let file_name = original.pointer("/backing/fileName");
    let empty_placeholder = match file_name {
        None => true,
        Some(Value::String(path)) => matches!(path.trim(), "" | "[]"),
        Some(_) => {
            return Err("The selected CD/DVD ISO backing has an invalid file path; fix it in VM Settings before connecting".into())
        }
    };
    if !empty_placeholder {
        return Ok(original.clone());
    }
    if original
        .pointer("/connectable/connected")
        .and_then(Value::as_bool)
        != Some(false)
    {
        return Err("The selected CD/DVD ISO backing has no usable file; disconnect it in VM Settings before connecting".into());
    }
    let mut target = original.clone();
    target["backing"] = remote_cdrom_backing();
    Ok(target)
}

async fn edit_device(
    client: &mut VCenterClient,
    vm: &str,
    version: String,
    device: Value,
    context: &mut TaskContext<'_>,
) -> Result<(), NetError> {
    use vcenter::settings::{DeviceChange, DeviceOperation, VmSettingsChange};
    run_reconfiguration(
        client,
        vm,
        &VmSettingsChange {
            change_version: version,
            device_changes: vec![DeviceChange {
                operation: DeviceOperation::Edit,
                device,
            }],
            ..Default::default()
        },
        context,
    )
    .await
}

async fn release_native(
    client: &mut VCenterClient,
    lease: &NativeLease,
    context: &mut TaskContext<'_>,
) -> Result<NativeReleaseOutcome, NetError> {
    let Some(cdrom) = &lease.cdrom else {
        return Ok(NativeReleaseOutcome::Restored);
    };
    if !cdrom.changed {
        return Ok(NativeReleaseOutcome::Restored);
    }
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
    let (settings, restored) = loop {
        let settings = client
            .load_vm_settings(&lease.vm)
            .await
            .map_err(|error| error_string(&error))?;
        let Some(current) = settings
            .devices
            .iter()
            .find(|device| device.key == cdrom.key && device.type_name == "VirtualCdrom")
        else {
            return Ok(NativeReleaseOutcome::Superseded);
        };
        match restore_cdrom_device(cdrom, &current.raw)? {
            RestorePlan::Done(outcome) => return Ok(outcome),
            RestorePlan::Edit(device) => break (settings, device),
            RestorePlan::WaitForDisconnect => {
                if tokio::time::Instant::now() >= deadline {
                    return Err("The local CD/DVD drive is still connected in vSphere; retry cleanup after it disconnects".into());
                }
                wait_task_step(client, context, std::time::Duration::from_millis(250)).await;
            }
        }
    };
    edit_device(
        client,
        &lease.vm,
        settings.change_version,
        restored,
        context,
    )
    .await?;
    let verified = client
        .load_vm_settings(&lease.vm)
        .await
        .map_err(|error| error_string(&error))?;
    let restored = verified
        .devices
        .iter()
        .find(|device| device.key == cdrom.key && device.type_name == "VirtualCdrom")
        .ok_or("The restored CD/DVD drive is unavailable")?;
    if DeviceSignature::of(&restored.raw) != cdrom.original_signature
        || restored
            .raw
            .pointer("/connectable/connected")
            .and_then(Value::as_bool)
            != cdrom.original_connected
    {
        return Err("CD/DVD backing restoration could not be verified".into());
    }
    Ok(NativeReleaseOutcome::Restored)
}

enum RestorePlan {
    Done(NativeReleaseOutcome),
    Edit(Value),
    WaitForDisconnect,
}

fn restore_cdrom_device(cdrom: &CdromLease, current: &Value) -> Result<RestorePlan, NetError> {
    let signature = DeviceSignature::of(current);
    let connected = current
        .pointer("/connectable/connected")
        .and_then(Value::as_bool);
    if signature == cdrom.original_signature && connected == cdrom.original_connected {
        return Ok(RestorePlan::Done(NativeReleaseOutcome::Restored));
    }
    if !cdrom.installed_signatures.contains(&signature) && signature != cdrom.original_signature {
        return Ok(RestorePlan::Done(NativeReleaseOutcome::Superseded));
    }
    if connected == Some(true) {
        return if cdrom.installed_signatures.contains(&signature)
            && current
                .pointer("/backing/_typeName")
                .and_then(Value::as_str)
                == Some("VirtualCdromRemoteAtapiBackingInfo")
        {
            Ok(RestorePlan::WaitForDisconnect)
        } else {
            Ok(RestorePlan::Done(NativeReleaseOutcome::Superseded))
        };
    }
    let mut restored = current.clone();
    match &cdrom.original_backing {
        Some(backing) => {
            restored["backing"] = backing.clone();
        }
        None => {
            restored
                .as_object_mut()
                .ok_or("Invalid CD/DVD device")?
                .remove("backing");
        }
    }
    set_connected(&mut restored, cdrom.original_connected)?;
    Ok(RestorePlan::Edit(restored))
}

async fn prepare_failure(
    client: &mut VCenterClient,
    mut lease: NativeLease,
    error: NetError,
    context: &mut TaskContext<'_>,
) -> (Result<NativePreparation, NetError>, Option<NativeLease>) {
    let changed = lease.cdrom.as_ref().is_some_and(|cdrom| cdrom.changed);
    if !changed {
        return (Err(error), None);
    }
    let old_owner = context.owner;
    context.owner = VmTaskOwner::NativeRelease;
    let restoration = release_native(client, &lease, context).await;
    context.owner = old_owner;
    match restoration {
        Ok(NativeReleaseOutcome::Restored) => (Err(error), None),
        Ok(NativeReleaseOutcome::Superseded) => (
            Err(NetError::Message(format!(
                "{error}; the CD/DVD drive changed outside this connection and was not overwritten"
            ))),
            None,
        ),
        Err(cleanup) => {
            // Retain the lease so an explicit release or account transition can retry.
            if let Some(cdrom) = lease.cdrom.as_mut() {
                cdrom.changed = true;
            }
            (
                Err(NetError::Message(format!(
                    "{error}; CD/DVD rollback failed: {cleanup}"
                ))),
                Some(lease),
            )
        }
    }
}

async fn prepare_native(
    client: &mut VCenterClient,
    vm: &str,
    kind: NativeDeviceKind,
    context: &mut TaskContext<'_>,
) -> (Result<NativePreparation, NetError>, Option<NativeLease>) {
    let mut settings = match client.load_vm_settings(vm).await {
        Ok(settings) => settings,
        Err(error) => return (Err(error_string(&error)), None),
    };
    if settings.power_state != "poweredOn" {
        return (
            Err("Power on the VM before connecting a local device".into()),
            None,
        );
    }
    if matches!(kind, NativeDeviceKind::Usb) {
        if !settings.devices.iter().any(|device| {
            matches!(
                device.type_name.as_str(),
                "VirtualUSBController" | "VirtualUSBXHCIController"
            )
        }) {
            return (Err("Add a USB controller in Virtual Machine Settings before connecting a local USB device".into()), None);
        }
        return match client.acquire_remote_device_ticket(vm).await {
            Ok(ticket) => (
                Ok(NativePreparation {
                    ticket,
                    device_id: "USB".into(),
                }),
                Some(NativeLease {
                    vm: vm.into(),
                    node: "USB".into(),
                    cdrom: None,
                }),
            ),
            Err(error) => (Err(error_string(&error)), None),
        };
    }
    let NativeDeviceKind::Iso { cdrom } = kind else {
        unreachable!()
    };
    let node = match cdrom_node(&settings, cdrom) {
        Ok(node) => node,
        Err(error) => return (Err(error), None),
    };
    let original = settings
        .devices
        .iter()
        .find(|device| device.key == cdrom)
        .expect("node checked device")
        .raw
        .clone();
    let restore_target = match cdrom_restoration_target(&original) {
        Ok(target) => target,
        Err(error) => return (Err(error), None),
    };
    let original_connected = restore_target
        .pointer("/connectable/connected")
        .and_then(Value::as_bool);
    let mut lease = NativeLease {
        vm: vm.into(),
        node: node.clone(),
        cdrom: Some(CdromLease {
            key: cdrom,
            original_backing: restore_target.get("backing").cloned(),
            original_connected,
            original_signature: DeviceSignature::of(&restore_target),
            installed_signatures: Vec::new(),
            changed: false,
        }),
    };
    let already_client = original
        .pointer("/backing/_typeName")
        .and_then(Value::as_str)
        == Some("VirtualCdromRemoteAtapiBackingInfo");
    if already_client && original_connected == Some(true) {
        return (
            Err("The CD/DVD drive is already connected from another client".into()),
            None,
        );
    }
    if !already_client {
        let mut device = original;
        if original_connected == Some(true) {
            if let Err(error) = set_connected(&mut device, Some(false)) {
                return (Err(error), None);
            }
            lease.cdrom.as_mut().expect("ISO lease").changed = true;
            lease
                .cdrom
                .as_mut()
                .expect("ISO lease")
                .installed_signatures
                .push(DeviceSignature::of(&device));
            if let Err(error) =
                edit_device(client, vm, settings.change_version.clone(), device, context).await
            {
                return prepare_failure(client, lease, error, context).await;
            }
            settings = match client.load_vm_settings(vm).await {
                Ok(settings) => settings,
                Err(error) => {
                    return prepare_failure(client, lease, error_string(&error), context).await
                }
            };
            device = match settings.devices.iter().find(|item| item.key == cdrom) {
                Some(item) => item.raw.clone(),
                None => {
                    return prepare_failure(
                        client,
                        lease,
                        "The selected CD/DVD drive was removed".into(),
                        context,
                    )
                    .await
                }
            };
            lease
                .cdrom
                .as_mut()
                .expect("ISO lease")
                .installed_signatures
                .push(DeviceSignature::of(&device));
        }
        device["backing"] = remote_cdrom_backing();
        if let Err(error) = set_connected(&mut device, Some(false)) {
            return prepare_failure(client, lease, error, context).await;
        }
        lease.cdrom.as_mut().expect("ISO lease").changed = true;
        lease
            .cdrom
            .as_mut()
            .expect("ISO lease")
            .installed_signatures
            .push(DeviceSignature::of(&device));
        if let Err(error) = edit_device(client, vm, settings.change_version, device, context).await
        {
            return prepare_failure(client, lease, error, context).await;
        }
        let refreshed = match client.load_vm_settings(vm).await {
            Ok(settings) => settings,
            Err(error) => {
                return prepare_failure(client, lease, error_string(&error), context).await
            }
        };
        let Some(installed) = refreshed.devices.iter().find(|item| item.key == cdrom) else {
            return prepare_failure(
                client,
                lease,
                "The selected CD/DVD drive was removed".into(),
                context,
            )
            .await;
        };
        lease
            .cdrom
            .as_mut()
            .expect("ISO lease")
            .installed_signatures
            .push(DeviceSignature::of(&installed.raw));
    } else {
        // The native session can still change runtime connection state.
        lease.cdrom.as_mut().expect("ISO lease").changed = true;
        lease
            .cdrom
            .as_mut()
            .expect("ISO lease")
            .installed_signatures
            .push(DeviceSignature::of(&original));
    }
    match client.acquire_remote_device_ticket(vm).await {
        Ok(ticket) => (
            Ok(NativePreparation {
                ticket,
                device_id: node,
            }),
            Some(lease),
        ),
        Err(error) => prepare_failure(client, lease, error_string(&error), context).await,
    }
}

async fn release_all_native(
    client: &mut VCenterClient,
    leases: &mut HashMap<u64, NativeLease>,
    tx: &ScopedEvents<'_>,
    controls: &mut mpsc::UnboundedReceiver<TaskControl>,
    recovery: &mut RecoveryCoordinator,
) -> bool {
    let mut ids: Vec<_> = leases.keys().copied().collect();
    ids.sort_unstable();
    let mut clean = true;
    for request_id in ids {
        let lease = leases.get(&request_id).expect("lease ID retained");
        let vm = lease.vm.clone();
        let result = {
            let mut context = TaskContext {
                vm: &vm,
                request_id,
                owner: VmTaskOwner::NativeRelease,
                events: tx,
                controls,
                recovery,
                cancelled: false,
                pending_answer: None,
            };
            release_native(client, lease, &mut context).await
        };
        if result.is_ok() {
            leases.remove(&request_id);
        } else {
            clean = false;
        }
        let _ = tx
            .send(NetEvent::NativeReleased {
                vm,
                request_id,
                result,
            })
            .await;
    }
    clean
}

async fn finalize_operation_recovery(
    client: &mut VCenterClient,
    leases: &mut HashMap<u64, NativeLease>,
    previous_events: &ScopedEvents<'_>,
    controls: &mut mpsc::UnboundedReceiver<TaskControl>,
    recovery: &mut RecoveryCoordinator,
    handled_logins: &mut HashSet<u64>,
) -> bool {
    let Some(generation) = recovery.latest_successful_login else {
        return true;
    };
    let tx = ScopedEvents {
        generation,
        output: previous_events.output,
    };
    let clean = release_all_native(client, leases, &tx, controls, recovery).await;
    handled_logins.extend(recovery.handled_logins.drain(..));
    let latest = recovery.latest_successful_login.expect("accepted login");
    if clean {
        for mut previous in recovery.superseded_clients.drain(..) {
            previous.logout().await;
        }
        if latest == recovery.intent_epoch.load(Ordering::SeqCst) {
            let _ = previous_events
                .output
                .send((latest, NetEvent::Login { result: Ok(()) }))
                .await;
        }
        true
    } else {
        let original = recovery.superseded_clients.remove(0);
        let mut candidate = std::mem::replace(client, original);
        candidate.logout().await;
        for mut intermediate in recovery.superseded_clients.drain(..) {
            intermediate.logout().await;
        }
        let _ = previous_events
            .output
            .send((
                latest,
                NetEvent::Login {
                    result: Err(
                        "Local device restoration failed; the previous session is still active"
                            .into(),
                    ),
                },
            ))
            .await;
        false
    }
}

async fn connect(
    host: String,
    username: String,
    password: String,
    thumbprint: Option<String>,
    proxy: Option<mks::proxy::ProxyConfig>,
) -> Result<VCenterClient, NetError> {
    let base = url::Url::parse(&format!("https://{host}/"))
        .map_err(|_| NetError::from("Invalid vCenter hostname"))?;
    let policy = match thumbprint {
        Some(tp) => TlsPolicy::AcceptThumbprint(tp),
        None => TlsPolicy::System,
    };
    let mut client = VCenterClient::new_with_proxy(base, policy, username, password, proxy);
    client.login().await.map_err(|e| error_string(&e))?;
    Ok(client)
}

#[cfg(test)]
mod native_lease_tests {
    use super::*;

    fn lease() -> CdromLease {
        let original = json!({
            "_typeName":"VirtualCdrom", "key":3000, "controllerKey":200,
            "unitNumber":0, "backing":{"_typeName":"VirtualCdromIsoBackingInfo","fileName":"[store] original.iso"},
            "connectable":{"connected":true,"startConnected":false}
        });
        let installed = json!({
            "_typeName":"VirtualCdrom", "key":3000, "controllerKey":200,
            "unitNumber":0, "backing":{"_typeName":"VirtualCdromRemoteAtapiBackingInfo","deviceName":"","useAutoDetect":false},
            "connectable":{"connected":false,"startConnected":false}
        });
        CdromLease {
            key: 3000,
            original_backing: original.get("backing").cloned(),
            original_connected: Some(true),
            original_signature: DeviceSignature::of(&original),
            installed_signatures: vec![DeviceSignature::of(&installed)],
            changed: true,
        }
    }

    #[test]
    fn restore_only_owned_backing_and_preserve_unrelated_fields() {
        let mut current = json!({
            "_typeName":"VirtualCdrom", "key":3000, "controllerKey":200,
            "unitNumber":0, "backing":{"_typeName":"VirtualCdromRemoteAtapiBackingInfo","deviceName":"","useAutoDetect":false},
            "connectable":{"connected":false,"startConnected":true},
            "deviceInfo":{"summary":"changed while connected"}, "futureField":"other editor"
        });
        let RestorePlan::Edit(restored) = restore_cdrom_device(&lease(), &current).unwrap() else {
            panic!("expected owned backing restoration")
        };
        assert_eq!(restored["backing"]["fileName"], "[store] original.iso");
        assert_eq!(restored["connectable"]["connected"], true);
        assert_eq!(restored["connectable"]["startConnected"], true);
        assert_eq!(restored["futureField"], "other editor");
        current["backing"]["deviceName"] = json!("other device");
        assert!(matches!(
            restore_cdrom_device(&lease(), &current),
            Ok(RestorePlan::Done(NativeReleaseOutcome::Superseded))
        ));
        current["backing"]["deviceName"] = json!("");
        current["connectable"]["connected"] = json!(true);
        assert!(matches!(
            restore_cdrom_device(&lease(), &current),
            Ok(RestorePlan::WaitForDisconnect)
        ));
    }

    #[test]
    fn empty_iso_placeholder_has_replayable_disconnected_restoration_target() {
        let mut empty = json!({
            "_typeName":"VirtualCdrom", "key":3000, "controllerKey":200, "unitNumber":0,
            "backing":{"_typeName":"VirtualCdromIsoBackingInfo","fileName":"[]"},
            "connectable":{"connected":false,"startConnected":false}
        });
        let target = cdrom_restoration_target(&empty).unwrap();
        assert_eq!(target["backing"], remote_cdrom_backing());
        assert_eq!(target["connectable"], empty["connectable"]);
        empty["connectable"]["connected"] = json!(true);
        assert!(cdrom_restoration_target(&empty).is_err());
        empty["backing"]["fileName"] = json!("[store] real.iso");
        assert_eq!(cdrom_restoration_target(&empty).unwrap(), empty);
    }
}
