use font8x8::UnicodeFonts;
use futures_util::{SinkExt, StreamExt};
use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use image::{Rgb, RgbImage};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use tokio_tungstenite::tungstenite::{protocol::Role, Message};

pub struct Fixture {
    pub host: String,
    pub pin: String,
    state: Arc<Mutex<FixtureState>>,
    _runtime: tokio::runtime::Runtime,
}

struct FixtureState {
    configs: HashMap<String, Value>,
    version: u64,
    ticket_failures: usize,
    ticket_requests: usize,
    reconfigurations: usize,
    vi_logins: usize,
    api_session_requests: usize,
    power_requests: usize,
    vi_session: String,
    vi_session_user: String,
    task_status_authorized_user: Option<String>,
    question_authorized_user: Option<String>,
    restore_task_authorized_user: Option<String>,
    reconfigure_requests: usize,
    vi_auth_fault_remaining: usize,
    vi_auth_fault_status: StatusCode,
    vi_auth_fault_body: Value,
    block_next_reconfigure: bool,
    blocked_reconfigure: Option<BlockedReconfigure>,
    answer_failures: usize,
    answer_attempts: usize,
    task_polls: usize,
    task_auth_fault_remaining: usize,
    restore_task_auth_fault_remaining: usize,
    task_status_failures: usize,
    delayed_terminal_polls: usize,
}

struct BlockedReconfigure {
    vm: String,
    spec: Value,
    state: BlockedState,
}

#[derive(Clone, Copy)]
enum BlockedState {
    Waiting,
    Success,
    Declined,
}

impl FixtureState {
    fn new() -> Self {
        Self {
            configs: HashMap::from([
                ("vm-demo-linux".into(), vm_config(false)),
                ("vm-demo-windows".into(), vm_config(true)),
            ]),
            version: 1,
            ticket_failures: 0,
            ticket_requests: 0,
            reconfigurations: 0,
            vi_logins: 0,
            api_session_requests: 0,
            power_requests: 0,
            vi_session: String::new(),
            vi_session_user: String::new(),
            task_status_authorized_user: None,
            question_authorized_user: None,
            restore_task_authorized_user: None,
            reconfigure_requests: 0,
            vi_auth_fault_remaining: 0,
            vi_auth_fault_status: StatusCode::UNAUTHORIZED,
            vi_auth_fault_body: Value::Null,
            block_next_reconfigure: false,
            blocked_reconfigure: None,
            answer_failures: 0,
            answer_attempts: 0,
            task_polls: 0,
            task_auth_fault_remaining: 0,
            restore_task_auth_fault_remaining: 0,
            task_status_failures: 0,
            delayed_terminal_polls: 0,
        }
    }

    fn reconfigure(&mut self, vm: &str, spec: &Value) -> bool {
        let Some(mut config) = self.configs.get(vm).cloned() else {
            return false;
        };
        if spec.get("changeVersion") != config.get("changeVersion") {
            return false;
        }
        for (spec_key, config_key) in [
            ("name", "name"),
            ("guestId", "guestId"),
            ("cpuHotAddEnabled", "cpuHotAddEnabled"),
            ("memoryHotAddEnabled", "memoryHotAddEnabled"),
        ] {
            if let Some(value) = spec.get(spec_key) {
                config[config_key] = value.clone();
            }
        }
        for (spec_key, hardware_key) in [
            ("numCPUs", "numCPU"),
            ("numCoresPerSocket", "numCoresPerSocket"),
            ("memoryMB", "memoryMB"),
        ] {
            if let Some(value) = spec.get(spec_key) {
                config["hardware"][hardware_key] = value.clone();
            }
        }
        if let Some(tools) = spec.get("tools") {
            if let Some(sync) = tools.get("syncTimeWithHost") {
                config["tools"]["syncTimeWithHost"] = sync.clone();
            }
        }
        if let Some(changes) = spec.get("deviceChange").and_then(Value::as_array) {
            let Some(devices) = config["hardware"]["device"].as_array_mut() else {
                return false;
            };
            for change in changes {
                let Some(device) = change.get("device") else {
                    return false;
                };
                let Some(key) = device.get("key").and_then(Value::as_i64) else {
                    return false;
                };
                match change.get("operation").and_then(Value::as_str) {
                    Some("add") => devices.push(device.clone()),
                    Some("edit") => {
                        let Some(current) = devices.iter_mut().find(|item| item["key"] == key)
                        else {
                            return false;
                        };
                        *current = device.clone();
                    }
                    Some("remove") => devices.retain(|item| item["key"] != key),
                    _ => return false,
                }
            }
        }
        self.version += 1;
        self.reconfigurations += 1;
        config["changeVersion"] = json!(format!("fixture-{}", self.version));
        self.configs.insert(vm.into(), config);
        true
    }
}
impl Fixture {
    pub fn start() -> Result<Self, Box<dyn std::error::Error>> {
        let certified =
            rcgen::generate_simple_self_signed(vec!["localhost".into(), "127.0.0.1".into()])?;
        let certificate = certified.cert.der().clone();
        let pin = mks::tls::thumbprint_of(std::slice::from_ref(&certificate)).expect("certificate");
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let tls = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_single_cert(
                vec![certificate],
                rustls::pki_types::PrivatePkcs8KeyDer::from(certified.signing_key.serialize_der())
                    .into(),
            )?;
        let runtime = tokio::runtime::Runtime::new()?;
        let listener = runtime.block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))?;
        let host = listener.local_addr()?.to_string();
        let endpoint = host.clone();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(tls));
        let state = Arc::new(Mutex::new(FixtureState::new()));
        let server_state = state.clone();
        let server_pin = pin.clone();
        runtime.spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let acceptor = acceptor.clone();
                let endpoint = endpoint.clone();
                let state = server_state.clone();
                let pin = server_pin.clone();
                tokio::spawn(async move {
                    let Ok(tls) = acceptor.accept(tcp).await else {
                        return;
                    };
                    let service = hyper::service::service_fn(move |req| {
                        serve(req, endpoint.clone(), pin.clone(), state.clone())
                    });
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(TokioIo::new(tls), service)
                        .with_upgrades()
                        .await;
                });
            }
        });
        Ok(Self {
            host,
            pin,
            state,
            _runtime: runtime,
        })
    }

    pub fn config(&self, vm: &str) -> Value {
        self.state.lock().unwrap().configs[vm].clone()
    }

    pub fn edit_config(&self, vm: &str, edit: impl FnOnce(&mut Value)) {
        let mut state = self.state.lock().unwrap();
        edit(state.configs.get_mut(vm).expect("fixture VM"));
        state.version += 1;
        let version = state.version;
        state.configs.get_mut(vm).unwrap()["changeVersion"] = json!(format!("fixture-{version}"));
    }

    pub fn fail_next_native_ticket(&self) {
        self.state.lock().unwrap().ticket_failures += 1;
    }

    pub fn ticket_requests(&self) -> usize {
        self.state.lock().unwrap().ticket_requests
    }

    pub fn reconfigurations(&self) -> usize {
        self.state.lock().unwrap().reconfigurations
    }

    pub fn reject_next_two_vi_configs_as_unauthenticated(&self) {
        // A client retry consumes one fault; the second reaches the actor.
        let mut state = self.state.lock().unwrap();
        state.vi_auth_fault_remaining = 2;
        state.vi_auth_fault_status = StatusCode::FORBIDDEN;
        state.vi_auth_fault_body = json!({"_typeName":"NotAuthenticated"});
    }

    pub fn reject_next_vi_config_as_permission_denied(&self) {
        let mut state = self.state.lock().unwrap();
        state.vi_auth_fault_remaining = 1;
        state.vi_auth_fault_status = StatusCode::FORBIDDEN;
        state.vi_auth_fault_body = json!({"_typeName":"NoPermission","faultMessage":[{"message":"fixture-secret-ticket"}]});
    }

    pub fn vi_logins(&self) -> usize {
        self.state.lock().unwrap().vi_logins
    }

    pub fn api_session_requests(&self) -> usize {
        self.state.lock().unwrap().api_session_requests
    }

    pub fn power_requests(&self) -> usize {
        self.state.lock().unwrap().power_requests
    }

    pub fn require_account_for_blocked_task(&self, account: &str) {
        self.state.lock().unwrap().task_status_authorized_user = Some(account.into());
    }

    pub fn require_account_for_question(&self, account: &str) {
        self.state.lock().unwrap().question_authorized_user = Some(account.into());
    }

    pub fn require_account_for_restore_task(&self, account: &str) {
        self.state.lock().unwrap().restore_task_authorized_user = Some(account.into());
    }

    pub fn reconfigure_requests(&self) -> usize {
        self.state.lock().unwrap().reconfigure_requests
    }

    pub fn block_next_reconfigure_with_cdrom_question(&self) {
        self.state.lock().unwrap().block_next_reconfigure = true;
    }

    pub fn fail_next_vm_answer(&self) {
        self.state.lock().unwrap().answer_failures += 1;
    }

    pub fn answer_attempts(&self) -> usize {
        self.state.lock().unwrap().answer_attempts
    }

    pub fn task_polls(&self) -> usize {
        self.state.lock().unwrap().task_polls
    }

    pub fn reject_next_two_task_reads_as_unauthenticated(&self) {
        self.state.lock().unwrap().task_auth_fault_remaining = 2;
    }

    pub fn reject_next_two_restore_task_reads_as_unauthenticated(&self) {
        self.state.lock().unwrap().restore_task_auth_fault_remaining = 2;
    }

    pub fn fail_next_task_status_transiently(&self) {
        self.state.lock().unwrap().task_status_failures += 1;
    }

    pub fn delay_answered_task_polls(&self, polls: usize) {
        self.state.lock().unwrap().delayed_terminal_polls = polls;
    }
}
async fn serve(
    mut req: Request<hyper::body::Incoming>,
    host: String,
    pin: String,
    state: Arc<Mutex<FixtureState>>,
) -> Result<Response<Full<Bytes>>, Infallible> {
    let path = req.uri().path().to_owned();
    if req.method() == Method::POST && path == "/api/session" {
        state.lock().unwrap().api_session_requests += 1;
    }
    if req.method() == Method::POST
        && path.starts_with("/api/vcenter/vm/")
        && path.ends_with("/power")
    {
        state.lock().unwrap().power_requests += 1;
    }
    if path.starts_with("/ticket/") {
        if req
            .headers()
            .get("sec-websocket-protocol")
            .and_then(|v| v.to_str().ok())
            != Some("binary")
        {
            return Ok(Response::builder()
                .status(400)
                .body(Full::new(Bytes::new()))
                .unwrap());
        }
        let key = req
            .headers()
            .get("sec-websocket-key")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();
        let upgrade = hyper::upgrade::on(&mut req);
        tokio::spawn(async move {
            if let Ok(io) = upgrade.await {
                let ws = tokio_tungstenite::WebSocketStream::from_raw_socket(
                    TokioIo::new(io),
                    Role::Server,
                    None,
                )
                .await;
                let _ = console(ws, path.contains("linux")).await;
            }
        });
        return Ok(Response::builder()
            .header("sec-websocket-protocol", "binary")
            .status(StatusCode::SWITCHING_PROTOCOLS)
            .header("connection", "Upgrade")
            .header("upgrade", "websocket")
            .header(
                "sec-websocket-accept",
                tokio_tungstenite::tungstenite::handshake::derive_accept_key(key.as_bytes()),
            )
            .body(Full::new(Bytes::new()))
            .unwrap());
    }
    if path == "/api/session" {
        if req.method() == hyper::Method::POST
            && !matches!(
                req.headers()
                    .get("authorization")
                    .and_then(|v| v.to_str().ok()),
                Some(
                    "Basic ZGVtbzpkZW1v"
                        | "Basic bGltaXRlZDpsaW1pdGVk"
                        | "Basic Y29ycmVjdGVkOmNvcnJlY3RlZA=="
                )
            )
        {
            return Ok(json_response(StatusCode::UNAUTHORIZED, Value::Null, false));
        }
        return Ok(json_response(
            StatusCode::OK,
            json!("local-fixture-session"),
            false,
        ));
    } else if path == "/api/vcenter/vm" {
        let state = state.lock().unwrap();
        let vms = ["vm-demo-linux", "vm-demo-windows"]
            .into_iter()
            .filter_map(|vm| {
                let config = state.configs.get(vm)?;
                Some(json!({
                    "vm":vm,
                    "name":config["name"],
                    "power_state":"POWERED_ON",
                    "cpu_count":config["hardware"]["numCPU"],
                    "memory_size_mib":config["hardware"]["memoryMB"]
                }))
            })
            .collect::<Vec<_>>();
        return Ok(json_response(StatusCode::OK, json!(vms), false));
    } else if path == "/api/vcenter/datastore" {
        return Ok(json_response(
            StatusCode::OK,
            json!([
                {"datastore":"datastore-demo","name":"demo-store","type":"VMFS","free_space":96636764160_i64,"capacity":128849018880_i64}
            ]),
            false,
        ));
    } else if path == "/api/vcenter/storage/policies" {
        return Ok(json_response(
            StatusCode::OK,
            json!([
                {"policy":"policy-default","name":"Datastore Default"},
                {"policy":"policy-thin","name":"Thin Provisioning"}
            ]),
            false,
        ));
    } else if path.starts_with("/api/vcenter/storage/policies/") {
        return Ok(json_response(
            StatusCode::OK,
            json!({"compatible_datastores":[{"datastore":"datastore-demo"}]}),
            false,
        ));
    } else if path.ends_with("/storage/policy") {
        return Ok(json_response(
            StatusCode::OK,
            json!({"disks":{"2000":"policy-default"}}),
            false,
        ));
    } else if path.ends_with("/console/tickets") {
        let vm = path.split('/').nth(4).unwrap_or("vm-demo-linux");
        return Ok(json_response(
            StatusCode::OK,
            json!({"ticket":format!("wss://{host}/ticket/{vm}")}),
            false,
        ));
    }
    if let Some(route) = path.strip_prefix("/sdk/vim25/8.0.1.0/") {
        return Ok(vi_response(req, route, &host, &pin, state).await);
    }
    Ok(json_response(StatusCode::NOT_FOUND, Value::Null, false))
}

fn json_response(status: StatusCode, body: Value, vi_login: bool) -> Response<Full<Bytes>> {
    let mut response = Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .header("cache-control", "no-store");
    if vi_login {
        response = response.header("vmware-api-session-id", "local-fixture-vi-session");
    }
    response
        .body(Full::new(Bytes::from(body.to_string())))
        .unwrap()
}

async fn vi_response(
    req: Request<hyper::body::Incoming>,
    route: &str,
    host: &str,
    pin: &str,
    state: Arc<Mutex<FixtureState>>,
) -> Response<Full<Bytes>> {
    let method = req.method().clone();
    let parts = route.split('/').collect::<Vec<_>>();
    if method == Method::GET
        && parts.as_slice() == ["ServiceInstance", "ServiceInstance", "content"]
    {
        return json_response(
            StatusCode::OK,
            json!({"sessionManager":{"type":"SessionManager","value":"SessionManager"}}),
            false,
        );
    }
    if method == Method::POST && parts.as_slice() == ["SessionManager", "SessionManager", "Login"] {
        let Ok(body) = req.into_body().collect().await else {
            return json_response(StatusCode::BAD_REQUEST, Value::Null, false);
        };
        let body: Value = serde_json::from_slice(&body.to_bytes()).unwrap_or(Value::Null);
        let user = body["userName"].as_str().unwrap_or("");
        if !matches!(user, "demo" | "limited" | "corrected") || body["password"] != user {
            return json_response(StatusCode::UNAUTHORIZED, Value::Null, false);
        }
        let mut state = state.lock().unwrap();
        state.vi_logins += 1;
        state.vi_session = format!("local-fixture-vi-session-{}", state.vi_logins);
        state.vi_session_user = user.into();
        return Response::builder()
            .status(StatusCode::OK)
            .header("content-type", "application/json")
            .header("vmware-api-session-id", state.vi_session.as_str())
            .body(Full::new(Bytes::from(json!({"key":"fixture"}).to_string())))
            .unwrap();
    }
    let session = state.lock().unwrap().vi_session.clone();
    if req
        .headers()
        .get("vmware-api-session-id")
        .and_then(|value| value.to_str().ok())
        != Some(session.as_str())
    {
        return json_response(StatusCode::UNAUTHORIZED, Value::Null, false);
    }
    if method == Method::GET && matches!(parts.as_slice(), ["VirtualMachine", _, "config"]) {
        let mut state = state.lock().unwrap();
        if state.vi_auth_fault_remaining > 0 {
            state.vi_auth_fault_remaining -= 1;
            return json_response(
                state.vi_auth_fault_status,
                state.vi_auth_fault_body.clone(),
                false,
            );
        }
    }
    if method == Method::GET && parts.as_slice() == ["Task", "task-blocked", "info"] {
        let mut state = state.lock().unwrap();
        if state
            .task_status_authorized_user
            .as_ref()
            .is_some_and(|allowed| allowed != &state.vi_session_user)
        {
            return json_response(
                StatusCode::FORBIDDEN,
                json!({"_typeName":"NoPermission","faultMessage":[{"message":"private-ticket-value"}]}),
                false,
            );
        }
        if state.task_status_failures > 0 {
            state.task_status_failures -= 1;
            return json_response(StatusCode::SERVICE_UNAVAILABLE, Value::Null, false);
        }
        if state.task_auth_fault_remaining > 0 {
            state.task_auth_fault_remaining -= 1;
            return json_response(
                StatusCode::FORBIDDEN,
                json!({"_typeName":"NotAuthenticated"}),
                false,
            );
        }
    }
    if method == Method::GET && parts.as_slice() == ["Task", "task-reconfigure", "info"] {
        let mut state = state.lock().unwrap();
        if state
            .restore_task_authorized_user
            .as_ref()
            .is_some_and(|allowed| allowed != &state.vi_session_user)
        {
            return json_response(
                StatusCode::FORBIDDEN,
                json!({"_typeName":"NoPermission","faultMessage":[{"message":"private-ticket-value"}]}),
                false,
            );
        }
        if state.restore_task_auth_fault_remaining > 0 {
            state.restore_task_auth_fault_remaining -= 1;
            return json_response(
                StatusCode::FORBIDDEN,
                json!({"_typeName":"NotAuthenticated"}),
                false,
            );
        }
    }
    let result = match (method, parts.as_slice()) {
        (Method::POST, ["SessionManager", "SessionManager", "Logout"]) => json!(null),
        (Method::POST, ["VirtualMachine", vm, "AcquireTicket"]) if is_demo_vm(vm) => {
            let Ok(body) = req.into_body().collect().await else {
                return json_response(StatusCode::BAD_REQUEST, Value::Null, false);
            };
            let body: Value = serde_json::from_slice(&body.to_bytes()).unwrap_or(Value::Null);
            if body["ticketType"] != "webRemoteDevice" {
                return json_response(StatusCode::BAD_REQUEST, Value::Null, false);
            }
            let mut state = state.lock().unwrap();
            state.ticket_requests += 1;
            if state.ticket_failures > 0 {
                state.ticket_failures -= 1;
                return json_response(
                    StatusCode::SERVICE_UNAVAILABLE,
                    json!({"error_type":"SERVICE_UNAVAILABLE"}),
                    false,
                );
            }
            json!({"ticket":"fixture-native-ticket","host":"127.0.0.1","port":443,
                "sslThumbprint":pin,"url":format!("wss://{host}/native/{vm}")})
        }
        (Method::GET, ["VirtualMachine", vm, "config"]) => state
            .lock()
            .unwrap()
            .configs
            .get(*vm)
            .cloned()
            .unwrap_or(Value::Null),
        (Method::GET, ["VirtualMachine", vm, "runtime"]) if is_demo_vm(vm) => {
            let state = state.lock().unwrap();
            if state
                .blocked_reconfigure
                .as_ref()
                .is_some_and(|task| task.vm == *vm && matches!(task.state, BlockedState::Waiting))
                && state
                    .question_authorized_user
                    .as_ref()
                    .is_some_and(|allowed| allowed != &state.vi_session_user)
            {
                return json_response(
                    StatusCode::FORBIDDEN,
                    json!({"_typeName":"NoPermission","faultMessage":[{"message":"private-ticket-value"}]}),
                    false,
                );
            }
            let question = state.blocked_reconfigure.as_ref().and_then(|task| {
                (task.vm == *vm && matches!(task.state, BlockedState::Waiting)).then(|| json!({
                    "_typeName":"VirtualMachineQuestionInfo",
                    "id":"question-cd-lock",
                    "text":"The guest operating system has locked the CD-ROM device.\nDisconnect anyway?",
                    "choice":{"_typeName":"ChoiceOption","choiceInfo":[
                        {"key":"yes","label":"Yes"}, {"key":"no","label":"No"}
                    ],"defaultIndex":1},
                    "message":[{"id":"msg.cdromdisconnect.locked","text":"Guest CD lock"}]
                }))
            });
            json!({"powerState":if *vm == "vm-demo-linux" {"poweredOff"} else {"poweredOn"},
                "question":question})
        }
        (Method::GET, ["VirtualMachine", vm, "snapshot"]) if is_demo_vm(vm) => Value::Null,
        (Method::GET, ["VirtualMachine", vm, "environmentBrowser"]) if is_demo_vm(vm) => {
            json!({"type":"EnvironmentBrowser","value":"browser-demo"})
        }
        (Method::POST, ["EnvironmentBrowser", "browser-demo", "QueryConfigTarget"]) => {
            json!({
                "usb":[{"name":"Demo ESXi USB key","physicalPath":"1/2"}],
                "cdRom":[{"name":"vmhba0:C0:T0:L0"}],
                "network":[{"name":"Demo VM Network","network":{"type":"Network","value":"network-demo"}}],
                "distributedVirtualPortgroup":[],
                "datastore":[{"name":"demo-store","datastore":{"type":"Datastore","value":"datastore-demo"}}]
            })
        }
        (Method::POST, ["EnvironmentBrowser", "browser-demo", "QueryConfigOption"]) => {
            json!({"guestOSDescriptor":[
                {"_typeName":"GuestOsDescriptor","id":"ubuntu64Guest","fullName":"Ubuntu Linux (64-bit)"},
                {"_typeName":"GuestOsDescriptor","id":"windows9_64Guest","fullName":"Microsoft Windows 10 (64-bit)"},
                {"_typeName":"GuestOsDescriptor","id":"otherGuest64","fullName":"Other (64-bit)"}
            ]})
        }
        (Method::GET, ["Datastore", "datastore-demo", "name"]) => json!("demo-store"),
        (Method::GET, ["Datastore", "datastore-demo", "browser"]) => {
            json!({"type":"HostDatastoreBrowser","value":"browser-demo"})
        }
        (
            Method::POST,
            ["HostDatastoreBrowser", "browser-demo", "SearchDatastoreSubFolders_Task"],
        ) => {
            json!({"type":"Task","value":"task-iso"})
        }
        (Method::GET, ["Task", "task-iso", "info"]) => {
            json!({"state":"success","result":[
                {"folderPath":"[demo-store] installers/","file":[
                    {"_typeName":"IsoImageFileInfo","path":"ubuntu-24.04.iso","fileSize":5_000_000_000_i64},
                    {"_typeName":"IsoImageFileInfo","path":"windows-11.iso","fileSize":6_000_000_000_i64}
                ]},
                {"folderPath":"[demo-store] tools/","file":[
                    {"_typeName":"IsoImageFileInfo","path":"rescue.iso","fileSize":700_000_000_i64}
                ]}
            ]})
        }
        (Method::GET, ["Task", "task-reconfigure", "info"]) => json!({"state":"success"}),
        (Method::GET, ["Task", "task-blocked", "info"]) => {
            let mut state = state.lock().unwrap();
            state.task_polls += 1;
            match state.blocked_reconfigure.as_ref().map(|task| task.state) {
                Some(BlockedState::Waiting) => json!({"state":"running"}),
                Some(BlockedState::Success) if state.delayed_terminal_polls > 0 => {
                    state.delayed_terminal_polls -= 1;
                    json!({"state":"running"})
                }
                Some(BlockedState::Success) => json!({"state":"success"}),
                Some(BlockedState::Declined) => json!({"state":"error","error":{
                    "_typeName":"GenericVmConfigFault",
                    "faultMessage":[{"message":"Connection control operation failed for disk 'sata0:0'. private-ticket-value"}],
                    "localizedMessage":"Connection control operation failed for disk 'sata0:0'."
                }}),
                None => return json_response(StatusCode::NOT_FOUND, Value::Null, false),
            }
        }
        (Method::POST, ["VirtualMachine", vm, "AnswerVM"]) if is_demo_vm(vm) => {
            let Ok(body) = req.into_body().collect().await else {
                return json_response(StatusCode::BAD_REQUEST, Value::Null, false);
            };
            let body: Value = serde_json::from_slice(&body.to_bytes()).unwrap_or(Value::Null);
            let mut state = state.lock().unwrap();
            state.answer_attempts += 1;
            if state.answer_failures > 0 {
                state.answer_failures -= 1;
                return json_response(StatusCode::SERVICE_UNAVAILABLE, Value::Null, false);
            }
            let Some(task) = state.blocked_reconfigure.as_ref() else {
                return json_response(StatusCode::CONFLICT, Value::Null, false);
            };
            if task.vm != *vm
                || !matches!(task.state, BlockedState::Waiting)
                || body["questionId"] != "question-cd-lock"
            {
                return json_response(StatusCode::CONFLICT, Value::Null, false);
            }
            match body["answerChoice"].as_str() {
                Some("yes") => {
                    let spec = task.spec.clone();
                    if !state.reconfigure(vm, &spec) {
                        return json_response(StatusCode::CONFLICT, Value::Null, false);
                    }
                    state.blocked_reconfigure.as_mut().unwrap().state = BlockedState::Success;
                }
                Some("no") => {
                    state.blocked_reconfigure.as_mut().unwrap().state = BlockedState::Declined
                }
                _ => return json_response(StatusCode::BAD_REQUEST, Value::Null, false),
            }
            json!(null)
        }
        (Method::POST, ["VirtualMachine", vm, "ReconfigVM_Task"]) if is_demo_vm(vm) => {
            let Ok(body) = req.into_body().collect().await else {
                return json_response(StatusCode::BAD_REQUEST, Value::Null, false);
            };
            let body: Value = serde_json::from_slice(&body.to_bytes()).unwrap_or(Value::Null);
            let mut state = state.lock().unwrap();
            state.reconfigure_requests += 1;
            if state.block_next_reconfigure {
                if body["spec"]["changeVersion"] != state.configs[*vm]["changeVersion"] {
                    return json_response(StatusCode::CONFLICT, Value::Null, false);
                }
                state.block_next_reconfigure = false;
                state.blocked_reconfigure = Some(BlockedReconfigure {
                    vm: (*vm).into(),
                    spec: body["spec"].clone(),
                    state: BlockedState::Waiting,
                });
                json!({"type":"Task","value":"task-blocked"})
            } else if state.reconfigure(vm, &body["spec"]) {
                json!({"type":"Task","value":"task-reconfigure"})
            } else {
                return json_response(StatusCode::CONFLICT, Value::Null, false);
            }
        }
        _ => return json_response(StatusCode::NOT_FOUND, Value::Null, false),
    };
    json_response(StatusCode::OK, result, false)
}

fn is_demo_vm(vm: &str) -> bool {
    vm == "vm-demo-linux" || vm == "vm-demo-windows"
}

fn vm_config(windows: bool) -> Value {
    let (name, guest, iso) = if windows {
        ("Demo Windows", "windows9_64Guest", "windows-11.iso")
    } else {
        ("Demo Linux", "ubuntu64Guest", "ubuntu-24.04.iso")
    };
    json!({
        "name":name,"guestId":guest,"changeVersion":"fixture-1",
        "cpuHotAddEnabled":true,"memoryHotAddEnabled":true,
        "tools":{"syncTimeWithHost":true},
        "hardware":{"numCPU":4,"numCoresPerSocket":2,"memoryMB":8192,"device":[
            {"_typeName":"VirtualAHCIController","key":1500,"busNumber":0,"deviceInfo":{"label":"SATA controller 0"}},
            {"_typeName":"VirtualCdrom","key":3000,"controllerKey":1500,"unitNumber":0,
                "deviceInfo":{"label":"CD/DVD drive 1"},
                "backing":{"_typeName":"VirtualCdromIsoBackingInfo","fileName":format!("[demo-store] installers/{iso}")},
                "connectable":{"_typeName":"VirtualDeviceConnectInfo","connected":false,"startConnected":true,"allowGuestControl":true}},
            {"_typeName":"VirtualDisk","key":2000,"controllerKey":1500,"unitNumber":1,
                "deviceInfo":{"label":"Hard disk 1"},"capacityInBytes":64_i64*1024*1024*1024,
                "backing":{"_typeName":"VirtualDiskFlatVer2BackingInfo","fileName":format!("[demo-store] {name}/{name}.vmdk"),
                    "diskMode":"persistent","thinProvisioned":true,"datastore":{"type":"Datastore","value":"datastore-demo"}}},
            {"_typeName":"VirtualVmxnet3","key":4000,"deviceInfo":{"label":"Network adapter 1"},
                "macAddress":"02:00:00:12:34:56","backing":{"_typeName":"VirtualEthernetCardNetworkBackingInfo","deviceName":"Demo VM Network","network":{"type":"Network","value":"network-demo"}},
                "connectable":{"_typeName":"VirtualDeviceConnectInfo","connected":true,"startConnected":true,"allowGuestControl":true}},
            {"_typeName":"VirtualUSBXHCIController","key":5000,"busNumber":0,"deviceInfo":{"label":"USB controller 1"}},
            {"_typeName":"VirtualMachineVideoCard","key":6000,"numDisplays":1,"enable3DSupport":true,"deviceInfo":{"label":"Video card"}}
        ]}
    })
}
async fn console<S>(
    mut ws: tokio_tungstenite::WebSocketStream<S>,
    linux: bool,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let init = mks::frame::Writer::new()
        .u16(1024)
        .u16(600)
        .bytes(&[32, 24, 0, 1])
        .u16(255)
        .u16(255)
        .u16(255)
        .bytes(&[16, 8, 0, 0, 0, 0])
        .u32(13)
        .bytes(b"Local Fixture")
        .finish();
    ws.send(Message::Binary(init.into())).await?;
    let input = Arc::new(Mutex::new(
        "Click the console and type to exercise guest input".to_string(),
    ));
    let mut frame = 0;
    while let Some(message) = ws.next().await {
        let Message::Binary(bytes) = message? else {
            continue;
        };
        if bytes.first() == Some(&3) {
            tokio::time::sleep(std::time::Duration::from_millis(120)).await;
            frame += 1;
            let state = input.lock().unwrap().clone();
            let png = draw_guest(linux, frame, &state)?;
            let length = png.len();
            let mut length_bytes = vec![
                (length as u8 & 0x7f) | 0x80,
                ((length >> 7) as u8 & 0x7f) | 0x80,
                (length >> 14) as u8,
            ];
            if length < 128 {
                length_bytes = vec![length as u8];
            } else if length < 16384 {
                length_bytes = vec![(length as u8 & 0x7f) | 0x80, (length >> 7) as u8];
            }
            let mut packet = mks::frame::Writer::new()
                .bytes(&[0, 0])
                .u16(1)
                .i16(0)
                .i16(0)
                .i16(1024)
                .i16(600)
                .i32(mks::consts::enc::TIGHT_PNG)
                .u8(160)
                .bytes(&length_bytes)
                .bytes(&png)
                .finish();
            ws.send(Message::Binary(std::mem::take(&mut packet).into()))
                .await?;
        } else if bytes.len() > 6 && bytes[0] == 127 {
            let message = match bytes[1] {
                0 => format!(
                    "Keyboard scan code: {} / {}",
                    u16::from_be_bytes([bytes[4], bytes[5]]),
                    if bytes[6] != 0 { "pressed" } else { "released" }
                ),
                6 if bytes.len() > 8 => format!(
                    "Text input: {}",
                    char::from_u32(u32::from_be_bytes(bytes[4..8].try_into()?)).unwrap_or('?')
                ),
                2 if bytes.len() > 16 => format!(
                    "Pointer: x={} y={} buttons={}",
                    i32::from_be_bytes(bytes[5..9].try_into()?),
                    i32::from_be_bytes(bytes[9..13].try_into()?),
                    i32::from_be_bytes(bytes[13..17].try_into()?)
                ),
                _ => "Console command received".into(),
            };
            *input.lock().unwrap() = message;
        }
    }
    Ok(())
}
fn text(img: &mut RgbImage, x: u32, y: u32, value: &str, color: [u8; 3], scale: u32) {
    for (i, ch) in value.chars().enumerate() {
        if let Some(glyph) = font8x8::BASIC_FONTS.get(ch) {
            for (row, bits) in glyph.iter().enumerate() {
                for col in 0..8 {
                    if bits & (1 << col) != 0 {
                        for dy in 0..scale {
                            for dx in 0..scale {
                                let px = x + i as u32 * 8 * scale + col * scale + dx;
                                let py = y + row as u32 * scale + dy;
                                if px < img.width() && py < img.height() {
                                    img.put_pixel(px, py, Rgb(color));
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
fn draw_guest(linux: bool, frame: u64, input: &str) -> Result<Vec<u8>, image::ImageError> {
    let mut img = RgbImage::from_pixel(1024, 600, Rgb([15, 23, 36]));
    for y in 0..58 {
        for x in 0..1024 {
            img.put_pixel(x, y, Rgb(if linux { [28, 48, 65] } else { [25, 49, 78] }));
        }
    }
    text(
        &mut img,
        28,
        22,
        if linux {
            "DEMO LINUX - CONSOLE SESSION"
        } else {
            "DEMO WINDOWS - CONSOLE SESSION"
        },
        [224, 234, 246],
        2,
    );
    text(
        &mut img,
        28,
        88,
        "LOCAL PROTOCOL FIXTURE / SIMULATED GUEST",
        [82, 194, 157],
        2,
    );
    let lines = if linux {
        vec![
            "demo@linux:~$ systemctl status demo-service",
            "* demo-service - Console input fixture",
            "  Active: running",
            "  Transport: MKS over secure WebSocket",
            "",
            "demo@linux:~$ console-info",
            "  Display       1024 x 600 / Tight PNG",
            "  Keyboard      set-1 scan codes + Unicode",
            "  Mouse         absolute guest coordinates",
        ]
    } else {
        vec![
            "Windows console demonstration",
            "",
            "VM Remote Console display and input fixture",
            "",
            "Session transport: MKS over secure WebSocket",
            "Display: 1024 x 600 / Tight PNG",
            "",
            "The guest display in this screenshot is simulated.",
            "Application tabs and controls are the running client.",
        ]
    };
    for (i, line) in lines.iter().enumerate() {
        text(&mut img, 28, 145 + i as u32 * 29, line, [192, 209, 226], 2);
    }
    text(&mut img, 28, 465, input, [246, 201, 109], 2);
    text(
        &mut img,
        28,
        520,
        &format!("Live framebuffer updates: {frame:06}"),
        [82, 194, 157],
        2,
    );
    text(
        &mut img,
        28,
        568,
        "No production host, account or guest data",
        [130, 153, 175],
        1,
    );
    let mut png = std::io::Cursor::new(Vec::new());
    img.write_to(&mut png, image::ImageFormat::Png)?;
    Ok(png.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use mks::tls::TlsPolicy;
    use vcenter::{
        settings::{DeviceChange, DeviceOperation, VmSettingsChange},
        VCenterClient,
    };

    #[test]
    fn local_vi_fixture_serves_settings_targets_iso_and_reconfigure() {
        let fixture = Fixture::start().unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let url = url::Url::parse(&format!("https://{}/", fixture.host)).unwrap();
            let mut client = VCenterClient::new(
                url,
                TlsPolicy::AcceptThumbprint(fixture.pin.clone()),
                "demo".into(),
                "demo".into(),
            );
            client.login().await.unwrap();
            let vms = client.list_vms().await.unwrap();
            assert_eq!(vms.len(), 2);
            assert_eq!(vms[0].name, "Demo Linux");
            let settings = client.load_vm_settings("vm-demo-linux").await.unwrap();
            assert_eq!(settings.guest_id, "ubuntu64Guest");
            assert_eq!(settings.devices.len(), 6);
            let targets = client.config_targets("vm-demo-linux").await.unwrap();
            assert_eq!(targets.cdrom[0]["name"], "vmhba0:C0:T0:L0");
            assert_eq!(targets.usb[0]["physicalPath"], "1/2");
            assert_eq!(targets.guest_os.len(), 3);
            let files = client.list_iso_files("datastore-demo").await.unwrap();
            assert_eq!(files.len(), 3);
            assert_eq!(files[0].path, "[demo-store] installers/ubuntu-24.04.iso");
            let mut cdrom = settings
                .devices
                .iter()
                .find(|device| device.type_name == "VirtualCdrom")
                .unwrap()
                .raw
                .clone();
            cdrom["backing"] = json!({
                "_typeName":"VirtualCdromAtapiBackingInfo",
                "deviceName":"vmhba0:C0:T0:L0",
                "useAutoDetect":false
            });
            client
                .reconfigure_vm(
                    "vm-demo-linux",
                    &VmSettingsChange {
                        change_version: settings.change_version,
                        name: Some("Demo Linux Renamed".into()),
                        device_changes: vec![DeviceChange {
                            operation: DeviceOperation::Edit,
                            device: cdrom,
                        }],
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
            let changed = client.load_vm_settings("vm-demo-linux").await.unwrap();
            assert_eq!(changed.name, "Demo Linux Renamed");
            assert_eq!(
                changed
                    .devices
                    .iter()
                    .find(|device| device.type_name == "VirtualCdrom")
                    .unwrap()
                    .raw["backing"]["deviceName"],
                "vmhba0:C0:T0:L0"
            );
            assert_ne!(changed.change_version, "fixture-1");
            client.logout().await;
        });
    }
}
