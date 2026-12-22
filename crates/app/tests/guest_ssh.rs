use russh::{
    server::{self, Msg, Server as _, Session},
    Channel, ChannelId,
};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use tokio::sync::mpsc;
use vm_remote_console::{
    guest_profiles::{GuestProfile, Protocol},
    guest_session::{self, TerminalCommand},
};
use zeroize::Zeroizing;

#[derive(Clone)]
struct Server {
    auth: Arc<AtomicUsize>,
    public_key: Option<russh::keys::PublicKey>,
}
impl server::Server for Server {
    type Handler = Self;
    fn new_client(&mut self, _: Option<std::net::SocketAddr>) -> Self {
        self.clone()
    }
}
impl server::Handler for Server {
    type Error = russh::Error;
    async fn auth_publickey(
        &mut self,
        user: &str,
        key: server::VerifiedPublicKey<'_>,
    ) -> Result<server::Auth, Self::Error> {
        self.auth.fetch_add(1, Ordering::SeqCst);
        Ok(
            if user == "fixture-user" && self.public_key.as_ref() == Some(key.public_key) {
                server::Auth::Accept
            } else {
                server::Auth::reject()
            },
        )
    }
    async fn auth_password(
        &mut self,
        user: &str,
        password: &str,
    ) -> Result<server::Auth, Self::Error> {
        self.auth.fetch_add(1, Ordering::SeqCst);
        Ok(
            if user == "fixture-user" && password == "fixture-only-value" {
                server::Auth::Accept
            } else {
                server::Auth::reject()
            },
        )
    }
    async fn channel_open_session(
        &mut self,
        _: Channel<Msg>,
        reply: server::ChannelOpenHandle,
        _: &mut Session,
    ) -> Result<(), Self::Error> {
        reply.accept().await;
        Ok(())
    }
    async fn pty_request(
        &mut self,
        channel: ChannelId,
        _: &str,
        _: u32,
        _: u32,
        _: u32,
        _: u32,
        _: &[(russh::Pty, u32)],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(channel)?;
        Ok(())
    }
    async fn shell_request(
        &mut self,
        channel: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(channel)?;
        session.data(channel, b"\x1b[32mNative SSH ready\x1b[0m\r\n".as_slice())?;
        Ok(())
    }
    async fn data(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.data(channel, data.to_vec())?;
        Ok(())
    }
    async fn window_change_request(
        &mut self,
        channel: ChannelId,
        cols: u32,
        rows: u32,
        _: u32,
        _: u32,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.data(channel, format!("\r\nsize {cols}x{rows}\r\n").into_bytes())?;
        Ok(())
    }
}

#[tokio::test]
async fn native_ssh_verifies_identity_before_authentication_and_runs_an_interactive_terminal() {
    exercise(false, russh::kex::MLKEM768X25519_SHA256).await;
}

#[tokio::test]
async fn native_ssh_decrypts_a_private_key_before_verified_public_key_authentication() {
    exercise(true, russh::kex::CURVE25519).await;
}

#[test]
fn ssh_offers_the_hybrid_first() {
    assert_eq!(
        russh::Preferred::default().kex[0],
        russh::kex::MLKEM768X25519_SHA256
    );
}

/// Runs the session against a server with only the key exchange `kex`.
async fn exercise(encrypted_key: bool, kex: russh::kex::Name) {
    let key =
        russh::keys::PrivateKey::random(&mut rand::rng(), russh::keys::Algorithm::Ed25519).unwrap();
    let fingerprint = key
        .public_key()
        .fingerprint(russh::keys::HashAlg::Sha256)
        .to_string();
    let auth = Arc::new(AtomicUsize::new(0));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let temporary = tempfile::tempdir().unwrap();
    let client_key =
        russh::keys::PrivateKey::random(&mut rand::rng(), russh::keys::Algorithm::Ed25519).unwrap();
    let key_path = temporary.path().join("fixture-key");
    if encrypted_key {
        client_key
            .encrypt(&mut rand::rng(), "fixture-only-value")
            .unwrap()
            .write_openssh_file(&key_path, russh::keys::ssh_key::LineEnding::LF)
            .unwrap();
    }
    let mut server = Server {
        auth: auth.clone(),
        public_key: encrypted_key.then(|| client_key.public_key().clone()),
    };
    let config = Arc::new(server::Config {
        keys: vec![key],
        auth_rejection_time: std::time::Duration::ZERO,
        auth_rejection_time_initial: Some(std::time::Duration::ZERO),
        preferred: russh::Preferred {
            kex: vec![kex].into(),
            ..Default::default()
        },
        ..Default::default()
    });
    let task = tokio::spawn(async move {
        server.run_on_socket(config, &listener).await.unwrap();
    });
    let profile = GuestProfile {
        id: 1,
        connection: "fixture-vcenter".into(),
        vm: "vm-1".into(),
        name: "Fixture SSH".into(),
        protocol: Protocol::Ssh,
        hostname: "127.0.0.1".into(),
        port,
        username: "fixture-user".into(),
        private_key: if encrypted_key {
            key_path.to_str().unwrap().into()
        } else {
            String::new()
        },
        ..Default::default()
    };
    let (events, mut receiver) = mpsc::channel(16);
    let (_, commands) = mpsc::channel(8);
    let terminal = guest_session::terminal();
    let failure = guest_session::ssh::run(
        profile.clone(),
        Zeroizing::new("fixture-only-value".into()),
        terminal.clone(),
        commands,
        &events,
    )
    .await
    .unwrap_err();
    assert!(failure.to_string().contains(&fingerprint));
    assert_eq!(
        auth.load(Ordering::SeqCst),
        0,
        "unverified server received authentication"
    );
    let mut bad_key = profile.clone();
    bad_key.fingerprint = "SHA256:wrong-identity".into();
    let (_, commands) = mpsc::channel(8);
    assert!(guest_session::ssh::run(
        bad_key,
        Zeroizing::new("fixture-only-value".into()),
        terminal.clone(),
        commands,
        &events
    )
    .await
    .is_err());
    assert_eq!(
        auth.load(Ordering::SeqCst),
        0,
        "changed server received authentication"
    );
    let mut trusted = profile;
    trusted.fingerprint = fingerprint;
    let (input, commands) = mpsc::channel(8);
    let driver_terminal = terminal.clone();
    let driver = tokio::spawn(async move {
        guest_session::ssh::run(
            trusted,
            Zeroizing::new("fixture-only-value".into()),
            driver_terminal,
            commands,
            &events,
        )
        .await
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !matches!(
            receiver.recv().await,
            Some(mks::client::Event::Connected { .. })
        ) {}
        input
            .send(TerminalCommand::Data(b"interactive input".to_vec()))
            .await
            .unwrap();
        input.send(TerminalCommand::Resize(40, 120)).await.unwrap();
        while !terminal.lock().screen().contents().contains("size 120x40") {
            receiver.recv().await.unwrap();
        }
    })
    .await
    .unwrap();
    let text = terminal.lock().screen().contents();
    assert!(text.contains("Native SSH ready") && text.contains("interactive input"));
    assert_eq!(auth.load(Ordering::SeqCst), 1);
    drop(input);
    driver.await.unwrap().unwrap();
    task.abort();
}
