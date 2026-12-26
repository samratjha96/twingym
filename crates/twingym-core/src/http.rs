use crate::World;
use axum::{
    extract::{OriginalUri, Request},
    http::{HeaderMap, HeaderName, HeaderValue, header},
    middleware::Next,
    response::Response,
};
use std::{sync::Arc, time::Duration};

#[derive(Clone, Copy, Debug)]
pub struct FaultTag(pub &'static str);

#[derive(Clone)]
pub struct ProtocolConfig {
    pub service: &'static str,
    pub request_id_prefix: &'static str,
    pub request_id_header: Option<HeaderName>,
}

pub fn request_path(req: &Request) -> String {
    req.extensions()
        .get::<OriginalUri>()
        .map(|uri| &uri.0)
        .unwrap_or_else(|| req.uri())
        .path()
        .to_owned()
}

pub fn extract_bearer_token(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?.trim();
    let (scheme, token) = raw.split_once(char::is_whitespace)?;
    let token = token.trim();
    (scheme.eq_ignore_ascii_case("bearer") && !token.is_empty()).then(|| token.to_owned())
}

pub async fn run_protocol(
    world: Arc<World>,
    cfg: ProtocolConfig,
    req: Request,
    next: Next,
) -> Response {
    let method = req.method().clone();
    let path = request_path(&req);
    let latency = world.chaos_latency_ms(cfg.service);
    if latency != 0 {
        tokio::time::sleep(Duration::from_millis(latency)).await;
    }
    let mut response = next.run(req).await;
    let request_id = world.next_id(cfg.request_id_prefix);
    let fault = response.extensions().get::<FaultTag>().map(|f| f.0);
    let _ = world.record_request(
        cfg.service,
        method.as_str(),
        &path,
        response.status().as_u16(),
        &request_id,
        false,
        fault,
    );
    if let Some(header_name) = cfg.request_id_header
        && let Ok(val) = HeaderValue::from_str(&request_id)
    {
        response.headers_mut().insert(header_name, val);
    }
    response
}
