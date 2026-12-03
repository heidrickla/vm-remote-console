//! Renders the README screenshots headless from the local fixtures, with no window or display:
//! `cargo run -p vm-remote-console --example screenshots -- docs/screenshots [rdp-fixture-executable]`.
//! The RDP captures need the executable built from tools/rdp-fixture.
use egui_kittest::{kittest::Queryable, Harness};
use std::{
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};
use vm_remote_console::{
    config,
    console::ConsoleState,
    guest_profiles::{GuestProfile, ProfileScope, Protocol},
    ui,
};
use zeroize::Zeroizing;
#[path = "support/fixture.rs"]
pub mod fixture;

const SIZE: [f32; 2] = [1280.0, 860.0];
const LINUX: &str = "vm-demo-linux";
const WINDOWS: &str = "vm-demo-windows";

struct Shot {
    app: ui::App,
}
impl eframe::App for Shot {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        self.app.ui(ui, frame);
    }
}

type Shots<'a> = Harness<'a, Shot>;

/// Steps in real time, since the fixture and network actors run on their own threads.
fn wait_for(h: &mut Shots, what: &str, done: impl Fn(&ui::App) -> bool) {
    let start = Instant::now();
    while !done(&h.state().app) {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "timed out: {what}; status: {}",
            h.state().app.status
        );
        h.step();
        std::thread::sleep(Duration::from_millis(20));
    }
    settle(h);
}
fn settle(h: &mut Shots) {
    for _ in 0..20 {
        h.step();
        std::thread::sleep(Duration::from_millis(10));
    }
}
fn save(h: &mut Shots, dir: &Path, name: &str) {
    settle(h);
    let image = h.render().expect("render");
    let path = dir.join(name);
    if name.ends_with(".jpg") {
        let rgb = image::DynamicImage::ImageRgba8(image).into_rgb8();
        let file = std::fs::File::create(&path).expect("create screenshot");
        image::codecs::jpeg::JpegEncoder::new_with_quality(file, 88)
            .encode_image(&rgb)
            .expect("encode JPEG");
    } else {
        image.save(&path).expect("save PNG");
    }
    println!("{}", path.display());
}
fn tab(app: &ui::App, vm: &str) -> Option<usize> {
    app.tabs.iter().position(|t| t.vm == vm)
}
fn connected(app: &ui::App, vm: &str) -> bool {
    tab(app, vm).is_some_and(|i| {
        let console = &app.tabs[i].console;
        console.state == ConsoleState::Connected && console.fb.lock().expect("fb").width > 0
    })
}
/// Right-clicks the inventory row of a VM; its console tab carries the same name further right.
fn context_menu(h: &mut Shots, label: &str) {
    let sidebar = h.state().app.config.sidebar_width;
    h.query_all_by_label_contains(label)
        .find(|node| node.rect().max.x <= sidebar)
        .unwrap_or_else(|| panic!("no {label} row"))
        .click_secondary();
    settle(h);
}
fn click(h: &mut Shots, label: &str) {
    h.get_by_label(label).click();
    settle(h);
}

/// A loopback SSH server that accepts any password and prints a shell prompt.
#[derive(Clone)]
struct SshGuest;
impl russh::server::Server for SshGuest {
    type Handler = Self;
    fn new_client(&mut self, _: Option<std::net::SocketAddr>) -> Self {
        Self
    }
}
impl russh::server::Handler for SshGuest {
    type Error = russh::Error;
    async fn auth_password(
        &mut self,
        _: &str,
        _: &str,
    ) -> Result<russh::server::Auth, Self::Error> {
        Ok(russh::server::Auth::Accept)
    }
    async fn channel_open_session(
        &mut self,
        _: russh::Channel<russh::server::Msg>,
        reply: russh::server::ChannelOpenHandle,
        _: &mut russh::server::Session,
    ) -> Result<(), Self::Error> {
        reply.accept().await;
        Ok(())
    }
    async fn shell_request(
        &mut self,
        channel: russh::ChannelId,
        session: &mut russh::server::Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(channel)?;
        session.data(
            channel,
            "Welcome to the SSH demo guest\r\n\r\n\
             demo@ssh-guest:~$ uname -sr\r\nLinux 6.8.0-demo\r\n\
             demo@ssh-guest:~$ uptime -p\r\nup 3 days, 4 hours\r\n\
             demo@ssh-guest:~$ "
                .as_bytes()
                .to_vec(),
        )?;
        Ok(())
    }
}
/// Starts the SSH guest and returns its port and host-key fingerprint.
fn start_ssh(rt: &tokio::runtime::Runtime) -> Result<(u16, String), Box<dyn std::error::Error>> {
    use russh::{keys::ssh_key::private::Ed25519Keypair, server::Server as _};
    let key = russh::keys::PrivateKey::from(Ed25519Keypair::from_seed(&[7; 32]));
    let fingerprint = key
        .public_key()
        .fingerprint(russh::keys::HashAlg::Sha256)
        .to_string();
    let config = Arc::new(russh::server::Config {
        keys: vec![key],
        ..Default::default()
    });
    let socket = rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))?;
    let port = socket.local_addr()?.port();
    rt.spawn(async move { SshGuest.run_on_socket(config, &socket).await });
    Ok((port, fingerprint))
}
/// The RDP fixture prints its port and certificate fingerprint, then serves until killed.
struct RdpFixture(Child);
impl Drop for RdpFixture {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn start_rdp(executable: &str) -> Result<(RdpFixture, u16, String), Box<dyn std::error::Error>> {
    let mut child = RdpFixture(
        Command::new(executable)
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()?,
    );
    let mut output = BufReader::new(child.0.stdout.take().ok_or("fixture stdout")?);
    let mut metadata = String::new();
    output.read_line(&mut metadata)?;
    std::thread::spawn(move || std::io::copy(&mut output, &mut std::io::sink()));
    let (port, fingerprint) = metadata.trim().split_once(' ').ok_or("fixture metadata")?;
    Ok((child, port.parse()?, fingerprint.into()))
}
fn standalone(
    id: u64,
    name: &str,
    protocol: Protocol,
    port: u16,
    fingerprint: String,
) -> GuestProfile {
    GuestProfile {
        scope: ProfileScope::Standalone,
        id,
        name: name.into(),
        protocol,
        hostname: "127.0.0.1".into(),
        port,
        username: "demo".into(),
        fingerprint,
        remember_password: false,
        ..Default::default()
    }
}
fn guest_tab(app: &ui::App, name: &str) -> Option<usize> {
    app.tabs.iter().position(|t| {
        t.console
            .guest_profile
            .as_ref()
            .is_some_and(|p| p.name == name)
            && t.console.state == ConsoleState::Connected
    })
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = PathBuf::from(std::env::args().nth(1).unwrap_or("docs/screenshots".into()));
    std::fs::create_dir_all(&dir)?;
    let fixture = fixture::Fixture::start()?;
    let host = fixture.host.clone();
    let mut config = config::Config {
        remember_passwords: false,
        audio_enabled: false,
        theme: Some(config::ThemeMode::Dark),
        pinned_certificates: vec![config::CertificatePin {
            host: host.clone(),
            thumbprint: fixture.pin.clone(),
        }],
        ..Default::default()
    };
    let group = config.create_group(&host, "Development")?;
    config.move_vm_to_group(&host, LINUX, Some(group))?;
    let config_dir = tempfile::tempdir()?;
    let mut app = ui::App::from_config(config, Some(config_dir.path().join("config.toml")));
    app.connect_host = host.clone();
    app.connect_username = "demo".into();
    app.connect_password = "demo".into();
    app.login();

    let mut h = Harness::builder()
        .with_size(SIZE)
        .with_theme(egui::Theme::Dark)
        .with_accessibility_check(false)
        // The fallback fonts eframe adds for a window, for symbols the bundled font lacks.
        .with_context_setup(|ctx| {
            ctx.add_font_provider(std::sync::Arc::new(
                egui_system_font_provider::SystemFontProvider::new(),
            ))
        })
        .wgpu()
        .build_eframe(|_| Shot { app });
    h.set_render_cursor(false);

    wait_for(&mut h, "inventory", |app| {
        app.vms.values().any(|vms| !vms.is_empty())
    });
    let app = &mut h.state_mut().app;
    app.select_vm(host.clone(), WINDOWS.into(), "Demo Windows".into());
    app.select_vm(host.clone(), LINUX.into(), "Demo Linux".into());
    wait_for(&mut h, "consoles", |app| {
        connected(app, LINUX) && connected(app, WINDOWS)
    });
    save(&mut h, &dir, "console-linux.jpg");

    // The exported framebuffer, as Save screenshot writes it.
    {
        let app = &h.state().app;
        let fb = app.tabs[tab(app, LINUX).unwrap()]
            .console
            .fb
            .lock()
            .expect("fb");
        image::save_buffer(
            dir.join("guest-export.png"),
            &fb.pixels,
            fb.width as u32,
            fb.height as u32,
            image::ColorType::Rgba8,
        )?;
    }

    h.state_mut().app.active_tab = tab(&h.state().app, WINDOWS);
    settle(&mut h);
    save(&mut h, &dir, "console-windows.jpg");
    h.state_mut().app.active_tab = tab(&h.state().app, LINUX);
    settle(&mut h);

    context_menu(&mut h, "Demo Linux");
    save(&mut h, &dir, "vm-actions-current.png");
    h.key_press(egui::Key::Escape);
    settle(&mut h);

    h.state_mut().app.open_settings(&host, LINUX, "Demo Linux");
    wait_for(&mut h, "VM settings", |app| {
        app.settings
            .as_ref()
            .is_some_and(|s| s.draft.is_some() && !s.loading)
    });
    save(&mut h, &dir, "vm-settings-hardware.jpg");
    click(&mut h, "Hard disk 1");
    save(&mut h, &dir, "disk-settings.jpg");
    click(&mut h, "Options");
    save(&mut h, &dir, "vm-settings-options.jpg");
    h.state_mut().app.settings = None;

    h.state_mut().app.inventory_search = "demo lin".into();
    save(&mut h, &dir, "inventory-search.jpg");
    h.state_mut().app.inventory_search.clear();

    h.state_mut().app.config.show_sidebar = false;
    save(&mut h, &dir, "inventory-collapsed.jpg");
    h.state_mut().app.config.show_sidebar = true;

    h.state_mut().app.show_preferences = true;
    save(&mut h, &dir, "preferences.jpg");
    h.state_mut().app.show_preferences = false;
    h.state_mut().app.preferences = None;
    settle(&mut h);

    click(&mut h, "View");
    h.get_by_label("Theme").hover();
    save(&mut h, &dir, "system-theme.jpg");
    h.key_press(egui::Key::Escape);
    settle(&mut h);

    wait_for(&mut h, "quality samples", |app| {
        let console = &app.tabs[tab(app, LINUX).unwrap()].console;
        console.quality.snapshot(Instant::now()).rating
            != vm_remote_console::quality::Rating::Measuring
    });
    h.hover_at(egui::pos2(SIZE[0] - 18.0, SIZE[1] - 10.0));
    save(&mut h, &dir, "connection-quality.jpg");

    let console = h.state().app.tabs[tab(&h.state().app, LINUX).unwrap()]
        .console
        .fb
        .clone();
    let revision = console.lock().expect("fb").revision;
    let centre = egui::pos2(SIZE[0] * 0.6, SIZE[1] * 0.5);
    h.hover_at(centre);
    h.event(egui::Event::PointerButton {
        pos: centre,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: egui::Modifiers::NONE,
    });
    h.event(egui::Event::PointerButton {
        pos: centre,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: egui::Modifiers::NONE,
    });
    settle(&mut h);
    h.key_press(egui::Key::A);
    wait_for(&mut h, "guest input echo", |_| {
        console.lock().expect("fb").revision != revision
    });
    save(&mut h, &dir, "console-input.jpg");

    h.state_mut().app.set_fullscreen(true);
    settle(&mut h);
    h.hover_at(egui::pos2(SIZE[0] / 2.0, 4.0));
    save(&mut h, &dir, "fullscreen.jpg");
    h.state_mut().app.set_fullscreen(false);
    settle(&mut h);

    // Native guest sessions on standalone servers, beside the VM consoles.
    let guests = tokio::runtime::Runtime::new()?;
    let (ssh_port, ssh_fingerprint) = start_ssh(&guests)?;
    let ssh = standalone(1, "SSH demo", Protocol::Ssh, ssh_port, ssh_fingerprint);
    let rdp = match std::env::args().nth(2) {
        Some(executable) => {
            let (fixture, port, fingerprint) = start_rdp(&executable)?;
            Some((
                fixture,
                standalone(2, "RDP demo", Protocol::Rdp, port, fingerprint),
            ))
        }
        None => None,
    };
    let app = &mut h.state_mut().app;
    for profile in std::iter::once(&ssh).chain(rdp.iter().map(|(_, p)| p)) {
        app.config.guest_profiles.push(profile.clone());
    }
    if let Some((_, profile)) = &rdp {
        app.connect_guest(
            profile.clone(),
            Zeroizing::new("demo".into()),
            profile.name.clone(),
        );
    }
    app.connect_guest(ssh.clone(), Zeroizing::new("demo".into()), ssh.name.clone());
    wait_for(&mut h, "SSH guest", |app| {
        guest_tab(app, "SSH demo").is_some()
    });
    save(&mut h, &dir, "native-ssh.jpg");
    if rdp.is_some() {
        wait_for(&mut h, "RDP guest", |app| {
            guest_tab(app, "RDP demo").is_some()
        });
        h.state_mut().app.active_tab = guest_tab(&h.state().app, "RDP demo");
        save(&mut h, &dir, "standalone-connections.jpg");
    }
    Ok(())
}
