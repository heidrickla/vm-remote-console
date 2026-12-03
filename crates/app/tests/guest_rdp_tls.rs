use std::sync::{Arc, Mutex};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::mpsc,
};
use vm_remote_console::{
    guest_profiles::{GuestProfile, Protocol},
    guest_session,
};
use zeroize::Zeroizing;

#[tokio::test]
async fn rdp_tls_identity_gates_credential_exchange_and_hides_the_pre_tls_username() {
    use tokio_rustls::rustls::{pki_types::PrivatePkcs8KeyDer, ServerConfig};
    let rcgen::CertifiedKey { cert, signing_key } =
        rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let certificate = cert.der().clone();
    let fingerprint = mks::tls::thumbprint_of(std::slice::from_ref(&certificate)).unwrap();
    let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
    let config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![certificate],
            PrivatePkcs8KeyDer::from(signing_key.serialize_der()).into(),
        )
        .unwrap();
    for pin in ["".to_owned(), "00".repeat(32), fingerprint.clone()] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config.clone()));
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut header = [0; 4];
            socket.read_exact(&mut header).await.unwrap();
            let size = usize::from(u16::from_be_bytes([header[2], header[3]]));
            assert!((4..4096).contains(&size));
            let mut request = vec![0; size - 4];
            socket.read_exact(&mut request).await.unwrap();
            assert!(!String::from_utf8_lossy(&request).contains("fixture-account"));
            let response = ironrdp_core::encode_vec(&ironrdp_pdu::x224::X224(
                ironrdp_pdu::nego::ConnectionConfirm::Response {
                    flags: ironrdp_pdu::nego::ResponseFlags::empty(),
                    protocol: ironrdp_pdu::nego::SecurityProtocol::HYBRID,
                },
            ))
            .unwrap();
            socket.write_all(&response).await.unwrap();
            let Ok(mut tls) = acceptor.accept(socket).await else {
                return false;
            };
            let mut bytes = [0; 4096];
            matches!(tls.read(&mut bytes).await, Ok(n) if n > 0)
        });
        let profile = GuestProfile {
            id: 1,
            connection: "fixture-vc".into(),
            vm: "vm-1".into(),
            name: "RDP fixture".into(),
            protocol: Protocol::Rdp,
            hostname: "127.0.0.1".into(),
            port,
            username: "fixture-account".into(),
            fingerprint: pin.clone(),
            ..Default::default()
        };
        let (_, commands) = mpsc::unbounded_channel();
        let (events, _) = mpsc::channel(8);
        let fb = Arc::new(Mutex::new(mks::Framebuffer::new(0, 0, String::new())));
        let error = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            guest_session::rdp::run(
                profile,
                Zeroizing::new("fixture-only-value".into()),
                fb,
                commands,
                &events,
            ),
        )
        .await
        .unwrap()
        .unwrap_err();
        let sent_authentication = server.await.unwrap();
        if pin == fingerprint {
            assert!(sent_authentication, "verified server did not reach CredSSP");
        } else {
            assert!(!sent_authentication);
            assert!(error.to_string().contains(&fingerprint));
        }
    }
}
