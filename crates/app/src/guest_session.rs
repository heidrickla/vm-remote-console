//! Native guest transports behind the same tab lifetime and display boundary.
pub mod rdp;
pub mod ssh;
use crate::guest_profiles::{GuestProfile, Protocol};
use mks::client::{Command, Event, Session, SharedFramebuffer};
use std::sync::Arc;
use tokio::sync::{mpsc, watch};
use zeroize::Zeroizing;

pub type Terminal = Arc<parking_lot::Mutex<vt100::Parser>>;
pub struct GuestChannels {
    pub commands: mpsc::Sender<TerminalCommand>,
    pub terminal: Terminal,
}
pub enum TerminalCommand {
    Data(Vec<u8>),
    Resize(u16, u16),
}

pub struct TransportIo {
    pub proxy: Option<mks::proxy::ProxyConfig>,
    pub fb: SharedFramebuffer,
    pub commands: mpsc::UnboundedReceiver<Command>,
    pub events: mpsc::Sender<Event>,
    pub terminal_commands: mpsc::Receiver<TerminalCommand>,
    pub terminal: Terminal,
}

pub fn spawn(
    rt: &tokio::runtime::Runtime,
    profile: GuestProfile,
    secret: Zeroizing<String>,
    io: TransportIo,
) -> Session {
    let TransportIo {
        fb,
        commands,
        events,
        terminal_commands,
        terminal,
        proxy,
    } = io;
    let (shutdown_tx, mut shutdown) = watch::channel(false);
    rt.spawn(async move {
        let run = async {
            match profile.protocol {
                Protocol::Ssh => {
                    ssh::run_with_proxy(
                        profile,
                        secret,
                        terminal,
                        terminal_commands,
                        &events,
                        proxy,
                    )
                    .await
                }
                Protocol::Rdp => {
                    rdp::run_with_proxy(profile, secret, fb, commands, &events, proxy).await
                }
                Protocol::Console => anyhow::bail!("Guest transport requires SSH or RDP"),
            }
        };
        let result = tokio::select! { result = run => result, _ = shutdown.changed() => Ok(()) };
        // Errors contain protocol diagnostics only; neither credentials nor whole PDUs are logged.
        let reason = match result {
            Ok(()) => "disconnected".into(),
            Err(e) => e.to_string(),
        };
        let _ = events.send(Event::Disconnected { reason }).await;
    });
    Session { shutdown_tx }
}

pub fn terminal() -> Terminal {
    Arc::new(parking_lot::Mutex::new(vt100::Parser::new(
        std::num::NonZeroU16::new(24).unwrap(),
        std::num::NonZeroU16::new(80).unwrap(),
        5000,
    )))
}
