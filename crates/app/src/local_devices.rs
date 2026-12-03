//! Owns native device helpers; credentials travel through private pipes only.
use native_device::{Event, Request, IPC_VERSION, MAX_LINE_BYTES};
use std::{io, path::PathBuf, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
    sync::mpsc,
    task::JoinHandle,
    time::{timeout, Instant},
};

pub enum DeviceEvent {
    Native(Event),
    Failed(&'static str),
    Exited,
}

pub struct NativeSession {
    commands: mpsc::Sender<Request>,
    pub events: mpsc::Receiver<DeviceEvent>,
    task: Option<JoinHandle<()>>,
}

impl NativeSession {
    #[cfg(test)]
    pub(crate) fn injected() -> (Self, mpsc::Sender<DeviceEvent>) {
        let (commands, _command_rx) = mpsc::channel(1);
        let (events_tx, events) = mpsc::channel(16);
        (
            Self {
                commands,
                events,
                task: None,
            },
            events_tx,
        )
    }

    pub fn start(rt: &tokio::runtime::Runtime, initial: Request) -> Result<Self, String> {
        let path = helper_path()?;
        let (commands, rx) = mpsc::channel(8);
        let (tx, events) = mpsc::channel(32);
        let task = rt.spawn(run(path, initial, rx, tx));
        Ok(Self {
            commands,
            events,
            task: Some(task),
        })
    }

    pub fn disconnect(&self) {
        let _ = self.commands.try_send(Request::Shutdown { request_id: 0 });
    }

    pub async fn finish(mut self) {
        self.disconnect();
        if let Some(mut task) = self.task.take() {
            if timeout(Duration::from_secs(4), &mut task).await.is_err() {
                task.abort();
                let _ = task.await;
            }
        }
    }
}

impl Drop for NativeSession {
    fn drop(&mut self) {
        self.disconnect();
    }
}

fn helper_path() -> Result<PathBuf, String> {
    let executable = std::env::current_exe().map_err(|_| "Application location is unavailable")?;
    helper_path_for(&executable)
}

fn helper_path_for(executable: &std::path::Path) -> Result<PathBuf, String> {
    let mut directory = executable
        .parent()
        .ok_or("Application directory is unavailable")?;
    if directory.file_name().is_some_and(|name| name == "examples") {
        directory = directory
            .parent()
            .ok_or("Application directory is unavailable")?;
    }
    let mut candidates = vec![directory.join("vmrc-native-device-helper.exe")];
    if directory
        .file_name()
        .is_some_and(|name| name == "debug" || name == "release")
    {
        if let Some(target) = directory.parent() {
            candidates.push(
                target
                    .join("i686-pc-windows-msvc")
                    .join(directory.file_name().unwrap())
                    .join("vmrc-native-device-helper.exe"),
            );
        }
    }
    candidates
        .into_iter()
        .find(|path| is_x86_helper(path))
        .ok_or_else(|| {
            "The 32-bit native device helper is not installed beside the application".into()
        })
}

fn is_x86_helper(path: &std::path::Path) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    let check = || -> io::Result<bool> {
        let mut file = std::fs::File::open(path)?;
        let mut dos = [0u8; 64];
        file.read_exact(&mut dos)?;
        if &dos[..2] != b"MZ" {
            return Ok(false);
        }
        let offset = u32::from_le_bytes(dos[60..64].try_into().unwrap());
        if !(64..=1_048_576).contains(&offset) {
            return Ok(false);
        }
        file.seek(SeekFrom::Start(offset.into()))?;
        let mut pe = [0u8; 6];
        file.read_exact(&mut pe)?;
        Ok(&pe[..4] == b"PE\0\0" && u16::from_le_bytes([pe[4], pe[5]]) == 0x014c)
    };
    check().unwrap_or(false)
}

async fn write_request(
    writer: &mut (impl tokio::io::AsyncWrite + Unpin),
    request: &Request,
) -> io::Result<()> {
    let mut data = serde_json::to_vec(request).map_err(|_| io::ErrorKind::InvalidData)?;
    if data.len() > MAX_LINE_BYTES {
        return Err(io::ErrorKind::InvalidData.into());
    }
    data.push(b'\n');
    timeout(Duration::from_secs(2), writer.write_all(&data))
        .await
        .map_err(|_| io::ErrorKind::TimedOut)??;
    writer.flush().await
}

async fn read_event(
    reader: &mut (impl AsyncBufRead + Unpin),
    pending: &mut Vec<u8>,
) -> io::Result<Option<Event>> {
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return if pending.is_empty() {
                Ok(None)
            } else {
                Err(io::ErrorKind::UnexpectedEof.into())
            };
        }
        let end = available
            .iter()
            .position(|byte| *byte == b'\n')
            .map(|i| i + 1);
        let count = end.unwrap_or(available.len());
        if pending.len() + count > MAX_LINE_BYTES + 1 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        pending.extend_from_slice(&available[..count]);
        reader.consume(count);
        if end.is_some() {
            let event = serde_json::from_slice(pending).map_err(|_| io::ErrorKind::InvalidData);
            pending.clear();
            return Ok(event.map(Some)?);
        }
    }
}

async fn run(
    path: PathBuf,
    initial: Request,
    mut commands: mpsc::Receiver<Request>,
    events: mpsc::Sender<DeviceEvent>,
) {
    let mut command = Command::new(path);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x08000000);
    let Ok(mut child) = command.spawn() else {
        let _ = events.try_send(DeviceEvent::Failed(
            "Native device helper could not be started",
        ));
        return;
    };
    let mut writer = child.stdin.take().expect("piped helper input");
    let mut reader = BufReader::new(child.stdout.take().expect("piped helper output"));
    let mut pending = Vec::new();
    let mut initial = Some(initial);
    let mut stopping = false;
    let mut deadline = Some(Instant::now() + Duration::from_secs(10));
    let mut tick = tokio::time::interval(Duration::from_millis(100));
    loop {
        tokio::select! {
            result = read_event(&mut reader, &mut pending) => {
                let event = match result {
                    Ok(Some(event)) => event,
                    Ok(None) => break,
                    Err(_) => { let _ = events.try_send(DeviceEvent::Failed("Native device helper returned an invalid response")); break; }
                };
                if let Event::Ready { ipc_version } = event {
                    if stopping { break; }
                    if ipc_version != IPC_VERSION || initial.is_none() {
                        let _ = events.try_send(DeviceEvent::Failed("Native device helper protocol does not match the application"));
                        break;
                    }
                    if write_request(&mut writer, &initial.take().unwrap()).await.is_err() {
                        let _ = events.try_send(DeviceEvent::Failed("Native device helper could not receive the request"));
                        break;
                    }
                    deadline = Some(Instant::now() + Duration::from_secs(20));
                }
                let stop = matches!(event, Event::Error {..} | Event::UsbDevices {..} | Event::Disconnected {..});
                let finished = matches!(event, Event::Stopped {..});
                if matches!(event, Event::Connected {..}) { deadline = None; }
                if events.try_send(DeviceEvent::Native(event)).is_err() { break; }
                if finished { break; }
                if stop && !stopping {
                    let _ = write_request(&mut writer, &Request::Shutdown {request_id:0}).await;
                    stopping = true;
                    deadline = Some(Instant::now() + Duration::from_secs(2));
                }
            }
            request = commands.recv(), if !stopping => {
                let request = request.unwrap_or(Request::Shutdown {request_id:0});
                stopping = matches!(request, Request::Shutdown {..} | Request::Disconnect {..});
                if write_request(&mut writer, &request).await.is_err() { break; }
                if stopping { deadline = Some(Instant::now() + Duration::from_secs(2)); }
            }
            _ = tick.tick() => {
                if child.try_wait().ok().flatten().is_some() { break; }
                if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                    let _ = events.try_send(DeviceEvent::Failed(if stopping {"Native device helper did not finish cleanup in time"} else {"Native device connection timed out"}));
                    break;
                }
            }
        }
    }
    drop(writer);
    if timeout(Duration::from_secs(1), child.wait()).await.is_err() {
        let _ = child.kill().await;
    }
    let _ = events.try_send(DeviceEvent::Exited);
}

pub fn error_message(code: &str) -> &'static str {
    match code {
        "unsupported_vmware_installation" => {
            "The native device backend requires a supported VMware device-library installation"
        }
        "usb_open_failed" => "The selected USB device could not be opened",
        "usb_arbitrator_unavailable" => "VMware USB arbitration is unavailable",
        "native_proxy_unsupported" => "Native device redirection cannot use this connection proxy",
        "usb_device_not_present" => "The selected USB device is no longer available",
        "invalid_ticket_url" | "invalid_ticket_identity" => {
            "vCenter returned an incomplete native-device ticket"
        }
        "iso_open_failed" => "The local ISO image could not be opened",
        _ => "The native device operation failed",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn development_helper_selection_skips_the_64_bit_workspace_binary() {
        let temp = tempfile::tempdir().unwrap();
        let debug = temp.path().join("target/debug");
        let native = temp.path().join("target/i686-pc-windows-msvc/debug");
        std::fs::create_dir_all(debug.join("examples")).unwrap();
        std::fs::create_dir_all(&native).unwrap();
        let image = |machine: u16| {
            let mut bytes = vec![0u8; 128];
            bytes[..2].copy_from_slice(b"MZ");
            bytes[60..64].copy_from_slice(&64u32.to_le_bytes());
            bytes[64..68].copy_from_slice(b"PE\0\0");
            bytes[68..70].copy_from_slice(&machine.to_le_bytes());
            bytes
        };
        std::fs::write(debug.join("vmrc-native-device-helper.exe"), image(0x8664)).unwrap();
        let helper = native.join("vmrc-native-device-helper.exe");
        std::fs::write(&helper, image(0x014c)).unwrap();
        assert_eq!(
            helper_path_for(&debug.join("vm-remote-console.exe")).unwrap(),
            helper
        );
        assert_eq!(
            helper_path_for(&debug.join("examples/demo.exe")).unwrap(),
            helper
        );
    }
    #[tokio::test]
    async fn helper_messages_are_bounded_and_partial_lines_survive_other_events() {
        let mut pending = Vec::new();
        let mut reader = BufReader::new(&b"{\"event\":\"connected\",\"request_id\":4}\n"[..]);
        assert!(matches!(
            read_event(&mut reader, &mut pending).await.unwrap(),
            Some(Event::Connected { request_id: 4 })
        ));
        assert!(read_event(&mut reader, &mut pending)
            .await
            .unwrap()
            .is_none());
        let data = vec![b'x'; MAX_LINE_BYTES + 2];
        let mut reader = BufReader::new(data.as_slice());
        assert!(read_event(&mut reader, &mut pending).await.is_err());
        assert!(pending.len() <= MAX_LINE_BYTES + 1);
        let (mut writer, reader) = tokio::io::duplex(256);
        let mut reader = BufReader::new(reader);
        let mut pending = Vec::new();
        writer
            .write_all(b"{\"event\":\"connected\",")
            .await
            .unwrap();
        assert!(timeout(
            Duration::from_millis(5),
            read_event(&mut reader, &mut pending)
        )
        .await
        .is_err());
        assert!(!pending.is_empty());
        writer.write_all(b"\"request_id\":5}\n").await.unwrap();
        assert!(matches!(
            read_event(&mut reader, &mut pending).await.unwrap(),
            Some(Event::Connected { request_id: 5 })
        ));
    }
}
