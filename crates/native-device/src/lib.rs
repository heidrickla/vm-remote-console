//! Protocol shared by the 64-bit application and the 32-bit device helper.
//! Each JSON line is bounded by the helper and never contains a login password.

use serde::{Deserialize, Serialize};
use url::Url;

pub const IPC_VERSION: u32 = 1;
pub const MAX_LINE_BYTES: usize = 16 * 1024;

/// A short-lived remote-device ticket obtained by the parent from vCenter.
/// Do not derive Debug: this structure includes a bearer URL.
#[derive(Clone, Deserialize, Serialize)]
pub struct RemoteTicket {
    pub url: String,
    pub host: String,
    pub ssl_thumbprint: String,
    #[serde(default)]
    pub proxy: Option<String>,
}

impl RemoteTicket {
    /// Validate the fields before any native DLL call. The certificate pin is
    /// still checked by VMware's WebSocket transport during the TLS handshake.
    pub fn validate(&self) -> Result<(), &'static str> {
        let url = Url::parse(&self.url).map_err(|_| "invalid_ticket_url")?;
        if url.scheme() != "wss"
            || url.host_str().is_none()
            || url.port_or_known_default().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
            || self.url.len() > 4096
        {
            return Err("invalid_ticket_url");
        }
        if self.host.is_empty()
            || self.host.len() > 255
            || self.host.as_bytes().contains(&0)
            || self.ssl_thumbprint.len() != 59
            || !self
                .ssl_thumbprint
                .split(':')
                .all(|part| part.len() == 2 && part.bytes().all(|byte| byte.is_ascii_hexdigit()))
            || self.ssl_thumbprint.split(':').count() != 20
        {
            return Err("invalid_ticket_identity");
        }
        if self.proxy.is_some() {
            return Err("native_proxy_unsupported");
        }
        Ok(())
    }
}

/// Requests are one JSON line apiece on the helper's stdin. The helper handles
/// one open remote device per process, so no request can switch hosts midway.
#[derive(Deserialize, Serialize)]
#[serde(tag = "command", rename_all = "snake_case")]
pub enum Request {
    OpenIso {
        request_id: u64,
        path: String,
        device_id: String,
        ticket: RemoteTicket,
    },
    OpenUsb {
        request_id: u64,
        device_key: String,
        device_id: String,
        ticket: RemoteTicket,
    },
    ListUsb {
        request_id: u64,
    },
    Disconnect {
        request_id: u64,
    },
    Shutdown {
        request_id: u64,
    },
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct UsbDevice {
    /// VMware's opaque device key, returned by the local USB enumerator.
    pub key: String,
    pub label: String,
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    Ready {
        ipc_version: u32,
    },
    Opened {
        request_id: u64,
    },
    Connecting {
        request_id: u64,
    },
    Connected {
        request_id: u64,
    },
    Disconnected {
        request_id: u64,
        reason: u32,
        subreason: u32,
    },
    UsbDevices {
        request_id: u64,
        devices: Vec<UsbDevice>,
    },
    Error {
        request_id: u64,
        code: String,
    },
    Stopped {
        request_id: u64,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_ticket() -> RemoteTicket {
        RemoteTicket {
            url: "wss://127.0.0.1:443/ticket/opaque".into(),
            host: "127.0.0.1".into(),
            ssl_thumbprint: "AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD".into(),
            proxy: None,
        }
    }

    #[test]
    fn only_secure_bounded_ticket_is_accepted() {
        let mut ticket = valid_ticket();
        assert!(ticket.validate().is_ok());
        ticket.url = "ws://127.0.0.1/ticket/opaque".into();
        assert_eq!(ticket.validate(), Err("invalid_ticket_url"));
        ticket.url = "wss://user:password@127.0.0.1/ticket/opaque".into();
        assert_eq!(ticket.validate(), Err("invalid_ticket_url"));
        ticket.url = "wss://127.0.0.1:443/ticket/opaque".into();
        ticket.proxy = Some("http://127.0.0.1:3128".into());
        assert_eq!(ticket.validate(), Err("native_proxy_unsupported"));
    }

    #[test]
    fn ticket_url_rejects_each_unsafe_component_and_size_boundary() {
        let base = valid_ticket();
        for (case, url) in [
            ("cleartext", "ws://127.0.0.1/ticket".to_owned()),
            ("username only", "wss://user@127.0.0.1/ticket".to_owned()),
            (
                "password only",
                "wss://:password@127.0.0.1/ticket".to_owned(),
            ),
            ("fragment", "wss://127.0.0.1/ticket#secret".to_owned()),
            ("oversized", format!("wss://127.0.0.1/{}", "x".repeat(4096))),
        ] {
            let mut ticket = base.clone();
            ticket.url = url;
            assert_eq!(ticket.validate(), Err("invalid_ticket_url"), "{case}");
        }
        let mut boundary = base;
        boundary.url = format!(
            "wss://127.0.0.1/{}",
            "x".repeat(4096 - "wss://127.0.0.1/".len())
        );
        assert_eq!(boundary.url.len(), 4096);
        assert!(boundary.validate().is_ok());
    }

    #[test]
    fn ticket_identity_rejects_each_unsafe_component() {
        let base = valid_ticket();
        let mut cases = Vec::new();
        let mut empty_host = base.clone();
        empty_host.host.clear();
        cases.push(("empty host", empty_host));
        let mut long_host = base.clone();
        long_host.host = "h".repeat(256);
        cases.push(("host exceeds native buffer", long_host));
        let mut nul_host = base.clone();
        nul_host.host = "host\0suffix".into();
        cases.push(("NUL host", nul_host));
        let mut short_pin = base.clone();
        short_pin.ssl_thumbprint.pop();
        cases.push(("short pin", short_pin));
        let mut non_hex_pin = base.clone();
        non_hex_pin.ssl_thumbprint.replace_range(..2, "GG");
        cases.push(("non-hex pin", non_hex_pin));
        let mut wrong_delimiter = base.clone();
        wrong_delimiter.ssl_thumbprint = wrong_delimiter.ssl_thumbprint.replace(':', "-");
        cases.push(("wrong pin delimiter", wrong_delimiter));
        for (case, ticket) in cases {
            assert_eq!(ticket.validate(), Err("invalid_ticket_identity"), "{case}");
        }
        let mut boundary = base;
        boundary.host = "h".repeat(255);
        boundary.ssl_thumbprint.make_ascii_lowercase();
        assert!(boundary.validate().is_ok());
    }
}
