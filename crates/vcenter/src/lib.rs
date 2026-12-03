//! vCenter REST client: session login, console tickets, power operations,
//! VM inventory, CD-ROM device changes, datastore file browsing, snapshots.

use base64::Engine;
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Bytes;
use hyper::header::HeaderValue;
use hyper::{Method, Request, StatusCode};
use hyper_util::client::legacy::connect::{Connected, Connection};
use hyper_util::client::legacy::Client;
use hyper_util::rt::{TokioExecutor, TokioIo};
use mks::proxy::{self, ProxyConfig};
use mks::tls::{build_client_config, TlsPolicy};
use std::{
    future::Future,
    io,
    pin::Pin,
    task::{Context, Poll},
};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tower_service::Service;

#[derive(Clone)]
struct ProxyConnector {
    proxy: Option<ProxyConfig>,
}

struct ProxyStream(tokio::net::TcpStream);

impl Connection for ProxyStream {
    fn connected(&self) -> Connected {
        Connected::new()
    }
}

impl AsyncRead for ProxyStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

impl AsyncWrite for ProxyStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

impl Service<http::Uri> for ProxyConnector {
    type Response = TokioIo<ProxyStream>;
    type Error = io::Error;
    type Future = Pin<Box<dyn Future<Output = io::Result<Self::Response>> + Send>>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
    fn call(&mut self, uri: http::Uri) -> Self::Future {
        let proxy = self.proxy.clone();
        Box::pin(async move {
            let host = uri.host().ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "missing destination host")
            })?;
            let port = uri
                .port_u16()
                .unwrap_or(if uri.scheme_str() == Some("https") {
                    443
                } else {
                    80
                });
            Ok(TokioIo::new(ProxyStream(
                proxy::connect(proxy.as_ref(), host, port).await?,
            )))
        })
    }
}
use serde::{Deserialize, Serialize};
use url::Url;

pub mod settings;

#[derive(Debug, thiserror::Error)]
pub enum VcError {
    #[error("certificate not verified (thumbprint {0})")]
    UnverifiedCert(String),
    #[error("http error: {0}")]
    Http(String),
    #[error("request failed: {0}")]
    Request(String),
    #[error("api error {status}: {body}")]
    Api { status: u16, body: String },
    #[error("not logged in")]
    NotLoggedIn,
    #[error("bad response body: {0}")]
    Body(String),
}

impl VcError {
    pub fn unverified_thumbprint(&self) -> Option<String> {
        match self {
            VcError::UnverifiedCert(t) => Some(t.clone()),
            _ => None,
        }
    }

    /// Whether the server rejected authentication rather than VM privileges.
    pub fn is_authentication_error(&self) -> bool {
        matches!(
            self,
            VcError::NotLoggedIn | VcError::Api { status: 401, .. }
        ) || matches!(self, VcError::Api { status: 403, body } if body == "Unauthenticated")
    }
}

fn api_error_type(bytes: &[u8]) -> Option<&'static str> {
    let value: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let vapi = value.get("error_type").and_then(serde_json::Value::as_str);
    let vi = value.get("_typeName").and_then(serde_json::Value::as_str);
    match (vapi, vi) {
        (Some("UNAUTHORIZED"), _) | (_, Some("NoPermission")) => Some("Unauthorized"),
        (Some("UNAUTHENTICATED"), _) | (_, Some("NotAuthenticated" | "AuthenticationRequired")) => {
            Some("Unauthenticated")
        }
        _ => None,
    }
}

pub(crate) fn authentication_response(status: StatusCode, bytes: &[u8]) -> bool {
    status == StatusCode::UNAUTHORIZED
        || (status == StatusCode::FORBIDDEN && api_error_type(bytes) == Some("Unauthenticated"))
}

pub(crate) fn api_error(status: StatusCode, bytes: &[u8]) -> VcError {
    VcError::Api {
        status: status.as_u16(),
        body: api_error_type(bytes)
            .unwrap_or_else(|| status.canonical_reason().unwrap_or("Request rejected"))
            .into(),
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct VmSummary {
    #[serde(rename = "vm")]
    pub id: String,
    pub name: String,
    pub power_state: String,
    #[serde(default)]
    pub cpu_count: Option<i64>,
    #[serde(rename = "memory_size_MiB", default)]
    pub memory_size_mib: Option<i64>,
    #[serde(default, alias = "guest_OS")]
    pub guest_os: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ConsoleTicket {
    pub ticket: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CdromDevice {
    pub cdrom: String,
    #[serde(default)]
    pub backing: Option<CdromBacking>,
    #[serde(rename = "start_connected", default)]
    pub start_connected: bool,
    #[serde(rename = "allow_guest_control", default)]
    pub allow_guest_control: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct CdromBacking {
    #[serde(rename = "type")]
    pub backing_type: String,
    #[serde(rename = "iso_file", default, skip_serializing_if = "Option::is_none")]
    pub iso_file: Option<String>,
    #[serde(
        rename = "auto_detect",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub auto_detect: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DatastoreInfo {
    pub datastore: String,
    pub name: String,
    #[serde(rename = "type", default)]
    pub datastore_type: String,
    #[serde(rename = "free_space", default)]
    pub free_space: Option<i64>,
    #[serde(rename = "capacity", default)]
    pub capacity: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DatastoreFile {
    pub filename: String,
    #[serde(rename = "file_size", default)]
    pub file_size: i64,
    #[serde(rename = "file_type", default)]
    pub file_type: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SnapshotInfo {
    pub snapshot: String,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(rename = "create_time", default)]
    pub create_time: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GuestIdentity {
    #[serde(rename = "full_name", default)]
    pub full_name: Option<String>,
    #[serde(rename = "family", default)]
    pub family: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct PowerInfo {
    #[serde(default)]
    pub state: Option<String>,
    #[serde(rename = "clean_power_operation", default)]
    pub clean_power_operation: Option<String>,
}

pub struct VCenterClient {
    base: Url,
    http: Client<hyper_rustls::HttpsConnector<ProxyConnector>, Full<Bytes>>,
    session_id: Option<String>,
    vi_session_id: Option<String>,
    vi_session_manager: Option<String>,
    username: String,
    password: String,
    authentication_failed: bool,
}

impl VCenterClient {
    /// Create a client for a vCenter REST base like `https://host/`.
    pub fn new(base: Url, policy: TlsPolicy, username: String, password: String) -> Self {
        Self::new_with_proxy(base, policy, username, password, None)
    }

    pub fn new_with_proxy(
        base: Url,
        policy: TlsPolicy,
        username: String,
        password: String,
        proxy: Option<ProxyConfig>,
    ) -> Self {
        let config = match &policy {
            TlsPolicy::System => build_client_config(None),
            TlsPolicy::AcceptThumbprint(_) => build_client_config(Some(policy.clone())),
        };
        let https = hyper_rustls::HttpsConnectorBuilder::new()
            .with_tls_config(config)
            .https_or_http()
            .enable_http1()
            .wrap_connector(ProxyConnector { proxy });
        let http = Client::builder(TokioExecutor::new()).build(https);
        Self {
            base,
            http,
            session_id: None,
            vi_session_id: None,
            vi_session_manager: None,
            username,
            password,
            authentication_failed: false,
        }
    }

    pub fn is_logged_in(&self) -> bool {
        self.session_id.is_some()
    }

    pub fn host(&self) -> String {
        self.base.host_str().unwrap_or_default().to_string()
    }

    fn api_url(&self, path: &str) -> Result<Url, VcError> {
        self.base
            .join(path.trim_start_matches('/'))
            .map_err(|_| VcError::Http("invalid API path".into()))
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> Result<(StatusCode, Vec<u8>), VcError> {
        tokio::time::timeout(
            std::time::Duration::from_secs(30),
            self.send_inner(method, path, body),
        )
        .await
        .map_err(|_| VcError::Request("request timed out after 30 seconds".into()))?
    }

    async fn send_inner(
        &self,
        method: Method,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> Result<(StatusCode, Vec<u8>), VcError> {
        let url = self.api_url(path)?;
        let login = method == Method::POST && path == "/api/session";
        let mut builder = Request::builder().method(method).uri(url.as_str());
        let headers = builder.headers_mut().expect("headers available");
        headers.insert("accept", HeaderValue::from_static("application/json"));
        headers.insert("content-type", HeaderValue::from_static("application/json"));
        if login {
            let encoded = base64::engine::general_purpose::STANDARD
                .encode(format!("{}:{}", self.username, self.password));
            let mut value = HeaderValue::from_str(&format!("Basic {encoded}"))
                .map_err(|_| VcError::Http("invalid authorization header".into()))?;
            value.set_sensitive(true);
            headers.insert("authorization", value);
        } else if let Some(sid) = &self.session_id {
            let mut value = HeaderValue::from_str(sid)
                .map_err(|_| VcError::Body("invalid session token".into()))?;
            value.set_sensitive(true);
            headers.insert("vmware-api-session-id", value);
        }
        let req = builder
            .body(Full::new(Bytes::from(
                body.map(|b| b.to_string()).unwrap_or_default(),
            )))
            .map_err(|_| VcError::Http("invalid API request".into()))?;

        let resp = self.http.request(req).await.map_err(|e| {
            // surface unverified-cert thumbprints through hyper-rustls errors
            if let Some(fp) = mks::tls::unverified_thumbprint(&e) {
                return VcError::UnverifiedCert(fp);
            }
            VcError::Request("transport failed".into())
        })?;
        let status = resp.status();
        let bytes = Limited::new(resp.into_body(), 16 * 1024 * 1024)
            .collect()
            .await
            .map_err(|_| VcError::Request("response body could not be read".into()))?
            .to_bytes();
        Ok((status, bytes.to_vec()))
    }

    async fn send_json(
        &mut self,
        method: Method,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> Result<serde_json::Value, VcError> {
        let (mut status, mut bytes) = self.send(method.clone(), path, body.clone()).await?;
        // A vAPI error discriminator can identify an expired session on a 403.
        if authentication_response(status, &bytes) {
            self.session_id = None;
            self.login().await?;
            (status, bytes) = self.send(method, path, body).await?;
        }
        if !status.is_success() {
            if authentication_response(status, &bytes) {
                self.authentication_failed = true;
                self.session_id = None;
            }
            return Err(api_error(status, &bytes));
        }
        if bytes.is_empty() {
            Ok(serde_json::Value::Null)
        } else {
            serde_json::from_slice(&bytes).map_err(|e| VcError::Body(e.to_string()))
        }
    }

    /// Login and cache the session token.
    pub async fn login(&mut self) -> Result<(), VcError> {
        let (status, bytes) = self.send(Method::POST, "/api/session", None).await?;
        if authentication_response(status, &bytes) {
            self.authentication_failed = true;
            self.session_id = None;
            return Err(api_error(status, &bytes));
        }
        if !status.is_success() {
            return Err(api_error(status, &bytes));
        }
        // Token may come back as a quoted JSON string or raw.
        let text = String::from_utf8_lossy(&bytes);
        let token = serde_json::from_str::<String>(&text)
            .unwrap_or_else(|_| text.trim().trim_matches('"').to_string());
        if token.is_empty() {
            return Err(VcError::Body("empty session token".into()));
        }
        self.session_id = Some(token);
        self.authentication_failed = false;
        Ok(())
    }

    pub async fn logout(&mut self) {
        self.logout_vi().await;
        if self.session_id.is_some() {
            let _ = self.send(Method::DELETE, "/api/session", None).await;
            self.session_id = None;
        }
    }

    async fn ensure_session(&mut self) -> Result<(), VcError> {
        if self.authentication_failed {
            return Err(VcError::Api {
                status: 401,
                body: "login refused".into(),
            });
        }
        if self.session_id.is_none() {
            self.login().await?;
        }
        Ok(())
    }

    pub async fn list_vms(&mut self) -> Result<Vec<VmSummary>, VcError> {
        self.ensure_session().await?;
        let v = self.send_json(Method::GET, "/api/vcenter/vm", None).await?;
        serde_json::from_value(v).map_err(|e| VcError::Body(e.to_string()))
    }

    pub async fn console_ticket(&mut self, vm: &str) -> Result<ConsoleTicket, VcError> {
        self.ensure_session().await?;
        let path = format!("/api/vcenter/vm/{}/console/tickets", urlencoding_escape(vm));
        let v = self
            .send_json(
                Method::POST,
                &path,
                Some(serde_json::json!({"type":"WEBMKS"})),
            )
            .await?;
        serde_json::from_value(v).map_err(|e| VcError::Body(e.to_string()))
    }

    pub async fn power_info(&mut self, vm: &str) -> Result<PowerInfo, VcError> {
        self.ensure_session().await?;
        let path = format!("/api/vcenter/vm/{vm}/power");
        let v = self.send_json(Method::GET, &path, None).await?;
        serde_json::from_value(v).map_err(|e| VcError::Body(e.to_string()))
    }

    pub async fn power_op(&mut self, vm: &str, action: &str) -> Result<(), VcError> {
        self.ensure_session().await?;
        let path = power_path(vm, action)?;
        self.send_json(Method::POST, &path, Some(serde_json::json!({})))
            .await?;
        Ok(())
    }

    pub async fn guest_identity(&mut self, vm: &str) -> Result<GuestIdentity, VcError> {
        self.ensure_session().await?;
        let path = format!("/api/vcenter/vm/{vm}/guest/identity");
        let v = self.send_json(Method::GET, &path, None).await?;
        serde_json::from_value(v).map_err(|e| VcError::Body(e.to_string()))
    }

    pub async fn list_cdroms(&mut self, vm: &str) -> Result<Vec<CdromDevice>, VcError> {
        self.ensure_session().await?;
        let path = format!("/api/vcenter/vm/{vm}/hardware/cdrom");
        let v = self.send_json(Method::GET, &path, None).await?;
        serde_json::from_value(v).map_err(|e| VcError::Body(e.to_string()))
    }

    pub async fn update_cdrom(
        &mut self,
        vm: &str,
        cdrom: &str,
        backing: Option<CdromBacking>,
        start_connected: Option<bool>,
    ) -> Result<(), VcError> {
        self.ensure_session().await?;
        let mut body = serde_json::Map::new();
        if let Some(b) = backing {
            body.insert("backing".into(), serde_json::to_value(b).unwrap());
        }
        if let Some(s) = start_connected {
            body.insert("start_connected".into(), serde_json::Value::Bool(s));
        }
        let path = format!("/api/vcenter/vm/{vm}/hardware/cdrom/{cdrom}");
        self.send_json(Method::PATCH, &path, Some(serde_json::Value::Object(body)))
            .await?;
        Ok(())
    }

    pub async fn list_datastores(&mut self) -> Result<Vec<DatastoreInfo>, VcError> {
        self.ensure_session().await?;
        let v = self
            .send_json(Method::GET, "/api/vcenter/datastore", None)
            .await?;
        serde_json::from_value(v).map_err(|e| VcError::Body(e.to_string()))
    }

    pub async fn list_datastore_files(
        &mut self,
        datastore: &str,
        path: Option<&str>,
    ) -> Result<Vec<DatastoreFile>, VcError> {
        self.ensure_session().await?;
        let mut url_path = format!("/api/vcenter/datastore/{datastore}/file?");
        let mut query = Vec::new();
        if let Some(p) = path {
            query.push(format!("filter.path={}", urlencoding_escape(p)));
        }
        // vCenter expects an inventory path to a folder; root is fine without filter.
        url_path.push_str(&query.join("&"));
        let v = self.send_json(Method::GET, &url_path, None).await?;
        // Response: {"file": [ ... ]}
        let files = v
            .get("file")
            .cloned()
            .unwrap_or(serde_json::Value::Array(vec![]));
        serde_json::from_value(files).map_err(|e| VcError::Body(e.to_string()))
    }

    pub async fn list_snapshots(&mut self, vm: &str) -> Result<Vec<SnapshotInfo>, VcError> {
        self.ensure_session().await?;
        let path = format!("/api/vcenter/vm/{vm}/snapshots");
        let v = self.send_json(Method::GET, &path, None).await?;
        // v7 returns {"snapshots": [...]}, v8 returns an array.
        let arr = if v.is_array() {
            v
        } else {
            v.get("snapshots")
                .cloned()
                .unwrap_or(serde_json::Value::Array(vec![]))
        };
        serde_json::from_value(arr).map_err(|e| VcError::Body(e.to_string()))
    }

    pub async fn create_snapshot(
        &mut self,
        vm: &str,
        name: &str,
        description: &str,
    ) -> Result<(), VcError> {
        self.ensure_session().await?;
        let path = format!("/api/vcenter/vm/{vm}/snapshots");
        let body = serde_json::json!({
            "spec": { "name": name, "description": description, "memory": false }
        });
        self.send_json(Method::POST, &path, Some(body)).await?;
        Ok(())
    }

    pub async fn revert_snapshot(&mut self, vm: &str, snapshot: &str) -> Result<(), VcError> {
        self.ensure_session().await?;
        let path = format!("/api/vcenter/vm/{vm}/snapshots/{snapshot}?action=revert");
        self.send_json(Method::POST, &path, Some(serde_json::json!({})))
            .await?;
        Ok(())
    }

    pub async fn delete_snapshot(&mut self, vm: &str, snapshot: &str) -> Result<(), VcError> {
        self.ensure_session().await?;
        let path = format!("/api/vcenter/vm/{vm}/snapshots/{snapshot}");
        self.send_json(Method::DELETE, &path, None).await?;
        Ok(())
    }
}

fn power_path(vm: &str, action: &str) -> Result<String, VcError> {
    let vm = urlencoding_escape(vm);
    match action {
        "shutdown" | "reboot" => Ok(format!("/api/vcenter/vm/{vm}/guest/power?action={action}")),
        "start" | "stop" | "reset" | "suspend" => {
            Ok(format!("/api/vcenter/vm/{vm}/power?action={action}"))
        }
        _ => Err(VcError::Http("unknown power action".into())),
    }
}

fn urlencoding_escape(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[cfg(test)]
mod wire_tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn rest_requests_traverse_http_connect_proxy() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut tunnel = Vec::new();
            while !tunnel.ends_with(b"\r\n\r\n") {
                let mut byte = [0];
                socket.read_exact(&mut byte).await.unwrap();
                tunnel.push(byte[0]);
            }
            assert!(String::from_utf8(tunnel)
                .unwrap()
                .starts_with("CONNECT vm.example.com:80 HTTP/1.1\r\n"));
            socket
                .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                .await
                .unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                let mut byte = [0];
                socket.read_exact(&mut byte).await.unwrap();
                request.push(byte[0]);
            }
            assert!(String::from_utf8(request)
                .unwrap()
                .starts_with("POST /api/session HTTP/1.1\r\n"));
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\nConnection: close\r\n\r\n\"session\"",
                )
                .await
                .unwrap();
        });
        let proxy = ProxyConfig {
            kind: mks::proxy::ProxyKind::HttpConnect,
            host: "127.0.0.1".into(),
            port,
            username: None,
            password: None,
        };
        let mut client = VCenterClient::new_with_proxy(
            Url::parse("http://vm.example.com/").unwrap(),
            TlsPolicy::System,
            "user".into(),
            "pass".into(),
            Some(proxy),
        );
        tokio::time::timeout(std::time::Duration::from_secs(5), client.login())
            .await
            .unwrap()
            .unwrap();
        assert!(client.is_logged_in());
        server.await.unwrap();
    }

    #[tokio::test]
    async fn expired_session_renews_once_and_refused_credentials_do_not_loop() {
        for accepted in [true, false] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
            let server = tokio::spawn(async move {
                let responses = if accepted {
                    vec![(401, "null"), (200, "\"renewed\""), (200, "[]")]
                } else {
                    vec![(401, "null"), (401, "null")]
                };
                let mut paths = Vec::new();
                for (status, body) in responses {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    let mut data = Vec::new();
                    loop {
                        let mut buf = [0; 2048];
                        let n = socket.read(&mut buf).await.unwrap();
                        assert!(n > 0);
                        data.extend_from_slice(&buf[..n]);
                        if data.windows(4).any(|w| w == b"\r\n\r\n") {
                            break;
                        }
                    }
                    let request = String::from_utf8(data).unwrap();
                    paths.push(request.lines().next().unwrap().to_string());
                    if paths.len() == 3 {
                        assert!(request
                            .to_ascii_lowercase()
                            .contains("vmware-api-session-id: renewed"));
                    }
                    socket.write_all(format!("HTTP/1.1 {status} Response\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
                }
                paths
            });
            let mut client = VCenterClient::new(
                base,
                TlsPolicy::System,
                "fixture-user".into(),
                "fixture-pass".into(),
            );
            client.session_id = Some("expired".into());
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                let result = client.list_vms().await;
                if accepted {
                    assert!(result.unwrap().is_empty());
                } else {
                    assert!(matches!(result, Err(VcError::Api { status: 401, .. })));
                    assert!(matches!(
                        client.list_vms().await,
                        Err(VcError::Api { status: 401, .. })
                    ));
                }
            })
            .await
            .unwrap();
            let paths = server.await.unwrap();
            assert_eq!(paths[0], "GET /api/vcenter/vm HTTP/1.1");
            assert_eq!(paths[1], "POST /api/session HTTP/1.1");
            assert_eq!(paths.len(), if accepted { 3 } else { 2 });
        }
    }

    #[tokio::test]
    async fn typed_403_authentication_renews_once_without_exposing_server_text() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        let server = tokio::spawn(async move {
            let mut paths = Vec::new();
            for (status, body) in [
                (
                    403,
                    r#"{"error_type":"UNAUTHENTICATED","messages":[{"default_message":"secret-ticket-and-password"}]}"#,
                ),
                (200, "\"renewed\""),
                (200, "[]"),
            ] {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut data = Vec::new();
                loop {
                    let mut buf = [0; 2048];
                    let n = socket.read(&mut buf).await.unwrap();
                    assert!(n > 0);
                    data.extend_from_slice(&buf[..n]);
                    if data.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                paths.push(String::from_utf8(data).unwrap());
                socket.write_all(format!("HTTP/1.1 {status} Response\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
            }
            paths
        });
        let mut client = VCenterClient::new(base, TlsPolicy::System, "user".into(), "pass".into());
        client.session_id = Some("expired".into());
        let result = tokio::time::timeout(std::time::Duration::from_secs(5), client.list_vms())
            .await
            .unwrap();
        assert!(result.unwrap().is_empty());
        let requests = server.await.unwrap();
        assert!(requests[0].starts_with("GET /api/vcenter/vm "));
        assert!(requests[1].starts_with("POST /api/session "));
        assert!(requests[2]
            .to_ascii_lowercase()
            .contains("vmware-api-session-id: renewed"));
    }

    #[tokio::test]
    async fn forbidden_privilege_response_does_not_renew_or_disclose_messages() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut data = Vec::new();
            loop {
                let mut buf = [0; 2048];
                let n = socket.read(&mut buf).await.unwrap();
                assert!(n > 0);
                data.extend_from_slice(&buf[..n]);
                if data.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let body = r#"{"error_type":"UNAUTHORIZED","messages":[{"default_message":"secret-ticket-and-password"}]}"#;
            socket.write_all(format!("HTTP/1.1 403 Forbidden\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
            tokio::time::timeout(std::time::Duration::from_millis(300), listener.accept())
                .await
                .is_err()
        });
        let mut client = VCenterClient::new(base, TlsPolicy::System, "user".into(), "pass".into());
        client.session_id = Some("valid".into());
        let error = client.list_vms().await.unwrap_err();
        assert!(matches!(error, VcError::Api { status: 403, .. }));
        assert!(!error.to_string().contains("secret-ticket-and-password"));
        assert!(!error.is_authentication_error());
        assert!(client.is_logged_in());
        assert!(server.await.unwrap());
    }

    #[test]
    fn permission_faults_keep_a_safe_category_without_becoming_login_failures() {
        for (body, category) in [
            (
                r#"{"error_type":"UNAUTHORIZED","messages":[{"default_message":"private-session-token"}]}"#,
                "Unauthorized",
            ),
            (
                r#"{"_typeName":"NoPermission","faultMessage":[{"message":"private-session-token"}]}"#,
                "Unauthorized",
            ),
            (
                r#"{"error_type":"UNRECOGNIZED","messages":[{"default_message":"private-session-token"}]}"#,
                "Forbidden",
            ),
        ] {
            let error = api_error(StatusCode::FORBIDDEN, body.as_bytes());
            assert!(matches!(&error, VcError::Api { status: 403, body } if body == category));
            assert!(!error.is_authentication_error());
            assert!(!authentication_response(
                StatusCode::FORBIDDEN,
                body.as_bytes()
            ));
            assert!(!error.to_string().contains("private-session-token"));
        }
    }

    #[tokio::test]
    async fn repeated_typed_403_authentication_stops_after_one_replay() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        let server = tokio::spawn(async move {
            let mut paths = Vec::new();
            for (status, body) in [
                (403, r#"{"error_type":"UNAUTHENTICATED"}"#),
                (200, "\"renewed\""),
                (
                    403,
                    r#"{"error_type":"UNAUTHENTICATED","messages":[{"default_message":"secret-ticket-and-password"}]}"#,
                ),
            ] {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut data = Vec::new();
                loop {
                    let mut buf = [0; 2048];
                    let n = socket.read(&mut buf).await.unwrap();
                    assert!(n > 0);
                    data.extend_from_slice(&buf[..n]);
                    if data.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                paths.push(
                    String::from_utf8(data)
                        .unwrap()
                        .lines()
                        .next()
                        .unwrap()
                        .to_owned(),
                );
                socket.write_all(format!("HTTP/1.1 {status} Response\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
            }
            tokio::time::timeout(std::time::Duration::from_millis(300), listener.accept())
                .await
                .is_err()
                .then_some(paths)
        });
        let mut client = VCenterClient::new(base, TlsPolicy::System, "user".into(), "pass".into());
        client.session_id = Some("expired".into());
        let error = client.list_vms().await.unwrap_err();
        assert!(matches!(error, VcError::Api { status: 403, .. }));
        assert!(error.is_authentication_error());
        assert!(!error.to_string().contains("secret-ticket-and-password"));
        assert!(!client.is_logged_in());
        assert_eq!(
            server.await.unwrap().unwrap(),
            [
                "GET /api/vcenter/vm HTTP/1.1",
                "POST /api/session HTTP/1.1",
                "GET /api/vcenter/vm HTTP/1.1"
            ]
        );
    }

    #[tokio::test]
    async fn login_ticket_and_soft_hard_power_match_http_contracts() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        let server = tokio::spawn(async move {
            let mut requests = Vec::new();
            for body in [
                "\"mock-session\"",
                r#"{"ticket":"wss://host/ticket/fixture"}"#,
                "null",
                "null",
                "null",
            ] {
                let (mut tcp, _) = listener.accept().await.unwrap();
                let mut data = Vec::new();
                loop {
                    let mut bytes = [0u8; 2048];
                    let count = tcp.read(&mut bytes).await.unwrap();
                    assert!(count > 0);
                    data.extend_from_slice(&bytes[..count]);
                    if let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                        let headers = String::from_utf8_lossy(&data[..end]).to_ascii_lowercase();
                        let len = headers
                            .lines()
                            .find_map(|l| {
                                l.strip_prefix("content-length:")
                                    .and_then(|s| s.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if data.len() >= end + 4 + len {
                            break;
                        }
                    }
                }
                requests.push(String::from_utf8(data).unwrap());
                let response=format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len());
                tcp.write_all(response.as_bytes()).await.unwrap();
            }
            requests
        });
        let mut client = VCenterClient::new(base, TlsPolicy::System, "user".into(), "pass".into());
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            client.login().await.unwrap();
            assert_eq!(
                client.console_ticket("vm-1").await.unwrap().ticket,
                "wss://host/ticket/fixture"
            );
            client.power_op("vm-1", "shutdown").await.unwrap();
            client.power_op("vm-1", "stop").await.unwrap();
            client.logout().await;
        })
        .await
        .unwrap();
        let requests = server.await.unwrap();
        assert!(requests[0].starts_with("POST /api/session HTTP/1.1"));
        assert!(requests[0]
            .to_ascii_lowercase()
            .contains("authorization: basic dxnlcjpwyxnz"));
        assert!(!requests[0].contains("password"));
        assert!(requests[1].starts_with("POST /api/vcenter/vm/vm-1/console/tickets HTTP/1.1"));
        assert!(requests[1]
            .to_ascii_lowercase()
            .contains("vmware-api-session-id: mock-session"));
        assert!(requests[1].ends_with(r#"{"type":"WEBMKS"}"#));
        assert!(requests[2].starts_with("POST /api/vcenter/vm/vm-1/guest/power?action=shutdown "));
        assert!(requests[3].starts_with("POST /api/vcenter/vm/vm-1/power?action=stop "));
        assert!(!client.is_logged_in());
    }
}
