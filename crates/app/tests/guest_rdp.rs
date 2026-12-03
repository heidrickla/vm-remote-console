use std::{
    path::PathBuf,
    process::Stdio,
    sync::{Arc, Mutex},
};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Command,
    sync::mpsc,
};
use vm_remote_console::{
    guest_profiles::{GuestProfile, Protocol},
    guest_session,
};
use zeroize::Zeroizing;

fn hidden(command: &mut Command) {
    #[cfg(windows)]
    {
        command.creation_flags(0x08000000);
    }
    #[cfg(not(windows))]
    let _ = command;
}

#[tokio::test]
async fn native_rdp_decodes_pixels_and_delivers_keyboard_and_pointer_input() {
    exercise(false).await;
}
#[tokio::test]
async fn native_rdp_completes_credssp_nla_before_desktop_input_and_resize() {
    exercise(true).await;
}
async fn exercise(nla: bool) {
    let root =
        PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("Cargo package directory"))
            .join("../..")
            .canonicalize()
            .unwrap();
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target"))
        .join("rdp-fixture");
    let configured = std::env::var_os("VMRC_RDP_FIXTURE").map(PathBuf::from);
    let mut build = Command::new("cargo");
    build
        .arg("build")
        .arg("--locked")
        .arg("--manifest-path")
        .arg(root.join("tools/rdp-fixture/Cargo.toml"))
        .arg("--target-dir")
        .arg(&target);
    hidden(&mut build);
    if configured.is_none() {
        let status = build.status().await.unwrap();
        assert!(status.success(), "RDP interop fixture could not build");
    }
    let executable = configured.unwrap_or_else(|| {
        target
            .join("debug")
            .join(format!("vmrc-rdp-fixture{}", std::env::consts::EXE_SUFFIX))
    });
    assert!(
        executable.is_file(),
        "RDP interop fixture executable is missing"
    );
    let mut launch = Command::new(executable);
    if nla {
        launch.arg("--nla");
    }
    launch
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    hidden(&mut launch);
    let mut server = launch.spawn().unwrap();
    let mut lines = BufReader::new(server.stdout.take().unwrap()).lines();
    let metadata = tokio::time::timeout(std::time::Duration::from_secs(5), lines.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let (port, fingerprint) = metadata.split_once(' ').unwrap();
    let profile = GuestProfile {
        id: 1,
        connection: "fixture-vc".into(),
        vm: "vm-1".into(),
        name: "RDP fixture".into(),
        protocol: Protocol::Rdp,
        hostname: "127.0.0.1".into(),
        port: port.parse().unwrap(),
        username: "fixture-account".into(),
        fingerprint: fingerprint.into(),
        ..Default::default()
    };
    let (commands, receiver) = mpsc::unbounded_channel();
    let (events, mut event_receiver) = mpsc::channel(32);
    let fb = Arc::new(Mutex::new(mks::Framebuffer::new(0, 0, String::new())));
    let driver_fb = fb.clone();
    let driver = tokio::spawn(async move {
        guest_session::rdp::run(
            profile,
            Zeroizing::new("fixture-only-value".into()),
            driver_fb,
            receiver,
            &events,
        )
        .await
    });
    let mut phase = "initial frame";
    let mut received = Vec::new();
    let mut display_ready = false;
    let mut capability_notifications = 0;
    let result = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while fb.lock().unwrap().revision == 0 {
            let event = event_receiver
                .recv()
                .await
                .expect("RDP event channel closed");
            received.push(match event {
                mks::client::Event::Connected { .. } => "connected",
                mks::client::Event::ServerCaps { .. } => "capabilities",
                mks::client::Event::Update => "update",
                _ => "other",
            });
            if let mks::client::Event::ServerCaps { caps } = event {
                capability_notifications += 1;
                display_ready |= caps & mks::consts::server_caps::REQUEST_RESOLUTION != 0;
            }
        }
        {
            let image = fb.lock().unwrap();
            assert_eq!((image.width, image.height), (320, 240));
            assert_eq!(&image.pixels[..4], &[12, 34, 56, 255]);
        }
        commands
            .send(mks::client::Command::KeyVScan {
                vscan: 30,
                down: true,
            })
            .unwrap();
        commands
            .send(mks::client::Command::KeyVScan {
                vscan: 30,
                down: false,
            })
            .unwrap();
        commands
            .send(mks::client::Command::Pointer {
                absolute: true,
                x: 40,
                y: 50,
                buttons: 1,
                wheel_x: 0,
                wheel_y: 0,
            })
            .unwrap();
        let mut keyboard = false;
        let mut mouse = false;
        while !keyboard || !mouse {
            match lines.next_line().await.unwrap().unwrap().as_str() {
                "keyboard" => keyboard = true,
                "mouse" => mouse = true,
                _ => {}
            }
        }
        phase = "display capabilities";
        while !display_ready {
            if let Some(mks::client::Event::ServerCaps { caps }) = event_receiver.recv().await {
                capability_notifications += 1;
                display_ready = caps & mks::consts::server_caps::REQUEST_RESOLUTION != 0;
            }
        }
        commands
            .send(mks::client::Command::RequestResolution {
                width: 640,
                height: 480,
            })
            .unwrap();
        phase = "resized frame";
        while {
            let image = fb.lock().unwrap();
            image.width != 640 || image.pixels.get(..4) != Some(&[12, 34, 56, 255])
        } {
            if matches!(
                event_receiver
                    .recv()
                    .await
                    .expect("RDP resize event channel closed"),
                mks::client::Event::ServerCaps { .. }
            ) {
                capability_notifications += 1;
            }
        }
        {
            let image = fb.lock().unwrap();
            assert_eq!((image.width, image.height), (640, 480));
        }
        commands
            .send(mks::client::Command::KeyVScan {
                vscan: 48,
                down: true,
            })
            .unwrap();
        commands
            .send(mks::client::Command::KeyVScan {
                vscan: 48,
                down: false,
            })
            .unwrap();
        while lines.next_line().await.unwrap().unwrap() != "keyboard" {}
        while let Ok(event) = event_receiver.try_recv() {
            if matches!(event, mks::client::Event::ServerCaps { .. }) {
                capability_notifications += 1;
            }
        }
        assert_eq!(
            capability_notifications, 1,
            "display capability readiness is a one-time transition"
        );
    })
    .await;
    assert!(
        result.is_ok(),
        "RDP phase {phase}, earlier events {received:?}, driver finished {}",
        driver.is_finished()
    );
    if commands.send(mks::client::Command::Disconnect).is_err() {
        let outcome = driver.await.unwrap();
        let _ = server.kill().await;
        let mut diagnostics = String::new();
        use tokio::io::AsyncReadExt;
        if let Some(mut error) = server.stderr.take() {
            let _ = error.read_to_string(&mut diagnostics).await;
        }
        panic!(
            "RDP closed before explicit disconnect: {outcome:?}; fixture from {}: {diagnostics}",
            root.display()
        );
    }
    driver.await.unwrap().unwrap();
    server.kill().await.unwrap();
    server.wait().await.unwrap();
}
