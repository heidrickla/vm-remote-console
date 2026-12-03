#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

//! Entry point for the VM Remote Console: a native Rust (eframe/egui) Windows
//! app that speaks MKS over WebSocket against vSphere/vCenter.

use vm_remote_console::{config::Config, rendering, ui};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    env_logger::Builder::from_env(env_logger::Env::default().filter_or("VMRC_LOG", "info")).init();

    let (config, path) = Config::load();
    let native_options = rendering::native_options(&config);
    eframe::run_native(
        "VM Remote Console",
        native_options,
        Box::new(move |cc| {
            let mut app = ui::App::from_config(config, path);
            app.renderer_info = rendering::renderer_name(cc);
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| format!("{e}").into())
}
