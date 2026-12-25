//! Drives the MCP JSON-RPC loop against a real loopback TwinGym server.

use serde_json::{Value, json};
use std::sync::Arc;
use tokio::io::{
    AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines, ReadHalf, WriteHalf,
};
use twin_github::GitHubTwin;
use twin_linear::LinearTwin;
use twin_stripe::StripeTwin;
use twingym_core::{Twin, World, build_app};
use twingym_mcp::{Control, console_router, serve};

struct Server {
    world: Arc<World>,
    url: String,
}

async fn start_server(admin_token: Option<&str>) -> Server {
    let twins: Vec<Arc<dyn Twin>> = vec![
        Arc::new(StripeTwin),
        Arc::new(GitHubTwin),
        Arc::new(LinearTwin),
    ];
    let world = Arc::new(World::new(&twins).unwrap());
    let app =
        build_app(world.clone(), twins, admin_token.map(String::from)).merge(console_router());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Server { world, url }
}

struct Mcp {
    tx: WriteHalf<DuplexStream>,
    rx: Lines<BufReader<ReadHalf<DuplexStream>>>,
    next_id: i64,
}

impl Mcp {
    fn connect(url: &str, admin_token: Option<&str>) -> Self {
        let (client, server) = tokio::io::duplex(1 << 20);
        let (server_rx, server_tx) = tokio::io::split(server);
        let control = Control::new(url, admin_token.map(String::from)).unwrap();
        tokio::spawn(serve(BufReader::new(server_rx), server_tx, control));
        let (rx, tx) = tokio::io::split(client);
        Self {
            tx,
            rx: BufReader::new(rx).lines(),
            next_id: 0,
        }
    }

    async fn send_line(&mut self, line: &str) {
        self.tx
            .write_all(format!("{line}\n").as_bytes())
            .await
            .unwrap();
    }

    async fn recv(&mut self) -> Value {
        let line = self
            .rx
            .next_line()
            .await
            .unwrap()
            .expect("server closed stdout");
        serde_json::from_str(&line).unwrap()
    }

    async fn request(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        let msg = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        self.send_line(&msg.to_string()).await;
        let reply = self.recv().await;
        assert_eq!(reply["jsonrpc"], "2.0");
        assert_eq!(reply["id"], id, "reply id mismatch: {reply}");
        reply
    }

    /// Call a tool; returns (isError, parsed text payload).
    async fn call(&mut self, name: &str, args: Value) -> (bool, Value) {
        let reply = self
            .request("tools/call", json!({"name": name, "arguments": args}))
            .await;
        let result = &reply["result"];
        assert!(
            reply.get("error").is_none(),
            "unexpected JSON-RPC error: {reply}"
        );
        assert_eq!(result["content"][0]["type"], "text");
        let text = result["content"][0]["text"].as_str().unwrap();
        (
            result["isError"].as_bool().unwrap(),
            serde_json::from_str(text).unwrap(),
        )
    }

    async fn ok(&mut self, name: &str, args: Value) -> Value {
        let (is_error, body) = self.call(name, args).await;
        assert!(!is_error, "{name} failed: {body}");
        body
    }
}

async fn setup() -> (Server, Mcp) {
    let server = start_server(None).await;
    let mcp = Mcp::connect(&server.url, None);
    (server, mcp)
}

fn tmp_path(name: &str) -> String {
    format!(
        "{}/{name}-{}.pod",
        env!("CARGO_TARGET_TMPDIR"),
        std::process::id()
    )
}

#[tokio::test]
async fn lifecycle_and_protocol_errors() {
    let (_server, mut mcp) = setup().await;

    let discover = mcp
        .request(
            "server/discover",
            json!({"_meta": {"io.modelcontextprotocol/protocolVersion": "2026-07-28"}}),
        )
        .await;
    assert_eq!(discover["result"]["resultType"], "complete");
    assert_eq!(
        discover["result"]["supportedVersions"],
        json!(["2026-07-28"])
    );
    assert_eq!(
        discover["result"]["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
        "twingym"
    );
    assert!(discover["result"]["capabilities"]["tools"].is_object());

    let bad_version = mcp
        .request(
            "tools/list",
            json!({"_meta": {"io.modelcontextprotocol/protocolVersion": "2025-03-26"}}),
        )
        .await;
    assert_eq!(bad_version["error"]["code"], -32022);
    assert_eq!(
        bad_version["error"]["data"]["supported"],
        json!(["2026-07-28"])
    );
    assert_eq!(bad_version["error"]["data"]["requested"], "2025-03-26");

    let legacy_init = mcp
        .request("initialize", json!({"protocolVersion": "2025-06-18"}))
        .await;
    assert_eq!(legacy_init["error"]["code"], -32601);
    assert!(
        legacy_init["error"]["message"]
            .as_str()
            .unwrap()
            .contains("2026-07-28")
    );

    // A notification gets no reply: the next line read must answer server/discover.
    mcp.send_line(r#"{"jsonrpc":"2.0","method":"notifications/cancelled"}"#)
        .await;
    let after_note = mcp.request("server/discover", json!({})).await;
    assert_eq!(
        after_note["result"]["supportedVersions"],
        json!(["2026-07-28"])
    );

    let missing = mcp.request("resources/list", json!({})).await;
    assert_eq!(missing["error"]["code"], -32601);

    mcp.send_line("{not json").await;
    let parse = mcp.recv().await;
    assert_eq!(parse["error"]["code"], -32700);
    assert_eq!(parse["id"], Value::Null);

    let bad_tool = mcp
        .request(
            "tools/call",
            json!({"name": "drop_tables", "arguments": {}}),
        )
        .await;
    assert_eq!(bad_tool["error"]["code"], -32602);
}

#[tokio::test]
async fn tools_list_exposes_every_tool_with_schema() {
    let (_server, mut mcp) = setup().await;
    let reply = mcp
        .request(
            "tools/list",
            json!({"_meta": {"io.modelcontextprotocol/protocolVersion": "2026-07-28"}}),
        )
        .await;
    assert_eq!(reply["result"]["resultType"], "complete");
    let tools = reply["result"]["tools"].as_array().unwrap();
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(
        names,
        [
            "list_services",
            "get_state",
            "get_request_log",
            "reset_world",
            "seed_fixture",
            "snapshot",
            "restore",
            "advance_clock",
            "set_chaos",
            "check_invariants",
            "export_pod",
            "import_pod",
            "state_diff",
            "register_webhook",
            "list_webhooks",
            "webhook_deliveries",
        ]
    );
    for t in tools {
        assert_eq!(t["inputSchema"]["type"], "object", "{t}");
        assert!(t["title"].as_str().is_some_and(|s| !s.is_empty()), "{t}");
        assert!(t["description"].as_str().is_some_and(|d| !d.is_empty()));
        assert!(t["annotations"].is_object(), "{t}");
    }
    let restore = tools.iter().find(|t| t["name"] == "restore").unwrap();
    assert_eq!(restore["inputSchema"]["required"], json!(["snapshot_id"]));
    assert_eq!(restore["annotations"]["destructiveHint"], true);

    let call = mcp
        .request(
            "tools/call",
            json!({"name": "list_services", "arguments": {}}),
        )
        .await;
    assert_eq!(call["result"]["resultType"], "complete");
    assert_eq!(call["result"]["isError"], false);
    assert!(call["result"]["structuredContent"]["services"].is_array());
}

#[tokio::test]
async fn list_services_returns_descriptors() {
    let (_server, mut mcp) = setup().await;
    let body = mcp.ok("list_services", json!({})).await;
    let names: Vec<&str> = body["services"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["stripe", "github", "linear"]);
    assert_eq!(
        body["services"][0]["resources"][0]["table"],
        "stripe_customers"
    );
}

#[tokio::test]
async fn snapshot_advance_restore_rewinds_clock_and_data() {
    let (server, mut mcp) = setup().await;
    let before = mcp.ok("get_state", json!({"service": "stripe"})).await["clock"]
        .as_i64()
        .unwrap();

    let snap = mcp.ok("snapshot", json!({})).await;
    let id = snap["snapshot_id"].as_str().unwrap().to_string();

    let advanced = mcp.ok("advance_clock", json!({"seconds": 3600})).await;
    assert_eq!(advanced["clock"], before + 3600);
    server
        .world
        .put("stripe_customers", "cus_late", &json!({"id": "cus_late"}))
        .unwrap();
    let mid = mcp.ok("get_state", json!({"service": "stripe"})).await;
    assert_eq!(mid["clock"], before + 3600);
    assert_eq!(
        mid["resources"]["stripe_customers"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    mcp.ok("restore", json!({"snapshot_id": id})).await;
    let after = mcp.ok("get_state", json!({"service": "stripe"})).await;
    assert_eq!(after["clock"], before);
    assert_eq!(after["resources"]["stripe_customers"], json!([]));

    let (is_error, body) = mcp
        .call("restore", json!({"snapshot_id": "snap_nope"}))
        .await;
    assert!(is_error);
    assert_eq!(body["status"], 404);

    let (is_error, body) = mcp.call("advance_clock", json!({"seconds": "soon"})).await;
    assert!(is_error, "{body}");
}

#[tokio::test]
async fn state_diff_tracks_previous_call_and_snapshot_baselines() {
    let (server, mut mcp) = setup().await;
    let w = &server.world;

    let first = mcp.ok("state_diff", json!({})).await;
    assert_eq!(
        first["baseline_set"]["rows"]["stripe"]["stripe_customers"],
        0
    );

    w.put(
        "stripe_customers",
        "cus_1",
        &json!({"id": "cus_1", "email": "a@x.io"}),
    )
    .unwrap();
    let added = mcp.ok("state_diff", json!({})).await;
    assert_eq!(
        added["summary"],
        json!({"added": 1, "removed": 0, "changed": 0})
    );
    assert_eq!(
        added["changes"]["stripe"]["stripe_customers"]["added"][0]["id"],
        "cus_1"
    );

    let snap = mcp.ok("snapshot", json!({})).await["snapshot_id"]
        .as_str()
        .unwrap()
        .to_string();

    w.put(
        "stripe_customers",
        "cus_1",
        &json!({"id": "cus_1", "email": "b@x.io"}),
    )
    .unwrap();
    w.put(
        "github_issues",
        "ghi_1",
        &json!({"id": "ghi_1", "title": "bug"}),
    )
    .unwrap();
    let changed = mcp.ok("state_diff", json!({"service": "stripe"})).await;
    assert_eq!(
        changed["summary"],
        json!({"added": 0, "removed": 0, "changed": 1})
    );
    assert_eq!(
        changed["changes"]["stripe"]["stripe_customers"]["changed"][0],
        json!({"id": "cus_1", "fields": {"email": {"before": "a@x.io", "after": "b@x.io"}}})
    );
    assert!(
        changed["changes"].get("github").is_none(),
        "service filter leaked: {changed}"
    );

    w.delete("stripe_customers", "cus_1").unwrap();
    mcp.ok("advance_clock", json!({"seconds": 60})).await;
    let vs_snap = mcp.ok("state_diff", json!({"snapshot_id": snap})).await;
    assert_eq!(vs_snap["baseline"], snap);
    assert_eq!(
        vs_snap["summary"],
        json!({"added": 1, "removed": 1, "changed": 0})
    );
    assert_eq!(
        vs_snap["changes"]["stripe"]["stripe_customers"]["removed"][0]["id"],
        "cus_1"
    );
    assert_eq!(
        vs_snap["changes"]["github"]["github_issues"]["added"][0]["id"],
        "ghi_1"
    );
    assert_eq!(
        vs_snap["clock"]["after"].as_i64().unwrap() - vs_snap["clock"]["before"].as_i64().unwrap(),
        60
    );

    let (is_error, _) = mcp
        .call("state_diff", json!({"snapshot_id": "snap_unknown"}))
        .await;
    assert!(is_error);
}

#[tokio::test]
async fn pod_export_import_roundtrip() {
    let (server, mut mcp) = setup().await;
    server
        .world
        .put(
            "linear_issues",
            "lin_1",
            &json!({"id": "lin_1", "title": "ship"}),
        )
        .unwrap();
    let clock = mcp.ok("advance_clock", json!({"seconds": 86400})).await["clock"]
        .as_i64()
        .unwrap();

    let path = tmp_path("roundtrip");
    let exported = mcp.ok("export_pod", json!({"path": path})).await;
    assert_eq!(exported["clock"], clock);
    let file: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(file["clock"], clock);

    mcp.ok("reset_world", json!({})).await;
    let wiped = mcp.ok("get_state", json!({"service": "linear"})).await;
    assert_eq!(wiped["resources"]["linear_issues"], json!([]));
    assert_ne!(wiped["clock"], clock);

    mcp.ok("import_pod", json!({"path": path})).await;
    let back = mcp.ok("get_state", json!({"service": "linear"})).await;
    assert_eq!(back["clock"], clock);
    assert_eq!(back["resources"]["linear_issues"][0]["title"], "ship");
    std::fs::remove_file(&path).unwrap();

    let (is_error, _) = mcp
        .call("import_pod", json!({"path": tmp_path("missing")}))
        .await;
    assert!(is_error);
}

#[tokio::test]
async fn request_log_chaos_invariants_and_reset_errors() {
    let (server, mut mcp) = setup().await;
    let w = &server.world;
    w.record_request("stripe", "POST", "/v1/customers", 200, "req_1", false, None)
        .unwrap();
    let second = w
        .record_request("github", "GET", "/github/issues", 200, "req_2", false, None)
        .unwrap();
    w.record_request(
        "stripe",
        "GET",
        "/v1/customers",
        429,
        "req_3",
        false,
        Some("rate_limit"),
    )
    .unwrap();

    let stripe = mcp
        .ok("get_request_log", json!({"service": "stripe"}))
        .await;
    let ids: Vec<&str> = stripe["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["request_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["req_1", "req_3"]);
    let after = mcp.ok("get_request_log", json!({"after": second})).await;
    assert_eq!(after["entries"].as_array().unwrap().len(), 1);
    assert_eq!(after["entries"][0]["request_id"], "req_3");

    let (is_error, bad_chaos) = mcp
        .call(
            "set_chaos",
            json!({"service": "github", "fail_after_commit_once": {"create_issue": 1}}),
        )
        .await;
    assert!(is_error);
    assert_eq!(bad_chaos["status"], 400);

    mcp.ok("set_chaos", json!({"service": "github", "seed": 3, "rate_limit_prob": 0.5, "fail_after_commit_once": {"POST /repos/{owner}/{repo}/issues": 1}})).await;
    let state = mcp.ok("get_state", json!({"service": "github"})).await;
    assert_eq!(state["chaos"]["config"]["rate_limit_prob"], 0.5);
    assert_eq!(
        state["chaos"]["remaining_once"]["POST /repos/{owner}/{repo}/issues"],
        1
    );

    let inv = mcp
        .ok("check_invariants", json!({"service": "github"}))
        .await;
    let keys: Vec<&String> = inv["invariants"].as_object().unwrap().keys().collect();
    assert_eq!(keys, ["github"]);

    let (is_error, body) = mcp
        .call(
            "reset_world",
            json!({"service": "stripe", "fixture": "no_such_fixture"}),
        )
        .await;
    assert!(is_error);
    assert_eq!(body["status"], 400);
}

#[tokio::test]
async fn admin_token_is_forwarded() {
    let server = start_server(Some("s3cret")).await;

    let mut anon = Mcp::connect(&server.url, None);
    let (is_error, body) = anon.call("list_services", json!({})).await;
    assert!(is_error);
    assert_eq!(body["status"], 401);

    let mut wrong = Mcp::connect(&server.url, Some("nope"));
    let (is_error, _) = wrong.call("snapshot", json!({})).await;
    assert!(is_error);

    let mut authed = Mcp::connect(&server.url, Some("s3cret"));
    let body = authed.ok("list_services", json!({})).await;
    assert_eq!(body["services"].as_array().unwrap().len(), 3);
    authed.ok("snapshot", json!({})).await;
}

#[tokio::test]
async fn unreachable_server_is_a_tool_error() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let mut mcp = Mcp::connect(&url, None);
    let (is_error, body) = mcp.call("list_services", json!({})).await;
    assert!(is_error);
    assert!(
        body["error"].as_str().unwrap().contains("unreachable"),
        "{body}"
    );
}

#[tokio::test]
async fn console_is_served_and_service_agnostic() {
    let server = start_server(Some("s3cret")).await;
    let http = reqwest::Client::new();

    let index = http.get(format!("{}/", server.url)).send().await.unwrap();
    assert_eq!(index.status(), 200);
    assert!(
        index.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/html")
    );
    assert_eq!(index.headers()["cache-control"], "no-cache");
    let html = index.text().await.unwrap();
    assert!(html.contains(r#"<script src="/console/app.js">"#));

    for (path, kind) in [
        ("/console/app.js", "text/javascript"),
        ("/console/style.css", "text/css"),
    ] {
        let resp = http
            .get(format!("{}{path}", server.url))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200, "{path}");
        assert!(
            resp.headers()["content-type"]
                .to_str()
                .unwrap()
                .starts_with(kind),
            "{path}"
        );
        assert_eq!(resp.headers()["cache-control"], "no-cache", "{path}");
    }

    let js = http
        .get(format!("{}/console/app.js", server.url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap()
        .to_lowercase();
    for name in ["stripe", "github", "linear", "customer", "issue"] {
        assert!(!js.contains(name), "console JS hardcodes '{name}'");
    }
    assert!(
        !js.contains("innerhtml"),
        "console JS must not inject markup"
    );
}

/// Send raw lines and return the replies, or panic if the loop stalls.
async fn raw(mcp: &mut Mcp, line: &str) -> Value {
    mcp.send_line(line).await;
    tokio::time::timeout(std::time::Duration::from_secs(2), mcp.recv())
        .await
        .expect("no reply within 2s")
}

#[tokio::test]
async fn malformed_envelopes_are_rejected_before_dispatch() {
    let (_server, mut mcp) = setup().await;
    let clock = |s: Value| s["clock"].as_i64().unwrap();
    let start = clock(mcp.ok("get_state", json!({"service": "stripe"})).await);

    // Wrong jsonrpc version must not run the tool.
    let reply = raw(&mut mcp, r#"{"jsonrpc":"1.0","id":7,"method":"tools/call","params":{"name":"advance_clock","arguments":{"seconds":10}}}"#).await;
    assert_eq!(reply["error"]["code"], -32600, "{reply}");
    assert_eq!(reply["id"], 7);
    assert_eq!(
        clock(mcp.ok("get_state", json!({"service": "stripe"})).await),
        start
    );

    for line in [
        "{}",
        "[]",
        "42",
        r#"{"jsonrpc":"2.0","id":{},"method":"ping"}"#,
        r#"{"jsonrpc":"2.0","id":[1],"method":"ping"}"#,
    ] {
        let reply = raw(&mut mcp, line).await;
        assert_eq!(reply["error"]["code"], -32600, "{line} -> {reply}");
        assert_eq!(reply["id"], Value::Null, "{line} -> {reply}");
    }
    let reply = raw(&mut mcp, r#"{"jsonrpc":"2.0","id":"a","method":7}"#).await;
    assert_eq!(
        (reply["error"]["code"].clone(), reply["id"].clone()),
        (json!(-32600), json!("a"))
    );
    let reply = raw(
        &mut mcp,
        r#"{"jsonrpc":"2.0","id":"b","method":"ping","params":"x"}"#,
    )
    .await;
    assert_eq!(
        (reply["error"]["code"].clone(), reply["id"].clone()),
        (json!(-32600), json!("b"))
    );

    // The valid counterparts still work, and a valid notification stays silent.
    mcp.send_line(r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{}}"#)
        .await;
    let reply = raw(
        &mut mcp,
        r#"{"jsonrpc":"2.0","id":"p","method":"server/discover"}"#,
    )
    .await;
    assert_eq!(
        reply["result"]["supportedVersions"],
        json!(["2026-07-28"]),
        "{reply}"
    );
    mcp.ok("advance_clock", json!({"seconds": 10})).await;
    assert_eq!(
        clock(mcp.ok("get_state", json!({"service": "stripe"})).await),
        start + 10
    );
}

#[tokio::test]
async fn invalid_arguments_never_mutate_the_world() {
    let (server, mut mcp) = setup().await;
    server
        .world
        .put("stripe_customers", "cus_keep", &json!({"id": "cus_keep"}))
        .unwrap();
    mcp.ok("snapshot", json!({})).await;
    mcp.ok(
        "set_chaos",
        json!({"service": "stripe", "rate_limit_prob": 0.5}),
    )
    .await;

    for (tool, args) in [
        ("reset_world", json!({"fixtures": "misspelled"})),
        ("reset_world", json!({"service": 1})),
        (
            "set_chaos",
            json!({"service": "stripe", "rate_limit_prob": 2}),
        ),
        ("set_chaos", json!({"service": "stripe", "latency_ms": -5})),
        (
            "set_chaos",
            json!({"service": "stripe", "fail_after_commit": {"create": 1.5}}),
        ),
        (
            "set_chaos",
            json!({"service": "stripe", "fail_after_commit_once": {"create": "x"}}),
        ),
        ("advance_clock", json!({"seconds": 1.5})),
        ("advance_clock", json!({})),
        (
            "restore",
            json!({"snapshot_id": "snap_000001", "extra": true}),
        ),
    ] {
        let (is_error, body) = mcp.call(tool, args.clone()).await;
        assert!(is_error, "{tool} {args} was accepted: {body}");
    }
    // Malformed argument containers must not fall back to `{}`.
    for params in [
        r#"{"name":"reset_world","arguments":null}"#,
        r#"{"name":"reset_world","arguments":[]}"#,
        r#"{"name":"reset_world","argument":{"fixture":"bogus"}}"#,
        r#"{"name":"set_chaos","arguments":null}"#,
    ] {
        let reply = raw(
            &mut mcp,
            &format!(r#"{{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{params}}}"#),
        )
        .await;
        assert_eq!(reply["error"]["code"], -32602, "{params} => {reply}");
    }
    let state = mcp.ok("get_state", json!({"service": "stripe"})).await;
    assert_eq!(state["resources"]["stripe_customers"][0]["id"], "cus_keep");
    assert_eq!(state["snapshots"].as_array().unwrap().len(), 1, "{state}");
    assert_eq!(state["chaos"]["config"]["rate_limit_prob"], 0.5);
    assert_eq!(state["clock"], 1_700_000_000);

    // A valid reset with omitted arguments and MCP `_meta` still clears rows,
    // snapshots and chaos.
    let reply = raw(
        &mut mcp,
        r#"{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"reset_world","_meta":{"progressToken":1}}}"#,
    )
    .await;
    assert_eq!(reply["result"]["isError"], false, "{reply}");
    let state = mcp.ok("get_state", json!({"service": "stripe"})).await;
    assert_eq!(state["resources"]["stripe_customers"], json!([]));
    assert_eq!(state["snapshots"], json!([]));
    assert_eq!(state["chaos"]["config"]["rate_limit_prob"], 0.0);
}

#[tokio::test]
async fn state_diff_rejects_unknown_service_without_moving_baseline() {
    let (server, mut mcp) = setup().await;
    mcp.ok("state_diff", json!({})).await;
    server
        .world
        .put("stripe_customers", "cus_new", &json!({"id": "cus_new"}))
        .unwrap();

    let (is_error, body) = mcp.call("state_diff", json!({"service": "strpie"})).await;
    assert!(is_error, "{body}");

    let diff = mcp.ok("state_diff", json!({"service": "stripe"})).await;
    assert_eq!(
        diff["summary"],
        json!({"added": 1, "removed": 0, "changed": 0})
    );
}

#[tokio::test]
async fn pod_files_are_never_clobbered_or_blocking() {
    let (_server, mut mcp) = setup().await;
    let dir = format!(
        "{}/pods-{}",
        env!("CARGO_TARGET_TMPDIR"),
        std::process::id()
    );
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let sentinel = format!("{dir}/sentinel");
    std::fs::write(&sentinel, "valuable").unwrap();
    let link = format!("{dir}/link.pod");
    std::os::unix::fs::symlink(&sentinel, &link).unwrap();
    let fifo = format!("{dir}/pipe.pod");
    let c = std::ffi::CString::new(fifo.clone()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);

    let in_time = std::time::Duration::from_secs(2);
    for (tool, path) in [
        ("export_pod", &sentinel),
        ("export_pod", &link),
        ("export_pod", &fifo),
        ("import_pod", &link),
        ("import_pod", &fifo),
        ("import_pod", &dir),
    ] {
        let (is_error, body) = tokio::time::timeout(in_time, mcp.call(tool, json!({"path": path})))
            .await
            .unwrap_or_else(|_| panic!("{tool} {path} blocked"));
        assert!(is_error, "{tool} {path} accepted: {body}");
        let discover = tokio::time::timeout(in_time, mcp.request("server/discover", json!({})))
            .await
            .expect("server/discover blocked");
        assert_eq!(
            discover["result"]["supportedVersions"],
            json!(["2026-07-28"])
        );
    }
    assert_eq!(std::fs::read_to_string(&sentinel).unwrap(), "valuable");

    // A fresh path still exports and imports.
    let fresh = format!("{dir}/fresh.pod");
    mcp.ok("export_pod", json!({"path": fresh})).await;
    mcp.ok("import_pod", json!({"path": fresh})).await;
    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn streamable_http_mcp_2026_07_28_endpoint() {
    let twins: Vec<Arc<dyn twingym_core::Twin>> = vec![Arc::new(StripeTwin)];
    let world = Arc::new(World::new(&twins).unwrap());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://{addr}");
    let mcp_router = twingym_mcp::mcp_http_router(base_url.clone(), Some("s3cr3t".into()));
    let app =
        twingym_core::build_app_with_console(world, twins, Some("s3cr3t".into()), Some(mcp_router));
    let _task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let client = reqwest::Client::new();
    let url = format!("{base_url}/_twin/mcp");

    let unauth = client
        .post(&url)
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "server/discover"}))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), reqwest::StatusCode::UNAUTHORIZED);

    let cross_site = client
        .post(&url)
        .header("X-TwinGym-Admin-Token", "s3cr3t")
        .header("Origin", "https://evil.example")
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "server/discover"}))
        .send()
        .await
        .unwrap();
    assert_eq!(cross_site.status(), reqwest::StatusCode::FORBIDDEN);

    let bad_ver: Value = client
        .post(&url)
        .header("X-TwinGym-Admin-Token", "s3cr3t")
        .header("MCP-Protocol-Version", "2024-11-05")
        .json(&json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(bad_ver["error"]["code"], -32022);

    let discover: Value = client
        .post(&url)
        .header("X-TwinGym-Admin-Token", "s3cr3t")
        .header("MCP-Protocol-Version", "2026-07-28")
        .json(&json!({"jsonrpc": "2.0", "id": 3, "method": "server/discover"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        discover["result"]["supportedVersions"],
        json!(["2026-07-28"])
    );

    let call: Value = client
        .post(&url)
        .header("X-TwinGym-Admin-Token", "s3cr3t")
        .header("MCP-Protocol-Version", "2026-07-28")
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {"name": "list_services", "arguments": {}}
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(call["result"]["isError"], false);
    assert_eq!(
        call["result"]["structuredContent"]["services"][0]["name"],
        "stripe"
    );
}

#[tokio::test]
async fn redirects_are_not_followed_with_the_admin_token() {
    use axum::{Router, http::HeaderMap, response::Redirect, routing::get};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let hits = Arc::new(AtomicUsize::new(0));
    let leaked = Arc::new(AtomicUsize::new(0));
    let (h, l) = (hits.clone(), leaked.clone());
    let other = Router::new().fallback(move |headers: HeaderMap| {
        h.fetch_add(1, Ordering::SeqCst);
        if headers.contains_key("x-twingym-admin-token") {
            l.fetch_add(1, Ordering::SeqCst);
        }
        async { "{}" }
    });
    let other_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let other_url = format!("http://{}", other_listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(other_listener, other).await.unwrap() });

    let target = format!("{other_url}/_twin/services");
    let redirector = Router::new().route(
        "/_twin/services",
        get(move || async move { Redirect::to(&target) }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, redirector).await.unwrap() });

    let mut mcp = Mcp::connect(&url, Some("s3cret"));
    let (is_error, body) = mcp.call("list_services", json!({})).await;
    assert!(is_error, "{body}");
    assert_eq!(body["status"], 303);
    assert_eq!(hits.load(Ordering::SeqCst), 0, "redirect was followed");
    assert_eq!(leaked.load(Ordering::SeqCst), 0, "token leaked");

    // The second origin is reachable: only the redirect hop is refused.
    let mut direct = Mcp::connect(&other_url, Some("s3cret"));
    direct.ok("list_services", json!({})).await;
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}
