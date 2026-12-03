//! TCP tunnels for console and REST connections.

use base64::Engine;
use std::{fmt, io, net::Ipv6Addr, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_HTTP_HEADER: usize = 8192;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyKind {
    HttpConnect,
    Socks5,
}

#[derive(Clone)]
pub struct ProxyConfig {
    pub kind: ProxyKind,
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub password: Option<String>,
}

impl fmt::Debug for ProxyConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProxyConfig")
            .field("kind", &self.kind)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "[redacted]"))
            .finish()
    }
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}
fn rejected(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, message)
}

fn validate_host(host: &str) -> io::Result<()> {
    let bare = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host);
    if bare.is_empty()
        || host.len() > 253
        || ((host.contains(':') || host != bare) && bare.parse::<Ipv6Addr>().is_err())
        || ((host.contains('[') || host.contains(']')) && bare == host)
        || host
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '/' | '@' | '\\'))
    {
        return Err(invalid("invalid proxy or destination host"));
    }
    Ok(())
}

/// Validate a transport destination and return its unbracketed host literal.
pub fn destination_host(host: &str) -> io::Result<&str> {
    validate_host(host)?;
    Ok(bare_host(host))
}

fn bare_host(host: &str) -> &str {
    host.strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host)
}

impl ProxyConfig {
    pub fn validate(&self) -> io::Result<()> {
        validate_host(&self.host)?;
        if self.port == 0 {
            return Err(invalid("proxy port must be nonzero"));
        }
        if self.password.is_some() != self.username.is_some() {
            return Err(invalid(
                "proxy credentials must include username and password",
            ));
        }
        if let (Some(user), Some(pass)) = (&self.username, &self.password) {
            if user.is_empty()
                || user.len() > 255
                || pass.len() > 255
                || user.bytes().any(|b| b < 32 || b == 127 || b == b':')
                || pass.bytes().any(|b| b < 32 || b == 127)
            {
                return Err(invalid("invalid proxy credentials"));
            }
        }
        Ok(())
    }
}

/// Open a direct TCP connection or a tunnel. DNS for the destination is done by
/// the proxy when one is configured.
pub async fn connect(proxy: Option<&ProxyConfig>, host: &str, port: u16) -> io::Result<TcpStream> {
    validate_host(host)?;
    if port == 0 {
        return Err(invalid("destination port must be nonzero"));
    }
    if let Some(proxy) = proxy {
        proxy.validate()?;
    }
    let endpoint = proxy.map_or_else(|| (bare_host(host), port), |p| (bare_host(&p.host), p.port));
    let mut stream = timeout(CONNECT_TIMEOUT, TcpStream::connect(endpoint))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "TCP connection timed out"))??;
    if let Some(proxy) = proxy {
        timeout(HANDSHAKE_TIMEOUT, async {
            match proxy.kind {
                ProxyKind::HttpConnect => http_connect(&mut stream, proxy, host, port).await,
                ProxyKind::Socks5 => socks5_connect(&mut stream, proxy, host, port).await,
            }
        })
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "proxy handshake timed out"))??;
    }
    Ok(stream)
}

async fn http_connect(
    stream: &mut TcpStream,
    proxy: &ProxyConfig,
    host: &str,
    port: u16,
) -> io::Result<()> {
    let host = bare_host(host);
    let authority = if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    let mut request = format!(
        "CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\nProxy-Connection: Keep-Alive\r\n"
    );
    if let (Some(user), Some(pass)) = (&proxy.username, &proxy.password) {
        let encoded = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}"));
        request.push_str(&format!("Proxy-Authorization: Basic {encoded}\r\n"));
    }
    request.push_str("\r\n");
    stream.write_all(request.as_bytes()).await?;
    let mut head = Vec::new();
    while head.len() < MAX_HTTP_HEADER {
        let mut byte = [0];
        stream.read_exact(&mut byte).await?;
        head.push(byte[0]);
        if head.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    if !head.ends_with(b"\r\n\r\n") {
        return Err(invalid("proxy response headers too large"));
    }
    let first = head.split(|b| *b == b'\n').next().unwrap_or_default();
    let accepted = first.starts_with(b"HTTP/1.1 200 ")
        || first.starts_with(b"HTTP/1.0 200 ")
        || first.ends_with(b" 200\r");
    if !accepted {
        return Err(rejected("HTTP proxy refused tunnel"));
    }
    Ok(())
}

async fn socks5_connect(
    stream: &mut TcpStream,
    proxy: &ProxyConfig,
    host: &str,
    port: u16,
) -> io::Result<()> {
    let auth = proxy.username.is_some();
    stream
        .write_all(if auth { &[5, 1, 2] } else { &[5, 1, 0] })
        .await?;
    let mut choice = [0; 2];
    stream.read_exact(&mut choice).await?;
    if choice != [5, if auth { 2 } else { 0 }] {
        return Err(rejected("SOCKS5 authentication method refused"));
    }
    if let (Some(user), Some(pass)) = (&proxy.username, &proxy.password) {
        let mut data = vec![1, user.len() as u8];
        data.extend_from_slice(user.as_bytes());
        data.push(pass.len() as u8);
        data.extend_from_slice(pass.as_bytes());
        stream.write_all(&data).await?;
        let mut result = [0; 2];
        stream.read_exact(&mut result).await?;
        if result != [1, 0] {
            return Err(rejected("SOCKS5 credentials refused"));
        }
    }
    let host = bare_host(host);
    let mut request = vec![5, 1, 0];
    if let Ok(ip) = host.parse::<Ipv6Addr>() {
        request.push(4);
        request.extend_from_slice(&ip.octets());
    } else {
        let bytes = host.as_bytes();
        if bytes.len() > 255 {
            return Err(invalid("SOCKS5 destination host too long"));
        }
        request.extend_from_slice(&[3, bytes.len() as u8]);
        request.extend_from_slice(bytes);
    }
    request.extend_from_slice(&port.to_be_bytes());
    stream.write_all(&request).await?;
    let mut header = [0; 4];
    stream.read_exact(&mut header).await?;
    if header[0] != 5 || header[2] != 0 || header[1] != 0 {
        return Err(rejected("SOCKS5 tunnel refused"));
    }
    let n = match header[3] {
        1 => 4,
        4 => 16,
        3 => {
            let mut len = [0];
            stream.read_exact(&mut len).await?;
            len[0] as usize
        }
        _ => return Err(invalid("invalid SOCKS5 reply")),
    };
    let mut address = vec![0; n + 2];
    stream.read_exact(&mut address).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    fn config(kind: ProxyKind, port: u16) -> ProxyConfig {
        ProxyConfig {
            kind,
            host: "127.0.0.1".into(),
            port,
            username: None,
            password: None,
        }
    }

    #[test]
    fn host_validation_rejects_unsafe_authorities_and_preserves_valid_forms() {
        let longest_host = [
            "h".repeat(63),
            "h".repeat(63),
            "h".repeat(63),
            "h".repeat(61),
        ]
        .join(".");
        assert_eq!(longest_host.len(), 253);
        for host in ["vm.example.com", "127.0.0.1", "::1", "[::1]", &longest_host] {
            assert!(validate_host(host).is_ok(), "valid authority rejected");
        }
        for host in [
            "",
            "[::1",
            "::1]",
            "[vm.example.com]",
            "host[example",
            "host]example",
            "vm:443",
            "a/b",
            "a@b",
            "a\\b",
        ] {
            assert_eq!(
                validate_host(host).unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
        }
        assert!(validate_host(&format!("{longest_host}h")).is_err());
        for byte in (0u8..=32).chain(std::iter::once(127)) {
            let host = format!("vm{}internal", char::from(byte));
            assert!(
                validate_host(&host).is_err(),
                "unsafe authority byte {byte}"
            );
        }
    }

    #[test]
    fn proxy_credentials_validate_independently_at_protocol_byte_limits() {
        for kind in [ProxyKind::HttpConnect, ProxyKind::Socks5] {
            let mut proxy = config(kind, 443);
            assert!(proxy.validate().is_ok());
            proxy.port = 0;
            assert!(proxy.validate().is_err());
            proxy.port = 443;
            for (username, password) in [
                (Some("user".into()), None),
                (None, Some("password".into())),
                (Some(String::new()), Some("password".into())),
                (Some("u".repeat(256)), Some("password".into())),
                (Some("user".into()), Some("p".repeat(256))),
                (Some("user:name".into()), Some("password".into())),
            ] {
                proxy.username = username;
                proxy.password = password;
                assert_eq!(
                    proxy.validate().unwrap_err().kind(),
                    io::ErrorKind::InvalidInput
                );
            }
            for (username, password) in [
                ("u".repeat(255), "p".repeat(255)),
                ("user".into(), String::new()),
                (" user ".into(), "password: with spaces".into()),
                (format!("{}é", "u".repeat(253)), "password".into()),
            ] {
                proxy.username = Some(username);
                proxy.password = Some(password);
                assert!(proxy.validate().is_ok(), "valid credentials rejected");
            }
            for byte in (0u8..32).chain(std::iter::once(127)) {
                proxy.username = Some(format!("user{}name", char::from(byte)));
                proxy.password = Some("password".into());
                assert!(proxy.validate().is_err(), "unsafe username byte {byte}");
                proxy.username = Some("user".into());
                proxy.password = Some(format!("pass{}word", char::from(byte)));
                assert!(proxy.validate().is_err(), "unsafe password byte {byte}");
            }
        }
    }

    #[tokio::test]
    async fn http_connect_uses_destination_and_redacts_authentication() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut config = config(
            ProxyKind::HttpConnect,
            listener.local_addr().unwrap().port(),
        );
        config.username = Some("fixture-user".into());
        config.password = Some("fixture-password".into());
        assert!(!format!("{config:?}").contains("fixture-password"));
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                let mut byte = [0];
                socket.read_exact(&mut byte).await.unwrap();
                request.push(byte[0]);
            }
            socket
                .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                .await
                .unwrap();
            String::from_utf8(request).unwrap()
        });
        connect(Some(&config), "vm.example.com", 443).await.unwrap();
        let request = server.await.unwrap();
        assert!(request.starts_with("CONNECT vm.example.com:443 HTTP/1.1\r\n"));
        assert!(request.contains("Proxy-Authorization: Basic "));
        assert!(!request.contains("fixture-password"));
    }

    #[tokio::test]
    async fn socks5_uses_remote_dns_and_authentication() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut config = config(ProxyKind::Socks5, listener.local_addr().unwrap().port());
        config.username = Some("user".into());
        config.password = Some("pass".into());
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut greeting = [0; 3];
            socket.read_exact(&mut greeting).await.unwrap();
            assert_eq!(greeting, [5, 1, 2]);
            socket.write_all(&[5, 2]).await.unwrap();
            let mut auth = [0; 11];
            socket.read_exact(&mut auth).await.unwrap();
            assert_eq!(&auth, b"\x01\x04user\x04pass");
            socket.write_all(&[1, 0]).await.unwrap();
            let mut prefix = [0; 5];
            socket.read_exact(&mut prefix).await.unwrap();
            assert_eq!(prefix, [5, 1, 0, 3, 14]);
            let mut rest = [0; 16];
            socket.read_exact(&mut rest).await.unwrap();
            assert_eq!(&rest, b"vm.example.com\x01\xbb");
            socket
                .write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0])
                .await
                .unwrap();
        });
        connect(Some(&config), "vm.example.com", 443).await.unwrap();
        server.await.unwrap();
    }

    #[tokio::test]
    async fn invalid_configuration_is_rejected_before_network() {
        let mut config = config(ProxyKind::HttpConnect, 1);
        config.username = Some("user".into());
        config.password = Some("bad\r\nInjected: yes".into());
        assert_eq!(
            connect(Some(&config), "vm.example.com", 443)
                .await
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
    }

    #[tokio::test]
    async fn bracketed_ipv6_destination_uses_correct_proxy_address_form() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let config = config(ProxyKind::Socks5, listener.local_addr().unwrap().port());
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut greeting = [0; 3];
            socket.read_exact(&mut greeting).await.unwrap();
            socket.write_all(&[5, 0]).await.unwrap();
            let mut request = [0; 22];
            socket.read_exact(&mut request).await.unwrap();
            assert_eq!(&request[..4], &[5, 1, 0, 4]);
            assert_eq!(&request[4..20], &Ipv6Addr::LOCALHOST.octets());
            assert_eq!(&request[20..], &443u16.to_be_bytes());
            socket
                .write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0])
                .await
                .unwrap();
        });
        connect(Some(&config), "[::1]", 443).await.unwrap();
        server.await.unwrap();
        assert!(validate_host("[other]").is_err());
    }

    #[tokio::test]
    async fn bracketed_ipv6_http_authority_is_not_double_bracketed() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let config = config(
            ProxyKind::HttpConnect,
            listener.local_addr().unwrap().port(),
        );
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                let mut byte = [0];
                socket.read_exact(&mut byte).await.unwrap();
                request.push(byte[0]);
            }
            assert!(String::from_utf8(request)
                .unwrap()
                .starts_with("CONNECT [::1]:443 HTTP/1.1\r\n"));
            socket
                .write_all(b"HTTP/1.1 200 Connected\r\n\r\n")
                .await
                .unwrap();
        });
        connect(Some(&config), "[::1]", 443).await.unwrap();
        server.await.unwrap();
    }
}
