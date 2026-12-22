use crate::config::Config;
use eframe::{egui, egui_wgpu, wgpu, NativeOptions};
use std::sync::Arc;

pub fn native_options(config: &Config) -> NativeOptions {
    let mut setup = egui_wgpu::WgpuSetupCreateNew::without_display_handle();
    if !config.hardware_acceleration {
        setup.native_adapter_selector = Some(Arc::new(|adapters, surface| {
            adapters.iter().find(|adapter| adapter.get_info().device_type==wgpu::DeviceType::Cpu
                && surface.is_none_or(|s|adapter.is_surface_supported(s)))
                .cloned().ok_or_else(|| "No software graphics adapter is available. Enable hardware acceleration in config.toml.".into())
        }));
    }
    NativeOptions {
        renderer: eframe::Renderer::Wgpu,
        wgpu_options: egui_wgpu::WgpuConfiguration {
            wgpu_setup: egui_wgpu::WgpuSetup::CreateNew(setup),
            ..Default::default()
        },
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1200.0, 800.0])
            .with_min_inner_size([800.0, 600.0])
            // Matches packaging/vm-remote-console.desktop, so the window gets its launcher's name and icon.
            .with_app_id("vm-remote-console")
            .with_title("VM Remote Console"),
        ..Default::default()
    }
}

pub fn renderer_name(cc: &eframe::CreationContext<'_>) -> String {
    cc.wgpu_render_state
        .as_ref()
        .map(|state| {
            let info = state.adapter.get_info();
            format!("{} ({:?})", info.name, info.device_type)
        })
        .unwrap_or_else(|| "OpenGL".into())
}
