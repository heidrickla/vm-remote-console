//! Console tab state: one MKS session per open VM console.

use std::sync::{Arc, Mutex};
use std::time::Instant;

use mks::client::{Command, Event, Session, SharedFramebuffer};
use mks::tls::UNVERIFIED_PREFIX;
use tokio::sync::mpsc;

#[derive(Debug, Clone, PartialEq)]
pub enum ConsoleState {
    WaitingTicket,
    Connecting,
    Connected,
    Failed(String),
    Closed(String),
}

impl ConsoleState {
    pub fn label(&self) -> &'static str {
        match self {
            ConsoleState::WaitingTicket => "connecting",
            ConsoleState::Connecting => "connecting",
            ConsoleState::Connected => "connected",
            ConsoleState::Failed(_) => "failed",
            ConsoleState::Closed(_) => "closed",
        }
    }

    pub fn detail(&self) -> Option<&str> {
        match self {
            ConsoleState::Failed(e) | ConsoleState::Closed(e) => Some(e),
            _ => None,
        }
    }
}

pub struct ConsoleTab {
    pub vm: String,
    pub vm_name: String,
    pub host: String,
    pub state: ConsoleState,
    pub fb: SharedFramebuffer,
    pub texture: Option<egui::TextureHandle>,
    pub texture_revision: Option<u64>,
    pub texture_swap: bool,
    pub cursor: mks::cursor::CursorState,
    pub cursor_texture: Option<egui::TextureHandle>,
    pub cursor_texture_revision: Option<u64>,
    pub pressed_keys: std::collections::BTreeSet<u16>,
    pub rdp_alt_graph: bool,
    pub cmd_tx: mpsc::UnboundedSender<Command>,
    pub evt_rx: mpsc::Receiver<Event>,
    pub session: Option<Session>,
    pub guest_profile: Option<crate::guest_profiles::GuestProfile>,
    pub terminal: Option<crate::guest_session::GuestChannels>,
    pub guest_identity_prompt: Option<String>,
    pub guest_secret: Option<zeroize::Zeroizing<String>>,
    /// Set when a connection failed with an unverified-certificate error.
    pub cert_prompt: Option<String>,
    /// Pending ticket URL for a retry after certificate acceptance.
    pub pending_url: Option<String>,
    /// Whether the console canvas has keyboard focus (input sent to the VM).
    pub grabbed: bool,
    pub pointer_buttons: u32,
    pub pointer_position: (i32, i32),
    pub updates: u64,
    pub fps: f32,
    pub server_caps: u32,
    pub display: crate::display::DisplayState,
    pub quality: crate::quality::Monitor,
    connection_proxy: Option<mks::proxy::ProxyConfig>,
    last_update: Option<Instant>,
    frames_since_rate: u32,
    rate_window: Instant,
}

impl ConsoleTab {
    pub fn display_name(&self) -> &str {
        self.guest_profile
            .as_ref()
            .filter(|p| p.scope == crate::guest_profiles::ProfileScope::Standalone)
            .map_or(&self.vm_name, |p| &p.name)
    }
    pub fn tab_title(&self) -> String {
        match self.guest_profile.as_ref() {
            None => self.display_name().into(),
            Some(profile) if profile.scope == crate::guest_profiles::ProfileScope::Standalone => {
                format!("{} · {}", self.display_name(), profile.protocol.label())
            }
            Some(profile) => format!(
                "{} · {} ({})",
                self.display_name(),
                profile.protocol.label(),
                profile.name
            ),
        }
    }
    pub fn new(vm: String, vm_name: String, host: String) -> Self {
        let (cmd_tx, _cmd_rx) = mpsc::unbounded_channel();
        let (_evt_tx, evt_rx) = mpsc::channel(mks::client::EVENT_CAPACITY);
        Self {
            vm,
            vm_name,
            host,
            state: ConsoleState::WaitingTicket,
            fb: Arc::new(Mutex::new(mks::Framebuffer::new(0, 0, String::new()))),
            texture: None,
            texture_revision: None,
            texture_swap: false,
            cursor: Default::default(),
            cursor_texture: None,
            cursor_texture_revision: None,
            pressed_keys: Default::default(),
            rdp_alt_graph: false,
            cmd_tx,
            evt_rx,
            session: None,
            guest_profile: None,
            terminal: None,
            guest_identity_prompt: None,
            guest_secret: None,
            cert_prompt: None,
            pending_url: None,
            grabbed: false,
            pointer_buttons: 0,
            pointer_position: (0, 0),
            updates: 0,
            fps: 0.0,
            server_caps: 0,
            display: crate::display::DisplayState::default(),
            quality: crate::quality::Monitor::default(),
            connection_proxy: None,
            last_update: None,
            frames_since_rate: 0,
            rate_window: Instant::now(),
        }
    }

    /// Start the MKS connection task for `url` with `policy`, routing protocol
    /// commands through this tab and events through its receiver.
    pub fn start_session(
        &mut self,
        rt: &tokio::runtime::Runtime,
        url: url::Url,
        policy: mks::TlsPolicy,
    ) {
        self.start_session_with_options(
            rt,
            url,
            mks::ConnectOptions {
                tls: policy,
                proxy: None,
            },
        );
    }
    pub fn restart_pinned_session(
        &mut self,
        rt: &tokio::runtime::Runtime,
        url: url::Url,
        thumbprint: String,
    ) {
        self.start_session_with_options(
            rt,
            url,
            mks::ConnectOptions {
                tls: mks::TlsPolicy::AcceptThumbprint(thumbprint),
                proxy: self.connection_proxy.clone(),
            },
        );
    }
    pub fn start_session_with_options(
        &mut self,
        rt: &tokio::runtime::Runtime,
        url: url::Url,
        options: mks::ConnectOptions,
    ) {
        self.prepare_session();
        self.connection_proxy = options.proxy.clone();
        if let (Some(host), Some(port)) = (url.host_str(), url.port_or_known_default()) {
            self.quality
                .set_target(host.into(), port, options.proxy.clone());
        }
        self.pending_url = Some(url.to_string());
        let (evt_tx, evt_rx) = mpsc::channel(mks::client::EVENT_CAPACITY);
        self.evt_rx = evt_rx;
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        self.cmd_tx = cmd_tx.clone();
        self.session = Some(mks::spawn_with_options(
            rt,
            url,
            options,
            Arc::clone(&self.fb),
            cmd_rx,
            evt_tx,
        ));
        self.state = ConsoleState::Connecting;
        self.cert_prompt = None;
    }

    pub fn start_guest(
        &mut self,
        rt: &tokio::runtime::Runtime,
        profile: crate::guest_profiles::GuestProfile,
        secret: zeroize::Zeroizing<String>,
        proxy: Option<mks::proxy::ProxyConfig>,
    ) {
        self.prepare_session();
        self.quality
            .set_target(profile.hostname.clone(), profile.port, proxy.clone());
        let (events, receiver) = mpsc::channel(mks::client::EVENT_CAPACITY);
        self.evt_rx = receiver;
        let (commands, receiver) = mpsc::unbounded_channel();
        self.cmd_tx = commands;
        let (terminal_commands, terminal_receiver) = mpsc::channel(128);
        let terminal = crate::guest_session::terminal();
        self.guest_secret = Some(secret.clone());
        self.session = Some(crate::guest_session::spawn(
            rt,
            profile.clone(),
            secret,
            crate::guest_session::TransportIo {
                proxy,
                fb: Arc::clone(&self.fb),
                commands: receiver,
                events,
                terminal_commands: terminal_receiver,
                terminal: Arc::clone(&terminal),
            },
        ));
        self.terminal = (profile.protocol == crate::guest_profiles::Protocol::Ssh).then_some(
            crate::guest_session::GuestChannels {
                commands: terminal_commands,
                terminal,
            },
        );
        self.guest_profile = Some(profile);
        self.state = ConsoleState::Connecting;
    }

    pub fn is_vm_console(&self) -> bool {
        self.guest_profile.is_none()
    }

    pub fn disconnect(&mut self) {
        self.quality.reset();
        self.release_input();
        if let Some(session) = &self.session {
            let _ = session.shutdown_tx.send(true);
        }
        self.session = None;
        self.state = ConsoleState::Closed("disconnected".to_string());
        self.evt_rx.close();
        while self.evt_rx.try_recv().is_ok() {}
        self.cert_prompt = None;
        self.pending_url = None;
        self.grabbed = false;
        self.texture = None;
        self.cursor = Default::default();
        self.cursor_texture = None;
        self.cursor_texture_revision = None;
        self.pressed_keys.clear();
        self.guest_identity_prompt = None;
        self.guest_secret = None;
    }
    fn prepare_session(&mut self) {
        self.disconnect();
        self.server_caps = 0;
        self.display = crate::display::DisplayState::default();
        // A canceled producer may still own its old buffer until its task exits.
        self.fb = Arc::new(Mutex::new(mks::Framebuffer::new(0, 0, String::new())));
    }

    /// Drain pending protocol events; returns true if the framebuffer changed.
    pub fn pump_events(&mut self, mut audio: Option<&mut crate::audio::AudioSink>) -> bool {
        let mut dirty = false;
        for _ in 0..mks::client::EVENT_CAPACITY {
            let Ok(event) = self.evt_rx.try_recv() else {
                break;
            };
            match event {
                Event::Connected { .. } => {
                    self.guest_secret = None;
                    dirty = true;
                    self.state = ConsoleState::Connected;
                    self.pending_url = None;
                }
                Event::Update => {
                    dirty = true;
                    self.updates += 1;
                    self.frames_since_rate += 1;
                    self.last_update = Some(Instant::now());
                    if self.rate_window.elapsed().as_secs_f32() >= 1.0 {
                        self.fps = self.frames_since_rate as f32
                            / self.rate_window.elapsed().as_secs_f32();
                        self.frames_since_rate = 0;
                        self.rate_window = Instant::now();
                    }
                }
                Event::Disconnected { reason } => {
                    self.quality.reset();
                    dirty = true;
                    self.release_input();
                    self.session = None;
                    self.grabbed = false;
                    if self.guest_profile.is_some() {
                        self.guest_identity_prompt = reason
                            .split_once(crate::guest_session::ssh::KEY_PREFIX)
                            .map(|(_, tail)| tail.trim().to_owned())
                            .or_else(|| {
                                reason.split_once(UNVERIFIED_PREFIX).map(|(_, tail)| {
                                    tail.chars().take_while(char::is_ascii_hexdigit).collect()
                                })
                            });
                        self.state = ConsoleState::Closed(reason);
                        if self.guest_identity_prompt.is_none() {
                            self.guest_secret = None;
                        }
                    } else if let Some((_, tail)) = reason.split_once(UNVERIFIED_PREFIX) {
                        let fp: String = tail.chars().take_while(char::is_ascii_hexdigit).collect();
                        self.cert_prompt = Some(fp);
                        self.state = ConsoleState::Failed("certificate not verified".to_string());
                    } else {
                        self.state = ConsoleState::Closed(reason);
                    }
                }
                Event::DesktopSize { .. } => dirty = true,
                Event::Audio(chunk) => {
                    if let Some(sink) = audio.as_deref_mut() {
                        sink.play(&chunk);
                    }
                }
                Event::ServerCaps { caps } => self.server_caps = caps,
                Event::Bell
                | Event::CutText(_)
                | Event::Heartbeat(_)
                | Event::SessionClose(_)
                | Event::CursorPosition { .. } => {}
            }
        }
        dirty
    }

    pub fn send_cad(&self) {
        for code in mks::consts::key_vscan_cad() {
            let _ = self.cmd_tx.send(Command::KeyVScan {
                vscan: code,
                down: true,
            });
        }
        for code in mks::consts::key_vscan_cad() {
            let _ = self.cmd_tx.send(Command::KeyVScan {
                vscan: code,
                down: false,
            });
        }
    }

    pub fn release_input(&mut self) {
        self.rdp_alt_graph = false;
        for vscan in std::mem::take(&mut self.pressed_keys) {
            let _ = self.cmd_tx.send(Command::KeyVScan { vscan, down: false });
        }
        if self.grabbed || self.pointer_buttons != 0 {
            let _ = self.cmd_tx.send(Command::Pointer {
                absolute: true,
                x: self.pointer_position.0,
                y: self.pointer_position.1,
                buttons: 0,
                wheel_x: 0,
                wheel_y: 0,
            });
        }
        self.pointer_buttons = 0;
        self.grabbed = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn input_release_and_remote_close_reset_the_same_session_state() {
        let mut tab = ConsoleTab::new("vm".into(), "VM".into(), "host".into());
        let (commands, mut output) = mpsc::unbounded_channel();
        tab.cmd_tx = commands;
        tab.pointer_position = (87, 32);
        tab.pointer_buttons = 2;
        tab.pressed_keys.insert(29);
        tab.release_input();
        assert!(matches!(
            output.try_recv().unwrap(),
            Command::KeyVScan {
                vscan: 29,
                down: false
            }
        ));
        assert!(matches!(
            output.try_recv().unwrap(),
            Command::Pointer {
                absolute: true,
                x: 87,
                y: 32,
                buttons: 0,
                ..
            }
        ));
        assert_eq!(tab.pointer_buttons, 0);
        assert!(tab.pressed_keys.is_empty());
        assert!(!tab.grabbed);
        let (events, rx) = mpsc::channel(mks::client::EVENT_CAPACITY);
        tab.evt_rx = rx;
        tab.pointer_buttons = 1;
        tab.grabbed = true;
        events
            .try_send(Event::Disconnected {
                reason: "fixture close".into(),
            })
            .unwrap();
        tab.pump_events(None);
        assert_eq!(tab.pointer_buttons, 0);
        assert!(!tab.grabbed);
        tab.prepare_session();
        assert_eq!(tab.pointer_buttons, 0);
    }
    #[test]
    fn reconnect_uses_a_fresh_canvas_and_old_producers_cannot_change_it() {
        let mut tab = ConsoleTab::new("vm".into(), "VM".into(), "host".into());
        tab.fb.lock().unwrap().resize(2, 1).unwrap();
        let old = Arc::clone(&tab.fb);
        old.lock().unwrap().pixels.fill(255);
        tab.prepare_session();
        assert!(
            !Arc::ptr_eq(&old, &tab.fb),
            "sessions must not share framebuffer storage"
        );
        tab.fb.lock().unwrap().resize(2, 1).unwrap();
        old.lock().unwrap().pixels.fill(128);
        assert!(tab
            .fb
            .lock()
            .unwrap()
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .all(|p| *p == [0, 0, 0, 255]));
    }
    #[test]
    fn disconnect_closes_old_events_and_clears_old_ticket_state() {
        let mut tab = ConsoleTab::new("vm".into(), "VM".into(), "host".into());
        let (tx, rx) = mpsc::channel(mks::client::EVENT_CAPACITY);
        tab.evt_rx = rx;
        tx.try_send(Event::Update).unwrap();
        tab.pending_url = Some("wss://fixture.test/old".into());
        tab.cert_prompt = Some("fixture".into());
        tab.disconnect();
        assert!(tx.try_send(Event::Update).is_err());
        assert!(!tab.pump_events(None));
        assert!(matches!(tab.state, ConsoleState::Closed(_)));
        assert!(tab.pending_url.is_none());
        assert!(tab.cert_prompt.is_none());
    }
    #[test]
    fn protocol_event_queue_is_bounded_and_non_frame_events_are_not_dirty() {
        let mut tab = ConsoleTab::new("vm".into(), "VM".into(), "host".into());
        let (tx, rx) = mpsc::channel(mks::client::EVENT_CAPACITY);
        tab.evt_rx = rx;
        for _ in 0..mks::client::EVENT_CAPACITY {
            tx.try_send(Event::Heartbeat(0)).unwrap();
        }
        assert!(tx.try_send(Event::Update).is_err());
        assert!(!tab.pump_events(None));
        assert!(tab.evt_rx.is_empty());
    }
}
