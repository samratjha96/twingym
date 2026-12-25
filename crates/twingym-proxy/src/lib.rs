//! `twingym exec`: run a command with its vendor HTTPS traffic routed to a local twin.
//!
//! The proxy terminates TLS for simulated hosts with certificates from an ephemeral CA,
//! then forwards plain HTTP to the twin server with the original `Host` header so the
//! server can dispatch to the right twin. Every other host is refused with 502, so a
//! proxy-aware command under `twingym exec` never reaches a real vendor API.
//!
//! Boundary: interception works through environment variables only. Clients that honor
//! HTTPS_PROXY/HTTP_PROXY (curl, Python requests/httpx, Go net/http, Node with
//! NODE_USE_ENV_PROXY=1, which exec sets) are routed and isolated. A client that ignores
//! proxy variables, or a subprocess that rewrites its environment, connects directly and
//! can reach the real network; environment variables cannot guarantee egress isolation.
//! Use network-level isolation (e.g. a container without outbound access) when that matters.

mod ca;

use std::collections::HashSet;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use bytes::Bytes;
use http::header::{self, HeaderMap, HeaderName, HeaderValue};
use http::{Method, Request, Response, StatusCode, Uri, Version};
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::{TokioExecutor, TokioIo};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_rustls::TlsAcceptor;

use crate::ca::LocalCa;

type ProxyBody = BoxBody<Bytes, hyper::Error>;

const PROXY_ENV: &[&str] = &["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy"];
const CA_ENV: &[&str] = &[
    "SSL_CERT_FILE",
    "REQUESTS_CA_BUNDLE",
    "NODE_EXTRA_CA_CERTS",
    "CURL_CA_BUNDLE",
];
/// Replaces any inherited bypass list, which could route vendor traffic around the proxy.
/// Loopback stays direct so the command can still reach its own local servers.
const BYPASS_ENV: &[&str] = &["NO_PROXY", "no_proxy"];
const LOOPBACK_BYPASS: &str = "localhost,127.0.0.1,::1";
/// Node ignores HTTPS_PROXY unless this is set (Node >= 22.21 / 24.5); force it on.
const NODE_PROXY_ENV: &str = "NODE_USE_ENV_PROXY";

/// Run `cmd` with HTTPS for `hosts` intercepted and forwarded to the twin at `twin_addr`.
/// Returns the command's exit code (128 + signal number if it was killed by a signal).
pub async fn run_exec(twin_addr: &str, hosts: &[String], cmd: &[String]) -> Result<i32> {
    let (program, args) = cmd
        .split_first()
        .context("twingym exec needs a command to run, e.g. `twingym exec -- curl ...`")?;
    let proxy = Proxy::start(twin_addr, hosts).await?;

    let ca_dir = tempfile::Builder::new().prefix("twingym-ca-").tempdir()?;
    let ca_path = ca_dir.path().join("twingym-ca.pem");
    std::fs::write(&ca_path, proxy.ca_pem())?;

    let proxy_url = format!("http://{}", proxy.addr());
    let mut command = tokio::process::Command::new(program);
    command.args(args).kill_on_drop(true);
    for var in PROXY_ENV {
        command.env(var, &proxy_url);
    }
    for var in CA_ENV {
        command.env(var, &ca_path);
    }
    for var in BYPASS_ENV {
        command.env(var, LOOPBACK_BYPASS);
    }
    command.env(NODE_PROXY_ENV, "1");
    command.env_remove("TWINGYM_ADMIN_TOKEN");
    for var in ["ALL_PROXY", "all_proxy", "GRPC_PROXY", "grpc_proxy"] {
        command.env_remove(var);
    }
    let mut child = command
        .spawn()
        .with_context(|| format!("failed to start `{program}`"))?;

    // Ctrl-C reaches the child through the terminal's process group; keep waiting for it
    // to exit so the CA directory is still cleaned up.
    let status = loop {
        tokio::select! {
            status = child.wait() => break status?,
            _ = tokio::signal::ctrl_c() => continue,
        }
    };

    drop(proxy);
    ca_dir.close()?;
    Ok(exit_code(status))
}

fn exit_code(status: std::process::ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        return code;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return 128 + signal;
        }
    }
    1
}

/// A running intercept proxy on `127.0.0.1`. Stops when dropped.
pub struct Proxy {
    addr: SocketAddr,
    ca_pem: String,
    task: JoinHandle<()>,
}

impl Proxy {
    pub async fn start(twin_addr: &str, hosts: &[String]) -> Result<Self> {
        let state = Arc::new(State {
            twin_authority: twin_authority(twin_addr)?,
            hosts: hosts.iter().map(|h| h.to_ascii_lowercase()).collect(),
            ca: LocalCa::generate()?,
            client: Client::builder(TokioExecutor::new()).build_http(),
        });
        let ca_pem = state.ca.cert_pem();
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let task = tokio::spawn(accept_loop(listener, state));
        Ok(Self { addr, ca_pem, task })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// PEM of the ephemeral CA that signs every intercepted host's certificate.
    pub fn ca_pem(&self) -> &str {
        &self.ca_pem
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct State {
    twin_authority: String,
    hosts: HashSet<String>,
    ca: LocalCa,
    client: Client<HttpConnector, Incoming>,
}

/// Accepts `http://host:port`, `host:port`, with or without a trailing slash.
fn twin_authority(twin_addr: &str) -> Result<String> {
    if twin_addr.starts_with("https://") {
        bail!("--twin-url must be a plain http:// URL, got {twin_addr}");
    }
    let rest = twin_addr.strip_prefix("http://").unwrap_or(twin_addr);
    let authority = rest.split('/').next().unwrap_or_default();
    if authority.is_empty() {
        bail!("--twin-url has no host: {twin_addr}");
    }
    authority
        .parse::<http::uri::Authority>()
        .with_context(|| format!("invalid --twin-url {twin_addr}"))?;
    Ok(authority.to_string())
}

async fn accept_loop(listener: TcpListener, state: Arc<State>) {
    loop {
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(err) => {
                tracing::warn!("proxy accept failed: {err}");
                continue;
            }
        };
        let state = state.clone();
        tokio::spawn(async move {
            let service = service_fn(move |req| proxy_request(state.clone(), req));
            if let Err(err) = http1::Builder::new()
                .serve_connection(TokioIo::new(stream), service)
                .with_upgrades()
                .await
            {
                tracing::debug!("proxy connection ended: {err}");
            }
        });
    }
}

async fn proxy_request(
    state: Arc<State>,
    req: Request<Incoming>,
) -> Result<Response<ProxyBody>, Infallible> {
    if req.method() == Method::CONNECT {
        let Some(authority) = req.uri().authority().cloned() else {
            return Ok(text_response(
                StatusCode::BAD_REQUEST,
                "CONNECT needs host:port",
            ));
        };
        let host = authority.host().to_ascii_lowercase();
        if authority.port_u16() != Some(443) || !state.hosts.contains(&host) {
            return Ok(refuse(authority.as_str()));
        }
        tokio::spawn(async move {
            if let Err(err) = serve_tunnel(state, host.clone(), req).await {
                tracing::debug!("tunnel for {host} ended: {err:#}");
            }
        });
        return Ok(Response::new(empty()));
    }

    // Plain-HTTP proxy request (absolute-form URI) for http:// URLs.
    match req.uri().host().map(str::to_ascii_lowercase) {
        Some(host)
            if state.hosts.contains(&host) && matches!(req.uri().port_u16(), None | Some(80)) =>
        {
            forward(state, host, 80, req).await
        }
        Some(host) => Ok(refuse(&host)),
        None => Ok(text_response(
            StatusCode::BAD_REQUEST,
            "twingym proxy only accepts proxy requests",
        )),
    }
}

async fn serve_tunnel(state: Arc<State>, host: String, req: Request<Incoming>) -> Result<()> {
    let upgraded = hyper::upgrade::on(req).await?;
    let acceptor = TlsAcceptor::from(state.ca.server_config(&host)?);
    let tls = acceptor.accept(TokioIo::new(upgraded)).await?;
    let service = service_fn(move |req| forward(state.clone(), host.clone(), 443, req));
    http1::Builder::new()
        .serve_connection(TokioIo::new(tls), service)
        .await?;
    Ok(())
}

/// True when `authority` names `host` (case-insensitive) on `default_port` or no port.
fn authority_matches(authority: &str, host: &str, default_port: u16) -> bool {
    match authority.parse::<http::uri::Authority>() {
        Ok(a) => {
            a.host().eq_ignore_ascii_case(host)
                && a.port_u16().is_none_or(|port| port == default_port)
                && !a.as_str().contains('@')
        }
        Err(_) => false,
    }
}

/// The request's Host header and any absolute-form URI must name the checked `host`.
/// Otherwise a caller could reach another twin or an unsimulated Host through this tunnel.
fn target_mismatch(parts: &http::request::Parts, host: &str, default_port: u16) -> Option<String> {
    let mut hosts = parts.headers.get_all(header::HOST).iter();
    if let Some(value) = hosts.next() {
        let value = value.to_str().unwrap_or_default();
        if hosts.next().is_some() || !authority_matches(value, host, default_port) {
            return Some(format!("Host {value}"));
        }
    }
    if let Some(authority) = parts.uri.authority()
        && !authority_matches(authority.as_str(), host, default_port)
    {
        return Some(authority.to_string());
    }
    None
}

/// Send the request to the twin over plain HTTP, keeping the vendor `Host` header.
async fn forward(
    state: Arc<State>,
    host: String,
    default_port: u16,
    req: Request<Incoming>,
) -> Result<Response<ProxyBody>, Infallible> {
    let (mut parts, body) = req.into_parts();
    if let Some(target) = target_mismatch(&parts, &host, default_port) {
        return Ok(text_response(
            StatusCode::BAD_GATEWAY,
            &format!("twingym: {target} does not match the proxied host {host}; refusing"),
        ));
    }
    let path_and_query = parts.uri.path_and_query().map_or("/", |pq| pq.as_str());
    parts.uri = match format!("http://{}{}", state.twin_authority, path_and_query).parse::<Uri>() {
        Ok(uri) => uri,
        Err(err) => return Ok(text_response(StatusCode::BAD_REQUEST, &err.to_string())),
    };
    parts.version = Version::HTTP_11;
    strip_hop_by_hop(&mut parts.headers);
    if !parts.headers.contains_key(header::HOST) {
        match HeaderValue::from_str(&host) {
            Ok(value) => {
                parts.headers.insert(header::HOST, value);
            }
            Err(err) => return Ok(text_response(StatusCode::BAD_REQUEST, &err.to_string())),
        }
    }

    match state.client.request(Request::from_parts(parts, body)).await {
        Ok(response) => {
            let (mut parts, body) = response.into_parts();
            strip_hop_by_hop(&mut parts.headers);
            Ok(Response::from_parts(parts, body.boxed()))
        }
        Err(err) => Ok(text_response(
            StatusCode::BAD_GATEWAY,
            &format!(
                "twingym: twin server at http://{} is unreachable: {err}",
                state.twin_authority
            ),
        )),
    }
}

fn strip_hop_by_hop(headers: &mut HeaderMap) {
    let named: Vec<HeaderName> = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .filter_map(|name| HeaderName::from_bytes(name.trim().as_bytes()).ok())
        .collect();
    for name in named {
        headers.remove(name);
    }
    for name in [
        header::CONNECTION,
        header::PROXY_AUTHENTICATE,
        header::PROXY_AUTHORIZATION,
        header::TE,
        header::TRAILER,
        header::TRANSFER_ENCODING,
        header::UPGRADE,
    ] {
        headers.remove(name);
    }
    headers.remove("keep-alive");
    headers.remove("proxy-connection");
}

fn refuse(target: &str) -> Response<ProxyBody> {
    text_response(
        StatusCode::BAD_GATEWAY,
        &format!("twingym: {target} is not a simulated host; refusing to reach the real network"),
    )
}

fn text_response(status: StatusCode, message: &str) -> Response<ProxyBody> {
    let mut response = Response::new(
        Full::new(Bytes::from(format!("{message}\n")))
            .map_err(|never| match never {})
            .boxed(),
    );
    *response.status_mut() = status;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    response
}

fn empty() -> ProxyBody {
    http_body_util::Empty::new()
        .map_err(|never| match never {})
        .boxed()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn twin_authority_accepts_url_forms() {
        assert_eq!(
            twin_authority("http://127.0.0.1:5110").unwrap(),
            "127.0.0.1:5110"
        );
        assert_eq!(
            twin_authority("http://localhost:5110/").unwrap(),
            "localhost:5110"
        );
        assert_eq!(twin_authority("127.0.0.1:5110").unwrap(), "127.0.0.1:5110");
        assert!(twin_authority("https://127.0.0.1:5110").is_err());
        assert!(twin_authority("http://").is_err());
    }

    #[test]
    fn strips_hop_by_hop_headers() {
        let mut headers = HeaderMap::new();
        headers.insert(header::CONNECTION, HeaderValue::from_static("close, x-hop"));
        headers.insert("x-hop", HeaderValue::from_static("1"));
        headers.insert("proxy-connection", HeaderValue::from_static("keep-alive"));
        headers.insert(
            header::TRANSFER_ENCODING,
            HeaderValue::from_static("chunked"),
        );
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer sk_test"),
        );
        strip_hop_by_hop(&mut headers);
        assert_eq!(headers.len(), 1);
        assert!(headers.contains_key(header::AUTHORIZATION));
    }
}
