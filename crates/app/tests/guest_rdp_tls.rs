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
    use tokio_rustls::rustls::{
        crypto::aws_lc_rs, pki_types::PrivatePkcs8KeyDer, version, NamedGroup, ServerConfig,
    };
    let rcgen::CertifiedKey { cert, signing_key } =
        rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let certificate = cert.der().clone();
    let fingerprint = mks::tls::thumbprint_of(std::slice::from_ref(&certificate)).unwrap();
    // A current host, one with only X25519, and an older one with only TLS 1.2 and P-256.
    let current = (NamedGroup::X25519MLKEM768, &version::TLS13);
    let config = |(group, version)| {
        let mut provider = aws_lc_rs::default_provider();
        if group != NamedGroup::X25519MLKEM768 {
            provider.kx_groups.retain(|g| g.name() == group);
        }
        ServerConfig::builder_with_provider(Arc::new(provider))
            .with_protocol_versions(&[version])
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![certificate.clone()],
                PrivatePkcs8KeyDer::from(signing_key.serialize_der()).into(),
            )
            .unwrap()
    };
    for (pin, host) in [
        ("".to_owned(), current),
        ("00".repeat(32), current),
        (fingerprint.clone(), current),
        (fingerprint.clone(), (NamedGroup::X25519, &version::TLS13)),
        (
            fingerprint.clone(),
            (NamedGroup::secp256r1, &version::TLS12),
        ),
    ] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config(host)));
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
                return None;
            };
            let mut bytes = [0; 4096];
            let sent = matches!(tls.read(&mut bytes).await, Ok(n) if n > 0);
            let group = tls.get_ref().1.negotiated_key_exchange_group();
            sent.then(|| group.unwrap().name())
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
        let authenticated_over = server.await.unwrap();
        if pin == fingerprint {
            assert_eq!(
                authenticated_over,
                Some(host.0),
                "verified server did not reach CredSSP"
            );
        } else {
            assert_eq!(authenticated_over, None);
            assert!(error.to_string().contains(&fingerprint));
        }
    }
}

#[tokio::test]
async fn rdp_refuses_standard_security_downgrade_before_sending_credentials() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut header = [0; 4];
        socket.read_exact(&mut header).await.unwrap();
        let size = usize::from(u16::from_be_bytes([header[2], header[3]]));
        assert!((4..4096).contains(&size));
        let mut request = vec![0; size - 4];
        socket.read_exact(&mut request).await.unwrap();
        assert!(!String::from_utf8_lossy(&request).contains("fixture-account"));
        // The new IronRDP release supports Standard RDP Security on opt-in transports.
        // Our network client must still reject the server's plaintext selection.
        let response = ironrdp_core::encode_vec(&ironrdp_pdu::x224::X224(
            ironrdp_pdu::nego::ConnectionConfirm::Response {
                flags: ironrdp_pdu::nego::ResponseFlags::empty(),
                protocol: ironrdp_pdu::nego::SecurityProtocol::empty(),
            },
        ))
        .unwrap();
        socket.write_all(&response).await.unwrap();
        let mut next = [0; 1];
        match tokio::time::timeout(std::time::Duration::from_secs(5), socket.read(&mut next)).await
        {
            Ok(Ok(0)) => (),
            Ok(Err(error)) if error.kind() == std::io::ErrorKind::ConnectionReset => (),
            other => panic!("unexpected traffic or stalled connection after downgrade: {other:?}"),
        }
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
        ..Default::default()
    };
    let (_, commands) = mpsc::unbounded_channel();
    let (events, _) = mpsc::channel(8);
    let fb = Arc::new(Mutex::new(mks::Framebuffer::new(0, 0, String::new())));
    let result = tokio::time::timeout(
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
    .expect("client must promptly reject downgrade");
    assert!(result.is_err());
    server.await.unwrap();
}
