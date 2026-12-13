use anyhow::{Context, Result};
use axum_server::{
    accept::Accept,
    tls_rustls::{RustlsAcceptor, RustlsConfig},
};
use chrono::{Datelike, Duration as ChronoDuration, Utc};
use rcgen::{CertificateParams, DistinguishedName, DnType, KeyPair, date_time_ymd};
use std::future::Future;
use std::io;
use std::path::Path;
use std::pin::Pin;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use url::Url;

const MAX_HTTP_HEADER_BYTES: usize = 8192;
const PEEK_TIMEOUT: Duration = Duration::from_secs(5);
const READ_TIMEOUT: Duration = Duration::from_secs(5);

pub async fn load_or_generate_tls(
    data_dir: &Path,
    cert_path: Option<&str>,
    key_path: Option<&str>,
    extra_sans: &[String],
) -> Result<RustlsConfig> {
    if let (Some(c), Some(k)) = (cert_path, key_path)
        && !c.is_empty()
        && !k.is_empty()
    {
        return RustlsConfig::from_pem_file(c, k)
            .await
            .context("load configured TLS cert/key");
    }

    let tls_dir = data_dir.join("tls");
    std::fs::create_dir_all(&tls_dir).context("create tls dir")?;
    let auto_cert = tls_dir.join("cert.pem");
    let auto_key = tls_dir.join("key.pem");
    let sans_marker = tls_dir.join("sans.txt");

    let mut subject_alt_names = vec![
        "localhost".to_string(),
        "127.0.0.1".to_string(),
        "::1".to_string(),
        "mcm.local".to_string(),
    ];
    for san in extra_sans {
        let trimmed = san.trim();
        if !trimmed.is_empty() && !subject_alt_names.iter().any(|s| s.eq_ignore_ascii_case(trimmed))
        {
            subject_alt_names.push(trimmed.to_string());
        }
    }
    let desired_marker = subject_alt_names.join(",");
    let existing_marker = std::fs::read_to_string(&sans_marker).unwrap_or_default();
    let sans_changed = !extra_sans.is_empty() && existing_marker.trim() != desired_marker;

    if !auto_cert.exists() || !auto_key.exists() || sans_changed {
        let mut params = CertificateParams::new(subject_alt_names)
            .context("build self-signed certificate parameters")?;
        let mut dn = DistinguishedName::new();
        dn.push(DnType::CommonName, "Minecraft Server Manager");
        params.distinguished_name = dn;

        let now = Utc::now();
        let not_before = now - ChronoDuration::days(1);
        let not_after = now + ChronoDuration::days(365);
        params.not_before = date_time_ymd(
            not_before.year(),
            not_before.month() as u8,
            not_before.day() as u8,
        );
        params.not_after = date_time_ymd(
            not_after.year(),
            not_after.month() as u8,
            not_after.day() as u8,
        );

        let key_pair = KeyPair::generate().context("generate self-signed TLS key pair")?;
        let cert = params
            .self_signed(&key_pair)
            .context("sign self-signed TLS certificate")?;
        std::fs::write(&auto_cert, cert.pem()).context("write self-signed cert")?;
        std::fs::write(&auto_key, key_pair.serialize_pem()).context("write self-signed key")?;
        let _ = std::fs::write(&sans_marker, &desired_marker);
    }

    RustlsConfig::from_pem_file(&auto_cert, &auto_key)
        .await
        .context("load self-signed TLS config")
}

/// Multiplexes native TLS and plain HTTP on the same TCP port.
///
/// Connections beginning with byte `0x16` (TLS ClientHello) are handed off to
/// `RustlsAcceptor`. Plain HTTP connections either receive an HTTP->HTTPS
/// redirect (`301`/`308`) when `redirect_http` is enabled, or `426 Upgrade Required`.
#[derive(Clone)]
pub struct TlsOrRedirectAcceptor {
    inner: RustlsAcceptor,
    redirect_http: bool,
    fallback_port: u16,
}

impl TlsOrRedirectAcceptor {
    pub fn new(config: RustlsConfig, redirect_http: bool, fallback_port: u16) -> Self {
        Self {
            inner: RustlsAcceptor::new(config),
            redirect_http,
            fallback_port,
        }
    }
}

impl<S> Accept<TcpStream, S> for TlsOrRedirectAcceptor
where
    S: Send + 'static,
{
    type Stream = tokio_rustls::server::TlsStream<TcpStream>;
    type Service = S;
    type Future =
        Pin<Box<dyn Future<Output = io::Result<(Self::Stream, Self::Service)>> + Send>>;

    fn accept(&self, stream: TcpStream, service: S) -> Self::Future {
        let inner = self.inner.clone();
        let redirect_http = self.redirect_http;
        let fallback_port = self.fallback_port;

        Box::pin(async move {
            let mut first = [0u8; 1];
            let n = tokio::time::timeout(PEEK_TIMEOUT, stream.peek(&mut first))
                .await
                .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "connection peek timed out"))??;

            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "client closed connection before sending data",
                ));
            }

            if first[0] == 0x16 {
                return inner.accept(stream, service).await;
            }

            handle_plain_http_on_tls_port(stream, redirect_http, fallback_port).await;
            Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "plain HTTP request handled on HTTPS port",
            ))
        })
    }
}

fn sanitize_host(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 255 {
        return None;
    }
    if trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']'))
    {
        Some(trimmed.to_string())
    } else {
        None
    }
}

fn sanitize_target(raw: &str) -> String {
    let cleaned = raw.trim().replace(['\r', '\n'], "");
    if cleaned.is_empty() {
        return "/".to_string();
    }
    let path_and_query = if cleaned.starts_with("http://") || cleaned.starts_with("https://") {
        Url::parse(&cleaned)
            .map(|u| match u.query() {
                Some(q) => format!("{}?{q}", u.path()),
                None => u.path().to_string(),
            })
            .unwrap_or_else(|_| "/".to_string())
    } else if cleaned.starts_with('/') {
        cleaned
    } else {
        "/".to_string()
    };

    // Collapse leading `//...` so protocol-relative paths cannot cause open redirects.
    if path_and_query.starts_with("//") {
        format!("/{}", path_and_query.trim_start_matches('/'))
    } else {
        path_and_query
    }
}

fn build_plain_http_response(raw_request: &[u8], redirect_http: bool, fallback_port: u16) -> Vec<u8> {
    if !redirect_http {
        let body = "HTTPS is required. Please reconnect using https://.\n";
        return format!(
            "HTTP/1.1 426 Upgrade Required\r\n\
             Content-Type: text/plain; charset=utf-8\r\n\
             Upgrade: TLS/1.2, HTTP/1.1\r\n\
             Connection: Upgrade, close\r\n\
             Content-Length: {}\r\n\
             \r\n\
             {body}",
            body.len()
        )
        .into_bytes();
    }

    let text = String::from_utf8_lossy(raw_request);
    let mut lines = text.split("\r\n");
    let request_line = lines.next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("GET").to_ascii_uppercase();
    let target = sanitize_target(parts.next().unwrap_or("/"));

    let mut host: Option<String> = None;
    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':')
            && k.trim().eq_ignore_ascii_case("host")
        {
            host = sanitize_host(v);
            break;
        }
    }
    let host = host.unwrap_or_else(|| {
        if fallback_port == 443 {
            "localhost".to_string()
        } else {
            format!("localhost:{fallback_port}")
        }
    });

    let status = if matches!(method.as_str(), "GET" | "HEAD") {
        "301 Moved Permanently"
    } else {
        "308 Permanent Redirect"
    };

    format!(
        "HTTP/1.1 {status}\r\n\
         Location: https://{host}{target}\r\n\
         Cache-Control: no-store\r\n\
         Content-Length: 0\r\n\
         Connection: close\r\n\
         \r\n"
    )
    .into_bytes()
}

async fn handle_plain_http_on_tls_port(
    mut stream: TcpStream,
    redirect_http: bool,
    fallback_port: u16,
) {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];

    let _ = tokio::time::timeout(READ_TIMEOUT, async {
        while buf.len() < MAX_HTTP_HEADER_BYTES {
            match stream.read(&mut chunk).await {
                Ok(0) => break,
                Ok(n) => {
                    let take = n.min(MAX_HTTP_HEADER_BYTES - buf.len());
                    buf.extend_from_slice(&chunk[..take]);
                    if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    })
    .await;

    let resp = build_plain_http_response(&buf, redirect_http, fallback_port);
    let _ = tokio::time::timeout(READ_TIMEOUT, async {
        let _ = stream.write_all(&resp).await;
        let _ = stream.flush().await;
        let _ = stream.shutdown().await;
    })
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, routing::get};
    use tempfile::TempDir;

    #[test]
    fn builds_redirect_and_426_responses_safely() {
        let get_req = b"GET /servers/abc?tab=files HTTP/1.1\r\nHost: panel.example.com:8080\r\n\r\n";
        let resp = String::from_utf8(build_plain_http_response(get_req, true, 8080)).unwrap();
        assert!(resp.starts_with("HTTP/1.1 301 Moved Permanently\r\n"));
        assert!(resp.contains("Location: https://panel.example.com:8080/servers/abc?tab=files\r\n"));

        let post_req = b"POST /api/auth/login HTTP/1.1\r\nHost: panel.example.com:8080\r\n\r\n";
        let resp = String::from_utf8(build_plain_http_response(post_req, true, 8080)).unwrap();
        assert!(resp.starts_with("HTTP/1.1 308 Permanent Redirect\r\n"));
        assert!(resp.contains("Location: https://panel.example.com:8080/api/auth/login\r\n"));

        // Protocol-relative target cannot redirect to another domain
        let evil_req = b"GET //evil.example/phish HTTP/1.1\r\nHost: panel.example.com:8080\r\n\r\n";
        let resp = String::from_utf8(build_plain_http_response(evil_req, true, 8080)).unwrap();
        assert!(resp.contains("Location: https://panel.example.com:8080/evil.example/phish\r\n"));

        // Redirect disabled returns 426 Upgrade Required
        let resp = String::from_utf8(build_plain_http_response(get_req, false, 8080)).unwrap();
        assert!(resp.starts_with("HTTP/1.1 426 Upgrade Required\r\n"));
    }

    #[tokio::test]
    async fn same_port_serves_https_and_redirects_plain_http() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let tmp = TempDir::new().unwrap();
        let tls_cfg = load_or_generate_tls(tmp.path(), None, None, &[]).await.unwrap();

        let std_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = std_listener.local_addr().unwrap();
        let app = Router::new().route("/ping", get(|| async { "pong-https" }));
        let acceptor = TlsOrRedirectAcceptor::new(tls_cfg, true, addr.port());

        let server = tokio::spawn(async move {
            let _ = axum_server::from_tcp(std_listener)
                .acceptor(acceptor)
                .serve(app.into_make_service())
                .await;
        });

        // 1. Plain HTTP connection on the HTTPS port receives 301 redirect
        let mut raw = TcpStream::connect(addr).await.unwrap();
        raw.write_all(
            format!("GET /ping?ok=1 HTTP/1.1\r\nHost: localhost:{}\r\n\r\n", addr.port())
                .as_bytes(),
        )
        .await
        .unwrap();
        let mut reply = Vec::new();
        raw.read_to_end(&mut reply).await.unwrap();
        let reply_str = String::from_utf8_lossy(&reply);
        assert!(
            reply_str.starts_with("HTTP/1.1 301 Moved Permanently\r\n"),
            "unexpected plain HTTP reply: {reply_str}"
        );
        assert!(reply_str.contains(&format!(
            "Location: https://localhost:{}/ping?ok=1\r\n",
            addr.port()
        )));

        // 2. HTTPS connection on the exact same port serves the Axum app
        let client = reqwest::Client::builder()
            .danger_accept_invalid_certs(true)
            .build()
            .unwrap();
        let res = client
            .get(format!("https://127.0.0.1:{}/ping", addr.port()))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), reqwest::StatusCode::OK);
        assert_eq!(res.text().await.unwrap(), "pong-https");

        server.abort();
    }
}
