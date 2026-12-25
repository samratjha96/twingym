use crate::chaos::ChaosConfig;
use crate::error::CoreError;
use crate::twin::Twin;
use crate::world::{World, WorldPod};
use axum::extract::{DefaultBodyLimit, Path, Query, Request, State};
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Clone)]
pub struct ControlState {
    pub world: Arc<World>,
    pub twins: Arc<HashMap<String, Arc<dyn Twin>>>,
    pub twin_order: Arc<Vec<String>>,
    pub admin_token: Option<String>,
}

pub fn control_router(state: ControlState) -> Router {
    let protected = Router::new()
        .route("/services", get(list_services))
        .route("/state", get(get_state))
        .route("/log", get(get_log))
        .route("/reset", post(reset_world))
        .route("/seed", post(seed_world))
        .route("/snapshot", post(create_snapshot))
        .route("/restore", post(restore_snapshot))
        .route("/clock/advance", post(advance_clock))
        .route("/chaos", post(set_chaos))
        .route("/invariants/check", post(check_invariants))
        .route("/webhooks", get(list_webhooks).post(register_webhook))
        .route("/webhooks/deliveries", get(list_webhook_deliveries))
        .route("/webhooks/{id}", delete(delete_webhook))
        .route("/pod/export", get(export_pod))
        .route(
            "/pod/import",
            post(import_pod).layer(DefaultBodyLimit::max(64 * 1024 * 1024)),
        )
        .layer(middleware::from_fn_with_state(state.clone(), require_admin))
        .with_state(state.clone());

    Router::new()
        .route("/health", get(health))
        .merge(protected)
        .with_state(state)
}

fn is_cross_site_browser_request(req: &Request) -> bool {
    if matches!(
        req.headers()
            .get("sec-fetch-site")
            .and_then(|v| v.to_str().ok()),
        Some("cross-site")
    ) {
        return true;
    }
    let Some(origin) = req
        .headers()
        .get(http::header::ORIGIN)
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    let origin_authority = origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"))
        .map(|rest| rest.split('/').next().unwrap_or(rest));
    let host = req
        .headers()
        .get(http::header::HOST)
        .and_then(|v| v.to_str().ok());
    match (origin_authority, host) {
        (Some(orig), Some(host)) => !orig.eq_ignore_ascii_case(host),
        _ => true,
    }
}

async fn require_admin(State(state): State<ControlState>, req: Request, next: Next) -> Response {
    if !matches!(*req.method(), http::Method::GET | http::Method::HEAD)
        && is_cross_site_browser_request(&req)
    {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"error": "cross-site control request rejected"})),
        )
            .into_response();
    }
    if let Some(expected) = &state.admin_token {
        let provided = req
            .headers()
            .get("x-twingym-admin-token")
            .and_then(|v| v.to_str().ok());
        if provided != Some(expected.as_str()) {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({"error": "missing or invalid X-TwinGym-Admin-Token"})),
            )
                .into_response();
        }
    }
    next.run(req).await
}

async fn health(State(state): State<ControlState>) -> Json<Value> {
    Json(json!({
        "ok": true,
        "clock": state.world.now(),
        "services": *state.twin_order,
    }))
}

async fn list_services(State(state): State<ControlState>) -> Json<Value> {
    let list: Vec<Value> = state
        .twin_order
        .iter()
        .filter_map(|k| state.twins.get(k).map(|t| t.describe()))
        .collect();
    Json(json!({"services": list}))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ServiceQuery {
    service: Option<String>,
}

async fn get_state(State(state): State<ControlState>, Query(q): Query<ServiceQuery>) -> Response {
    let svc_name = match q.service.or_else(|| state.twin_order.first().cloned()) {
        Some(n) => n,
        None => {
            return (StatusCode::NOT_FOUND, Json(json!({"error": "no services"}))).into_response();
        }
    };
    let Some(twin) = state.twins.get(&svc_name) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error": format!("unknown service '{svc_name}'")})),
        )
            .into_response();
    };
    let _op = state.world.lock_op();
    let mut resources = serde_json::Map::new();
    for res in twin.resources() {
        let rows = state.world.list(&res.table).unwrap_or_default();
        resources.insert(res.table, Value::Array(rows));
    }
    let invariants = state
        .world
        .check_invariants_unlocked(twin.as_ref())
        .unwrap_or_default();
    Json(json!({
        "service": svc_name,
        "clock": state.world.now(),
        "resources": resources,
        "chaos": state.world.chaos_snapshot(&svc_name),
        "snapshots": state.world.list_snapshots(),
        "invariants": invariants,
    }))
    .into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LogQuery {
    service: Option<String>,
    #[serde(default)]
    after: i64,
}

async fn get_log(State(state): State<ControlState>, Query(q): Query<LogQuery>) -> Json<Value> {
    let entries = state
        .world
        .request_log(q.service.as_deref(), q.after)
        .unwrap_or_default();
    Json(json!({"entries": entries}))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SeedReq {
    service: String,
    fixture: String,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct ResetReq {
    initial_time: Option<i64>,
    service: Option<String>,
    fixture: Option<String>,
    #[serde(default)]
    seeds: Vec<SeedReq>,
}

async fn reset_world(State(state): State<ControlState>, body: axum::body::Bytes) -> Response {
    let req: ResetReq = if body.iter().all(|b| b.is_ascii_whitespace()) {
        ResetReq::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(req) => req,
            Err(e) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"error": format!("invalid reset payload: {e}")})),
                )
                    .into_response();
            }
        }
    };
    let mut plan: Vec<(&Arc<dyn Twin>, String)> = Vec::new();
    if req.service.is_some() || req.fixture.is_some() {
        let name = req.service.as_ref().or_else(|| state.twin_order.first());
        let Some(twin) = name.and_then(|name| state.twins.get(name)) else {
            let name = name.map(String::as_str).unwrap_or_default();
            return (
                StatusCode::NOT_FOUND,
                Json(json!({"error": format!("unknown service '{name}'")})),
            )
                .into_response();
        };
        if let Some(fixture) = req.fixture {
            plan.push((twin, fixture));
        }
    }
    for entry in req.seeds {
        let Some(twin) = state.twins.get(&entry.service) else {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({"error": format!("unknown service '{}'", entry.service)})),
            )
                .into_response();
        };
        if plan
            .iter()
            .any(|(existing, _)| existing.name() == twin.name())
        {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": format!("duplicate seed for service '{}'", entry.service)})),
            )
                .into_response();
        }
        plan.push((twin, entry.fixture));
    }
    for (twin, fixture) in &plan {
        if !twin.fixtures().contains(&fixture.as_str()) {
            let name = twin.name();
            let error = CoreError::InvalidArgument(format!(
                "unknown fixture '{fixture}' for service '{name}'"
            ));
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": error.to_string()})),
            )
                .into_response();
        }
    }

    // Seed a separate world so a partial seed can never reach the live one.
    let replacement = match state.world.prepare_reset(req.initial_time) {
        Ok(world) => world,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": e.to_string()})),
            )
                .into_response();
        }
    };
    let seeded = if plan.is_empty() {
        Value::Null
    } else if plan.len() == 1 {
        let (twin, fixture) = &plan[0];
        match twin.seed_fixture(&replacement, fixture) {
            Ok(value) => value,
            Err(e) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"error": e.to_string()})),
                )
                    .into_response();
            }
        }
    } else {
        let mut results = serde_json::Map::new();
        for (twin, fixture) in &plan {
            match twin.seed_fixture(&replacement, fixture) {
                Ok(value) => {
                    results.insert(twin.name().to_string(), value);
                }
                Err(e) => {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(json!({"error": e.to_string()})),
                    )
                        .into_response();
                }
            }
        }
        Value::Object(results)
    };
    let clock = replacement.now();
    state.world.commit_reset(replacement);
    Json(json!({"ok": true, "clock": clock, "seeded": seeded})).into_response()
}

async fn seed_world(State(state): State<ControlState>, Json(req): Json<SeedReq>) -> Response {
    let Some(twin) = state.twins.get(&req.service) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error": format!("unknown service '{}'", req.service)})),
        )
            .into_response();
    };
    match state.world.seed_service(twin.as_ref(), &req.fixture) {
        Ok(seeded) => Json(json!({
            "ok": true,
            "service": req.service,
            "fixture": req.fixture,
            "clock": state.world.now(),
            "seeded": seeded,
        }))
        .into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct SnapshotQuery {
    #[serde(default)]
    include_state: bool,
}

async fn create_snapshot(
    State(state): State<ControlState>,
    Query(q): Query<SnapshotQuery>,
) -> Response {
    let _op = state.world.lock_op();
    match state.world.snapshot_unlocked() {
        Ok(id) => {
            if !q.include_state {
                return Json(json!({"snapshot_id": id})).into_response();
            }
            let mut services = serde_json::Map::new();
            for name in state.twin_order.iter() {
                if let Some(twin) = state.twins.get(name) {
                    let mut tables = serde_json::Map::new();
                    for res in twin.resources() {
                        let rows = state.world.list(&res.table).unwrap_or_default();
                        tables.insert(res.table, Value::Array(rows));
                    }
                    services.insert(name.clone(), Value::Object(tables));
                }
            }
            Json(json!({
                "snapshot_id": id,
                "clock": state.world.now(),
                "services": services,
            }))
            .into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RestoreReq {
    snapshot_id: String,
}

async fn restore_snapshot(
    State(state): State<ControlState>,
    Json(req): Json<RestoreReq>,
) -> Response {
    match state.world.restore(&req.snapshot_id) {
        Ok(()) => Json(json!({"ok": true, "clock": state.world.now()})).into_response(),
        Err(e) => (StatusCode::NOT_FOUND, Json(json!({"error": e.to_string()}))).into_response(),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClockReq {
    seconds: i64,
}

async fn advance_clock(State(state): State<ControlState>, Json(req): Json<ClockReq>) -> Response {
    let ordered: Vec<Arc<dyn Twin>> = state
        .twin_order
        .iter()
        .filter_map(|name| state.twins.get(name).cloned())
        .collect();
    match state.world.advance_clock_with_twins(req.seconds, &ordered) {
        Ok(clock) => Json(json!({"clock": clock})).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChaosReq {
    service: Option<String>,
    #[serde(flatten)]
    config: ChaosConfig,
}

async fn set_chaos(State(state): State<ControlState>, Json(req): Json<ChaosReq>) -> Response {
    let Some(svc) = req.service.or_else(|| state.twin_order.first().cloned()) else {
        return (StatusCode::NOT_FOUND, Json(json!({"error": "no services"}))).into_response();
    };
    let Some(twin) = state.twins.get(&svc) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error": format!("unknown service '{svc}'")})),
        )
            .into_response();
    };
    let valid_ops = twin.chaos_operations();
    for op in req
        .config
        .fail_after_commit
        .keys()
        .chain(req.config.fail_after_commit_once.keys())
    {
        if !valid_ops.contains(&op.as_str()) {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "error": format!("unknown chaos operation '{op}' for service '{svc}'"),
                    "valid_operations": valid_ops,
                })),
            )
                .into_response();
        }
    }
    state.world.set_chaos(&svc, req.config);
    Json(json!({"ok": true, "service": svc})).into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RegisterWebhookReq {
    service: String,
    url: String,
    #[serde(default)]
    events: Vec<String>,
    #[serde(default)]
    secret: Option<String>,
}

async fn register_webhook(
    State(state): State<ControlState>,
    Json(req): Json<RegisterWebhookReq>,
) -> Response {
    if !state.twins.contains_key(&req.service) {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error": format!("unknown service '{}'", req.service)})),
        )
            .into_response();
    }
    match state
        .world
        .register_webhook(&req.service, &req.url, req.events, req.secret)
    {
        Ok(sub) => (StatusCode::CREATED, Json(sub)).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

async fn list_webhooks(
    State(state): State<ControlState>,
    Query(q): Query<ServiceQuery>,
) -> Response {
    match state.world.list_webhooks(q.service.as_deref()) {
        Ok(webhooks) => {
            let redacted: Vec<Value> = webhooks
                .into_iter()
                .map(|w| {
                    json!({
                        "id": w.id,
                        "service": w.service,
                        "url": w.url,
                        "events": w.events,
                        "has_secret": w.secret.is_some(),
                        "created_at": w.created_at,
                    })
                })
                .collect();
            Json(json!({"webhooks": redacted})).into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

async fn delete_webhook(State(state): State<ControlState>, Path(id): Path<String>) -> Response {
    match state.world.delete_webhook(&id) {
        Ok(true) => Json(json!({"ok": true, "id": id})).into_response(),
        Ok(false) => (
            StatusCode::NOT_FOUND,
            Json(json!({"error": format!("unknown webhook '{id}'")})),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

async fn list_webhook_deliveries(
    State(state): State<ControlState>,
    Query(q): Query<ServiceQuery>,
) -> Response {
    match state.world.webhook_deliveries(q.service.as_deref()) {
        Ok(deliveries) => Json(json!({"deliveries": deliveries})).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

async fn check_invariants(State(state): State<ControlState>, body: axum::body::Bytes) -> Response {
    let req: ServiceQuery = if body.iter().all(|b| b.is_ascii_whitespace()) {
        ServiceQuery { service: None }
    } else {
        match serde_json::from_slice(&body) {
            Ok(req) => req,
            Err(e) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"error": format!("invalid invariants payload: {e}")})),
                )
                    .into_response();
            }
        }
    };
    let mut all = serde_json::Map::new();
    let names: Vec<String> = match req.service {
        Some(s) => vec![s],
        None => state.twin_order.as_ref().clone(),
    };
    for name in names {
        let Some(twin) = state.twins.get(&name) else {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({"error": format!("unknown service '{name}'")})),
            )
                .into_response();
        };
        match state.world.check_invariants(twin.as_ref()) {
            Ok(res) => {
                all.insert(name, serde_json::to_value(res).unwrap_or(Value::Null));
            }
            Err(e) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({"error": e.to_string()})),
                )
                    .into_response();
            }
        }
    }
    Json(json!({"invariants": all})).into_response()
}

async fn export_pod(State(state): State<ControlState>) -> Response {
    match state.world.export_pod() {
        Ok(pod) => Json(pod).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": e.to_string()})),
        )
            .into_response(),
    }
}

async fn import_pod(State(state): State<ControlState>, Json(pod): Json<WorldPod>) -> Response {
    let world = state.world.clone();
    match tokio::task::spawn_blocking(move || world.import_pod(&pod)).await {
        Ok(Ok(())) => Json(json!({"ok": true, "clock": state.world.now()})).into_response(),
        Ok(Err(e)) => (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": e.to_string()})),
        )
            .into_response(),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": "pod import task failed"})),
        )
            .into_response(),
    }
}
