//! Check the application's hardware and software adapter selection without a window.
use eframe::{egui_wgpu::WgpuSetup, wgpu};
use vm_remote_console::{config::Config, rendering};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    for hardware in [true, false] {
        let config = Config {
            hardware_acceleration: hardware,
            ..Default::default()
        };
        let options = rendering::native_options(&config);
        let WgpuSetup::CreateNew(setup) = options.wgpu_options.wgpu_setup else {
            return Err("Expected native adapter creation".into());
        };
        let backends = setup.instance_descriptor.backends;
        let instance = wgpu::Instance::new(setup.instance_descriptor);
        rt.block_on(async {
            let adapter = if let Some(select) = setup.native_adapter_selector {
                let adapters = instance.enumerate_adapters(backends).await;
                select(&adapters, None)
                    .map_err(|e| format!("Software adapter selection failed: {e}"))?
            } else {
                instance
                    .request_adapter(&wgpu::RequestAdapterOptions {
                        power_preference: setup.power_preference,
                        ..Default::default()
                    })
                    .await?
            };
            let info = adapter.get_info();
            let (_device, _queue) = tokio::time::timeout(
                std::time::Duration::from_secs(20),
                adapter.request_device(&wgpu::DeviceDescriptor::default()),
            )
            .await??;
            if !hardware && info.device_type != wgpu::DeviceType::Cpu {
                return Err("Software selection used a hardware adapter".into());
            }
            println!(
                "{}: {} ({:?}, {:?}); device created",
                if hardware { "Hardware" } else { "Software" },
                info.name,
                info.device_type,
                info.backend
            );
            Ok::<(), Box<dyn std::error::Error>>(())
        })?;
    }
    Ok(())
}
