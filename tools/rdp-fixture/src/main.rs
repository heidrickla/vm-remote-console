//! RDP wire interoperability server using the application's reviewed crypto sources.
use ironrdp_server::{
    BitmapUpdate, DesktopSize, DisplayContext, DisplayUpdate, KeyboardEvent, MouseEvent,
    PixelFormat, RdpServer, RdpServerDisplay, RdpServerDisplayUpdates, RdpServerInputHandler,
    ServerResult,
};
use std::sync::Arc;
use tokio::sync::mpsc;

struct Display {
    updates: Arc<tokio::sync::Mutex<mpsc::Receiver<DisplayUpdate>>>,
    _sender: mpsc::Sender<DisplayUpdate>,
    size: DesktopSize,
}
struct Updates(Arc<tokio::sync::Mutex<mpsc::Receiver<DisplayUpdate>>>);
#[async_trait::async_trait]
impl RdpServerDisplayUpdates for Updates {
    async fn next_update(&mut self) -> ServerResult<Option<DisplayUpdate>> {
        Ok(self.0.lock().await.recv().await)
    }
}
#[async_trait::async_trait]
impl RdpServerDisplay for Display {
    async fn size(&mut self) -> DesktopSize {
        self.size
    }
    async fn updates(
        &mut self,
        _: DisplayContext,
    ) -> ServerResult<Box<dyn RdpServerDisplayUpdates>> {
        Ok(Box::new(Updates(Arc::clone(&self.updates))))
    }
    fn request_layout(&mut self, layout: ironrdp_displaycontrol::pdu::DisplayControlMonitorLayout) {
        if let Some(monitor) = layout.monitors().first() {
            let (width, height) = monitor.dimensions();
            self.size = DesktopSize {
                width: width as u16,
                height: height as u16,
            };
            let _ = self._sender.try_send(DisplayUpdate::Resize(self.size));
            let _ = self
                ._sender
                .try_send(bitmap(self.size.width, self.size.height));
            println!("resize");
        }
    }
}
struct Input;
impl RdpServerInputHandler for Input {
    fn keyboard(&mut self, _: KeyboardEvent) {
        println!("keyboard");
    }
    fn mouse(&mut self, _: MouseEvent) {
        println!("mouse");
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    use sha2::Digest;
    use tokio_rustls::rustls::{pki_types::PrivatePkcs8KeyDer, ServerConfig};
    let rcgen::CertifiedKey { cert, signing_key } =
        rcgen::generate_simple_self_signed(vec!["localhost".into()])?;
    let certificate = cert.der().clone();
    let fingerprint: String = sha2::Sha256::digest(certificate.as_ref())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let config = ServerConfig::builder_with_provider(Arc::new(
        tokio_rustls::rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_no_client_auth()
    .with_single_cert(
        vec![certificate],
        PrivatePkcs8KeyDer::from(signing_key.serialize_der()).into(),
    )?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    println!("{} {fingerprint}", addr.port());
    let (sender, updates) = mpsc::channel(8);
    sender.send(bitmap(320, 240)).await?;
    let builder = RdpServer::builder().with_addr(addr);
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let nla = std::env::args().any(|arg| arg == "--nla");
    let builder = if nla {
        builder.with_hybrid(acceptor, signing_key.public_key_raw().to_vec())
    } else {
        builder.with_tls(acceptor)
    };
    let mut server = builder
        .with_input_handler(Input)
        .with_display_handler(Display {
            updates: Arc::new(tokio::sync::Mutex::new(updates)),
            _sender: sender,
            size: DesktopSize {
                width: 320,
                height: 240,
            },
        })
        .build();
    if nla {
        server.set_credentials(Some(ironrdp_server::Credentials {
            username: "fixture-account".into(),
            password: "fixture-only-value".into(),
            domain: None,
        }));
    }
    let (stream, _) = listener.accept().await?;
    server.run_connection(stream).await?;
    Ok(())
}

fn bitmap(width: u16, height: u16) -> DisplayUpdate {
    use font8x8::UnicodeFonts;
    let mut data: Vec<_> = [12, 34, 56, 255]
        .into_iter()
        .cycle()
        .take(usize::from(width) * usize::from(height) * 4)
        .collect();
    for (line, text) in [
        "Native RDP session",
        "Encrypted display and input",
        "Local protocol fixture",
    ]
    .iter()
    .enumerate()
    {
        for (col, character) in text.chars().enumerate() {
            if let Some(glyph) = font8x8::BASIC_FONTS.get(character) {
                for (y, bits) in glyph.iter().enumerate() {
                    for x in 0..8 {
                        if bits & (1 << x) != 0 {
                            let px = 18 + col * 8 + x;
                            let py = 24 + line * 28 + y;
                            if px < usize::from(width) && py < usize::from(height) {
                                let p = (py * usize::from(width) + px) * 4;
                                data[p..p + 4].copy_from_slice(&[230, 238, 245, 255]);
                            }
                        }
                    }
                }
            }
        }
    }
    DisplayUpdate::Bitmap(BitmapUpdate {
        x: 0,
        y: 0,
        width: width.try_into().unwrap(),
        height: height.try_into().unwrap(),
        format: PixelFormat::RgbA32,
        data: data.into(),
        stride: (usize::from(width) * 4).try_into().unwrap(),
    })
}
