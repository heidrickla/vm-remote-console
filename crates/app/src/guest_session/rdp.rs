//! RDP sans-I/O driver. TLS verification completes before CredSSP receives credentials.
use crate::guest_profiles::GuestProfile;
use anyhow::{bail, Context};
use ironrdp_connector::{
    connection_activation::ConnectionActivationState, AudioPlaybackMode, ClientConnector, Config,
    Credentials, DesktopSize,
};
use ironrdp_core::WriteBuf;
use ironrdp_graphics::image_processing::PixelFormat;
use ironrdp_pdu::{
    gcc,
    input::{
        fast_path::{FastPathInputEvent, KeyboardFlags},
        mouse::PointerFlags,
        MousePdu,
    },
};
use ironrdp_session::{image::DecodedImage, ActiveStageBuilder, ActiveStageOutput};
use ironrdp_tokio::{FramedWrite, TokioFramed};
use mks::client::{Command, Event, SharedFramebuffer};
use std::{sync::Arc, time::Duration};
use tokio::sync::mpsc;
use x509_cert::der::Decode;
use zeroize::Zeroizing;

#[expect(
    deprecated,
    reason = "IronRDP still requires its legacy audio field; explicit audio_playback_mode takes precedence"
)]
fn config(profile: &GuestProfile, secret: &str) -> Config {
    Config {
        desktop_size: DesktopSize {
            width: 1280,
            height: 800,
        },
        monitor_layout: None,
        desktop_scale_factor: 100,
        desktop_physical_size: None,
        desktop_orientation: None,
        device_scale_factor: None,
        monitor_extended_layout: None,
        relative_mouse_input: false,
        enable_tls: true,
        enable_credssp: true,
        enable_standard_rdp_security: false,
        credentials: Credentials::UsernamePassword {
            username: profile.username.clone(),
            password: secret.into(),
        },
        domain: (!profile.domain.is_empty()).then(|| profile.domain.clone()),
        client_build: 26000,
        client_name: "VMRC".into(),
        keyboard_type: gcc::KeyboardType::IBM_ENHANCED,
        keyboard_subtype: 0,
        keyboard_functional_keys_count: 12,
        keyboard_layout: 0,
        connection_type: gcc::ConnectionType::Lan,
        ime_file_name: String::new(),
        bitmap: None,
        dig_product_id: String::new(),
        client_dir: String::new(),
        alternate_shell: String::new(),
        work_dir: String::new(),
        remote_application_mode: false,
        rail_support_level: ironrdp_pdu::rdp::capability_sets::RailSupportLevel::empty(),
        platform: ironrdp_pdu::rdp::capability_sets::MajorPlatformType::WINDOWS,
        hardware_id: None,
        request_data: Some(ironrdp_pdu::nego::NegoRequestData::cookie(String::new())),
        autologon: true,
        enable_audio_playback: false,
        enable_audio_capture: false,
        redirect_multiple_audio_devices: false,
        audio_playback_mode: Some(AudioPlaybackMode::Disabled),
        performance_flags: Default::default(),
        license_cache: None,
        timezone_info: Default::default(),
        dynamic_time_zone: None,
        compression_type: None,
        enable_server_pointer: true,
        pointer_software_rendering: false,
        multitransport_flags: None,
        support_dyn_vc_gfx_protocol: false,
        rdp_version: gcc::RdpVersion::V5_PLUS,
    }
}

// Keep the finalization future Send on our existing Tokio task. IronRDP 0.14's
// generic multitransport callback is not Send under the current Rust toolchain.
// We advertise TCP only and use its public connector/CredSSP transitions, never
// accepting a request to open another transport or bypass the verified TLS stream.
async fn finalize_tcp<S>(
    _upgraded: ironrdp_tokio::Upgraded,
    mut connector: ClientConnector,
    framed: &mut ironrdp_tokio::TokioFramed<S>,
    server_name: ironrdp_connector::ServerName,
    public_key: Vec<u8>,
) -> anyhow::Result<ironrdp_connector::ConnectionOutcome>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Sync + Send + Unpin,
{
    use ironrdp_connector::credssp::{CredsspAuth, CredsspSequence};
    let mut buf = WriteBuf::new();
    if connector.should_perform_credssp() {
        // The previous connect_finalize(None) also selected NTLM.
        let (sequence, request) = CredsspSequence::init_for_connector(
            &connector,
            server_name,
            public_key,
            CredsspAuth::Ntlm,
        )?;
        let sequence = ironrdp_tokio::perform_credssp_with_context(
            framed,
            &mut ironrdp_tokio::reqwest::ReqwestNetworkClient::new(),
            &mut buf,
            sequence,
            request,
        )
        .await?;
        connector.complete_credssp(sequence)?;
    }
    loop {
        if connector.should_perform_multitransport() {
            ironrdp_tokio::complete_multitransport(
                &mut connector,
                framed,
                ironrdp_connector::MultitransportResult::Failure(
                    ironrdp_pdu::rdp::multitransport::MultitransportResponsePdu::E_ABORT,
                ),
            )
            .await?;
            continue;
        }
        ironrdp_tokio::single_sequence_step(framed, &mut connector, &mut buf).await?;
        if let Some(outcome) = connector.state.take_outcome() {
            return Ok(outcome);
        }
    }
}

pub async fn run(
    profile: GuestProfile,
    secret: Zeroizing<String>,
    fb: SharedFramebuffer,
    commands: mpsc::UnboundedReceiver<Command>,
    events: &mpsc::Sender<Event>,
) -> anyhow::Result<()> {
    run_with_proxy(profile, secret, fb, commands, events, None).await
}
pub async fn run_with_proxy(
    profile: GuestProfile,
    secret: Zeroizing<String>,
    fb: SharedFramebuffer,
    mut commands: mpsc::UnboundedReceiver<Command>,
    events: &mpsc::Sender<Event>,
    proxy: Option<mks::proxy::ProxyConfig>,
) -> anyhow::Result<()> {
    let connect = async {
        let socket = mks::proxy::connect(proxy.as_ref(), &profile.hostname, profile.port).await?;
        socket.set_nodelay(true)?;
        let mut connector = ClientConnector::new(config(&profile, &secret), socket.local_addr()?);
        connector =
            connector.with_static_channel(ironrdp_dvc::DrdynvcClient::new().with_dynamic_channel(
                ironrdp_displaycontrol::client::DisplayControlClient::new(|_| Ok(Vec::new())),
            ));
        let mut framed = TokioFramed::new(socket);
        let upgrade = ironrdp_tokio::connect_begin(&mut framed, &mut connector).await?;
        let (socket, leftover) = framed.into_inner();
        let policy = if profile.fingerprint.is_empty() {
            mks::TlsPolicy::System
        } else {
            mks::TlsPolicy::AcceptThumbprint(profile.fingerprint.clone())
        };
        let tls_config = mks::tls::build_client_config(Some(policy));
        let name = rustls_server_name(&profile.hostname)?;
        let tls = tokio_rustls::TlsConnector::from(Arc::new(tls_config))
            .connect(name, socket)
            .await
            .map_err(|e| match mks::tls::unverified_thumbprint(&e) {
                Some(fp) => anyhow::anyhow!("{}{fp}", mks::tls::UNVERIFIED_PREFIX),
                None => anyhow::anyhow!("RDP TLS connection failed: {e}"),
            })?;
        let certificate = tls
            .get_ref()
            .1
            .peer_certificates()
            .and_then(|c| c.first())
            .context("RDP server certificate missing")?;
        let certificate = x509_cert::Certificate::from_der(certificate.as_ref())?;
        let key = certificate
            .tbs_certificate()
            .subject_public_key_info()
            .subject_public_key
            .as_bytes()
            .context("RDP server public key missing")?
            .to_vec();
        let upgraded = ironrdp_tokio::mark_as_upgraded(upgrade, &mut connector);
        let mut framed = TokioFramed::new_with_leftover(tls, leftover);
        let outcome = finalize_tcp(
            upgraded,
            connector,
            &mut framed,
            mks::proxy::destination_host(&profile.hostname)?.into(),
            key,
        )
        .await?;
        Ok::<_, anyhow::Error>((framed, outcome.into_connected()?))
    };
    let (framed, result) = tokio::time::timeout(Duration::from_secs(30), connect)
        .await
        .context("RDP connection timed out")??;
    drop(secret);
    let mut image = desktop(result.desktop_size.width, result.desktop_size.height)?;
    let activation = result.activation_factory;
    let mut active = ActiveStageBuilder {
        static_channels: result.static_channels,
        user_channel_id: result.user_channel_id,
        io_channel_id: result.io_channel_id,
        message_channel_id: result.message_channel_id,
        share_id: result.share_id,
        compression_type: result.compression_type,
        enable_server_pointer: true,
        pointer_software_rendering: false,
    }
    .build();
    let (mut reader, mut writer) = ironrdp_tokio::split_tokio_framed(framed);
    events
        .send(Event::Connected {
            width: image.width(),
            height: image.height(),
            name: profile.name,
        })
        .await?;
    let mut buttons = 0;
    let mut resize_ready = false;
    loop {
        let output = tokio::select! {
            frame = reader.read_pdu() => {
                let (action, frame) = frame.context("RDP frame read")?;
                active.process(&mut image, action, &frame, reader.last_read_at())
                    .with_context(|| format!("RDP {action:?} frame decode ({} bytes)", frame.len()))?
            }
            command = commands.recv() => match command {
                None | Some(Command::Disconnect) => return Ok(()),
                Some(Command::RequestResolution { width, height }) => {
                    let width = width.clamp(200, 8192) & !1;
                    let height = height.clamp(200, 8192);
                    if let Some(data) = active.encode_resize(width, height, Some(100), None) { writer.write_all(&data?).await?; }
                    Vec::new()
                }
                Some(command) => active.process_fastpath_input(&mut image, &input(command, &mut buttons)).context("RDP input encoding")?,
            }
        };
        if !resize_ready && active.display_control_ready() == Some(true) {
            resize_ready = true;
            events
                .send(Event::ServerCaps {
                    caps: mks::consts::server_caps::REQUEST_RESOLUTION,
                })
                .await
                .context("RDP capability notification")?;
        }
        let mut changed = false;
        for event in output {
            match event {
                ActiveStageOutput::ResponseFrame(data) => writer.write_all(&data).await?,
                ActiveStageOutput::GraphicsUpdate(_) => changed = true,
                ActiveStageOutput::Terminate(_) => return Ok(()),
                ActiveStageOutput::ServerRedirection(_) => bail!("RDP server requested another destination; update the profile before reconnecting"),
                ActiveStageOutput::PointerDefault => { let mut buffer = fb.lock().unwrap(); buffer.cursor.shape = None; buffer.cursor.visible = true; }
                ActiveStageOutput::PointerHidden => fb.lock().unwrap().cursor.visible = false,
                ActiveStageOutput::PointerPosition { x, y } => fb.lock().unwrap().cursor.position = Some((x as i16, y as i16)),
                ActiveStageOutput::PointerBitmap(pointer) => {
                    let mut buffer = fb.lock().unwrap();
                    buffer.cursor.shape = Some(Arc::new(mks::cursor::CursorShape {
                        size: [pointer.width.into(), pointer.height.into()], hotspot: [pointer.hotspot_x.into(), pointer.hotspot_y.into()], rgba: pointer.bitmap_data.clone() }));
                    buffer.cursor.shape_revision = buffer.cursor.shape_revision.wrapping_add(1);
                    buffer.cursor.visible = true;
                }
                ActiveStageOutput::DeactivateAll => {
                    let mut sequence = activation.create();
                    let mut buf = WriteBuf::new();
                    loop {
                        buf.clear();
                        let written = ironrdp_tokio::single_sequence_step_read(&mut reader, &mut sequence, &mut buf).await.context("RDP reactivation exchange")?;
                        if written.size().is_some() { writer.write_all(buf.filled()).await?; }
                        if let ConnectionActivationState::Finalized { desktop_size, share_id, enable_server_pointer, pointer_software_rendering, static_channel_chunk_size, .. } = sequence.connection_activation_state() {
                            image = desktop(desktop_size.width, desktop_size.height)?;
                            if !active.reactivate(sequence.io_channel_id(), sequence.user_channel_id(), share_id, enable_server_pointer, pointer_software_rendering, static_channel_chunk_size) { bail!("Invalid RDP channel size"); }
                            changed = true;
                            break;
                        }
                    }
                }
                _ => {}
            }
        }
        if changed {
            {
                let mut buffer = fb.lock().unwrap();
                buffer
                    .resize(image.width(), image.height())
                    .map_err(anyhow::Error::msg)?;
                buffer.pixels.copy_from_slice(image.data());
                for p in buffer.pixels.as_chunks_mut::<4>().0 {
                    p[3] = 255;
                }
                buffer.revision = buffer.revision.wrapping_add(1);
            }
            events.send(Event::Update).await?;
        }
    }
}

pub(crate) fn rustls_server_name(
    host: &str,
) -> anyhow::Result<tokio_rustls::rustls::pki_types::ServerName<'static>> {
    Ok(mks::proxy::destination_host(host)?.to_owned().try_into()?)
}
fn desktop(width: u16, height: u16) -> anyhow::Result<DecodedImage> {
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > 16_777_216 {
        bail!("RDP desktop exceeds supported dimensions");
    }
    Ok(DecodedImage::new(PixelFormat::RgbA32, width, height))
}

pub fn input(command: Command, previous: &mut u32) -> Vec<FastPathInputEvent> {
    let key = |vscan: u16, down: bool| {
        let mut flags = KeyboardFlags::empty();
        if !down {
            flags |= KeyboardFlags::RELEASE;
        }
        if vscan >= 256 {
            flags |= KeyboardFlags::EXTENDED;
        }
        FastPathInputEvent::KeyboardEvent(flags, (vscan & 255) as u8)
    };
    let unicode = |code: u32, down: bool| -> Vec<_> {
        let Some(character) = char::from_u32(code) else {
            return Vec::new();
        };
        let mut units = [0; 2];
        character
            .encode_utf16(&mut units)
            .iter()
            .map(|&unit| {
                FastPathInputEvent::UnicodeKeyboardEvent(
                    if down {
                        KeyboardFlags::empty()
                    } else {
                        KeyboardFlags::RELEASE
                    },
                    unit,
                )
            })
            .collect()
    };
    match command {
        Command::KeyVScan { vscan, down } => vec![key(vscan, down)],
        Command::KeyUnicode {
            unicode: code,
            down,
        } => unicode(code, down),
        Command::SendText(text) => text
            .into_iter()
            .flat_map(|c| unicode(c, true).into_iter().chain(unicode(c, false)))
            .collect(),
        Command::Pointer {
            x,
            y,
            buttons,
            wheel_x,
            wheel_y,
            ..
        } => {
            let mouse = |flags, wheel| {
                FastPathInputEvent::MouseEvent(MousePdu {
                    flags,
                    number_of_wheel_rotation_units: wheel,
                    x_position: x.clamp(0, 65535) as u16,
                    y_position: y.clamp(0, 65535) as u16,
                })
            };
            let mut events = vec![mouse(PointerFlags::MOVE, 0)];
            for (mask, flag) in [
                (1, PointerFlags::LEFT_BUTTON),
                (2, PointerFlags::RIGHT_BUTTON),
                (4, PointerFlags::MIDDLE_BUTTON_OR_WHEEL),
            ] {
                if (*previous ^ buttons) & mask != 0 {
                    events.push(mouse(
                        flag | if buttons & mask != 0 {
                            PointerFlags::DOWN
                        } else {
                            PointerFlags::empty()
                        },
                        0,
                    ));
                }
            }
            if wheel_x != 0 {
                events.push(mouse(
                    PointerFlags::HORIZONTAL_WHEEL,
                    i16::from(wheel_x.signum()) * 120,
                ));
            }
            if wheel_y != 0 {
                events.push(mouse(
                    PointerFlags::VERTICAL_WHEEL,
                    i16::from(wheel_y.signum()) * 120,
                ));
            }
            *previous = buttons;
            events
        }
        Command::SendCad => crate::keymap::cad_codes()
            .into_iter()
            .map(|c| key(c, true))
            .chain(
                crate::keymap::cad_codes()
                    .into_iter()
                    .rev()
                    .map(|c| key(c, false)),
            )
            .collect(),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rdp_config_enables_tls_and_credssp_without_plaintext_or_multitransport() {
        let cfg = config(&GuestProfile::default(), "fixture");
        assert!(cfg.enable_tls);
        assert!(cfg.enable_credssp);
        assert!(!cfg.enable_standard_rdp_security);
        assert!(cfg.multitransport_flags.is_none());
    }

    #[test]
    fn rdp_desktop_matches_the_framebuffer_for_odd_widths() {
        let image = desktop(321, 17).unwrap();
        assert_eq!((image.width(), image.height()), (321, 17));
        assert_eq!(image.data().len(), 321 * 17 * 4);
    }

    #[test]
    fn rdp_input_preserves_button_transitions_extended_keys_and_unicode_units() {
        let mut previous = 0;
        for (buttons, changed, down) in [
            (1, PointerFlags::LEFT_BUTTON, true),
            (3, PointerFlags::RIGHT_BUTTON, true),
            (2, PointerFlags::LEFT_BUTTON, false),
            (0, PointerFlags::RIGHT_BUTTON, false),
        ] {
            let events = input(
                Command::Pointer {
                    absolute: true,
                    x: 42,
                    y: 19,
                    buttons,
                    wheel_x: 0,
                    wheel_y: 0,
                },
                &mut previous,
            );
            assert_eq!(events.len(), 2);
            assert!(
                matches!(events[1], FastPathInputEvent::MouseEvent(MousePdu { flags, x_position:42, y_position:19, .. }) if flags.contains(changed) && flags.contains(PointerFlags::DOWN) == down)
            );
            assert_eq!(previous, buttons);
        }
        assert!(
            matches!(input(Command::KeyVScan { vscan:339, down:false }, &mut previous)[0], FastPathInputEvent::KeyboardEvent(flags,83) if flags.contains(KeyboardFlags::EXTENDED|KeyboardFlags::RELEASE))
        );
        let events = input(Command::SendText(vec![0x1f600]), &mut previous);
        assert_eq!(events.len(), 4);
        assert!(
            matches!(events[0], FastPathInputEvent::UnicodeKeyboardEvent(flags,0xd83d) if flags.is_empty())
        );
        assert!(
            matches!(events[2], FastPathInputEvent::UnicodeKeyboardEvent(flags,0xd83d) if flags.contains(KeyboardFlags::RELEASE))
        );
        assert!(input(Command::SendText(vec![0x110000]), &mut previous).is_empty());
        let events = input(
            Command::Pointer {
                absolute: true,
                x: -1,
                y: 99999,
                buttons: 0,
                wheel_x: -1,
                wheel_y: 1,
            },
            &mut previous,
        );
        assert!(
            matches!(events[1], FastPathInputEvent::MouseEvent(MousePdu { flags, number_of_wheel_rotation_units:-120, x_position:0, y_position:65535 }) if flags.contains(PointerFlags::HORIZONTAL_WHEEL))
        );
        assert!(matches!(
            events[2],
            FastPathInputEvent::MouseEvent(MousePdu {
                number_of_wheel_rotation_units: 120,
                ..
            })
        ));
        assert!(desktop(0, 10).is_err());
        assert!(desktop(10, 0).is_err());
        assert!(desktop(65535, 65535).is_err());
        assert!(desktop(320, 240).is_ok());
        assert!(matches!(
            config(&GuestProfile::default(), "fixture").credentials,
            Credentials::UsernamePassword { .. }
        ));
    }
}
