use super::{Terminal, TerminalCommand};
use crate::guest_profiles::GuestProfile;
use anyhow::{bail, Context};
use mks::client::Event;
use russh::{
    client,
    keys::{HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate},
    ChannelMsg,
};
use std::{sync::Arc, time::Duration};
use tokio::sync::mpsc;
use zeroize::Zeroizing;

pub const KEY_PREFIX: &str = "SSH_HOST_KEY:";
struct Peer {
    expected: String,
}
impl client::Handler for Peer {
    type Error = anyhow::Error;
    async fn check_server_key(
        &mut self,
        key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let fingerprint = key.public_key().fingerprint(HashAlg::Sha256).to_string();
        if self.expected != fingerprint {
            bail!("{KEY_PREFIX}{fingerprint}");
        }
        Ok(true)
    }
}

pub async fn run(
    profile: GuestProfile,
    secret: Zeroizing<String>,
    terminal: Terminal,
    commands: mpsc::Receiver<TerminalCommand>,
    events: &mpsc::Sender<Event>,
) -> anyhow::Result<()> {
    run_with_proxy(profile, secret, terminal, commands, events, None).await
}
pub async fn run_with_proxy(
    profile: GuestProfile,
    secret: Zeroizing<String>,
    terminal: Terminal,
    mut commands: mpsc::Receiver<TerminalCommand>,
    events: &mpsc::Sender<Event>,
    proxy: Option<mks::proxy::ProxyConfig>,
) -> anyhow::Result<()> {
    let config = client::Config {
        keepalive_interval: Some(Duration::from_secs(30)),
        keepalive_max: 3,
        ..Default::default()
    };
    let connect = async {
        let socket = mks::proxy::connect(proxy.as_ref(), &profile.hostname, profile.port).await?;
        let mut session = client::connect_stream(
            Arc::new(config),
            socket,
            Peer {
                expected: profile.fingerprint,
            },
        )
        .await?;
        let authentication = if profile.private_key.is_empty() {
            session
                .authenticate_password(&profile.username, &*secret)
                .await?
        } else {
            let key = russh::keys::load_secret_key(
                &profile.private_key,
                (!secret.is_empty()).then_some(secret.as_str()),
            )?;
            let hash = session.best_supported_rsa_hash().await?.flatten();
            session
                .authenticate_publickey(
                    &profile.username,
                    PrivateKeyWithHashAlg::new(Arc::new(key), hash),
                )
                .await?
        };
        if !authentication.success() {
            bail!("SSH authentication failed; edit the saved account and retry");
        }
        let channel = session.channel_open_session().await?;
        channel
            .request_pty(true, "xterm-256color", 80, 24, 0, 0, &[])
            .await?;
        channel.request_shell(true).await?;
        Ok::<_, anyhow::Error>((session, channel))
    };
    let (_session, mut channel) = tokio::time::timeout(Duration::from_secs(30), connect)
        .await
        .context("SSH connection timed out")??;
    drop(secret);
    events
        .send(Event::Connected {
            width: 80,
            height: 24,
            name: profile.name,
        })
        .await?;
    loop {
        tokio::select! {
            command = commands.recv() => match command {
                Some(TerminalCommand::Data(data)) => { channel.data(data.as_slice()).await?; }
                Some(TerminalCommand::Resize(rows, cols)) => { channel.window_change(cols.into(), rows.into(), 0, 0).await?; }
                None => { channel.close().await?; return Ok(()); }
            },
            message = channel.wait() => match message {
                Some(ChannelMsg::Data { data }) | Some(ChannelMsg::ExtendedData { data, .. }) => {
                    terminal.lock().process(&data);
                    events.send(Event::Update).await?;
                }
                None | Some(ChannelMsg::Close) | Some(ChannelMsg::Eof) | Some(ChannelMsg::ExitStatus { .. }) => return Ok(()),
                _ => {}
            }
        }
    }
}
