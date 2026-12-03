#[path = "../examples/support/fixture.rs"]
mod fixture;

use std::time::Duration;
use tokio::sync::mpsc;
use vm_remote_console::net::{
    self, HostEvent, HostRequest, NativeDeviceKind, NativeReleaseOutcome, NetError, NetEvent,
    NetRequest,
};
use vm_remote_console::{config::Config, ui::App};

const VM: &str = "vm-demo-windows";
const CDROM: usize = 1;

struct Actor {
    host: String,
    requests: mpsc::UnboundedSender<HostRequest>,
    events: mpsc::Receiver<HostEvent>,
    task: tokio::task::JoinHandle<()>,
}

impl Actor {
    fn start(host: String) -> Self {
        let (requests, rx) = mpsc::unbounded_channel();
        let (tx, events) = mpsc::channel(32);
        let task = tokio::spawn(net::run(rx, tx));
        Self {
            host,
            requests,
            events,
            task,
        }
    }

    fn send(&self, request: NetRequest) {
        self.send_generation(1, request);
    }

    fn send_generation(&self, generation: u64, request: NetRequest) {
        self.requests
            .send(HostRequest {
                generation,
                host: self.host.clone(),
                request,
            })
            .unwrap();
    }

    async fn event(&mut self) -> NetEvent {
        let event = self.scoped_event().await;
        assert_eq!(event.generation, 1);
        event.event
    }

    async fn scoped_event(&mut self) -> HostEvent {
        let event = tokio::time::timeout(Duration::from_secs(8), self.events.recv())
            .await
            .expect("actor timed out")
            .expect("actor stopped without an event");
        assert_eq!(event.host, self.host);
        event
    }

    async fn login(&mut self, fixture: &fixture::Fixture) {
        self.send(NetRequest::Login {
            host: self.host.clone(),
            username: "demo".into(),
            password: "demo".into(),
            thumbprint: Some(fixture.pin.clone()),
            proxy: None,
        });
        match self.event().await {
            NetEvent::Login { result } => assert!(result.is_ok(), "login failed"),
            _ => panic!("expected login event"),
        }
    }

    async fn stop(self) {
        drop(self.requests);
        tokio::time::timeout(Duration::from_secs(8), self.task)
            .await
            .expect("actor shutdown timed out")
            .unwrap();
    }
}

fn cdrom(config: &serde_json::Value) -> &serde_json::Value {
    &config["hardware"]["device"][CDROM]
}

fn runtime_test(test: impl std::future::Future<Output = ()>) {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(test);
    drop(runtime);
}

#[test]
fn release_restores_owned_cdrom_when_another_drive_appears_first() {
    let fixture = fixture::Fixture::start().unwrap();
    fixture.edit_config(VM, |config| {
        let devices = config["hardware"]["device"].as_array_mut().unwrap();
        let mut other = devices[CDROM].clone();
        other["key"] = 3001.into();
        other["unitNumber"] = 2.into();
        other["deviceInfo"]["label"] = "CD/DVD drive 2".into();
        other["backing"]["fileName"] = "[demo-store] installers/other.iso".into();
        devices.insert(CDROM, other);
    });
    let original = fixture.config(VM);
    runtime_test(async {
        let mut actor = Actor::start(fixture.host.clone());
        actor.login(&fixture).await;
        actor.send(NetRequest::NativePrepare {
            vm: VM.into(),
            request_id: 9,
            kind: NativeDeviceKind::Iso { cdrom: 3000 },
        });
        assert!(matches!(
            actor.event().await,
            NetEvent::NativePrepared {
                request_id: 9,
                result: Ok(_),
                ..
            }
        ));
        let prepared = fixture.config(VM);
        assert_eq!(
            prepared["hardware"]["device"][CDROM], original["hardware"]["device"][CDROM],
            "unrelated drive changed during preparation"
        );
        assert_eq!(
            prepared["hardware"]["device"][CDROM + 1]["backing"]["_typeName"],
            "VirtualCdromRemoteAtapiBackingInfo"
        );

        actor.send(NetRequest::NativeRelease {
            vm: VM.into(),
            request_id: 9,
        });
        assert!(matches!(
            actor.event().await,
            NetEvent::NativeReleased {
                request_id: 9,
                result: Ok(NativeReleaseOutcome::Restored),
                ..
            }
        ));
        let restored = fixture.config(VM);
        assert_eq!(
            restored["hardware"]["device"][CDROM], original["hardware"]["device"][CDROM],
            "unrelated drive changed during release"
        );
        assert_eq!(
            restored["hardware"]["device"][CDROM + 1],
            original["hardware"]["device"][CDROM + 1],
            "owned drive was not restored"
        );
        actor.stop().await;
    });
}

#[test]
fn preparation_owns_one_cdrom_and_release_preserves_external_edits() {
    let fixture = fixture::Fixture::start().unwrap();
    fixture.edit_config(VM, |config| {
        config["hardware"]["device"][CDROM]["connectable"]["connected"] = true.into()
    });
    let original = fixture.config(VM);
    runtime_test(async {
        let mut actor = Actor::start(fixture.host.clone());
        actor.login(&fixture).await;
        actor.send(NetRequest::NativeInfo {
            vm: VM.into(),
            request_id: 1,
        });
        match actor.event().await {
            NetEvent::NativeInfo {
                result, request_id, ..
            } => {
                assert_eq!(request_id, 1);
                let settings = result.expect("native info");
                assert!(settings.devices.iter().any(|device| device.key == 3000));
            }
            _ => panic!("expected native info"),
        }
        actor.send(NetRequest::NativePrepare {
            vm: VM.into(),
            request_id: 10,
            kind: NativeDeviceKind::Iso { cdrom: 3000 },
        });
        match actor.event().await {
            NetEvent::NativePrepared {
                result, request_id, ..
            } => {
                assert_eq!(request_id, 10);
                let prepared = result.expect("native prepare");
                assert_eq!(prepared.device_id, "sata0:0");
                assert!(prepared
                    .ticket
                    .url
                    .as_deref()
                    .unwrap()
                    .starts_with("wss://"));
                assert_eq!(
                    prepared.ticket.ssl_thumbprint.as_deref(),
                    Some(fixture.pin.as_str())
                );
            }
            _ => panic!("expected native prepared"),
        }
        let prepared = fixture.config(VM);
        assert_eq!(
            cdrom(&prepared)["backing"]["_typeName"],
            "VirtualCdromRemoteAtapiBackingInfo"
        );
        assert_eq!(cdrom(&prepared)["connectable"]["connected"], false);
        assert_eq!(
            prepared["hardware"]["device"][2],
            original["hardware"]["device"][2]
        );
        let reconfigurations = fixture.reconfigurations();
        assert_eq!(
            reconfigurations, 2,
            "connected media must be ejected before client backing"
        );

        actor.send(NetRequest::NativePrepare {
            vm: VM.into(),
            request_id: 11,
            kind: NativeDeviceKind::Iso { cdrom: 3000 },
        });
        match actor.event().await {
            NetEvent::NativePrepared { result, .. } => {
                assert!(result.is_err(), "duplicate lease accepted")
            }
            _ => panic!("expected duplicate lease result"),
        }
        assert_eq!(fixture.reconfigurations(), reconfigurations);
        assert_eq!(fixture.ticket_requests(), 1);

        fixture.edit_config(VM, |config| {
            config["name"] = "Externally renamed".into();
            config["hardware"]["device"][CDROM]["connectable"]["startConnected"] = false.into();
            config["hardware"]["device"][CDROM]["deviceInfo"]["summary"] = "external note".into();
        });
        actor.send(NetRequest::NativeRelease {
            vm: VM.into(),
            request_id: 10,
        });
        match actor.event().await {
            NetEvent::NativeReleased {
                result, request_id, ..
            } => {
                assert_eq!(request_id, 10);
                assert!(result.is_ok(), "release failed");
            }
            _ => panic!("expected native release"),
        }
        let restored = fixture.config(VM);
        assert_eq!(cdrom(&restored)["backing"], cdrom(&original)["backing"]);
        assert_eq!(cdrom(&restored)["connectable"]["connected"], true);
        assert_eq!(cdrom(&restored)["connectable"]["startConnected"], false);
        assert_eq!(cdrom(&restored)["deviceInfo"]["summary"], "external note");
        assert_eq!(restored["name"], "Externally renamed");
        assert_eq!(
            restored["hardware"]["device"][2],
            original["hardware"]["device"][2]
        );
        actor.stop().await;
    });
}

#[test]
fn ticket_failure_rolls_back_prepared_cdrom() {
    let fixture = fixture::Fixture::start().unwrap();
    fixture.fail_next_native_ticket();
    let original = fixture.config(VM);
    runtime_test(async {
        let mut actor = Actor::start(fixture.host.clone());
        actor.login(&fixture).await;
        actor.send(NetRequest::NativePrepare {
            vm: VM.into(),
            request_id: 20,
            kind: NativeDeviceKind::Iso { cdrom: 3000 },
        });
        match actor.event().await {
            NetEvent::NativePrepared { result, .. } => {
                assert!(result.is_err(), "ticket fault was ignored")
            }
            _ => panic!("expected native prepare failure"),
        }
        assert_eq!(fixture.ticket_requests(), 1);
        assert_eq!(
            fixture.reconfigurations(),
            2,
            "preparation was not rolled back"
        );
        assert_eq!(cdrom(&fixture.config(VM)), cdrom(&original));
        actor.stop().await;
    });
}

#[test]
fn disconnect_releases_lease_before_reporting_completion() {
    let fixture = fixture::Fixture::start().unwrap();
    let original = fixture.config(VM);
    runtime_test(async {
        let mut actor = Actor::start(fixture.host.clone());
        actor.login(&fixture).await;
        actor.send(NetRequest::NativePrepare {
            vm: VM.into(),
            request_id: 30,
            kind: NativeDeviceKind::Iso { cdrom: 3000 },
        });
        match actor.event().await {
            NetEvent::NativePrepared { result, .. } => assert!(result.is_ok()),
            _ => panic!("expected native preparation"),
        }
        actor.send_generation(2, NetRequest::Disconnect);
        let released = actor.scoped_event().await;
        assert_eq!(released.generation, 2);
        match released.event {
            NetEvent::NativeReleased {
                request_id, result, ..
            } => {
                assert_eq!(request_id, 30);
                assert!(result.is_ok());
            }
            _ => panic!("expected lease release before logout"),
        }
        assert_eq!(cdrom(&fixture.config(VM)), cdrom(&original));
        let disconnected = actor.scoped_event().await;
        assert_eq!(disconnected.generation, 2);
        assert!(matches!(disconnected.event, NetEvent::Disconnected));
        actor.stop().await;
    });
}

#[test]
fn app_disconnect_intent_reaches_actor_with_new_generation() {
    let fixture = fixture::Fixture::start().unwrap();
    let mut app = App::from_config(Config::default(), None);
    let (outgoing, mut app_requests) = mpsc::unbounded_channel();
    app.net_tx = outgoing;
    app.connect_host = fixture.host.clone();
    app.connect_username = "demo".into();
    app.connect_password = "demo".into();
    runtime_test(async {
        let mut actor = Actor::start(fixture.host.clone());
        app.login();
        let mut login = app_requests.try_recv().expect("App did not send Login");
        assert_eq!(login.generation, 1);
        if let NetRequest::Login { thumbprint, .. } = &mut login.request {
            *thumbprint = Some(fixture.pin.clone());
        } else {
            panic!("App sent an unexpected request");
        }
        actor.requests.send(login).unwrap();
        assert!(matches!(
            actor.event().await,
            NetEvent::Login { result: Ok(()) }
        ));

        app.disconnect_host(&fixture.host);
        let disconnect = app_requests
            .try_recv()
            .expect("App did not send Disconnect");
        assert_eq!(disconnect.generation, 2);
        assert!(matches!(disconnect.request, NetRequest::Disconnect));
        actor.requests.send(disconnect).unwrap();
        let event = actor.scoped_event().await;
        assert_eq!(event.generation, 2);
        assert!(matches!(event.event, NetEvent::Disconnected));
        actor.stop().await;
    });
}

#[test]
fn authentication_failure_retains_lease_until_replacement_login_restores_it() {
    let fixture = fixture::Fixture::start().unwrap();
    let original = fixture.config(VM);
    runtime_test(async {
        let mut actor = Actor::start(fixture.host.clone());
        actor.login(&fixture).await;
        actor.send(NetRequest::NativePrepare {
            vm: VM.into(),
            request_id: 40,
            kind: NativeDeviceKind::Iso { cdrom: 3000 },
        });
        match actor.event().await {
            NetEvent::NativePrepared { result, .. } => assert!(result.is_ok()),
            _ => panic!("expected native preparation"),
        }
        fixture.reject_next_two_vi_configs_as_unauthenticated();
        actor.send(NetRequest::NativeRelease {
            vm: VM.into(),
            request_id: 40,
        });
        match actor.event().await {
            NetEvent::NativeReleased {
                result: Err(NetError::Authentication),
                ..
            } => {}
            _ => panic!("expected authentication failure on release"),
        }
        assert_eq!(
            cdrom(&fixture.config(VM))["backing"]["_typeName"],
            "VirtualCdromRemoteAtapiBackingInfo"
        );
        assert_eq!(fixture.vi_logins(), 2);

        actor.send_generation(
            2,
            NetRequest::Login {
                host: fixture.host.clone(),
                username: "wrong".into(),
                password: "wrong".into(),
                thumbprint: Some(fixture.pin.clone()),
                proxy: None,
            },
        );
        let rejected = actor.scoped_event().await;
        assert_eq!(rejected.generation, 2);
        match rejected.event {
            NetEvent::Login { result } => {
                assert!(result.is_err(), "invalid replacement login succeeded")
            }
            _ => panic!("expected failed replacement login"),
        }
        assert_eq!(
            cdrom(&fixture.config(VM))["backing"]["_typeName"],
            "VirtualCdromRemoteAtapiBackingInfo"
        );

        actor.send_generation(
            3,
            NetRequest::Login {
                host: fixture.host.clone(),
                username: "demo".into(),
                password: "demo".into(),
                thumbprint: Some(fixture.pin.clone()),
                proxy: None,
            },
        );
        let restored = actor.scoped_event().await;
        assert_eq!(restored.generation, 3);
        match restored.event {
            NetEvent::NativeReleased {
                request_id,
                result: Ok(NativeReleaseOutcome::Restored),
                ..
            } => assert_eq!(request_id, 40),
            _ => panic!("replacement login did not restore lease first"),
        }
        assert_eq!(cdrom(&fixture.config(VM)), cdrom(&original));
        let adopted = actor.scoped_event().await;
        assert_eq!(adopted.generation, 3);
        assert!(matches!(adopted.event, NetEvent::Login { result: Ok(()) }));
        assert_eq!(fixture.vi_logins(), 3);
        actor.stop().await;
    });
}

#[test]
fn externally_replaced_media_is_not_overwritten_by_release() {
    let fixture = fixture::Fixture::start().unwrap();
    runtime_test(async {
        let mut actor = Actor::start(fixture.host.clone());
        actor.login(&fixture).await;
        actor.send(NetRequest::NativePrepare {
            vm: VM.into(),
            request_id: 50,
            kind: NativeDeviceKind::Iso { cdrom: 3000 },
        });
        match actor.event().await {
            NetEvent::NativePrepared { result, .. } => assert!(result.is_ok()),
            _ => panic!("expected native preparation"),
        }
        let reconfigurations = fixture.reconfigurations();
        fixture.edit_config(VM, |config| {
            config["hardware"]["device"][CDROM]["backing"] = serde_json::json!({
                "_typeName":"VirtualCdromIsoBackingInfo","fileName":"[demo-store] another-owner.iso"
            });
            config["hardware"]["device"][CDROM]["connectable"]["connected"] = true.into();
        });
        actor.send(NetRequest::NativeRelease {
            vm: VM.into(),
            request_id: 50,
        });
        match actor.event().await {
            NetEvent::NativeReleased {
                result: Ok(NativeReleaseOutcome::Superseded),
                ..
            } => {}
            _ => panic!("external media change was not reported as superseded"),
        }
        assert_eq!(fixture.reconfigurations(), reconfigurations);
        assert_eq!(
            cdrom(&fixture.config(VM))["backing"]["fileName"],
            "[demo-store] another-owner.iso"
        );
        actor.send_generation(
            2,
            NetRequest::Login {
                host: fixture.host.clone(),
                username: "demo".into(),
                password: "demo".into(),
                thumbprint: Some(fixture.pin.clone()),
                proxy: None,
            },
        );
        let adopted = actor.scoped_event().await;
        assert_eq!(adopted.generation, 2);
        assert!(matches!(adopted.event, NetEvent::Login { result: Ok(()) }));
        actor.send_generation(2, NetRequest::Disconnect);
        let disconnected = actor.scoped_event().await;
        assert_eq!(disconnected.generation, 2);
        assert!(matches!(disconnected.event, NetEvent::Disconnected));
        actor.stop().await;
    });
}

#[test]
fn release_waits_for_owned_cdrom_disconnect_before_restoring() {
    let fixture = fixture::Fixture::start().unwrap();
    let original = fixture.config(VM);
    runtime_test(async {
        let mut actor = Actor::start(fixture.host.clone());
        actor.login(&fixture).await;
        actor.send(NetRequest::NativePrepare {
            vm: VM.into(),
            request_id: 51,
            kind: NativeDeviceKind::Iso { cdrom: 3000 },
        });
        assert!(matches!(
            actor.event().await,
            NetEvent::NativePrepared { result: Ok(_), .. }
        ));
        fixture.edit_config(VM, |config| {
            config["hardware"]["device"][CDROM]["connectable"]["connected"] = true.into();
        });
        let prepared_writes = fixture.reconfigurations();
        actor.send(NetRequest::NativeRelease {
            vm: VM.into(),
            request_id: 51,
        });
        assert!(
            tokio::time::timeout(Duration::from_millis(150), actor.events.recv())
                .await
                .is_err()
        );
        assert_eq!(
            fixture.reconfigurations(),
            prepared_writes,
            "restoration started while helper was still connected"
        );
        fixture.edit_config(VM, |config| {
            config["hardware"]["device"][CDROM]["connectable"]["connected"] = false.into();
        });
        assert!(matches!(
            actor.event().await,
            NetEvent::NativeReleased {
                result: Ok(NativeReleaseOutcome::Restored),
                ..
            }
        ));
        assert_eq!(
            cdrom(&fixture.config(VM))["backing"],
            cdrom(&original)["backing"]
        );
        assert_eq!(fixture.reconfigurations(), prepared_writes + 1);
        actor.stop().await;
    });
}

#[test]
fn empty_iso_placeholder_normalizes_to_disconnected_client_backing() {
    let fixture = fixture::Fixture::start().unwrap();
    fixture.edit_config(VM, |config| {
        config["hardware"]["device"][CDROM]["backing"] = serde_json::json!({
            "_typeName":"VirtualCdromIsoBackingInfo","fileName":"[]"
        });
        config["hardware"]["device"][CDROM]["connectable"]["connected"] = false.into();
    });
    runtime_test(async {
        let mut actor = Actor::start(fixture.host.clone());
        actor.login(&fixture).await;
        actor.send(NetRequest::NativePrepare {
            vm: VM.into(),
            request_id: 52,
            kind: NativeDeviceKind::Iso { cdrom: 3000 },
        });
        assert!(matches!(
            actor.event().await,
            NetEvent::NativePrepared { result: Ok(_), .. }
        ));
        let prepared_writes = fixture.reconfigurations();
        actor.send(NetRequest::NativeRelease {
            vm: VM.into(),
            request_id: 52,
        });
        assert!(matches!(
            actor.event().await,
            NetEvent::NativeReleased {
                result: Ok(NativeReleaseOutcome::Restored),
                ..
            }
        ));
        let released = fixture.config(VM);
        assert_eq!(
            cdrom(&released)["backing"]["_typeName"],
            "VirtualCdromRemoteAtapiBackingInfo"
        );
        assert_eq!(cdrom(&released)["connectable"]["connected"], false);
        assert_eq!(
            fixture.reconfigurations(),
            prepared_writes,
            "invalid empty ISO backing was replayed"
        );
        actor.stop().await;
    });
}

#[test]
fn connected_empty_iso_placeholder_is_rejected_before_vm_edit() {
    let fixture = fixture::Fixture::start().unwrap();
    fixture.edit_config(VM, |config| {
        config["hardware"]["device"][CDROM]["backing"] = serde_json::json!({
            "_typeName":"VirtualCdromIsoBackingInfo","fileName":"[]"
        });
        config["hardware"]["device"][CDROM]["connectable"]["connected"] = true.into();
    });
    runtime_test(async {
        let mut actor = Actor::start(fixture.host.clone());
        actor.login(&fixture).await;
        actor.send(NetRequest::NativePrepare {
            vm: VM.into(),
            request_id: 53,
            kind: NativeDeviceKind::Iso { cdrom: 3000 },
        });
        assert!(matches!(
            actor.event().await,
            NetEvent::NativePrepared { result: Err(_), .. }
        ));
        assert_eq!(fixture.reconfigure_requests(), 0);
        actor.stop().await;
    });
}

#[test]
fn failed_release_retains_lease_for_explicit_retry() {
    let fixture = fixture::Fixture::start().unwrap();
    let original = fixture.config(VM);
    runtime_test(async {
        let mut actor = Actor::start(fixture.host.clone());
        actor.login(&fixture).await;
        actor.send(NetRequest::NativePrepare {
            vm: VM.into(),
            request_id: 54,
            kind: NativeDeviceKind::Iso { cdrom: 3000 },
        });
        assert!(matches!(
            actor.event().await,
            NetEvent::NativePrepared { result: Ok(_), .. }
        ));
        fixture.reject_next_vi_config_as_permission_denied();
        actor.send(NetRequest::NativeRelease {
            vm: VM.into(),
            request_id: 54,
        });
        assert!(matches!(
            actor.event().await,
            NetEvent::NativeReleased { result: Err(_), .. }
        ));
        assert_ne!(
            cdrom(&fixture.config(VM))["backing"],
            cdrom(&original)["backing"]
        );
        actor.send(NetRequest::NativeRelease {
            vm: VM.into(),
            request_id: 54,
        });
        assert!(matches!(
            actor.event().await,
            NetEvent::NativeReleased {
                result: Ok(NativeReleaseOutcome::Restored),
                ..
            }
        ));
        assert_eq!(
            cdrom(&fixture.config(VM))["backing"],
            cdrom(&original)["backing"]
        );
        actor.stop().await;
    });
}

#[test]
fn vi_permission_403_does_not_renew_or_prompt_for_login() {
    let fixture = fixture::Fixture::start().unwrap();
    runtime_test(async {
        let mut actor = Actor::start(fixture.host.clone());
        actor.login(&fixture).await;
        actor.send(NetRequest::NativeInfo {
            vm: VM.into(),
            request_id: 60,
        });
        assert!(matches!(
            actor.event().await,
            NetEvent::NativeInfo { result: Ok(_), .. }
        ));
        fixture.reject_next_vi_config_as_permission_denied();
        actor.send(NetRequest::NativeInfo {
            vm: VM.into(),
            request_id: 61,
        });
        let event = actor.event().await;
        assert!(
            !event.needs_login(),
            "permission denial was treated as expired login"
        );
        match event {
            NetEvent::NativeInfo {
                result: Err(error), ..
            } => {
                assert!(!error.to_string().contains("fixture-secret-ticket"));
            }
            _ => panic!("expected VI permission failure"),
        }
        assert_eq!(
            fixture.vi_logins(),
            1,
            "permission failure triggered VI renewal"
        );
        actor.send(NetRequest::NativeInfo {
            vm: VM.into(),
            request_id: 62,
        });
        assert!(matches!(
            actor.event().await,
            NetEvent::NativeInfo { result: Ok(_), .. }
        ));
        actor.stop().await;
    });
}

#[test]
fn actor_shutdown_restores_outstanding_lease() {
    let fixture = fixture::Fixture::start().unwrap();
    let original = fixture.config(VM);
    runtime_test(async {
        let mut actor = Actor::start(fixture.host.clone());
        actor.login(&fixture).await;
        actor.send(NetRequest::NativePrepare {
            vm: VM.into(),
            request_id: 70,
            kind: NativeDeviceKind::Iso { cdrom: 3000 },
        });
        assert!(matches!(
            actor.event().await,
            NetEvent::NativePrepared { result: Ok(_), .. }
        ));
        assert_eq!(
            cdrom(&fixture.config(VM))["backing"]["_typeName"],
            "VirtualCdromRemoteAtapiBackingInfo"
        );
        actor.stop().await;
        assert_eq!(cdrom(&fixture.config(VM)), cdrom(&original));
        assert_eq!(fixture.reconfigurations(), 2);
    });
}

#[test]
fn blocked_task_rejects_unlisted_answer_key_then_accepts_offered_choice() {
    let fixture = fixture::Fixture::start().unwrap();
    fixture.block_next_reconfigure_with_cdrom_question();
    runtime_test(async {
        let mut actor = Actor::start(fixture.host.clone());
        actor.login(&fixture).await;
        actor.send(NetRequest::NativePrepare {
            vm: VM.into(),
            request_id: 79,
            kind: NativeDeviceKind::Iso { cdrom: 3000 },
        });
        let question = match actor.event().await {
            NetEvent::VmTaskQuestion {
                request_id: 79,
                question,
                ..
            } => question,
            _ => panic!("expected blocked VM question"),
        };
        assert!(question.choices.iter().any(|choice| choice.key == "yes"));
        assert!(question
            .choices
            .iter()
            .all(|choice| choice.key != "unlisted"));

        actor.send(NetRequest::VmQuestionAnswer {
            vm: VM.into(),
            request_id: 79,
            owner: net::VmTaskOwner::NativePrepare,
            question_id: question.id.clone(),
            choice: "unlisted".into(),
        });
        assert!(
            tokio::time::timeout(Duration::from_millis(300), actor.events.recv())
                .await
                .is_err(),
            "an unlisted choice produced an answer event"
        );
        assert_eq!(fixture.answer_attempts(), 0);

        actor.send(NetRequest::VmQuestionAnswer {
            vm: VM.into(),
            request_id: 79,
            owner: net::VmTaskOwner::NativePrepare,
            question_id: question.id,
            choice: "yes".into(),
        });
        assert!(matches!(
            actor.event().await,
            NetEvent::VmQuestionAnswered { .. }
        ));
        assert_eq!(fixture.answer_attempts(), 1);
        assert!(matches!(
            actor.event().await,
            NetEvent::VmTaskQuestionCleared { .. }
        ));
        assert!(matches!(
            actor.event().await,
            NetEvent::NativePrepared {
                request_id: 79,
                result: Ok(_),
                ..
            }
        ));
        actor.send(NetRequest::NativeRelease {
            vm: VM.into(),
            request_id: 79,
        });
        assert!(matches!(
            actor.event().await,
            NetEvent::NativeReleased {
                result: Ok(NativeReleaseOutcome::Restored),
                ..
            }
        ));
        actor.stop().await;
    });
}

#[test]
fn blocked_reconfiguration_waits_for_answer_and_terminal_state() {
    let fixture = fixture::Fixture::start().unwrap();
    let original = fixture.config(VM);
    fixture.block_next_reconfigure_with_cdrom_question();
    fixture.fail_next_task_status_transiently();
    fixture.delay_answered_task_polls(2);
    runtime_test(async {
        let mut actor = Actor::start(fixture.host.clone());
        actor.login(&fixture).await;
        actor.send(NetRequest::NativePrepare {
            vm: VM.into(),
            request_id: 80,
            kind: NativeDeviceKind::Iso { cdrom: 3000 },
        });
        assert!(matches!(
            actor.event().await,
            NetEvent::VmQuestionAnswerFailed { .. }
        ));
        let question = match actor.event().await {
            NetEvent::VmTaskQuestion {
                question,
                request_id,
                ..
            } => {
                assert_eq!(request_id, 80);
                question
            }
            _ => panic!("expected blocked VM question"),
        };
        assert!(question.text.contains("locked the CD-ROM"));
        assert!(!question.text.contains('\n'));
        assert_eq!(
            question.message_id.as_deref(),
            Some("msg.cdromdisconnect.locked")
        );
        assert_eq!(fixture.reconfigurations(), 0);
        assert_eq!(cdrom(&fixture.config(VM)), cdrom(&original));

        actor.send(NetRequest::NativePrepare {
            vm: VM.into(),
            request_id: 81,
            kind: NativeDeviceKind::Iso { cdrom: 3000 },
        });
        fixture.fail_next_vm_answer();
        actor.send(NetRequest::VmQuestionAnswer {
            vm: VM.into(),
            request_id: 80,
            owner: net::VmTaskOwner::NativePrepare,
            question_id: question.id.clone(),
            choice: "yes".into(),
        });
        assert!(matches!(
            actor.event().await,
            NetEvent::VmQuestionAnswerFailed { .. }
        ));
        assert_eq!(fixture.reconfigurations(), 0);
        actor.send(NetRequest::VmQuestionAnswer {
            vm: VM.into(),
            request_id: 80,
            owner: net::VmTaskOwner::NativePrepare,
            question_id: question.id,
            choice: "yes".into(),
        });
        assert!(matches!(
            actor.event().await,
            NetEvent::VmQuestionAnswered { .. }
        ));
        assert!(
            tokio::time::timeout(Duration::from_millis(500), actor.events.recv())
                .await
                .is_err(),
            "native preparation finished before the server task reached a terminal state"
        );
        assert!(matches!(
            actor.event().await,
            NetEvent::VmTaskQuestionCleared { .. }
        ));
        assert!(matches!(
            actor.event().await,
            NetEvent::NativePrepared {
                request_id: 80,
                result: Ok(_),
                ..
            }
        ));
        assert!(matches!(
            actor.event().await,
            NetEvent::NativePrepared {
                request_id: 81,
                result: Err(_),
                ..
            }
        ));
        assert_eq!(fixture.answer_attempts(), 2);
        assert_eq!(fixture.reconfigurations(), 1);
        assert_eq!(
            cdrom(&fixture.config(VM))["backing"]["_typeName"],
            "VirtualCdromRemoteAtapiBackingInfo"
        );
        actor.send(NetRequest::NativeRelease {
            vm: VM.into(),
            request_id: 80,
        });
        assert!(matches!(
            actor.event().await,
            NetEvent::NativeReleased {
                result: Ok(NativeReleaseOutcome::Restored),
                ..
            }
        ));
        assert_eq!(cdrom(&fixture.config(VM)), cdrom(&original));
        actor.stop().await;
    });
}

#[test]
fn canceling_known_cd_lock_question_declines_without_mutation() {
    let fixture = fixture::Fixture::start().unwrap();
    let original = fixture.config(VM);
    fixture.block_next_reconfigure_with_cdrom_question();
    runtime_test(async {
        let mut actor = Actor::start(fixture.host.clone());
        actor.login(&fixture).await;
        actor.send(NetRequest::NativePrepare {
            vm: VM.into(),
            request_id: 82,
            kind: NativeDeviceKind::Iso { cdrom: 3000 },
        });
        assert!(matches!(
            actor.event().await,
            NetEvent::VmTaskQuestion { .. }
        ));
        actor.send(NetRequest::VmTaskCancel {
            vm: VM.into(),
            request_id: 82,
            owner: net::VmTaskOwner::NativePrepare,
        });
        assert!(matches!(
            actor.event().await,
            NetEvent::VmQuestionAnswered { .. }
        ));
        assert!(matches!(
            actor.event().await,
            NetEvent::VmTaskQuestionCleared { .. }
        ));
        match actor.event().await {
            NetEvent::NativePrepared {
                result: Err(error), ..
            } => {
                let text = error.to_string();
                assert!(
                    text.contains("CD/DVD connection control failed for disk sata0:0"),
                    "{text}"
                );
                assert!(!text.contains("private-ticket-value"));
            }
            _ => panic!("expected declined task failure"),
        }
        assert_eq!(fixture.answer_attempts(), 1);
        assert_eq!(fixture.reconfigurations(), 0);
        assert_eq!(cdrom(&fixture.config(VM)), cdrom(&original));
        actor.stop().await;
    });
}

#[test]
fn task_authentication_pause_waits_for_new_login_then_restores_before_adoption() {
    let fixture = fixture::Fixture::start().unwrap();
    let original = fixture.config(VM);
    fixture.block_next_reconfigure_with_cdrom_question();
    runtime_test(async {
        let mut actor = Actor::start(fixture.host.clone());
        actor.login(&fixture).await;
        actor.send(NetRequest::NativePrepare {
            vm: VM.into(),
            request_id: 83,
            kind: NativeDeviceKind::Iso { cdrom: 3000 },
        });
        let question = match actor.event().await {
            NetEvent::VmTaskQuestion { question, .. } => question,
            _ => panic!("expected blocked question"),
        };
        fixture.reject_next_two_task_reads_as_unauthenticated();
        assert!(matches!(
            actor.event().await,
            NetEvent::VmTaskAuthenticationRequired { request_id: 83, .. }
        ));
        let logins = fixture.vi_logins();
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert_eq!(
            fixture.vi_logins(),
            logins,
            "old credentials were retried while paused"
        );
        assert_eq!(fixture.reconfigurations(), 0);
        actor.send(NetRequest::VmTaskCancel {
            vm: VM.into(),
            request_id: 999,
            owner: net::VmTaskOwner::NativePrepare,
        });
        actor.send_generation(
            2,
            NetRequest::VmTaskCancel {
                vm: VM.into(),
                request_id: 83,
                owner: net::VmTaskOwner::NativePrepare,
            },
        );
        actor.send_generation(
            2,
            NetRequest::Login {
                host: fixture.host.clone(),
                username: "wrong".into(),
                password: "wrong".into(),
                thumbprint: Some(fixture.pin.clone()),
                proxy: None,
            },
        );
        let failed = actor.scoped_event().await;
        assert_eq!(failed.generation, 2);
        assert!(matches!(failed.event, NetEvent::Login { result: Err(_) }));
        assert_eq!(fixture.reconfigurations(), 0);
        actor.send_generation(
            2,
            NetRequest::Login {
                host: fixture.host.clone(),
                username: "demo".into(),
                password: "demo".into(),
                thumbprint: Some(fixture.pin.clone()),
                proxy: None,
            },
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(300), actor.events.recv())
                .await
                .is_err(),
            "stale login generation was retried"
        );
        actor.send_generation(
            3,
            NetRequest::Login {
                host: fixture.host.clone(),
                username: "demo".into(),
                password: "demo".into(),
                thumbprint: Some(fixture.pin.clone()),
                proxy: None,
            },
        );
        actor.send(NetRequest::VmQuestionAnswer {
            vm: VM.into(),
            request_id: 83,
            owner: net::VmTaskOwner::NativePrepare,
            question_id: question.id,
            choice: "yes".into(),
        });
        assert!(matches!(
            actor.event().await,
            NetEvent::VmQuestionAnswered { .. }
        ));
        assert!(matches!(
            actor.event().await,
            NetEvent::VmTaskQuestionCleared { .. }
        ));
        let released = actor.scoped_event().await;
        assert_eq!(released.generation, 3);
        assert!(matches!(
            released.event,
            NetEvent::NativeReleased {
                request_id: 83,
                result: Ok(NativeReleaseOutcome::Restored),
                ..
            }
        ));
        assert_eq!(cdrom(&fixture.config(VM)), cdrom(&original));
        let adopted = actor.scoped_event().await;
        assert_eq!(adopted.generation, 3);
        assert!(matches!(adopted.event, NetEvent::Login { result: Ok(()) }));
        assert!(matches!(
            actor.event().await,
            NetEvent::NativePrepared {
                request_id: 83,
                result: Err(_),
                ..
            }
        ));
        assert!(fixture.task_polls() >= 3);
        actor.stop().await;
    });
}

#[test]
fn repeated_expiry_during_restore_adopts_only_the_latest_login() {
    let fixture = fixture::Fixture::start().unwrap();
    let original = fixture.config(VM);
    fixture.block_next_reconfigure_with_cdrom_question();
    fixture.reject_next_two_restore_task_reads_as_unauthenticated();
    runtime_test(async {
        let mut actor = Actor::start(fixture.host.clone());
        actor.login(&fixture).await;
        actor.send(NetRequest::NativePrepare {
            vm: VM.into(),
            request_id: 84,
            kind: NativeDeviceKind::Iso { cdrom: 3000 },
        });
        let question = match actor.event().await {
            NetEvent::VmTaskQuestion { question, .. } => question,
            _ => panic!("expected first blocked question"),
        };
        fixture.reject_next_two_task_reads_as_unauthenticated();
        assert!(matches!(
            actor.event().await,
            NetEvent::VmTaskAuthenticationRequired {
                owner: net::VmTaskOwner::NativePrepare,
                ..
            }
        ));
        actor.send_generation(
            2,
            NetRequest::Login {
                host: fixture.host.clone(),
                username: "demo".into(),
                password: "demo".into(),
                thumbprint: Some(fixture.pin.clone()),
                proxy: None,
            },
        );
        actor.send(NetRequest::VmQuestionAnswer {
            vm: VM.into(),
            request_id: 84,
            owner: net::VmTaskOwner::NativePrepare,
            question_id: question.id,
            choice: "yes".into(),
        });
        assert!(matches!(
            actor.event().await,
            NetEvent::VmQuestionAnswered { .. }
        ));
        assert!(matches!(
            actor.event().await,
            NetEvent::VmTaskQuestionCleared { .. }
        ));
        let second_pause = actor.scoped_event().await;
        assert_eq!(second_pause.generation, 2);
        assert!(matches!(
            second_pause.event,
            NetEvent::VmTaskAuthenticationRequired {
                owner: net::VmTaskOwner::NativeRelease,
                request_id: 84,
                ..
            }
        ));
        assert!(
            tokio::time::timeout(Duration::from_millis(350), actor.events.recv())
                .await
                .is_err(),
            "intermediate login was adopted before the restoration task reached terminal state"
        );
        actor.send_generation(
            3,
            NetRequest::Login {
                host: fixture.host.clone(),
                username: "demo".into(),
                password: "demo".into(),
                thumbprint: Some(fixture.pin.clone()),
                proxy: None,
            },
        );
        let released = actor.scoped_event().await;
        assert_eq!(released.generation, 2);
        assert!(matches!(
            released.event,
            NetEvent::NativeReleased {
                request_id: 84,
                result: Ok(NativeReleaseOutcome::Restored),
                ..
            }
        ));
        assert_eq!(cdrom(&fixture.config(VM)), cdrom(&original));
        let adopted = actor.scoped_event().await;
        assert_eq!(adopted.generation, 3);
        assert!(matches!(adopted.event, NetEvent::Login { result: Ok(()) }));
        assert!(matches!(
            actor.event().await,
            NetEvent::NativePrepared {
                request_id: 84,
                result: Err(_),
                ..
            }
        ));
        actor.stop().await;
    });
}

#[test]
fn permission_refusal_keeps_task_owned_until_corrected_manual_login() {
    let fixture = fixture::Fixture::start().unwrap();
    let original = fixture.config(VM);
    fixture.block_next_reconfigure_with_cdrom_question();
    fixture.require_account_for_blocked_task("corrected");
    runtime_test(async {
        let mut actor = Actor::start(fixture.host.clone());
        actor.login(&fixture).await;
        actor.send(NetRequest::NativePrepare {
            vm: VM.into(),
            request_id: 85,
            kind: NativeDeviceKind::Iso { cdrom: 3000 },
        });
        let refused = actor.scoped_event().await;
        assert_eq!(refused.generation, 1);
        assert!(
            !refused.event.needs_login(),
            "permission 403 triggered auth prompt"
        );
        assert!(matches!(
            refused.event,
            NetEvent::VmQuestionAnswerFailed { .. }
        ));
        assert_eq!(
            fixture.vi_logins(),
            1,
            "permission 403 renewed old credentials"
        );
        assert_eq!(fixture.reconfigure_requests(), 1);
        assert_eq!(fixture.reconfigurations(), 0);

        actor.send_generation(
            2,
            NetRequest::Login {
                host: fixture.host.clone(),
                username: "limited".into(),
                password: "limited".into(),
                thumbprint: Some(fixture.pin.clone()),
                proxy: None,
            },
        );
        let limited = actor.scoped_event().await;
        assert_eq!(limited.generation, 2);
        assert!(
            matches!(limited.event, NetEvent::Login { result: Err(_) }),
            "candidate without Task.info access was adopted"
        );
        let limited_status = actor.scoped_event().await;
        assert_eq!(limited_status.generation, 1);
        assert!(!limited_status.event.needs_login());
        assert_eq!(
            fixture.reconfigure_requests(),
            1,
            "task was restarted after refusal"
        );

        actor.send_generation(
            3,
            NetRequest::Login {
                host: fixture.host.clone(),
                username: "corrected".into(),
                password: "corrected".into(),
                thumbprint: Some(fixture.pin.clone()),
                proxy: None,
            },
        );
        let question = match actor.event().await {
            NetEvent::VmTaskQuestion {
                question,
                request_id: 85,
                ..
            } => question,
            _ => panic!("corrected account did not resume original task"),
        };
        actor.send(NetRequest::VmQuestionAnswer {
            vm: VM.into(),
            request_id: 85,
            owner: net::VmTaskOwner::NativePrepare,
            question_id: question.id,
            choice: "yes".into(),
        });
        assert!(matches!(
            actor.event().await,
            NetEvent::VmQuestionAnswered { .. }
        ));
        assert!(matches!(
            actor.event().await,
            NetEvent::VmTaskQuestionCleared { .. }
        ));
        let restored = actor.scoped_event().await;
        assert_eq!(restored.generation, 3);
        assert!(matches!(
            restored.event,
            NetEvent::NativeReleased {
                request_id: 85,
                result: Ok(NativeReleaseOutcome::Restored),
                ..
            }
        ));
        assert_eq!(cdrom(&fixture.config(VM)), cdrom(&original));
        let adopted = actor.scoped_event().await;
        assert_eq!(adopted.generation, 3);
        assert!(matches!(adopted.event, NetEvent::Login { result: Ok(()) }));
        assert!(matches!(
            actor.event().await,
            NetEvent::NativePrepared {
                request_id: 85,
                result: Err(_),
                ..
            }
        ));
        assert_eq!(fixture.vi_logins(), 3);
        assert_eq!(
            fixture.reconfigure_requests(),
            2,
            "original task MOR was replaced"
        );
        actor.stop().await;
    });
}

#[test]
fn question_permission_refusal_accepts_manual_login_without_restarting_task() {
    let fixture = fixture::Fixture::start().unwrap();
    let original = fixture.config(VM);
    fixture.block_next_reconfigure_with_cdrom_question();
    fixture.require_account_for_question("corrected");
    runtime_test(async {
        let mut actor = Actor::start(fixture.host.clone());
        actor.login(&fixture).await;
        actor.send(NetRequest::NativePrepare {
            vm: VM.into(),
            request_id: 86,
            kind: NativeDeviceKind::Iso { cdrom: 3000 },
        });
        let refusal = actor.scoped_event().await;
        assert_eq!(refusal.generation, 1);
        assert!(!refusal.event.needs_login());
        assert!(matches!(
            refusal.event,
            NetEvent::VmQuestionAnswerFailed { .. }
        ));
        assert_eq!(fixture.vi_logins(), 1);
        assert_eq!(fixture.reconfigure_requests(), 1);
        actor.send_generation(
            2,
            NetRequest::Login {
                host: fixture.host.clone(),
                username: "corrected".into(),
                password: "corrected".into(),
                thumbprint: Some(fixture.pin.clone()),
                proxy: None,
            },
        );
        let question = match actor.event().await {
            NetEvent::VmTaskQuestion {
                question,
                request_id: 86,
                ..
            } => question,
            _ => panic!("question could not be read after corrected login"),
        };
        actor.send(NetRequest::VmQuestionAnswer {
            vm: VM.into(),
            request_id: 86,
            owner: net::VmTaskOwner::NativePrepare,
            question_id: question.id,
            choice: "yes".into(),
        });
        assert!(matches!(
            actor.event().await,
            NetEvent::VmQuestionAnswered { .. }
        ));
        assert!(matches!(
            actor.event().await,
            NetEvent::VmTaskQuestionCleared { .. }
        ));
        assert!(matches!(
            actor.scoped_event().await.event,
            NetEvent::NativeReleased {
                request_id: 86,
                result: Ok(NativeReleaseOutcome::Restored),
                ..
            }
        ));
        assert_eq!(cdrom(&fixture.config(VM)), cdrom(&original));
        let adopted = actor.scoped_event().await;
        assert_eq!(adopted.generation, 2);
        assert!(matches!(adopted.event, NetEvent::Login { result: Ok(()) }));
        assert!(matches!(
            actor.event().await,
            NetEvent::NativePrepared {
                request_id: 86,
                result: Err(_),
                ..
            }
        ));
        assert_eq!(fixture.reconfigure_requests(), 2);
        actor.stop().await;
    });
}

#[test]
fn release_task_permission_refusal_waits_for_manual_login_before_adoption() {
    let fixture = fixture::Fixture::start().unwrap();
    let original = fixture.config(VM);
    runtime_test(async {
        let mut actor = Actor::start(fixture.host.clone());
        actor.login(&fixture).await;
        actor.send(NetRequest::NativePrepare {
            vm: VM.into(),
            request_id: 87,
            kind: NativeDeviceKind::Iso { cdrom: 3000 },
        });
        assert!(matches!(
            actor.event().await,
            NetEvent::NativePrepared {
                request_id: 87,
                result: Ok(_),
                ..
            }
        ));
        fixture.require_account_for_restore_task("corrected");
        actor.send(NetRequest::NativeRelease {
            vm: VM.into(),
            request_id: 87,
        });
        let refusal = actor.scoped_event().await;
        assert_eq!(refusal.generation, 1);
        assert!(!refusal.event.needs_login());
        assert!(matches!(
            refusal.event,
            NetEvent::VmQuestionAnswerFailed { .. }
        ));
        assert_eq!(fixture.vi_logins(), 1);
        assert_eq!(fixture.reconfigure_requests(), 2);
        actor.send_generation(
            2,
            NetRequest::Login {
                host: fixture.host.clone(),
                username: "corrected".into(),
                password: "corrected".into(),
                thumbprint: Some(fixture.pin.clone()),
                proxy: None,
            },
        );
        let released = actor.scoped_event().await;
        assert_eq!(released.generation, 1);
        assert!(matches!(
            released.event,
            NetEvent::NativeReleased {
                request_id: 87,
                result: Ok(NativeReleaseOutcome::Restored),
                ..
            }
        ));
        assert_eq!(cdrom(&fixture.config(VM)), cdrom(&original));
        let adopted = actor.scoped_event().await;
        assert_eq!(adopted.generation, 2);
        assert!(matches!(adopted.event, NetEvent::Login { result: Ok(()) }));
        assert_eq!(
            fixture.reconfigure_requests(),
            2,
            "restore task was restarted"
        );
        actor.stop().await;
    });
}

#[test]
fn queued_old_disconnect_and_login_cannot_replace_adopted_client() {
    let fixture = fixture::Fixture::start().unwrap();
    fixture.block_next_reconfigure_with_cdrom_question();
    fixture.require_account_for_blocked_task("corrected");
    runtime_test(async {
        let mut actor = Actor::start(fixture.host.clone());
        actor.login(&fixture).await;
        actor.send(NetRequest::NativePrepare {
            vm: VM.into(),
            request_id: 88,
            kind: NativeDeviceKind::Iso { cdrom: 3000 },
        });
        assert!(matches!(
            actor.event().await,
            NetEvent::VmQuestionAnswerFailed { .. }
        ));
        actor.send(NetRequest::Power {
            vm: VM.into(),
            action: "stop".into(),
        });
        actor.send(NetRequest::Disconnect);
        actor.send(NetRequest::Login {
            host: fixture.host.clone(),
            username: "demo".into(),
            password: "demo".into(),
            thumbprint: Some(fixture.pin.clone()),
            proxy: None,
        });
        actor.send_generation(
            2,
            NetRequest::Login {
                host: fixture.host.clone(),
                username: "corrected".into(),
                password: "corrected".into(),
                thumbprint: Some(fixture.pin.clone()),
                proxy: None,
            },
        );
        let question = match actor.event().await {
            NetEvent::VmTaskQuestion {
                question,
                request_id: 88,
                ..
            } => question,
            _ => panic!("new account did not resume retained task"),
        };
        actor.send(NetRequest::VmQuestionAnswer {
            vm: VM.into(),
            request_id: 88,
            owner: net::VmTaskOwner::NativePrepare,
            question_id: question.id,
            choice: "yes".into(),
        });
        assert!(matches!(
            actor.event().await,
            NetEvent::VmQuestionAnswered { .. }
        ));
        assert!(matches!(
            actor.event().await,
            NetEvent::VmTaskQuestionCleared { .. }
        ));
        let cleanup = actor.scoped_event().await;
        assert_eq!(cleanup.generation, 2);
        assert!(matches!(
            cleanup.event,
            NetEvent::NativeReleased {
                request_id: 88,
                result: Ok(NativeReleaseOutcome::Restored),
                ..
            }
        ));
        let adopted = actor.scoped_event().await;
        assert_eq!(adopted.generation, 2);
        assert!(matches!(adopted.event, NetEvent::Login { result: Ok(()) }));
        assert!(matches!(
            actor.event().await,
            NetEvent::NativePrepared {
                request_id: 88,
                result: Err(_),
                ..
            }
        ));
        assert!(
            matches!(actor.event().await, NetEvent::Power { result: Err(_), .. }),
            "old-generation VM action reached the new client"
        );
        actor.send_generation(2, NetRequest::ListVms);
        let inventory = actor.scoped_event().await;
        assert_eq!(inventory.generation, 2);
        assert!(
            matches!(inventory.event, NetEvent::VmList { result: Ok(_) }),
            "queued old command disconnected or downgraded the new session"
        );
        assert_eq!(
            fixture.vi_logins(),
            2,
            "stale Login executed after adoption"
        );
        actor.stop().await;
    });
}

#[test]
fn disconnected_intent_fences_older_queued_login_even_without_a_client() {
    let fixture = fixture::Fixture::start().unwrap();
    runtime_test(async {
        let mut actor = Actor::start(fixture.host.clone());
        actor.login(&fixture).await;
        actor.send_generation(2, NetRequest::Disconnect);
        let disconnected = actor.scoped_event().await;
        assert_eq!(disconnected.generation, 2);
        assert!(matches!(disconnected.event, NetEvent::Disconnected));

        actor.send(NetRequest::Login {
            host: fixture.host.clone(),
            username: "demo".into(),
            password: "demo".into(),
            thumbprint: Some(fixture.pin.clone()),
            proxy: None,
        });
        actor.send_generation(2, NetRequest::ListVms);
        let inventory = actor.scoped_event().await;
        assert_eq!(inventory.generation, 2);
        assert!(matches!(
            inventory.event,
            NetEvent::VmList { result: Err(_) }
        ));
        assert_eq!(
            fixture.api_session_requests(),
            1,
            "old login reopened a disconnected host"
        );

        actor.send_generation(
            3,
            NetRequest::Login {
                host: fixture.host.clone(),
                username: "corrected".into(),
                password: "corrected".into(),
                thumbprint: Some(fixture.pin.clone()),
                proxy: None,
            },
        );
        let adopted = actor.scoped_event().await;
        assert_eq!(adopted.generation, 3);
        assert!(matches!(adopted.event, NetEvent::Login { result: Ok(()) }));
        actor.send_generation(3, NetRequest::ListVms);
        assert!(matches!(
            actor.scoped_event().await.event,
            NetEvent::VmList { result: Ok(_) }
        ));
        actor.stop().await;
    });
}

#[test]
fn failed_new_login_fences_old_vm_work_while_retained_task_finishes() {
    let fixture = fixture::Fixture::start().unwrap();
    fixture.block_next_reconfigure_with_cdrom_question();
    runtime_test(async {
        let mut actor = Actor::start(fixture.host.clone());
        actor.login(&fixture).await;
        actor.send(NetRequest::NativePrepare {
            vm: VM.into(),
            request_id: 89,
            kind: NativeDeviceKind::Iso { cdrom: 3000 },
        });
        let question = match actor.event().await {
            NetEvent::VmTaskQuestion { question, .. } => question,
            _ => panic!("expected retained task question"),
        };
        actor.send(NetRequest::Power {
            vm: VM.into(),
            action: "stop".into(),
        });
        actor.send_generation(
            2,
            NetRequest::Login {
                host: fixture.host.clone(),
                username: "wrong".into(),
                password: "wrong".into(),
                thumbprint: Some(fixture.pin.clone()),
                proxy: None,
            },
        );
        let failed = actor.scoped_event().await;
        assert_eq!(failed.generation, 2);
        assert!(matches!(failed.event, NetEvent::Login { result: Err(_) }));
        actor.send(NetRequest::VmQuestionAnswer {
            vm: VM.into(),
            request_id: 89,
            owner: net::VmTaskOwner::NativePrepare,
            question_id: question.id,
            choice: "yes".into(),
        });
        assert!(matches!(
            actor.event().await,
            NetEvent::VmQuestionAnswered { .. }
        ));
        assert!(matches!(
            actor.event().await,
            NetEvent::VmTaskQuestionCleared { .. }
        ));
        assert!(matches!(
            actor.event().await,
            NetEvent::NativePrepared { result: Ok(_), .. }
        ));
        assert!(matches!(
            actor.event().await,
            NetEvent::Power { result: Err(_), .. }
        ));
        assert_eq!(
            fixture.power_requests(),
            0,
            "old VM write reached the old client"
        );
        actor.send_generation(2, NetRequest::ListVms);
        assert!(matches!(
            actor.scoped_event().await.event,
            NetEvent::VmList { result: Err(_) }
        ));
        actor.send(NetRequest::NativeRelease {
            vm: VM.into(),
            request_id: 89,
        });
        assert!(matches!(
            actor.event().await,
            NetEvent::NativeReleased { result: Ok(_), .. }
        ));
        actor.stop().await;
    });
}

#[test]
fn newer_login_during_disconnect_cleanup_keeps_its_client() {
    let fixture = fixture::Fixture::start().unwrap();
    let original = fixture.config(VM);
    runtime_test(async {
        let mut actor = Actor::start(fixture.host.clone());
        actor.login(&fixture).await;
        actor.send(NetRequest::NativePrepare {
            vm: VM.into(),
            request_id: 90,
            kind: NativeDeviceKind::Iso { cdrom: 3000 },
        });
        assert!(matches!(
            actor.event().await,
            NetEvent::NativePrepared { result: Ok(_), .. }
        ));
        fixture.block_next_reconfigure_with_cdrom_question();
        actor.send_generation(2, NetRequest::Disconnect);
        let question = match actor.scoped_event().await {
            HostEvent {
                generation: 2,
                event: NetEvent::VmTaskQuestion { question, .. },
                ..
            } => question,
            _ => panic!("disconnect did not own restoration task"),
        };
        actor.send_generation(
            3,
            NetRequest::Login {
                host: fixture.host.clone(),
                username: "corrected".into(),
                password: "corrected".into(),
                thumbprint: Some(fixture.pin.clone()),
                proxy: None,
            },
        );
        actor.send_generation(
            2,
            NetRequest::VmQuestionAnswer {
                vm: VM.into(),
                request_id: 90,
                owner: net::VmTaskOwner::NativeRelease,
                question_id: question.id,
                choice: "yes".into(),
            },
        );
        assert!(matches!(
            actor.scoped_event().await.event,
            NetEvent::VmQuestionAnswered { .. }
        ));
        assert!(matches!(
            actor.scoped_event().await.event,
            NetEvent::VmTaskQuestionCleared { .. }
        ));
        let restored = actor.scoped_event().await;
        assert_eq!(restored.generation, 2);
        assert!(matches!(
            restored.event,
            NetEvent::NativeReleased { result: Ok(_), .. }
        ));
        assert_eq!(cdrom(&fixture.config(VM)), cdrom(&original));
        let adopted = actor.scoped_event().await;
        assert_eq!(adopted.generation, 3);
        assert!(matches!(adopted.event, NetEvent::Login { result: Ok(()) }));
        actor.send_generation(3, NetRequest::ListVms);
        assert!(matches!(
            actor.scoped_event().await.event,
            NetEvent::VmList { result: Ok(_) }
        ));
        actor.stop().await;
    });
}

#[test]
fn login_target_must_match_actor_host() {
    let fixture = fixture::Fixture::start().unwrap();
    runtime_test(async {
        let mut actor = Actor::start(fixture.host.clone());
        actor.send(NetRequest::Login {
            host: "other.example.invalid".into(),
            username: "demo".into(),
            password: "demo".into(),
            thumbprint: Some(fixture.pin.clone()),
            proxy: None,
        });
        assert!(matches!(
            actor.event().await,
            NetEvent::Login { result: Err(_) }
        ));
        assert_eq!(fixture.vi_logins(), 0);
        actor.stop().await;
    });
}
