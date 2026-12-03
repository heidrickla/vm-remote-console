//! MKS client: connects over WebSocket, decodes server messages into a shared
//! framebuffer, forwards commands to the server, and emits events to the UI.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use crate::consts::{client, enc, server, server_caps as caps, sub_enc};
use crate::decode::{decode_rect_body, Rect};
use crate::frame::{Reader, Writer};
use crate::proxy::{self, ProxyConfig};
use crate::tls::{build_client_config, TlsPolicy, UNVERIFIED_PREFIX};
use futures_util::{SinkExt, StreamExt};
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::Message;
use tokio_tungstenite::{Connector, WebSocketStream};

pub type SharedFramebuffer = Arc<Mutex<crate::decode::Framebuffer>>;
pub const EVENT_CAPACITY: usize = 32;

type WsStream = WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

#[derive(Debug, Clone)]
pub struct ConnectOptions {
    pub tls: TlsPolicy,
    pub proxy: Option<ProxyConfig>,
}

/// One server audio chunk.
#[derive(Debug, Clone)]
pub struct AudioChunk {
    pub length: u32,
    pub sample_rate: u32,
    pub num_channels: u32,
    pub sample_size: u32,
    pub container_size: u32,
    pub audio_timestamp_lo: u32,
    pub audio_timestamp_hi: u32,
    pub flags: u32,
    pub device_id: Option<u8>,
    pub data: Vec<u8>,
}

/// Events from the client to the UI.
#[derive(Debug)]
pub enum Event {
    Connected {
        width: u16,
        height: u16,
        name: String,
    },
    Disconnected {
        reason: String,
    },
    /// The framebuffer changed under its lock.
    Update,
    Bell,
    CutText(String),
    Heartbeat(u16),
    SessionClose(u32),
    Audio(AudioChunk),
    CursorPosition {
        x: i16,
        y: i16,
    },
    ServerCaps {
        caps: u32,
    },
    DesktopSize {
        width: u16,
        height: u16,
    },
}

/// Commands from the UI to the client.
#[derive(Debug)]
pub enum Command {
    KeyVScan {
        vscan: u16,
        down: bool,
    },
    KeyUnicode {
        unicode: u32,
        down: bool,
    },
    Pointer {
        absolute: bool,
        x: i32,
        y: i32,
        buttons: u32,
        wheel_x: i8,
        wheel_y: i8,
    },
    CutText(String),
    RequestResolution {
        width: u32,
        height: u32,
    },
    SendCad,
    SendText(Vec<u32>),
    Disconnect,
}

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("connect failed: {0}")]
    Connect(String),
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error("websocket error: {0}")]
    Ws(#[from] tokio_tungstenite::tungstenite::Error),
}

impl From<crate::frame::ReadError> for ClientError {
    fn from(e: crate::frame::ReadError) -> Self {
        ClientError::Protocol(e.to_string())
    }
}

/// Owns the connection task; drop `shutdown_tx` (or set true) to disconnect.
pub struct Session {
    pub shutdown_tx: watch::Sender<bool>,
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
    }
}

/// Spawn the connection task on the given runtime.
pub fn spawn(
    rt: &tokio::runtime::Runtime,
    url: url::Url,
    policy: TlsPolicy,
    shared_fb: SharedFramebuffer,
    cmd_tx: mpsc::UnboundedSender<Command>,
    cmd_rx: mpsc::UnboundedReceiver<Command>,
    evt_tx: mpsc::Sender<Event>,
) -> Session {
    let _ = cmd_tx;
    spawn_with_options(
        rt,
        url,
        ConnectOptions {
            tls: policy,
            proxy: None,
        },
        shared_fb,
        cmd_rx,
        evt_tx,
    )
}

pub fn spawn_with_options(
    rt: &tokio::runtime::Runtime,
    url: url::Url,
    options: ConnectOptions,
    shared_fb: SharedFramebuffer,
    cmd_rx: mpsc::UnboundedReceiver<Command>,
    evt_tx: mpsc::Sender<Event>,
) -> Session {
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    rt.spawn(async move {
        run_with_options(url, options, shared_fb, cmd_rx, evt_tx, shutdown_rx).await;
    });
    Session { shutdown_tx }
}

pub async fn run(
    url: url::Url,
    policy: TlsPolicy,
    shared_fb: SharedFramebuffer,
    cmd_rx: mpsc::UnboundedReceiver<Command>,
    evt_tx: mpsc::Sender<Event>,
    shutdown: watch::Receiver<bool>,
) {
    run_with_options(
        url,
        ConnectOptions {
            tls: policy,
            proxy: None,
        },
        shared_fb,
        cmd_rx,
        evt_tx,
        shutdown,
    )
    .await;
}

pub async fn run_with_options(
    url: url::Url,
    options: ConnectOptions,
    shared_fb: SharedFramebuffer,
    mut cmd_rx: mpsc::UnboundedReceiver<Command>,
    evt_tx: mpsc::Sender<Event>,
    mut shutdown: watch::Receiver<bool>,
) {
    let result = tokio::select! {
        result = connect_and_run(url, options, shared_fb, &mut cmd_rx, &evt_tx) => result,
        _ = async {
            loop {
                if *shutdown.borrow() || shutdown.changed().await.is_err() { break; }
            }
        } => Ok(()),
    };
    let reason = match result {
        Ok(()) => "closed".to_string(),
        Err(e) => format!("{e}"),
    };
    let _ = evt_tx.send(Event::Disconnected { reason }).await;
}

async fn connect_and_run(
    url: url::Url,
    options: ConnectOptions,
    shared_fb: SharedFramebuffer,
    cmd_rx: &mut mpsc::UnboundedReceiver<Command>,
    evt_tx: &mpsc::Sender<Event>,
) -> Result<(), ClientError> {
    let mut request = url
        .as_str()
        .into_client_request()
        .map_err(|e| ClientError::Connect(e.to_string()))?;
    request.headers_mut().insert(
        "sec-websocket-protocol",
        "binary".parse().expect("static protocol"),
    );

    let host = url
        .host_str()
        .ok_or_else(|| ClientError::Connect("missing destination host".into()))?;
    let port = url
        .port_or_known_default()
        .ok_or_else(|| ClientError::Connect("missing destination port".into()))?;
    let stream = proxy::connect(options.proxy.as_ref(), host, port)
        .await
        .map_err(|e| ClientError::Connect(e.to_string()))?;
    let connector = Some(Connector::Rustls(Arc::new(build_client_config(Some(
        options.tls,
    )))));
    let (ws, response) =
        tokio_tungstenite::client_async_tls_with_config(request, stream, None, connector)
            .await
            .map_err(|e| {
                if let Some(fp) = crate::tls::unverified_thumbprint(&e) {
                    ClientError::Connect(format!("{UNVERIFIED_PREFIX}{fp}"))
                } else {
                    ClientError::Connect(e.to_string())
                }
            })?;
    if response
        .headers()
        .get("sec-websocket-protocol")
        .and_then(|v| v.to_str().ok())
        != Some("binary")
    {
        return Err(ClientError::Protocol(
            "server did not negotiate binary WebMKS".into(),
        ));
    }
    log::info!(
        "websocket connected to {}",
        url.host_str().unwrap_or_default()
    );

    let (sink, stream) = ws.split();
    let mut c = Ctx {
        sink,
        fb: shared_fb,
        events: evt_tx.clone(),
        server_caps: 0,
        fb_w: 0,
        fb_h: 0,
        use_ack: false,
        last_jpeg: Vec::new(),
        swap_raw_red_blue: false,
    };
    let mut sock = Sock {
        stream,
        pending: VecDeque::new(),
    };

    // Peek: a 12-byte RFB header means the classic VNC handshake; otherwise the
    // first message is a direct ServerInit.
    let first = sock.peek_exact(12).await?;
    if first == b"RFB 003.008\n" {
        sock.read_exact(12).await?;
        c.send(&Writer::new().bytes(b"RFB 003.008\n").finish())
            .await?;
        let count = sock.read_exact(1).await?[0] as usize;
        if count == 0 {
            return Err(ClientError::Protocol(
                "server offered no usable security types".into(),
            ));
        }
        let types = sock.read_exact(count).await?.to_vec();
        let chosen = types.iter().copied().find(|t| *t == 1);
        match chosen {
            Some(1) => c.send(&Writer::new().u8(1).finish()).await?,
            _ => {
                return Err(ClientError::Protocol(
                    "server requires an authentication type we do not implement (use a WebMKS ticket URL)"
                        .into(),
                ))
            }
        }
        let res = sock.read_exact(4).await?;
        let mut rr = Reader::new(&res);
        if rr.u32()? != 0 {
            return Err(ClientError::Protocol("security handshake failed".into()));
        }
        c.send(&Writer::new().u8(1).finish()).await?; // ClientInit: shared desktops
    }

    // ServerInit (24 bytes + name).
    let init = sock.read_exact(24).await?;
    let mut r = Reader::new(&init);
    let width = r.u16()?;
    let height = r.u16()?;
    let bpp = r.u8()?;
    let depth = r.u8()?;
    let big_endian = r.u8()?;
    let true_color = r.u8()?;
    r.take(6)?;
    let red_shift = r.u8()?;
    let green_shift = r.u8()?;
    let blue_shift = r.u8()?;
    r.take(3)?;
    if true_color == 0 || big_endian != 0 || bpp != 32 || depth != 24 {
        return Err(ClientError::Protocol(format!(
            "unsupported pixel format (bpp={bpp}, depth={depth}, true_color={true_color}, big_endian={big_endian})"
        )));
    }
    if !matches!(
        (red_shift, green_shift, blue_shift),
        (16, 8, 0) | (0, 8, 16)
    ) {
        return Err(ClientError::Protocol(
            "unsupported pixel channel shifts".into(),
        ));
    }
    c.swap_raw_red_blue = red_shift == 16;
    let name_len = r.u32()?;
    if name_len > 1024 * 1024 {
        return Err(ClientError::Protocol("server name too large".into()));
    }
    let name = String::from_utf8_lossy(&sock.read_exact(name_len as usize).await?).into_owned();
    {
        let mut fb = c.fb.lock().unwrap();
        fb.resize(width, height)
            .map_err(|e| ClientError::Protocol(e.to_string()))?;
        fb.name = name.clone();
    }
    c.fb_w = width;
    c.fb_h = height;
    log::info!("server init: {width}x{height} \"{name}\"");
    let _ = evt_tx
        .send(Event::Connected {
            width,
            height,
            name,
        })
        .await;

    // Negotiate cursor metadata together with the local renderer.
    let encodings = [
        enc::COPY_RECT,
        enc::TIGHT_PNG,
        enc::DESKTOP_SIZE,
        enc::VMW_DEFINE_CURSOR,
        enc::VMW_CURSOR_STATE,
        enc::VMW_CURSOR_POSITION,
        enc::VMW_TYPEMATIC_INFO,
        enc::VMW_LED_STATE,
        enc::VMW_SERVER_CAPS,
        enc::VMW_SERVER_PUSH2,
        enc::VMW_FRAME_STAMP,
    ];
    let mut w = Writer::new()
        .u8(client::CLIENT_ENCODINGS)
        .u8(0)
        .u16(encodings.len() as u16);
    for e in encodings {
        w = w.i32(e);
    }
    c.send(&w.finish()).await?;
    c.request_update(false).await?;

    // Main loop: commands and server messages.
    loop {
        tokio::select! {
            cmd = cmd_rx.recv() => {
                match cmd {
                    Some(Command::Disconnect) | None => {
                        let _ = c.sink.send(Message::Close(None)).await;
                        return Ok(());
                    }
                    Some(cmd) => {
                        c.handle_command(cmd).await?;
                    }
                }
            }
            result = sock.wait_data() => {
                result?;
                c.dispatch_one(&mut sock).await?;
            }
        }
    }
}

fn key_event_msg(vscan: u16, down: bool) -> Vec<u8> {
    Writer::new()
        .u8(client::VMW)
        .u8(client::vmw::KEY_EVENT)
        .u16(8)
        .u16(vscan)
        .u8(down as u8)
        .u8(0)
        .finish()
}

fn unicode_key_msg(cp: u32, down: bool) -> Vec<u8> {
    Writer::new()
        .u8(client::VMW)
        .u8(client::vmw::KEY_EVENT2)
        .u16(10)
        .u32(cp)
        .u8(down as u8)
        .u8(0)
        .finish()
}

fn pointer_msg(absolute: bool, x: i32, y: i32, buttons: u32, wheel_x: i8, wheel_y: i8) -> Vec<u8> {
    Writer::new()
        .u8(client::VMW)
        .u8(client::vmw::POINTER_EVENT2)
        .u16(19)
        .u8(absolute as u8)
        .i32(x)
        .i32(y)
        .i32(buttons as i32)
        .u8(wheel_x as u8)
        .u8(wheel_y as u8)
        .finish()
}

fn update_request_msg(w: u16, h: u16, incremental: bool) -> Vec<u8> {
    Writer::new()
        .u8(client::FB_UPDATE_REQUEST)
        .u8(incremental as u8)
        .i16(0)
        .i16(0)
        .i16(w as i16)
        .i16(h as i16)
        .finish()
}

struct Ctx {
    sink: futures_util::stream::SplitSink<WsStream, Message>,
    fb: SharedFramebuffer,
    events: mpsc::Sender<Event>,
    server_caps: u32,
    fb_w: u16,
    fb_h: u16,
    use_ack: bool,
    last_jpeg: Vec<u8>,
    swap_raw_red_blue: bool,
}

impl Ctx {
    async fn send(&mut self, data: &[u8]) -> Result<(), ClientError> {
        self.sink
            .send(Message::Binary(data.to_vec().into()))
            .await
            .map_err(ClientError::from)
    }

    async fn request_update(&mut self, incremental: bool) -> Result<(), ClientError> {
        self.send(&update_request_msg(self.fb_w, self.fb_h, incremental))
            .await
    }

    async fn handle_command(&mut self, cmd: Command) -> Result<(), ClientError> {
        match cmd {
            Command::Disconnect => Ok(()),
            Command::KeyVScan { vscan, down } => self.send(&key_event_msg(vscan, down)).await,
            Command::KeyUnicode { unicode, down } => {
                self.send(&unicode_key_msg(unicode, down)).await
            }
            Command::SendText(codepoints) => {
                for cp in &codepoints {
                    self.send(&unicode_key_msg(*cp, true)).await?;
                }
                for cp in &codepoints {
                    self.send(&unicode_key_msg(*cp, false)).await?;
                }
                Ok(())
            }
            Command::Pointer {
                absolute,
                x,
                y,
                buttons,
                wheel_x,
                wheel_y,
            } => {
                self.send(&pointer_msg(absolute, x, y, buttons, wheel_x, wheel_y))
                    .await
            }
            Command::CutText(text) => {
                self.send(
                    &Writer::new()
                        .u8(client::CLIENT_CUT_TEXT)
                        .u8(0)
                        .u8(0)
                        .u8(0)
                        .u32(text.len() as u32)
                        .bytes(text.as_bytes())
                        .finish(),
                )
                .await
            }
            Command::RequestResolution { width, height } => {
                if self.server_caps & caps::REQUEST_RESOLUTION != 0 {
                    self.send(
                        &Writer::new()
                            .u8(client::VMW)
                            .u8(5)
                            .u16(8)
                            .u16(width as u16)
                            .u16((height as u16) & !1)
                            .finish(),
                    )
                    .await
                } else {
                    Ok(())
                }
            }
            Command::SendCad => {
                // Ctrl(29) Alt(56) Del(339): down then up, like the reference client.
                for vscan in [29u16, 56, 339] {
                    self.send(&key_event_msg(vscan, true)).await?;
                }
                for vscan in [29u16, 56, 339] {
                    self.send(&key_event_msg(vscan, false)).await?;
                }
                Ok(())
            }
        }
    }

    /// Read one server message from the socket and dispatch it.
    async fn dispatch_one(&mut self, sock: &mut Sock) -> Result<(), ClientError> {
        let ty = sock.read_exact(1).await?[0];
        match ty {
            server::FRAMEBUFFER_UPDATE => self.read_framebuffer_update(sock).await,
            server::SET_COLOR_MAP => {
                let head = sock.read_exact(5).await?;
                let mut r = Reader::new(&head);
                r.take(3)?;
                let count = r.u16()? as usize;
                sock.read_exact(count * 6).await?;
                Ok(())
            }
            server::RING_BELL => {
                let _ = self.events.try_send(Event::Bell);
                Ok(())
            }
            server::SERVER_CUT_TEXT => {
                sock.read_exact(3).await?;
                let b = sock.read_exact(4).await?;
                let len = u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize;
                if len > 1024 * 1024 {
                    return Err(ClientError::Protocol("clipboard message too large".into()));
                }
                let text = sock.read_exact(len).await?;
                let _ = self
                    .events
                    .try_send(Event::CutText(String::from_utf8_lossy(&text).into_owned()));
                Ok(())
            }
            server::VMW => self.read_vmw_message(sock).await,
            other => Err(ClientError::Protocol(format!(
                "illegal server message type {other}"
            ))),
        }
    }

    async fn read_framebuffer_update(&mut self, sock: &mut Sock) -> Result<(), ClientError> {
        let started = std::time::Instant::now();
        let head = sock.read_exact(3).await?;
        let update_id = head[0];
        let rect_count = u16::from_be_bytes([head[1], head[2]]) as usize;
        for _ in 0..rect_count {
            self.read_rect(sock).await?;
        }
        // Acknowledge and ask for the next update.
        if self.use_ack {
            // VMware reuses RFB's padding byte as an update ID. Echo it even
            // for an empty update; the final field is decode time in tenths.
            let decode_time =
                ((started.elapsed().as_millis() + 2) * 10).min(u16::MAX as u128) as u16;
            log::debug!("acknowledge framebuffer update id={update_id} rectangles={rect_count}");
            self.send(
                &Writer::new()
                    .u8(client::VMW)
                    .u8(client::vmw::ACK)
                    .u16(8)
                    .u8(update_id)
                    .u8(0)
                    .u16(decode_time)
                    .finish(),
            )
            .await?;
        } else {
            self.request_update(true).await?;
        }
        let _ = self.events.try_send(Event::Update);
        Ok(())
    }

    async fn read_rect(&mut self, sock: &mut Sock) -> Result<(), ClientError> {
        let head = sock.read_exact(12).await?;
        let mut r = Reader::new(&head);
        let rect = Rect {
            x: r.i16()?,
            y: r.i16()?,
            w: r.i16()?,
            h: r.i16()?,
        };
        let encoding = r.i32()?;

        macro_rules! apply {
            ($body:expr) => {{
                let mut fb = self.fb.lock().unwrap();
                let result =
                    decode_rect_body(&mut fb, rect, encoding, $body, Some(&mut self.last_jpeg));
                drop(fb);
                result.map_err(|e| ClientError::Protocol(e.to_string()))?
            }};
        }

        match encoding {
            enc::TIGHT_PNG => self.read_tight_rect(sock, rect).await,
            enc::RAW => {
                if rect.w < 0 || rect.h < 0 {
                    return Err(ClientError::Protocol("negative rectangle size".into()));
                }
                let n = rect.w as usize * rect.h as usize * 4;
                let mut body = sock.read_exact(n).await?;
                for px in body.as_chunks_mut::<4>().0 {
                    if self.swap_raw_red_blue {
                        px.swap(0, 2);
                    }
                }
                apply!(&body);
                Ok(())
            }
            enc::COPY_RECT => {
                let body = sock.read_exact(4).await?;
                apply!(&body);
                Ok(())
            }
            enc::DESKTOP_SIZE => {
                if let crate::decode::RectKind::DesktopSize(w, h) = apply!(&[]) {
                    {
                        let mut fb = self.fb.lock().unwrap();
                        fb.resize(w, h)
                            .map_err(|e| ClientError::Protocol(e.to_string()))?;
                    }
                    self.fb_w = w;
                    self.fb_h = h;
                    let _ = self.events.try_send(Event::DesktopSize {
                        width: w,
                        height: h,
                    });
                    self.request_update(false).await?;
                }
                Ok(())
            }
            enc::VMW_DEFINE_CURSOR => {
                let mut body = sock.read_exact(2).await?;
                let length = crate::cursor::CursorShape::payload_len(rect, body[0])
                    .map_err(|message| ClientError::Protocol(message.into()))?;
                body.extend(sock.read_exact(length).await?);
                apply!(&body);
                Ok(())
            }
            enc::VMW_CURSOR_STATE => {
                let body = sock.read_exact(2).await?;
                apply!(&body);
                Ok(())
            }
            enc::VMW_CURSOR_POSITION => {
                apply!(&[]);
                let _ = self.events.try_send(Event::CursorPosition {
                    x: rect.x,
                    y: rect.y,
                });
                Ok(())
            }
            enc::VMW_TYPEMATIC_INFO => {
                let _ = sock.read_exact(10).await?;
                Ok(())
            }
            enc::VMW_LED_STATE => {
                let _ = sock.read_exact(4).await?;
                Ok(())
            }
            enc::VMW_FRAME_STAMP => {
                let _ = sock.read_exact(8).await?;
                Ok(())
            }
            other => Err(ClientError::Protocol(format!(
                "unsupported rect encoding {other}"
            ))),
        }
    }

    async fn read_tight_rect(&mut self, sock: &mut Sock, rect: Rect) -> Result<(), ClientError> {
        let body = read_tight_payload(sock).await?;
        let mut fb = self.fb.lock().unwrap();
        decode_rect_body(
            &mut fb,
            rect,
            enc::TIGHT_PNG,
            &body,
            Some(&mut self.last_jpeg),
        )
        .map_err(|e| ClientError::Protocol(e.to_string()))?;
        Ok(())
    }

    async fn set_server_caps(&mut self, value: u32, unified: bool) -> Result<(), ClientError> {
        self.server_caps = value;
        self.use_ack = value & caps::UPDATE_ACK != 0;
        log::info!(
            "MKS capabilities: update_ack={} heartbeat={}",
            self.use_ack,
            value & caps::HEARTBEAT != 0
        );
        if value & caps::CLIENT_CAPS != 0 {
            let client_caps = if value & caps::HEARTBEAT != 0 {
                crate::consts::client_caps::HEARTBEAT
            } else {
                0
            };
            let message = if unified {
                Writer::new()
                    .u8(client::VMW)
                    .u8(client::vmw::UNIFIED_CAPS)
                    .u16(16)
                    .u32(2)
                    .u32(0)
                    .u32(client_caps)
            } else {
                Writer::new()
                    .u8(client::VMW)
                    .u8(client::vmw::CLIENT_CAPS)
                    .u16(8)
                    .u32(client_caps)
            };
            self.send(&message.finish()).await?;
        }
        if unified {
            self.send(
                &Writer::new()
                    .u8(client::VMW)
                    .u8(client::vmw::UNIFIED_CAPS)
                    .u16(16)
                    .u32(4)
                    .u32(0)
                    .u32(0)
                    .finish(),
            )
            .await?;
        }
        let _ = self.events.send(Event::ServerCaps { caps: value }).await;
        Ok(())
    }

    async fn read_vmw_message(&mut self, sock: &mut Sock) -> Result<(), ClientError> {
        let head = sock.read_exact(3).await?;
        let subtype = head[0];
        let len = u16::from_be_bytes([head[1], head[2]]) as usize;
        if len < 4 {
            return Err(ClientError::Protocol("short VMware message header".into()));
        }
        let payload_len = len - 4;
        match subtype {
            server::vmw::SERVER_CAPS => {
                let data = sock.read_exact(payload_len).await?;
                let mut r = Reader::new(&data);
                self.set_server_caps(r.u32()?, false).await?;
            }
            server::vmw::HEARTBEAT => {
                let data = sock.read_exact(payload_len).await?;
                let mut r = Reader::new(&data);
                let _ = self.events.try_send(Event::Heartbeat(r.u16()?));
            }
            server::vmw::SESSION_CLOSE => {
                let data = sock.read_exact(payload_len).await?;
                let mut r = Reader::new(&data);
                let reason = r.u32()?;
                let _ = self.events.try_send(Event::SessionClose(reason));
                return Err(ClientError::Protocol(format!(
                    "server ended session ({reason})"
                )));
            }
            server::vmw::AUDIO | server::vmw::AUDIO_DATA_MULTI => {
                let multi = subtype == server::vmw::AUDIO_DATA_MULTI;
                let data = sock.read_exact(if multi { 33 } else { 32 }).await?;
                let mut r = Reader::new(&data);
                let length = r.u32()?;
                if length > 1024 * 1024 {
                    return Err(ClientError::Protocol("audio chunk too large".into()));
                }
                let sample_rate = r.u32()?;
                let num_channels = r.u32()?;
                let sample_size = r.u32()?;
                let container_size = r.u32()?;
                let audio_timestamp_lo = r.u32()?;
                let audio_timestamp_hi = r.u32()?;
                let flags = r.u32()?;
                let device_id = if multi { Some(r.u8()?) } else { None };
                let body = sock.read_exact(length as usize).await?;
                let _ = self.events.try_send(Event::Audio(AudioChunk {
                    length,
                    sample_rate,
                    num_channels,
                    sample_size,
                    container_size,
                    audio_timestamp_lo,
                    audio_timestamp_hi,
                    flags,
                    device_id,
                    data: body,
                }));
            }
            server::vmw::UNIFIED_CAPS => {
                let data = sock.read_exact(payload_len).await?;
                let mut r = Reader::new(&data);
                let a = r.u32()?;
                let _b = r.u32()?;
                let caps = r.u32()?;
                if a == 1 {
                    self.set_server_caps(caps, true).await?;
                }
            }
            _ => {
                sock.read_exact(payload_len).await?;
            }
        }
        Ok(())
    }
}

async fn read_tight_payload(sock: &mut Sock) -> Result<Vec<u8>, ClientError> {
    let sub = sock.read_exact(1).await?[0];
    let mut encoded = vec![sub];
    let kind = sub & sub_enc::MASK;
    if kind == sub_enc::FILL {
        encoded.extend(sock.read_exact(3).await?);
        return Ok(encoded);
    }
    if kind != sub_enc::PNG && kind != sub_enc::JPEG && kind != sub_enc::DIFF_JPEG {
        return Err(ClientError::Protocol(format!(
            "unsupported tight subencoding {kind:#x}"
        )));
    }
    // Varint length: 1-3 bytes, high-bit continuation.
    let b0 = sock.read_exact(1).await?[0];
    encoded.push(b0);
    let mut len = (b0 & 0x7f) as usize;
    if b0 & 0x80 != 0 {
        let b1 = sock.read_exact(1).await?[0];
        encoded.push(b1);
        len += ((b1 & 0x7f) as usize) << 7;
        if b1 & 0x80 != 0 {
            let b2 = sock.read_exact(1).await?[0];
            encoded.push(b2);
            len += (b2 as usize) << 14;
        }
    }
    if len == 0 {
        return Err(ClientError::Protocol("tight rect with zero length".into()));
    }
    encoded.extend(sock.read_exact(len).await?);
    Ok(encoded)
}

/// Buffered socket reader stitching WebSocket messages into a continuous stream.
struct Sock {
    stream: futures_util::stream::SplitStream<WsStream>,
    pending: VecDeque<u8>,
}

impl Sock {
    /// Await until at least one byte is buffered.
    async fn wait_data(&mut self) -> Result<(), ClientError> {
        self.fill_to(1).await
    }

    async fn fill_to(&mut self, n: usize) -> Result<(), ClientError> {
        if n > crate::decode::MAX_FRAMEBUFFER_BYTES {
            return Err(ClientError::Protocol("message exceeds size limit".into()));
        }
        while self.pending.len() < n {
            match self.stream.next().await {
                Some(Ok(Message::Binary(b))) => {
                    if self.pending.len().saturating_add(b.len())
                        > crate::decode::MAX_FRAMEBUFFER_BYTES
                    {
                        return Err(ClientError::Protocol(
                            "receive buffer exceeds size limit".into(),
                        ));
                    }
                    self.pending.extend(b);
                }
                Some(Ok(Message::Text(_))) => continue,
                Some(Ok(Message::Ping(_))) | Some(Ok(Message::Pong(_))) => continue,
                Some(Ok(Message::Close(f))) => {
                    log::warn!(
                        "server closed MKS websocket: code={:?}, buffered_bytes={}",
                        f.as_ref().map(|frame| u16::from(frame.code)),
                        self.pending.len()
                    );
                    return Err(ClientError::Connect(format!(
                        "server closed the connection{}",
                        f.map(|f| if f.reason.is_empty() {
                            format!(" (code {})", u16::from(f.code))
                        } else {
                            format!(" (code {}: {})", u16::from(f.code), f.reason)
                        })
                        .unwrap_or_default()
                    )));
                }
                Some(Ok(Message::Frame(_))) => continue,
                Some(Err(e)) => return Err(ClientError::Ws(e)),
                None => return Err(ClientError::Connect("connection ended".into())),
            }
        }
        Ok(())
    }

    async fn read_exact(&mut self, n: usize) -> Result<Vec<u8>, ClientError> {
        self.fill_to(n).await?;
        Ok(self.pending.drain(..n).collect())
    }

    /// Read n bytes but leave them queued.
    async fn peek_exact(&mut self, n: usize) -> Result<Vec<u8>, ClientError> {
        self.fill_to(n).await?;
        Ok(self.pending.iter().take(n).copied().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio_tungstenite::tungstenite::handshake::server::{
        Callback, ErrorResponse, Request, Response,
    };
    struct BinaryHandshake;
    impl Callback for BinaryHandshake {
        fn on_request(
            self,
            request: &Request,
            mut response: Response,
        ) -> Result<Response, ErrorResponse> {
            assert_eq!(
                request
                    .headers()
                    .get("sec-websocket-protocol")
                    .and_then(|v| v.to_str().ok()),
                Some("binary")
            );
            response
                .headers_mut()
                .insert("sec-websocket-protocol", "binary".parse().unwrap());
            Ok(response)
        }
    }
    async fn accept_binary(tcp: tokio::net::TcpStream) -> WebSocketStream<tokio::net::TcpStream> {
        tokio_tungstenite::accept_hdr_async(tcp, BinaryHandshake)
            .await
            .unwrap()
    }
    #[tokio::test]
    async fn server_without_binary_negotiation_is_rejected_before_mks_traffic() {
        timeout(Duration::from_secs(10), async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = url::Url::parse(&format!(
                "ws://{}/ticket/fixture",
                listener.local_addr().unwrap()
            ))
            .unwrap();
            let server = tokio::spawn(async move {
                let (tcp, _) = listener.accept().await.unwrap();
                let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
                let message = timeout(Duration::from_secs(2), ws.next()).await.unwrap();
                assert!(!matches!(message, Some(Ok(Message::Binary(_)))));
            });
            let (_, mut cmd_rx) = mpsc::unbounded_channel();
            let (events, _) = mpsc::channel(EVENT_CAPACITY);
            let result = timeout(
                Duration::from_secs(2),
                connect_and_run(
                    url,
                    ConnectOptions {
                        tls: TlsPolicy::System,
                        proxy: None,
                    },
                    Arc::new(Mutex::new(crate::Framebuffer::new(0, 0, String::new()))),
                    &mut cmd_rx,
                    &events,
                ),
            )
            .await
            .unwrap();
            assert!(result.is_err());
            server.await.unwrap();
        })
        .await
        .expect("complete transport test must finish");
    }
    use std::time::Duration;
    use tokio::time::timeout;

    fn init() -> Vec<u8> {
        Writer::new()
            .u16(2)
            .u16(1)
            .bytes(&[32, 24, 0, 1])
            .u16(255)
            .u16(255)
            .u16(255)
            .bytes(&[16, 8, 0, 0, 0, 0])
            .u32(4)
            .bytes(b"test")
            .finish()
    }

    fn update(w: i16, h: i16, encoding: i32, body: &[u8]) -> Vec<u8> {
        Writer::new()
            .bytes(&[0, 0])
            .u16(1)
            .i16(0)
            .i16(0)
            .i16(w)
            .i16(h)
            .i32(encoding)
            .bytes(body)
            .finish()
    }

    #[tokio::test]
    async fn framebuffer_ack_echoes_each_update_id_including_idle_updates() {
        for unified in [false, true] {
            for flags in [
                caps::UPDATE_ACK | caps::CLIENT_CAPS | caps::HEARTBEAT,
                caps::CLIENT_CAPS,
                0,
            ] {
                check_framebuffer_flow(unified, flags).await;
            }
        }
    }

    async fn check_framebuffer_flow(unified: bool, flags: u32) {
        timeout(Duration::from_secs(10), async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = url::Url::parse(&format!(
                "ws://{}/ticket/fixture",
                listener.local_addr().unwrap()
            ))
            .unwrap();
            let server = tokio::spawn(async move {
                let (tcp, _) = listener.accept().await.unwrap();
                let mut ws = accept_binary(tcp).await;
                ws.send(Message::Binary(init().into())).await.unwrap();
                let encodings = ws.next().await.unwrap().unwrap().into_data();
                assert!(encodings
                    .windows(4)
                    .any(|bytes| bytes == enc::VMW_SERVER_CAPS.to_be_bytes()));
                assert!(encodings
                    .windows(4)
                    .any(|bytes| bytes == 1464686203i32.to_be_bytes()));
                for supported_cursor in [enc::VMW_DEFINE_CURSOR, enc::VMW_CURSOR_STATE, enc::VMW_CURSOR_POSITION] {
                    assert!(encodings.windows(4).any(|bytes| bytes == supported_cursor.to_be_bytes()), "cursor shape, visibility and position must be negotiated together");
                }
                ws.next().await.unwrap().unwrap();
                let announcement = if unified {
                    Writer::new().bytes(&[127, 10, 0, 16]).u32(1).u32(0).u32(flags)
                } else {
                    Writer::new().bytes(&[127, 0, 0, 8]).u32(flags)
                };
                ws.send(Message::Binary(announcement.finish().into())).await.unwrap();
                if flags & caps::CLIENT_CAPS != 0 {
                    let heartbeat = u8::from(flags & caps::HEARTBEAT != 0);
                    let expected = if unified {
                        vec![127, 17, 0, 16, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, heartbeat, 0]
                    } else {
                        vec![127, 3, 0, 8, 0, 0, heartbeat, 0]
                    };
                    assert_eq!(ws.next().await.unwrap().unwrap(), Message::Binary(expected.into()));
                }
                if unified {
                    assert_eq!(ws.next().await.unwrap().unwrap(), Message::Binary(vec![127, 17, 0, 16, 0, 0, 0, 4, 0, 0, 0, 0, 0, 0, 0, 0].into()));
                }
                for id in [1, 127, 255, 0] {
                    // Empty updates are valid on a static guest screen.
                    ws.send(Message::Binary(vec![0, id, 0, 0].into()))
                        .await
                        .unwrap();
                    let response = timeout(Duration::from_secs(2), ws.next())
                        .await
                        .unwrap()
                        .unwrap()
                        .unwrap();
                    let Message::Binary(bytes) = response else {
                        panic!("missing ACK: {response:?}")
                    };
                    if flags & caps::UPDATE_ACK != 0 {
                        assert_eq!(&bytes[..6], &[127, 4, 0, 8, id, 0], "ACK must echo update ID");
                        assert!(u16::from_be_bytes([bytes[6], bytes[7]]) >= 20, "ACK reports decode time plus two milliseconds in tenths, not frame count");
                    } else {
                        assert_eq!(&bytes[..], &[3, 1, 0, 0, 0, 0, 0, 2, 0, 1], "classic pull mode must remain available");
                    }
                    ws.send(Message::Ping(vec![id].into())).await.unwrap();
                    assert_eq!(
                        timeout(Duration::from_secs(2), ws.next())
                            .await
                            .unwrap()
                            .unwrap()
                            .unwrap(),
                        Message::Pong(vec![id].into())
                    );
                }
                ws.close(None).await.unwrap();
            });
            let (_commands, cmd_rx) = mpsc::unbounded_channel();
            let (events, mut event_rx) = mpsc::channel(EVENT_CAPACITY);
            let (_stop, stop_rx) = watch::channel(false);
            let client = tokio::spawn(run(
                url,
                TlsPolicy::System,
                Arc::new(Mutex::new(crate::Framebuffer::new(0, 0, String::new()))),
                cmd_rx,
                events,
                stop_rx,
            ));
            while !matches!(
                event_rx.recv().await,
                Some(Event::Disconnected { .. }) | None
            ) {}
            client.await.unwrap();
            server.await.unwrap();
        })
        .await
        .expect("ACK and idle control-frame exchange must complete");
    }

    #[tokio::test]
    async fn fragmented_handshake_tight_resize_and_multi_audio_stay_aligned() {
        timeout(Duration::from_secs(10), async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = url::Url::parse(&format!(
                "ws://{}/ticket/test",
                listener.local_addr().unwrap()
            ))
            .unwrap();
            let (done_tx, done_rx) = tokio::sync::oneshot::channel();
            let server = tokio::spawn(async move {
                let (tcp, _) = listener.accept().await.unwrap();
                let mut ws = accept_binary(tcp).await;
                for part in init().chunks(2) {
                    ws.send(Message::Binary(part.to_vec().into()))
                        .await
                        .unwrap();
                    tokio::task::yield_now().await;
                }
                ws.next().await.unwrap().unwrap();
                ws.next().await.unwrap().unwrap();
                let mut messages = update(2, 1, enc::RAW, &[0, 0, 255, 0, 0, 255, 0, 0]);
                messages.extend(update(1, 1, enc::DESKTOP_SIZE, &[]));
                messages.extend(update(1, 1, enc::TIGHT_PNG, &[sub_enc::FILL, 10, 20, 30]));
                messages.extend(update(
                    2,
                    1,
                    enc::VMW_DEFINE_CURSOR,
                    &[1, 0, 10, 20, 30, 255, 40, 50, 60, 0],
                ));
                messages.extend(update(0, 0, enc::VMW_CURSOR_STATE, &[0, 1]));
                messages.extend(update(0, 0, enc::VMW_CURSOR_POSITION, &[]));
                messages.extend(
                    Writer::new()
                        .u8(server::VMW)
                        .u8(server::vmw::AUDIO_DATA_MULTI)
                        .u16(36)
                        .u32(2)
                        .u32(48000)
                        .u32(1)
                        .u32(16)
                        .u32(16)
                        .u32(0)
                        .u32(0)
                        .u32(0)
                        .u8(9)
                        .bytes(&[0x11, 0x22])
                        .u8(server::RING_BELL)
                        .finish(),
                );
                for part in messages.chunks(5) {
                    ws.send(Message::Binary(part.to_vec().into()))
                        .await
                        .unwrap();
                }
                let _ = done_rx.await;
            });
            let fb = Arc::new(Mutex::new(crate::Framebuffer::new(0, 0, String::new())));
            let (_cmd_tx, cmd_rx) = mpsc::unbounded_channel();
            let (evt_tx, mut evt_rx) = mpsc::channel(EVENT_CAPACITY);
            let (stop_tx, stop_rx) = watch::channel(false);
            let client = tokio::spawn(run(
                url,
                TlsPolicy::System,
                Arc::clone(&fb),
                cmd_rx,
                evt_tx,
                stop_rx,
            ));
            timeout(Duration::from_secs(5), async {
                let mut audio_seen = false;
                loop {
                    match evt_rx.recv().await.unwrap() {
                        Event::Connected {
                            name,
                            width,
                            height,
                        } => {
                            assert_eq!((name.as_str(), width, height), ("test", 2, 1));
                        }
                        Event::Audio(chunk) => {
                            assert_eq!(chunk.device_id, Some(9));
                            assert_eq!(chunk.data, vec![0x11, 0x22]);
                            audio_seen = true;
                        }
                        Event::Bell => {
                            assert!(audio_seen);
                            break;
                        }
                        Event::Disconnected { reason } => panic!("unexpected disconnect: {reason}"),
                        _ => {}
                    }
                }
            })
            .await
            .expect("fragmented messages must not stall");
            {
                let f = fb.lock().unwrap();
                assert_eq!((f.width, f.height), (1, 1));
                assert_eq!(f.pixels, vec![10, 20, 30, 255]);
                assert!(f.cursor.visible);
                assert_eq!(f.cursor.position, Some((0, 0)));
                assert_eq!(
                    f.cursor.shape.as_ref().unwrap().rgba,
                    [30, 20, 10, 255, 60, 50, 40, 0]
                );
            }
            stop_tx.send(true).unwrap();
            timeout(Duration::from_secs(1), client)
                .await
                .unwrap()
                .unwrap();
            let _ = done_tx.send(());
            server.await.unwrap();
        })
        .await
        .expect("complete transport test must finish");
    }

    #[tokio::test]
    async fn session_shutdown_cancels_incomplete_handshake() {
        timeout(Duration::from_secs(10), async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url =
                url::Url::parse(&format!("ws://{}/", listener.local_addr().unwrap())).unwrap();
            let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
            let server = tokio::spawn(async move {
                let (tcp, _) = listener.accept().await.unwrap();
                let mut ws = accept_binary(tcp).await;
                ws.send(Message::Binary(vec![0].into())).await.unwrap();
                let _ = ready_tx.send(());
                while ws.next().await.is_some() {}
            });
            let (_cmd_tx, cmd_rx) = mpsc::unbounded_channel();
            let (evt_tx, mut evt_rx) = mpsc::channel(EVENT_CAPACITY);
            let (stop_tx, stop_rx) = watch::channel(false);
            let client = tokio::spawn(run(
                url,
                TlsPolicy::System,
                Arc::new(Mutex::new(crate::Framebuffer::new(0, 0, String::new()))),
                cmd_rx,
                evt_tx,
                stop_rx,
            ));
            ready_rx.await.unwrap();
            drop(stop_tx);
            timeout(Duration::from_secs(1), client)
                .await
                .unwrap()
                .unwrap();
            assert!(matches!(
                evt_rx.recv().await,
                Some(Event::Disconnected { .. })
            ));
            timeout(Duration::from_secs(1), server)
                .await
                .unwrap()
                .unwrap();
        })
        .await
        .expect("complete transport test must finish");
    }
}
