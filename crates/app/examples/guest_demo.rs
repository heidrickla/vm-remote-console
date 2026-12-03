#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]
//! Native guest transport preview with an isolated config and a loopback RDP server.
use std::{
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
};
use vm_remote_console::{
    config::Config,
    guest_profiles::{GuestProfile, ProfileScope, Protocol},
    rendering,
    ui::App,
};
use zeroize::Zeroizing;

struct Preview {
    app: App,
    _fixture: Fixture,
    _config: tempfile::TempDir,
}
struct Fixture {
    server: Child,
    output: Option<std::thread::JoinHandle<()>>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.server.kill();
        let _ = self.server.wait();
        if let Some(reader) = self.output.take() {
            let _ = reader.join();
        }
    }
}
impl eframe::App for Preview {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        self.app.ui(ui, frame);
    }
    fn on_exit(&mut self) {
        self.app.on_exit();
    }
    fn raw_input_hook(&mut self, ctx: &egui::Context, input: &mut egui::RawInput) {
        self.app.raw_input_hook(ctx, input);
    }
}
fn main() -> anyhow::Result<()> {
    let arguments: Vec<_> = std::env::args().skip(1).collect();
    let fixture = arguments.first().ok_or_else(|| {
        anyhow::anyhow!(
            "Usage: guest_demo <rdp-fixture-executable> [SSH host user key-path fingerprint]"
        )
    })?;
    let mut launch = Command::new(fixture);
    launch.stdout(Stdio::piped()).stderr(Stdio::inherit());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        launch.creation_flags(0x08000000);
    }
    let mut fixture = Fixture {
        server: launch.spawn()?,
        output: None,
    };
    let mut metadata = String::new();
    let mut output = BufReader::new(fixture.server.stdout.take().unwrap());
    output.read_line(&mut metadata)?;
    fixture.output = Some(std::thread::spawn(move || {
        let _ = std::io::copy(&mut output, &mut std::io::sink());
    }));
    let (port, fingerprint) = metadata
        .trim()
        .split_once(' ')
        .ok_or_else(|| anyhow::anyhow!("Fixture metadata missing"))?;
    let rdp = GuestProfile {
        scope: ProfileScope::Standalone,
        id: 1,
        name: "Native desktop".into(),
        protocol: Protocol::Rdp,
        hostname: "127.0.0.1".into(),
        port: port.parse()?,
        username: "preview".into(),
        fingerprint: fingerprint.into(),
        remember_password: false,
        ..Default::default()
    };
    let config_dir = tempfile::tempdir()?;
    let mut app = App::from_config(
        Config {
            audio_enabled: false,
            remember_passwords: false,
            guest_profiles: vec![rdp.clone()],
            ..Default::default()
        },
        Some(config_dir.path().join("config.toml")),
    );
    app.connect_guest(
        rdp,
        Zeroizing::new("fixture-only-value".into()),
        "RDP fixture".into(),
    );
    if arguments.len() == 5 {
        let ssh = GuestProfile {
            scope: ProfileScope::Standalone,
            id: 2,
            name: "SSH account".into(),
            protocol: Protocol::Ssh,
            hostname: arguments[1].clone(),
            port: 22,
            username: arguments[2].clone(),
            private_key: arguments[3].clone(),
            fingerprint: arguments[4].clone(),
            remember_password: false,
            ..Default::default()
        };
        app.config.guest_profiles.push(ssh.clone());
        app.connect_guest(ssh, Zeroizing::new(String::new()), "SSH guest".into());
    }
    let mut options = rendering::native_options(&app.config);
    options.viewport = options
        .viewport
        .with_title("VM Remote Console - Guest Preview")
        .with_inner_size([1280.0, 850.0]);
    eframe::run_native(
        "VM Remote Console - Guest Preview",
        options,
        Box::new(move |_| {
            Ok(Box::new(Preview {
                app,
                _fixture: fixture,
                _config: config_dir,
            }))
        }),
    )
    .map_err(|e| anyhow::anyhow!(e.to_string()))
}
