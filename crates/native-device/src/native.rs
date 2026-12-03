use native_device::{Event, RemoteTicket, Request, UsbDevice, IPC_VERSION, MAX_LINE_BYTES};
use std::ffi::{c_char, c_void, CStr, CString, OsStr};
use std::io::{self, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

const VMWARE_BASE: &str = "C:\\Program Files (x86)\\VMware\\VMware Remote Console\\vmwarebase.dll";
const EXPECTED_VERSION: (u16, u16, u16) = (12, 0, 2);
const LOAD_WITH_ALTERED_SEARCH_PATH: u32 = 0x8;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryExW(path: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *mut c_void;
    fn FreeLibrary(module: *mut c_void) -> i32;
}

#[link(name = "version")]
unsafe extern "system" {
    fn GetFileVersionInfoSizeW(path: *const u16, handle: *mut u32) -> u32;
    fn GetFileVersionInfoW(path: *const u16, handle: u32, len: u32, data: *mut c_void) -> i32;
    fn VerQueryValueW(
        data: *const c_void,
        key: *const u16,
        value: *mut *mut c_void,
        len: *mut u32,
    ) -> i32;
}

#[link(name = "ws2_32")]
unsafe extern "system" {
    fn WSACleanup() -> i32;
}

#[repr(C)]
struct FixedFileInfo {
    signature: u32,
    struct_version: u32,
    file_version_ms: u32,
    file_version_ls: u32,
    _remaining: [u32; 9],
}

type NoArgs = unsafe extern "C" fn();
type SocketInit = unsafe extern "C" fn() -> i32;
type WorkerInit = unsafe extern "C" fn(*const c_void, *const c_void, *mut c_void) -> u8;
type RemoteOpen = unsafe extern "C" fn(*const u32) -> *mut c_void;
type RemoteClose = unsafe extern "C" fn(*mut c_void);
type RemoteDisconnect = unsafe extern "C" fn(*mut c_void);
type OnDisconnected = unsafe extern "C" fn(*mut c_void, *mut c_void, u32, u32);
type OnConnected = unsafe extern "C" fn(*mut c_void, *mut c_void);
type RemoteConnect =
    unsafe extern "C" fn(*const u32, *mut c_void, OnDisconnected, OnConnected, *mut c_void);
type PollTimeout = unsafe extern "C" fn(i32, i32, i32, i32);
type VThreadInit = unsafe extern "C" fn(*const c_char);
type UsbArbInit = unsafe extern "C" fn(*mut c_void, *const u32) -> u8;
type UsbArbCleanup = unsafe extern "C" fn(*mut c_void);
type UsbEnumInit = unsafe extern "C" fn(*const u8) -> u8;
type UsbEnumArbInit = unsafe extern "C" fn() -> u8;
type UsbInit = unsafe extern "C" fn(*const u32);
type UsbEnumerate = unsafe extern "C" fn(*mut *mut c_void) -> i32;
type UsbFreeFields = unsafe extern "C" fn(*mut c_void);
type UsbKey = unsafe extern "C" fn(*const c_void) -> *mut c_char;
type UsbParseKey = unsafe extern "C" fn(*const c_char, *mut c_void) -> u8;
type UsbVectorInit = unsafe extern "C" fn(*mut c_void);
type VmwareStrdup = unsafe extern "C" fn(*const c_char) -> *mut c_char;

unsafe extern "C" {
    fn free(pointer: *mut c_void);
}

static USB_NAME_ALLOCATOR: AtomicUsize = AtomicUsize::new(0);

unsafe extern "C" fn usb_app_name() -> *mut c_char {
    let address = USB_NAME_ALLOCATOR.load(Ordering::Acquire);
    if address == 0 {
        return std::ptr::null_mut();
    }
    let strdup: VmwareStrdup = unsafe { std::mem::transmute(address) };
    unsafe { strdup(c"VMRC Native Device Helper".as_ptr()) }
}

unsafe extern "C" fn usb_hint(_kind: u32, _code: u32, _message: *const c_char) -> u32 {
    2
}
unsafe extern "C" fn usb_message(_kind: u32, _message: *const c_char) {}
unsafe extern "C" fn usb_backend_refresh() {}

struct Api {
    module: *mut c_void,
    aio_init: NoArgs,
    aio_cleanup: NoArgs,
    poll_init: NoArgs,
    poll_timeout: PollTimeout,
    socket_init: SocketInit,
    ssl_init: NoArgs,
    ssl_exit: NoArgs,
    worker_init: WorkerInit,
    worker_exit: NoArgs,
    thread_init: VThreadInit,
    thread_create: *const c_void,
    thread_destroy: *const c_void,
    open: RemoteOpen,
    close: RemoteClose,
    connect: RemoteConnect,
    disconnect: RemoteDisconnect,
    usb_arb_init: UsbArbInit,
    usb_arb_cleanup: UsbArbCleanup,
    usb_enum_init: UsbEnumInit,
    usb_enum_cleanup: NoArgs,
    usb_enumarb_init: UsbEnumArbInit,
    usb_enumarb_cleanup: NoArgs,
    usb_init: UsbInit,
    usb_cleanup: NoArgs,
    usb_enumerate: UsbEnumerate,
    usb_free_fields: UsbFreeFields,
    usb_key: UsbKey,
    usb_parse_key: UsbParseKey,
    usb_vector_init: UsbVectorInit,
    usb_generic_backend: *const c_void,
    util_strdup: VmwareStrdup,
}

impl Drop for Api {
    fn drop(&mut self) {
        unsafe { FreeLibrary(self.module) };
    }
}

impl Api {
    #[allow(
        clippy::missing_transmute_annotations,
        reason = "each VMware export is assigned to a field with its ABI-specific function type"
    )]
    fn load() -> Result<Self, &'static str> {
        let path = Path::new(VMWARE_BASE);
        if !path.is_file() || file_version(path)? != EXPECTED_VERSION {
            return Err("unsupported_vmware_installation");
        }
        let wide = wide(path.as_os_str());
        let module = unsafe {
            LoadLibraryExW(
                wide.as_ptr(),
                std::ptr::null_mut(),
                LOAD_WITH_ALTERED_SEARCH_PATH,
            )
        };
        if module.is_null() {
            return Err("vmware_load_failed");
        }
        let load = |name: &'static [u8]| -> Result<*const c_void, &'static str> {
            let symbol = unsafe { GetProcAddress(module, name.as_ptr().cast()) };
            if symbol.is_null() {
                Err("unsupported_vmware_abi")
            } else {
                Ok(symbol.cast())
            }
        };
        let result = (|| unsafe {
            Ok(Self {
                module,
                aio_init: std::mem::transmute(load(b"AIOMgr_Init\0")?),
                aio_cleanup: std::mem::transmute(load(b"AIOMgr_Cleanup\0")?),
                poll_init: std::mem::transmute(load(b"Poll_InitDefault\0")?),
                poll_timeout: std::mem::transmute(load(b"Poll_LoopTimeout\0")?),
                socket_init: std::mem::transmute(load(b"AsyncSocket_Init\0")?),
                ssl_init: std::mem::transmute(load(b"SSL_Init\0")?),
                ssl_exit: std::mem::transmute(load(b"SSL_Exit\0")?),
                worker_init: std::mem::transmute(load(b"Worker_Init\0")?),
                worker_exit: std::mem::transmute(load(b"Worker_Exit\0")?),
                thread_init: std::mem::transmute(load(b"VThread_Init\0")?),
                thread_create: load(b"VThread_CreateThreadDefault\0")?,
                thread_destroy: load(b"VThread_DestroyThread\0")?,
                open: std::mem::transmute(load(b"RemoteDevice_Open\0")?),
                close: std::mem::transmute(load(b"RemoteDevice_Close\0")?),
                connect: std::mem::transmute(load(b"RemoteDevice_Connect\0")?),
                disconnect: std::mem::transmute(load(b"RemoteDevice_Disconnect\0")?),
                usb_arb_init: std::mem::transmute(load(b"UsbArbLib_Init\0")?),
                usb_arb_cleanup: std::mem::transmute(load(b"UsbArbLib_Cleanup\0")?),
                usb_enum_init: std::mem::transmute(load(b"UsbEnum_Init\0")?),
                usb_enum_cleanup: std::mem::transmute(load(b"UsbEnum_Cleanup\0")?),
                usb_enumarb_init: std::mem::transmute(load(b"UsbEnumArb_Init\0")?),
                usb_enumarb_cleanup: std::mem::transmute(load(b"UsbEnumArb_Cleanup\0")?),
                usb_init: std::mem::transmute(load(b"RemoteUSB_Init\0")?),
                usb_cleanup: std::mem::transmute(load(b"RemoteUSB_Cleanup\0")?),
                usb_enumerate: std::mem::transmute(load(b"Usb_EnumerateDeviceProperties\0")?),
                usb_free_fields: std::mem::transmute(load(b"UsbDeviceProperties_FreeFields\0")?),
                usb_key: std::mem::transmute(load(b"UsbString_DeviceKeyFromDeviceProperties\0")?),
                usb_parse_key: std::mem::transmute(load(b"UsbString_ToDevicePropertiesConst\0")?),
                usb_vector_init: std::mem::transmute(load(b"VUsbInterfaceVector_Init\0")?),
                usb_generic_backend: load(b"usbGenericIF\0")?,
                util_strdup: std::mem::transmute(load(b"UtilSafeStrdup0\0")?),
            })
        })();
        if result.is_err() {
            unsafe { FreeLibrary(module) };
        }
        result
    }
}

fn wide(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain(std::iter::once(0)).collect()
}

fn file_version(path: &Path) -> Result<(u16, u16, u16), &'static str> {
    let path = wide(path.as_os_str());
    let size = unsafe { GetFileVersionInfoSizeW(path.as_ptr(), std::ptr::null_mut()) };
    if size == 0 || size > 1_048_576 {
        return Err("vmware_version_unavailable");
    }
    let mut data = vec![0u8; size as usize];
    if unsafe { GetFileVersionInfoW(path.as_ptr(), 0, size, data.as_mut_ptr().cast()) } == 0 {
        return Err("vmware_version_unavailable");
    }
    let mut value = std::ptr::null_mut();
    let mut len = 0;
    let root = [b'\\' as u16, 0];
    if unsafe { VerQueryValueW(data.as_ptr().cast(), root.as_ptr(), &mut value, &mut len) } == 0
        || len < std::mem::size_of::<FixedFileInfo>() as u32
        || value.is_null()
    {
        return Err("vmware_version_unavailable");
    }
    let info = unsafe { &*value.cast::<FixedFileInfo>() };
    if info.signature != 0xFEEF04BD {
        return Err("vmware_version_unavailable");
    }
    Ok((
        (info.file_version_ms >> 16) as u16,
        info.file_version_ms as u16,
        (info.file_version_ls >> 16) as u16,
    ))
}

#[repr(C)]
struct Transport {
    kind: u32,
    url: *const c_char,
    ssl_config: *const u8,
    proxy: *const c_char,
    extra: *const c_char,
}

struct CallbackContext {
    request_id: u64,
    events: Sender<Event>,
    state: AtomicU8,
}

unsafe extern "C" fn on_connected(context: *mut c_void, _handle: *mut c_void) {
    let context = unsafe { &*context.cast::<CallbackContext>() };
    context.state.store(2, Ordering::Release);
    let _ = context.events.send(Event::Connected {
        request_id: context.request_id,
    });
}

unsafe extern "C" fn on_disconnected(
    context: *mut c_void,
    _handle: *mut c_void,
    reason: u32,
    subreason: u32,
) {
    let context = unsafe { &*context.cast::<CallbackContext>() };
    context.state.store(3, Ordering::Release);
    let _ = context.events.send(Event::Disconnected {
        request_id: context.request_id,
        reason,
        subreason,
    });
}

struct NativeSession {
    api: Api,
    handle: *mut c_void,
    callback: Box<CallbackContext>,
    socket_initialized: bool,
    poll_initialized: bool,
    worker_initialized: bool,
    ssl_initialized: bool,
    usb_arb_initialized: bool,
    usb_enum_initialized: bool,
    usb_enumarb_initialized: bool,
    remote_usb_initialized: bool,
    cleaned: bool,
    usb_backends: Box<[*const c_void; 1]>,
    // The WebSocket connector copies the config but can retain string pointers
    // until the asynchronous handshake finishes.
    _strings: Vec<CString>,
    _ssl_config: Box<[u8; 0x5b8]>,
}

impl NativeSession {
    fn new(request_id: u64, events: Sender<Event>) -> Result<Self, &'static str> {
        let api = Api::load()?;
        unsafe { (api.aio_init)() };
        let usb_backends = Box::new([api.usb_generic_backend]);
        Ok(Self {
            api,
            handle: std::ptr::null_mut(),
            callback: Box::new(CallbackContext {
                request_id,
                events,
                state: AtomicU8::new(0),
            }),
            socket_initialized: false,
            poll_initialized: false,
            worker_initialized: false,
            ssl_initialized: false,
            usb_arb_initialized: false,
            usb_enum_initialized: false,
            usb_enumarb_initialized: false,
            remote_usb_initialized: false,
            cleaned: false,
            usb_backends,
            _strings: Vec::new(),
            _ssl_config: Box::new([0u8; 0x5b8]),
        })
    }

    fn open_iso(
        request_id: u64,
        path: String,
        device_id: String,
        events: Sender<Event>,
    ) -> Result<Self, &'static str> {
        if path.is_empty() || path.len() > 2048 || device_id.is_empty() || device_id.len() > 128 {
            return Err("invalid_device_request");
        }
        let path = PathBuf::from(path);
        if !path.is_file()
            || !path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("iso"))
        {
            return Err("invalid_iso_path");
        }
        let path =
            CString::new(path.to_string_lossy().as_bytes()).map_err(|_| "invalid_iso_path")?;
        let id = CString::new(device_id).map_err(|_| "invalid_device_request")?;
        let mut session = Self::new(request_id, events)?;
        let mut config = [0u32; 36];
        config[0] = 1; // image-mode CDROM
        config[1] = id.as_ptr() as u32;
        config[2] = path.as_ptr() as u32;
        let handle = unsafe { (session.api.open)(config.as_ptr()) };
        if handle.is_null() {
            return Err("iso_open_failed");
        }
        session.handle = handle;
        Ok(session)
    }

    fn init_connection(&mut self) -> Result<(), &'static str> {
        if self.poll_initialized {
            return Ok(());
        }
        unsafe {
            (self.api.thread_init)(c"vmrc-native-device-helper".as_ptr());
            (self.api.poll_init)();
            self.poll_initialized = true;
            if (self.api.socket_init)() != 0 {
                return Err("socket_init_failed");
            }
            self.socket_initialized = true;
            (self.api.ssl_init)();
            self.ssl_initialized = true;
            if (self.api.worker_init)(
                self.api.thread_create,
                self.api.thread_destroy,
                std::ptr::null_mut(),
            ) == 0
            {
                return Err("worker_init_failed");
            }
            self.worker_initialized = true;
        }
        Ok(())
    }

    fn init_usb(&mut self) -> Result<(), &'static str> {
        self.init_connection()?;
        if self.remote_usb_initialized {
            return Ok(());
        }
        unsafe {
            let arb_config = [0u32, 0, 0, 1];
            if (self.api.usb_arb_init)(std::ptr::null_mut(), arb_config.as_ptr()) == 0 {
                return Err("usb_arbitrator_unavailable");
            }
            self.usb_arb_initialized = true;
            let enum_flags = [1u8, 1];
            if (self.api.usb_enum_init)(enum_flags.as_ptr()) == 0 {
                return Err("usb_enumerator_unavailable");
            }
            self.usb_enum_initialized = true;
            if (self.api.usb_enumarb_init)() == 0 {
                return Err("usb_arbitrator_unavailable");
            }
            self.usb_enumarb_initialized = true;
            USB_NAME_ALLOCATOR.store(
                self.api.util_strdup as *const () as usize,
                Ordering::Release,
            );
            let init = [
                1u32,
                self.usb_backends.as_ptr() as u32,
                usb_app_name as *const () as u32,
                usb_hint as *const () as u32,
                usb_message as *const () as u32,
                usb_backend_refresh as *const () as u32,
            ];
            (self.api.usb_init)(init.as_ptr());
            self.remote_usb_initialized = true;
        }
        Ok(())
    }

    fn enumerate_usb(&mut self) -> Result<Vec<UsbDevice>, &'static str> {
        self.init_usb()?;
        for _ in 0..20 {
            self.poll();
        }
        let mut records = std::ptr::null_mut();
        let count = unsafe { (self.api.usb_enumerate)(&mut records) };
        if !(0..=1024).contains(&count) || (count > 0 && records.is_null()) {
            return Err("usb_enumeration_failed");
        }
        let mut devices = Vec::new();
        for index in 0..count as usize {
            let record = unsafe { records.cast::<u8>().add(index * 0x68) };
            let label_ptr = unsafe { *record.cast::<*const c_char>() };
            let label = if label_ptr.is_null() {
                String::new()
            } else {
                unsafe { CStr::from_ptr(label_ptr) }
                    .to_string_lossy()
                    .into_owned()
            };
            let key = unsafe { (self.api.usb_key)(record.cast()) };
            if !key.is_null() {
                let key_text = unsafe { CStr::from_ptr(key) }
                    .to_string_lossy()
                    .into_owned();
                if !key_text.is_empty() && key_text.len() <= 2048 {
                    devices.push(UsbDevice {
                        label,
                        key: key_text,
                    });
                }
                unsafe { free(key.cast()) };
            }
            unsafe { (self.api.usb_free_fields)(record.cast()) };
        }
        if !records.is_null() {
            unsafe { free(records) };
        }
        Ok(devices)
    }

    fn open_usb(
        request_id: u64,
        device_key: String,
        device_id: String,
        events: Sender<Event>,
    ) -> Result<Self, &'static str> {
        if device_key.is_empty() || device_key.len() > 2048 || device_id != "USB" {
            return Err("invalid_usb_request");
        }
        let mut session = Self::new(request_id, events)?;
        if !session
            .enumerate_usb()?
            .iter()
            .any(|device| device.key == device_key)
        {
            return Err("usb_device_not_present");
        }
        let key = CString::new(device_key).map_err(|_| "invalid_usb_request")?;
        let id = c"USB";
        let mut config = [0u32; 36];
        config[0] = 5;
        config[1] = id.as_ptr() as u32;
        let config_bytes = config.as_mut_ptr().cast::<u8>();
        let properties = unsafe { config_bytes.add(8).cast::<c_void>() };
        let parsed = unsafe { (session.api.usb_parse_key)(key.as_ptr(), properties) };
        if parsed == 0 {
            unsafe { (session.api.usb_free_fields)(properties) };
            return Err("invalid_usb_device_key");
        }
        unsafe {
            (session.api.usb_vector_init)(config_bytes.add(0x70).cast());
            *config_bytes.add(0x88).cast::<u16>() = 0x100;
        }
        let handle = unsafe { (session.api.open)(config.as_ptr()) };
        unsafe { (session.api.usb_free_fields)(properties) };
        if handle.is_null() {
            return Err("usb_open_failed");
        }
        session.handle = handle;
        Ok(session)
    }

    fn connect(&mut self, ticket: RemoteTicket) -> Result<(), &'static str> {
        ticket.validate()?;
        let url = CString::new(ticket.url).map_err(|_| "invalid_ticket_url")?;
        let host = CString::new(ticket.host).map_err(|_| "invalid_ticket_identity")?;
        let thumbprint =
            CString::new(ticket.ssl_thumbprint).map_err(|_| "invalid_ticket_identity")?;
        let proxy = ticket
            .proxy
            .map(CString::new)
            .transpose()
            .map_err(|_| "invalid_proxy")?;
        self._ssl_config[..host.as_bytes_with_nul().len()]
            .copy_from_slice(host.as_bytes_with_nul());
        self._ssl_config[0x200..0x200 + thumbprint.as_bytes_with_nul().len()]
            .copy_from_slice(thumbprint.as_bytes_with_nul());
        self._strings.push(url);
        self._strings.push(host);
        self._strings.push(thumbprint);
        if let Some(proxy) = proxy {
            self._strings.push(proxy);
        }
        let proxy_ptr = self
            ._strings
            .get(3)
            .map_or(std::ptr::null(), |proxy| proxy.as_ptr());
        self.init_connection()?;
        unsafe {
            let transport = Transport {
                kind: 3,
                url: self._strings[0].as_ptr(),
                ssl_config: self._ssl_config.as_ptr(),
                proxy: proxy_ptr,
                extra: std::ptr::null(),
            };
            self.callback.state.store(1, Ordering::Release);
            (self.api.connect)(
                (&transport as *const Transport).cast(),
                self.handle,
                on_disconnected,
                on_connected,
                (&mut *self.callback as *mut CallbackContext).cast(),
            );
        }
        Ok(())
    }

    fn poll(&self) {
        if self.poll_initialized {
            unsafe { (self.api.poll_timeout)(0, 0, 0, 50_000) };
        } else {
            thread::sleep(Duration::from_millis(50));
        }
    }

    fn disconnect_and_close(&mut self) {
        if self.cleaned {
            return;
        }
        let until = Instant::now() + Duration::from_secs(5);
        let mut sent_disconnect = false;
        while !self.handle.is_null() && matches!(self.callback.state.load(Ordering::Acquire), 1 | 2)
        {
            if self.callback.state.load(Ordering::Acquire) == 2 && !sent_disconnect {
                unsafe { (self.api.disconnect)(self.handle) };
                sent_disconnect = true;
            }
            if Instant::now() >= until {
                error(self.callback.request_id, "native_disconnect_timeout");
                // The DLL may still own the callback pointer. Exiting the
                // isolated helper lets Windows close its socket/file handles.
                std::process::exit(3);
            }
            self.poll();
        }
        if !self.handle.is_null() {
            unsafe { (self.api.close)(self.handle) };
        }
        self.handle = std::ptr::null_mut();
        unsafe {
            if self.remote_usb_initialized {
                (self.api.usb_cleanup)();
            }
            if self.usb_enumarb_initialized {
                (self.api.usb_enumarb_cleanup)();
            }
            if self.usb_enum_initialized {
                (self.api.usb_enum_cleanup)();
            }
            if self.usb_arb_initialized {
                (self.api.usb_arb_cleanup)(std::ptr::null_mut());
            }
            if self.worker_initialized {
                (self.api.worker_exit)();
            }
            if self.ssl_initialized {
                (self.api.ssl_exit)();
            }
            if self.socket_initialized {
                WSACleanup();
            }
            (self.api.aio_cleanup)();
            // Poll_Exit blocks in the installed 12.0.2 DLL after this
            // connection closes. Poll state is process-local and the helper
            // exits after Stopped, so Windows reclaims it on process exit.
        }
        self.cleaned = true;
    }
}

impl Drop for NativeSession {
    fn drop(&mut self) {
        if !self.cleaned {
            self.disconnect_and_close();
        }
    }
}

enum Input {
    Request(Request),
    Malformed,
    End,
}

fn read_commands(sender: Sender<Input>) {
    let mut stdin = io::stdin().lock();
    let mut line = Vec::new();
    let mut oversized = false;
    let mut chunk = [0u8; 4096];
    loop {
        let size = match stdin.read(&mut chunk) {
            Ok(size) => size,
            Err(_) => {
                let _ = sender.send(Input::End);
                return;
            }
        };
        if size == 0 {
            let _ = sender.send(Input::End);
            return;
        }
        for byte in &chunk[..size] {
            if *byte == b'\n' {
                let request = if oversized {
                    Input::Malformed
                } else {
                    serde_json::from_slice::<Request>(&line)
                        .map(Input::Request)
                        .unwrap_or(Input::Malformed)
                };
                if sender.send(request).is_err() {
                    return;
                }
                line.clear();
                oversized = false;
            } else if oversized {
                continue;
            } else if line.len() < MAX_LINE_BYTES {
                line.push(*byte);
            } else {
                // Discard oversized lines without ever echoing secret fields.
                line.clear();
                oversized = true;
            }
        }
    }
}

fn emit(event: Event) {
    let mut output = io::stdout().lock();
    if serde_json::to_writer(&mut output, &event).is_ok() {
        let _ = output.write_all(b"\n");
        let _ = output.flush();
    }
}

fn error(request_id: u64, code: &'static str) {
    emit(Event::Error {
        request_id,
        code: code.to_owned(),
    });
}

pub fn run() {
    emit(Event::Ready {
        ipc_version: IPC_VERSION,
    });
    let (input_tx, input_rx): (Sender<Input>, Receiver<Input>) = mpsc::channel();
    let (event_tx, event_rx): (Sender<Event>, Receiver<Event>) = mpsc::channel();
    thread::spawn(move || read_commands(input_tx));
    let mut session: Option<NativeSession> = None;
    loop {
        while let Ok(event) = event_rx.try_recv() {
            emit(event);
        }
        let input = input_rx.try_recv();
        if let Ok(Input::Request(request)) = &input {
            let remote = match request {
                Request::OpenIso {
                    request_id, ticket, ..
                }
                | Request::OpenUsb {
                    request_id, ticket, ..
                } => Some((*request_id, ticket)),
                _ => None,
            };
            if let Some((request_id, ticket)) = remote {
                if let Err(code) = ticket.validate() {
                    error(request_id, code);
                    continue;
                }
            }
        }
        match input {
            Ok(Input::Request(Request::OpenIso {
                request_id,
                path,
                device_id,
                ticket,
            })) => {
                if session.is_some() {
                    error(request_id, "device_already_open");
                    continue;
                }
                match NativeSession::open_iso(request_id, path, device_id, event_tx.clone()) {
                    Ok(mut opened) => {
                        emit(Event::Opened { request_id });
                        match opened.connect(ticket) {
                            Ok(()) => {
                                emit(Event::Connecting { request_id });
                                session = Some(opened);
                            }
                            Err(code) => error(request_id, code),
                        }
                    }
                    Err(code) => error(request_id, code),
                }
            }
            Ok(Input::Request(Request::OpenUsb {
                request_id,
                device_key,
                device_id,
                ticket,
            })) => {
                if session.is_some() {
                    error(request_id, "device_already_open");
                    continue;
                }
                match NativeSession::open_usb(request_id, device_key, device_id, event_tx.clone()) {
                    Ok(mut opened) => {
                        emit(Event::Opened { request_id });
                        match opened.connect(ticket) {
                            Ok(()) => {
                                emit(Event::Connecting { request_id });
                                session = Some(opened);
                            }
                            Err(code) => error(request_id, code),
                        }
                    }
                    Err(code) => error(request_id, code),
                }
            }
            Ok(Input::Request(Request::ListUsb { request_id })) => {
                if session.is_some() {
                    error(request_id, "device_already_open");
                    continue;
                }
                match NativeSession::new(request_id, event_tx.clone())
                    .and_then(|mut native| native.enumerate_usb())
                {
                    Ok(devices) => emit(Event::UsbDevices {
                        request_id,
                        devices,
                    }),
                    Err(code) => error(request_id, code),
                }
                emit(Event::Stopped { request_id });
                return;
            }
            Ok(Input::Request(Request::Disconnect { request_id })) => {
                if let Some(mut current) = session.take() {
                    current.disconnect_and_close();
                    emit(Event::Stopped { request_id });
                    return;
                } else {
                    error(request_id, "device_not_open");
                }
            }
            Ok(Input::Request(Request::Shutdown { request_id })) => {
                drop(session);
                emit(Event::Stopped { request_id });
                return;
            }
            Ok(Input::Malformed) => error(0, "invalid_ipc_request"),
            Ok(Input::End) | Err(mpsc::TryRecvError::Disconnected) => {
                drop(session);
                return;
            }
            Err(mpsc::TryRecvError::Empty) => {
                if let Some(current) = session.as_ref() {
                    current.poll();
                } else {
                    thread::sleep(Duration::from_millis(20));
                }
            }
        }
    }
}
