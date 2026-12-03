//! Local protocol fixture for repeatable UI screenshots, without a vSphere account.
use vm_remote_console::{config, rendering, ui};
#[path = "support/fixture.rs"]
pub mod fixture;

struct Demo {
    app: ui::App,
    _fixture: fixture::Fixture,
    _config_dir: tempfile::TempDir,
    opened: bool,
}
impl eframe::App for Demo {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        self.app.ui(ui, frame);
        if !self.opened && self.app.vms.values().any(|vms| !vms.is_empty()) {
            let host = self._fixture.host.clone();
            self.app.select_vm(
                host.clone(),
                "vm-demo-windows".into(),
                "Demo Windows".into(),
            );
            self.app
                .select_vm(host, "vm-demo-linux".into(), "Demo Linux".into());
            self.opened = true;
        }
    }
    fn on_exit(&mut self) {
        self.app.on_exit();
    }
    fn raw_input_hook(&mut self, ctx: &egui::Context, input: &mut egui::RawInput) {
        self.app.raw_input_hook(ctx, input);
    }
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let software = args.iter().any(|arg| arg == "--software");
    let compact = args.iter().any(|arg| arg == "--compact");
    let fixture = fixture::Fixture::start()?;
    let mut config = config::Config {
        remember_passwords: false,
        audio_enabled: false,
        hardware_acceleration: !software,
        sidebar_width: if compact { 180.0 } else { 260.0 },
        pinned_certificates: vec![config::CertificatePin {
            host: fixture.host.clone(),
            thumbprint: fixture.pin.clone(),
        }],
        ..Default::default()
    };
    let group = config.create_group(&fixture.host, "Development")?;
    config.move_vm_to_group(&fixture.host, "vm-demo-linux", Some(group))?;
    let mut options = rendering::native_options(&config);
    options.viewport = options
        .viewport
        .with_title("VM Remote Console - Local Fixture")
        .with_inner_size([1280.0, 900.0]);
    if compact {
        options.viewport = options
            .viewport
            .with_min_inner_size([480.0, 360.0])
            .with_inner_size([530.0, 600.0])
            .with_position([0.0, 0.0]);
    }
    let config_dir = tempfile::tempdir()?;
    let mut app = ui::App::from_config(config, Some(config_dir.path().join("config.toml")));
    app.connect_host = fixture.host.clone();
    app.connect_username = "demo".into();
    app.connect_password = "demo".into();
    app.login();
    eframe::run_native(
        "VM Remote Console - Local Fixture",
        options,
        Box::new(move |cc| {
            app.renderer_info = rendering::renderer_name(cc);
            Ok(Box::new(Demo {
                app,
                _fixture: fixture,
                _config_dir: config_dir,
                opened: false,
            }))
        }),
    )
    .map_err(|e| e.to_string().into())
}
