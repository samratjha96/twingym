use super::*;
use crate::twin::ResourceSpec;
use rusqlite::{Connection, DatabaseName};

struct DummyTwin;
impl Twin for DummyTwin {
    fn name(&self) -> &'static str {
        "dummy"
    }
    fn label(&self) -> &'static str {
        "Dummy"
    }
    fn mount(&self) -> &'static str {
        "/dummy"
    }
    fn hosts(&self) -> &'static [&'static str] {
        &["api.dummy.test"]
    }
    fn resources(&self) -> Vec<ResourceSpec> {
        vec![ResourceSpec {
            table: "dummy_items".to_string(),
            prefix: "itm".to_string(),
            label: "Items".to_string(),
            extra_columns_sql: String::new(),
        }]
    }
    fn fixtures(&self) -> Vec<&'static str> {
        vec!["seeded", "fails_after_write"]
    }
    fn seed_fixture(&self, world: &World, fixture: &str) -> Result<Value, CoreError> {
        if !self.fixtures().contains(&fixture) {
            return Err(CoreError::InvalidArgument(fixture.into()));
        }
        let id = world.next_id("itm");
        let row = serde_json::json!({"id": id, "fixture": fixture});
        world.put("dummy_items", &id, &row)?;
        if fixture == "fails_after_write" {
            return Err(CoreError::InvalidArgument("seed failed".into()));
        }
        Ok(row)
    }
    fn router(&self, _world: Arc<World>) -> axum::Router {
        axum::Router::new()
    }
}

#[tokio::test]
async fn reset_only_replaces_world_after_fixture_succeeds() {
    use axum::{
        body,
        http::{Request, StatusCode},
    };
    use serde_json::json;
    use tower::ServiceExt;

    let twins: Vec<Arc<dyn Twin>> = vec![Arc::new(DummyTwin)];
    let world = Arc::new(World::new(&twins).unwrap());
    let app = crate::app::build_app(world.clone(), twins, None);
    let post = |path, payload: Value| {
        let app = app.clone();
        async move {
            let request = Request::post(path)
                .header("content-type", "application/json")
                .body(body::Body::from(payload.to_string()))
                .unwrap();
            let response = app.oneshot(request).await.unwrap();
            let status = response.status();
            let bytes = body::to_bytes(response.into_body(), 4096).await.unwrap();
            (status, serde_json::from_slice::<Value>(&bytes).unwrap())
        }
    };
    let original = json!({"id": "saved", "value": 1});
    world.put("dummy_items", "saved", &original).unwrap();
    let (status, snapshot) = post("/_twin/snapshot", json!({})).await;
    assert_eq!(status, StatusCode::OK);
    let current = json!({"id": "saved", "value": 2});

    for (payload, expected) in [
        (
            json!({"service": "dummy", "fixture": "bogus"}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"service": "missing", "fixture": "seeded"}),
            StatusCode::NOT_FOUND,
        ),
        (json!({"service": "missing"}), StatusCode::NOT_FOUND),
        (
            json!({"fixture": "fails_after_write"}),
            StatusCode::BAD_REQUEST,
        ),
    ] {
        world.put("dummy_items", "saved", &current).unwrap();
        let live_clock = world.advance_clock(60).unwrap();
        let (status, _) = post("/_twin/reset", payload.clone()).await;
        assert_eq!(status, expected, "{payload}");
        let live_rows = world.list("dummy_items").unwrap();
        let clock_after_reset = world.now();
        let (status, result) = post("/_twin/restore", snapshot.clone()).await;
        assert_eq!(status, StatusCode::OK, "{payload}: {result}");
        assert_eq!(live_rows, vec![current.clone()], "{payload}");
        assert_eq!(clock_after_reset, live_clock, "{payload}");
        assert_eq!(world.list("dummy_items").unwrap(), vec![original.clone()]);
        assert_eq!(world.now(), DEFAULT_INITIAL_TIME);
    }

    let (status, result) = post(
        "/_twin/reset",
        json!({"fixture": "seeded", "initial_time": 42}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(result["clock"], 42);
    assert_eq!(result["seeded"]["fixture"], "seeded");
    assert_eq!(
        world.list("dummy_items").unwrap(),
        vec![result["seeded"].clone()]
    );
    assert_eq!(
        post("/_twin/restore", snapshot).await.0,
        StatusCode::NOT_FOUND
    );
}

#[test]
fn snapshot_restore_and_pod_roundtrip() {
    let twin: Arc<dyn Twin> = Arc::new(DummyTwin);
    let world = World::new(&[twin]).unwrap();
    let id = world.next_id("itm");
    world
        .put("dummy_items", &id, &serde_json::json!({"id": id, "v": 1}))
        .unwrap();
    let snap = world.snapshot().unwrap();

    world.advance_clock(3600).unwrap();
    world
        .put("dummy_items", &id, &serde_json::json!({"id": id, "v": 2}))
        .unwrap();
    assert_eq!(world.get("dummy_items", &id).unwrap().unwrap()["v"], 2);

    world.restore(&snap).unwrap();
    assert_eq!(world.now(), DEFAULT_INITIAL_TIME);
    assert_eq!(world.get("dummy_items", &id).unwrap().unwrap()["v"], 1);

    let pod = world.export_pod().unwrap();
    world.reset(None).unwrap();
    assert!(world.list("dummy_items").unwrap().is_empty());
    world.import_pod(&pod).unwrap();
    assert_eq!(world.get("dummy_items", &id).unwrap().unwrap()["v"], 1);
}

async fn control_request(
    app: &axum::Router,
    method: &str,
    path: &str,
    body: Value,
) -> (axum::http::StatusCode, Value) {
    use axum::body::{Body, to_bytes};
    use axum::http::Request;
    use tower::ServiceExt;

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

fn control_app() -> (axum::Router, Arc<World>) {
    let twins: Vec<Arc<dyn Twin>> = vec![Arc::new(DummyTwin)];
    let world = Arc::new(World::new(&twins).unwrap());
    (crate::app::build_app(world.clone(), twins, None), world)
}

#[tokio::test]
async fn pod_import_rejects_bad_database_without_changing_world() {
    use axum::http::StatusCode;
    use serde_json::json;

    let (app, world) = control_app();
    let path = "/_twin/log";
    world
        .record_request("dummy", "GET", "/items", 200, "req_1", false, None)
        .unwrap();
    let before = control_request(&app, "GET", path, Value::Null).await;
    assert_eq!(before.0, StatusCode::OK);
    assert_eq!(before.1["entries"][0]["request_id"], "req_1");
    let (status, pod) = control_request(&app, "GET", "/_twin/pod/export", Value::Null).await;
    assert_eq!(status, StatusCode::OK);

    let incomplete = Connection::open_in_memory().unwrap();
    incomplete
        .execute_batch("CREATE TABLE unrelated (id INTEGER);")
        .unwrap();
    for db_bytes in [
        json!([1, 2, 3]),
        json!(incomplete.serialize(DatabaseName::Main).unwrap().to_vec()),
    ] {
        let mut bad = pod.clone();
        bad["db_bytes"] = db_bytes;
        bad["clock"] = json!(123);
        let (status, body) = control_request(&app, "POST", "/_twin/pod/import", bad).await;
        let after = control_request(&app, "GET", path, Value::Null).await;
        assert_eq!(
            (status, after),
            (StatusCode::BAD_REQUEST, before.clone()),
            "{body}"
        );
        assert_eq!(world.now(), DEFAULT_INITIAL_TIME);
    }

    world.advance_clock(60).unwrap();
    world
        .record_request("dummy", "GET", "/items", 200, "req_2", false, None)
        .unwrap();
    assert_eq!(
        control_request(&app, "POST", "/_twin/pod/import", pod).await,
        (
            StatusCode::OK,
            json!({"ok": true, "clock": DEFAULT_INITIAL_TIME})
        )
    );
    assert_eq!(
        control_request(&app, "GET", path, Value::Null).await,
        before
    );
}

#[tokio::test]
async fn chaos_rejects_unknown_service() {
    use axum::http::StatusCode;
    use serde_json::json;

    let (app, world) = control_app();
    let path = "/_twin/chaos";
    for body in [
        json!({"latency_ms": 10}),
        json!({"service": "dummy", "latency_ms": 10}),
    ] {
        assert_eq!(
            control_request(&app, "POST", path, body).await,
            (StatusCode::OK, json!({"ok": true, "service": "dummy"}))
        );
        assert_eq!(world.chaos_latency_ms("dummy"), 10);
    }
    let unknown = json!({"service": "missing", "latency_ms": 10});
    assert_eq!(
        control_request(&app, "POST", path, unknown).await,
        (
            StatusCode::NOT_FOUND,
            json!({"error": "unknown service 'missing'"})
        )
    );
    assert_eq!(world.chaos_latency_ms("missing"), 0);

    let empty = crate::app::build_app(Arc::new(World::new(&[]).unwrap()), vec![], None);
    assert_eq!(
        control_request(&empty, "POST", path, json!({})).await,
        (StatusCode::NOT_FOUND, json!({"error": "no services"}))
    );
}

#[tokio::test]
async fn invariants_reject_unknown_service() {
    use axum::http::StatusCode;
    use serde_json::json;

    let (app, _) = control_app();
    let path = "/_twin/invariants/check";
    for body in [json!({}), json!({"service": "dummy"})] {
        assert_eq!(
            control_request(&app, "POST", path, body).await,
            (StatusCode::OK, json!({"invariants": {"dummy": []}}))
        );
    }
    assert_eq!(
        control_request(&app, "POST", path, json!({"service": "missing"})).await,
        (
            StatusCode::NOT_FOUND,
            json!({"error": "unknown service 'missing'"})
        )
    );
}

#[tokio::test]
async fn clock_overflow_returns_400_without_poisoning_world() {
    use axum::http::StatusCode;
    use serde_json::json;

    let (app, world) = control_app();
    let (status, _) = control_request(
        &app,
        "POST",
        "/_twin/clock/advance",
        json!({"seconds": i64::MAX}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(world.now(), DEFAULT_INITIAL_TIME);
    let (health_status, health) = control_request(&app, "GET", "/_twin/health", Value::Null).await;
    assert_eq!(health_status, StatusCode::OK);
    assert_eq!(health["ok"], true);
}

#[tokio::test]
async fn vendor_host_cannot_reach_control_plane_and_unknown_reset_fields_fail() {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use serde_json::json;
    use tower::ServiceExt;

    let (app, world) = control_app();
    world
        .put("dummy_items", "keep", &json!({"id": "keep"}))
        .unwrap();

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/_twin/reset")
                .header("host", "api.dummy.test")
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    assert!(world.get("dummy_items", "keep").unwrap().is_some());

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/_twin/reset")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"fixtures":["seeded"]}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(resp.status().is_client_error());
    assert!(world.get("dummy_items", "keep").unwrap().is_some());

    let (status, _) = control_request(
        &app,
        "POST",
        "/_twin/seed",
        json!({"service": "dummy", "fixture": "seeded"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(world.get("dummy_items", "keep").unwrap().is_some());
    assert_eq!(world.list("dummy_items").unwrap().len(), 2);

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/_twin/reset")
                .header("host", "127.0.0.1:5110")
                .header("origin", "https://evil.example")
                .header("sec-fetch-site", "cross-site")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert!(world.get("dummy_items", "keep").unwrap().is_some());

    let (_, mut pod) = control_request(&app, "GET", "/_twin/pod/export", Value::Null).await;
    pod["version"] = json!(999);
    assert_eq!(
        control_request(&app, "POST", "/_twin/pod/import", pod.clone())
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    pod["version"] = json!(1);
    pod["id_counter"] = json!(u64::MAX);
    assert_eq!(
        control_request(&app, "POST", "/_twin/pod/import", pod)
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
}
