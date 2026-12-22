#![cfg(windows)]

use futures_util::{SinkExt, StreamExt};
use native_device::{Event, RemoteTicket, Request};
use sha1::Digest;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::Duration;
use tokio_tungstenite::tungstenite::handshake::server::{
    ErrorResponse, Request as WsRequest, Response as WsResponse,
};
use tokio_tungstenite::tungstenite::Message;

struct HelperChild(std::process::Child);
impl std::ops::Deref for HelperChild {
    type Target = std::process::Child;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
impl std::ops::DerefMut for HelperChild {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}
impl Drop for HelperChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn helper_child(path: &str) -> HelperChild {
    use std::os::windows::process::CommandExt;
    HelperChild(
        Command::new(path)
            .creation_flags(0x08000000)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    )
}

#[test]
#[ignore = "requires the separately built 32-bit helper; opens no local device"]
fn invalid_ticket_is_rejected_before_local_device_initialization() {
    let helper = std::env::var("NATIVE_DEVICE_HELPER_EXE").expect("set helper executable path");
    let mut child = helper_child(&helper);
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let event = line
                .ok()
                .and_then(|line| serde_json::from_str::<Event>(&line).ok());
            if tx.send(event).is_err() {
                break;
            }
        }
    });
    let request = Request::OpenUsb {
        request_id: 12,
        device_key: "intentionally-absent-fixture-key".into(),
        device_id: "USB".into(),
        ticket: RemoteTicket {
            url: "ws://127.0.0.1/invalid".into(),
            host: "127.0.0.1".into(),
            ssl_thumbprint: "00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00".into(),
            proxy: None,
        },
    };
    let input = child.stdin.as_mut().unwrap();
    serde_json::to_writer(&mut *input, &request).unwrap();
    input.write_all(b"\n").unwrap();
    serde_json::to_writer(&mut *input, &Request::Shutdown { request_id: 13 }).unwrap();
    input.write_all(b"\n").unwrap();
    input.flush().unwrap();
    let mut events = Vec::new();
    while let Ok(event) = rx.recv_timeout(Duration::from_secs(5)) {
        let stopped = matches!(event, Some(Event::Stopped { .. }));
        events.push(event);
        if stopped {
            break;
        }
    }
    drop(child);
    reader.join().unwrap();
    assert!(events.iter().any(
        |event| matches!(event,Some(Event::Error{request_id:12,code}) if code=="invalid_ticket_url")
    ));
    assert!(!events
        .iter()
        .any(|event| matches!(event, Some(Event::Opened { .. }))));
    assert!(events
        .iter()
        .any(|event| matches!(event, Some(Event::Stopped { request_id: 13 }))));
}

#[allow(
    clippy::result_large_err,
    reason = "tungstenite requires a full HTTP response as the callback error type"
)]
fn negotiate_binary(
    request: &WsRequest,
    mut response: WsResponse,
) -> Result<WsResponse, ErrorResponse> {
    assert_eq!(
        request.headers().get("sec-websocket-protocol").unwrap(),
        "binary"
    );
    response
        .headers_mut()
        .insert("sec-websocket-protocol", "binary".parse().unwrap());
    Ok(response)
}

fn disposable_iso() -> PathBuf {
    static SEQUENCE: AtomicUsize = AtomicUsize::new(0);
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "native-device-fixture-{}-{}.iso",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let mut bytes = vec![0u8; 64 * 2048];
    bytes[16 * 2048] = 1;
    bytes[16 * 2048 + 1..16 * 2048 + 6].copy_from_slice(b"CD001");
    bytes[16 * 2048 + 6] = 1;
    bytes[16 * 2048 + 80..16 * 2048 + 84].copy_from_slice(&64u32.to_le_bytes());
    bytes[16 * 2048 + 84..16 * 2048 + 88].copy_from_slice(&64u32.to_be_bytes());
    bytes[16 * 2048 + 128..16 * 2048 + 130].copy_from_slice(&2048u16.to_le_bytes());
    bytes[16 * 2048 + 130..16 * 2048 + 132].copy_from_slice(&2048u16.to_be_bytes());
    bytes[17 * 2048] = 255;
    bytes[17 * 2048 + 1..17 * 2048 + 6].copy_from_slice(b"CD001");
    bytes[17 * 2048 + 6] = 1;
    std::fs::write(&path, bytes).unwrap();
    path
}

#[tokio::test]
#[ignore = "requires the separately built 32-bit helper; uses loopback WSS only"]
async fn iso_connect_sends_remote_device_hello_over_pinned_wss() {
    let helper = std::env::var("NATIVE_DEVICE_HELPER_EXE").expect("set helper executable path");
    let certified =
        rcgen::generate_simple_self_signed(vec!["localhost".into(), "127.0.0.1".into()]).unwrap();
    let cert = certified.cert.der().clone();
    let pin = sha1::Sha1::digest(cert.as_ref())
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect::<Vec<_>>()
        .join(":");
    let provider = std::sync::Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let tls = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert],
            rustls::pki_types::PrivatePkcs8KeyDer::from(certified.signing_key.serialize_der())
                .into(),
        )
        .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(std::sync::Arc::new(tls));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (tcp, _) = tokio::time::timeout(Duration::from_secs(8), listener.accept())
            .await
            .unwrap()
            .unwrap();
        let tls = acceptor.accept(tcp).await.unwrap();
        let mut ws = tokio_tungstenite::accept_hdr_async(tls, negotiate_binary)
            .await
            .unwrap();
        let frame = tokio::time::timeout(Duration::from_secs(8), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let bytes = frame.into_data();
        assert!(bytes.len() >= 20, "remote-device frame too short");
        assert_eq!(
            u32::from_le_bytes(bytes[0..4].try_into().unwrap()),
            0xfeed_f00d
        );
        assert!([1, 2].contains(&u32::from_le_bytes(bytes[4..8].try_into().unwrap())));
        let opcode = u32::from_le_bytes(bytes[8..12].try_into().unwrap());
        assert!(
            [0, 6].contains(&opcode),
            "unexpected remote-device hello opcode {opcode}"
        );
        // The server acknowledges the device hello. No guest I/O is sent.
        let mut ack = Vec::new();
        for word in [0xfeed_f00d_u32, 1, 0, 0, 0] {
            ack.extend_from_slice(&word.to_le_bytes());
        }
        ws.send(Message::Binary(ack.into())).await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        (opcode, bytes)
    });

    let iso = disposable_iso();
    let mut child = helper_child(&helper);
    let stdout = child.stdout.take().unwrap();
    let (events_tx, events_rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let event = match line {
                Ok(line) => match serde_json::from_str::<Event>(&line) {
                    Ok(event) => event,
                    Err(_) => Event::Error {
                        request_id: 0,
                        code: "fixture_invalid_event".into(),
                    },
                },
                Err(_) => {
                    let _ = events_tx.send(Event::Error {
                        request_id: 0,
                        code: "fixture_stdout_read_failed".into(),
                    });
                    return;
                }
            };
            if events_tx.send(event).is_err() {
                return;
            }
        }
    });
    let request = Request::OpenIso {
        request_id: 7,
        path: iso.to_string_lossy().into_owned(),
        device_id: "sata0:0".into(),
        ticket: RemoteTicket {
            url: format!("wss://127.0.0.1:{}/remote-device", addr.port()),
            host: "127.0.0.1".into(),
            ssl_thumbprint: pin,
            proxy: None,
        },
    };
    let input = child.stdin.as_mut().unwrap();
    serde_json::to_writer(&mut *input, &request).unwrap();
    input.write_all(b"\n").unwrap();
    input.flush().unwrap();
    let result = tokio::time::timeout(Duration::from_secs(10), server).await;
    if result.is_err() || result.as_ref().is_ok_and(|join| join.is_err()) {
        let _ = child.kill();
        let codes: Vec<_> = events_rx
            .try_iter()
            .filter_map(|event| match event {
                Event::Error { code, .. } => Some(code),
                Event::Opened { .. } => Some("opened".into()),
                Event::Connecting { .. } => Some("connecting".into()),
                Event::Connected { .. } => Some("connected".into()),
                Event::Disconnected { .. } => Some("disconnected".into()),
                _ => None,
            })
            .collect();
        panic!("fixture did not receive device hello; helper states: {codes:?}");
    }
    let (_opcode, frame) = result
        .expect("fixture did not receive remote device hello")
        .unwrap();
    assert_eq!(frame.len(), 20);
    let mut observed_open = false;
    let mut observed_connected = false;
    while let Ok(event) = events_rx.try_recv() {
        if matches!(event, Event::Opened { request_id: 7 }) {
            observed_open = true;
        }
        if matches!(event, Event::Connected { request_id: 7 }) {
            observed_connected = true;
        }
        if let Event::Error { code, .. } = event {
            panic!("helper failed with {code}");
        }
    }
    assert!(observed_open, "helper never reported open");
    assert!(
        observed_connected,
        "fixture acknowledgement did not complete the remote-device handshake"
    );
    let input = child.stdin.as_mut().unwrap();
    serde_json::to_writer(&mut *input, &Request::Shutdown { request_id: 8 }).unwrap();
    input.write_all(b"\n").unwrap();
    input.flush().unwrap();
    let until = std::time::Instant::now() + Duration::from_secs(8);
    while child.try_wait().unwrap().is_none() && std::time::Instant::now() < until {
        std::thread::sleep(Duration::from_millis(20));
    }
    if child.try_wait().unwrap().is_none() {
        let _ = child.kill();
        let codes: Vec<_> = events_rx
            .try_iter()
            .filter_map(|event| match event {
                Event::Error { code, .. } => Some(code),
                Event::Disconnected { .. } => Some("disconnected".into()),
                Event::Stopped { .. } => Some("stopped".into()),
                _ => None,
            })
            .collect();
        panic!("helper did not exit; cleanup states: {codes:?}");
    }
    assert!(child.wait().unwrap().success());
    std::fs::remove_file(iso).unwrap();
}

#[tokio::test]
#[ignore = "requires the separately built 32-bit helper; uses loopback WSS only"]
async fn iso_connect_rejects_mismatched_certificate_pin() {
    let helper = std::env::var("NATIVE_DEVICE_HELPER_EXE").expect("set helper executable path");
    let certified =
        rcgen::generate_simple_self_signed(vec!["localhost".into(), "127.0.0.1".into()]).unwrap();
    let cert = certified.cert.der().clone();
    let provider = std::sync::Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let tls = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert],
            rustls::pki_types::PrivatePkcs8KeyDer::from(certified.signing_key.serialize_der())
                .into(),
        )
        .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(std::sync::Arc::new(tls));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (tcp, _) = tokio::time::timeout(Duration::from_secs(8), listener.accept())
            .await
            .unwrap()
            .unwrap();
        // The native client rejects the mismatched pin with a TLS UnknownCA
        // alert, before any WebSocket upgrade or remote-device frame exists.
        let result = acceptor.accept(tcp).await;
        assert!(matches!(result, Err(ref error) if error.to_string().contains("UnknownCA")));
    });

    let iso = disposable_iso();
    let mut child = helper_child(&helper);
    let stdout = child.stdout.take().unwrap();
    let (events_tx, events_rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            match line {
                Ok(line) => {
                    let event = serde_json::from_str::<Event>(&line).unwrap_or(Event::Error {
                        request_id: 0,
                        code: "fixture_invalid_event".into(),
                    });
                    if events_tx.send(event).is_err() {
                        return;
                    }
                }
                Err(_) => {
                    let _ = events_tx.send(Event::Error {
                        request_id: 0,
                        code: "fixture_stdout_read_failed".into(),
                    });
                    return;
                }
            }
        }
    });
    let request = Request::OpenIso {
        request_id: 9,
        path: iso.to_string_lossy().into_owned(),
        device_id: "sata0:0".into(),
        ticket: RemoteTicket {
            url: format!("wss://127.0.0.1:{}/remote-device", addr.port()),
            host: "127.0.0.1".into(),
            ssl_thumbprint: "00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00:00".into(),
            proxy: None,
        },
    };
    let input = child.stdin.as_mut().unwrap();
    serde_json::to_writer(&mut *input, &request).unwrap();
    input.write_all(b"\n").unwrap();
    input.flush().unwrap();
    server.await.unwrap();
    let _ = child.kill();
    let _ = child.wait();
    std::fs::remove_file(iso).unwrap();
    let events: Vec<_> = events_rx.try_iter().collect();
    assert!(events
        .iter()
        .any(|event| matches!(event, Event::Opened { request_id: 9 })));
    assert!(!events
        .iter()
        .any(|event| matches!(event, Event::Connected { .. })));
}
