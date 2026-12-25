use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::State,
    http::{HeaderMap, Method, Request, StatusCode, header},
    routing::post,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io::ErrorKind,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{net::TcpListener, sync::mpsc, time::timeout};
use tower::ServiceExt;
use twin_slack::SlackTwin;
use twingym_core::{ChaosConfig, Twin, World, build_app};

const BOT: &str = "U01BOT00001";
const TEAM: &str = "T01ACME0001";
const INCIDENTS: &str = "C_INCIDENTS";
const TOKEN: &str = "Bearer xoxb-test";

struct App {
    world: Arc<World>,
    router: Router,
}

impl App {
    fn new() -> Self {
        let twins: Vec<Arc<dyn Twin>> = vec![Arc::new(SlackTwin)];
        let world = Arc::new(World::new(&twins).unwrap());
        let router = build_app(world.clone(), twins, None);
        Self { world, router }
    }

    async fn send(&self, request: Request<Body>) -> (StatusCode, HeaderMap, Value) {
        let response = self.router.clone().oneshot(request).await.unwrap();
        let (parts, body) = response.into_parts();
        let bytes = to_bytes(body, 1024 * 1024).await.unwrap();
        let body = serde_json::from_slice(&bytes).unwrap_or_else(|error| {
            panic!(
                "HTTP {}: {error}; {}",
                parts.status,
                String::from_utf8_lossy(&bytes)
            )
        });
        (parts.status, parts.headers, body)
    }

    async fn seed(&self) -> Value {
        let (status, _, body) = self
            .send(json_request(
                "/_twin/seed",
                json!({"service": "slack", "fixture": "incident_room"}),
            ))
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["ok"], true, "{body}");
        body["seeded"].clone()
    }

    async fn post(&self, method: &str, body: Value) -> (StatusCode, HeaderMap, Value) {
        self.send(json_request(&format!("/slack/api/{method}"), body))
            .await
    }

    async fn success(&self, method: &str, body: Value) -> Value {
        let (status, _, body) = self.post(method, body).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["ok"], true, "{body}");
        body
    }

    async fn error(&self, method: &str, body: Value, error: &str) {
        let (status, _, body) = self.post(method, body).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body, json!({"ok": false, "error": error}));
    }
}

fn json_request(path: &str, body: Value) -> Request<Body> {
    Request::builder()
        .method(Method::POST)
        .uri(path)
        .header(header::AUTHORIZATION, TOKEN)
        .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
        .body(Body::from(body.to_string()))
        .unwrap()
}

#[tokio::test]
async fn auth_and_parameter_formats_work_on_both_routes() {
    let app = App::new();
    let (status, headers, body) = app
        .send(
            Request::builder()
                .uri("/slack/api/auth.test")
                .header(header::AUTHORIZATION, "Basic local-test")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"ok": false, "error": "not_authed"}));
    let denied_request = headers["x-slack-req-id"].to_str().unwrap();

    for host in ["slack.com", "api.slack.com:443"] {
        let (status, _, body) = app
            .send(
                Request::builder()
                    .uri("/api/auth.test?token=xoxb-query")
                    .header(header::HOST, host)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body,
            json!({"ok": true, "url": "https://acme.slack.com/", "team": "Acme",
            "user": "acme-bot", "team_id": TEAM, "user_id": BOT, "bot_id": "B01BOT00001"})
        );
    }
    let (status, _, body) = app
        .send(
            Request::builder()
                .method(Method::POST)
                .uri("/slack/api/conversations.create?name=query-loses")
                .header(
                    header::CONTENT_TYPE,
                    "application/x-www-form-urlencoded; charset=utf-8",
                )
                .body(Body::from("name=form%2Dchannel&token=xoxb-form"))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["channel"]["name"], "form-channel");

    let (status, _, body) = app
        .send(
            Request::builder()
                .method(Method::POST)
                .uri("/slack/api/chat.postMessage?channel=%23form-channel")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"{"token":"xoxb-json","text":"body + query"}"#))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["message"]["text"], "body + query");
    assert_eq!(body["ts"], "1700000001.000100");

    let (status, _, body) = app
        .send(
            Request::builder()
                .method(Method::POST)
                .uri("/api/chat.postMessage?channel=%23form-channel&token=xoxb-query")
                .header(header::HOST, "slack.com")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(
                    "text=here%27s+the+test&blocks=%5B%7B%22type%22%3A%22divider%22%7D%5D",
                ))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["message"]["text"], "here's the test");
    assert_eq!(body["message"]["blocks"], json!([{"type": "divider"}]));

    app.error("made.up", json!({}), "unknown_method").await;
    let log = app.world.request_log(Some("slack"), 0).unwrap();
    assert_eq!(log.len(), 7);
    assert_eq!(log[0].request_id, denied_request);
    assert_eq!(log[0].path, "/slack/api/auth.test");
    assert_eq!(log[1].path, "/api/auth.test");
    assert_eq!(log[5].method, "POST");
    assert_eq!(log[6].path, "/slack/api/made.up");

    let head = Request::builder()
        .method(Method::HEAD)
        .uri("/slack/api/chat.postMessage?channel=%23form-channel&text=forbidden")
        .header(header::AUTHORIZATION, TOKEN)
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.router.clone().oneshot(head).await.unwrap().status(),
        StatusCode::METHOD_NOT_ALLOWED
    );
    assert_eq!(app.world.list("slack_messages").unwrap().len(), 2);
}

#[tokio::test]
async fn incident_actions_respect_identity_and_keep_private_feedback_out_of_history() {
    let app = App::new();
    let seed = app.seed().await;
    let maya = app
        .success("users.lookupByEmail", json!({"email": "Maya@acme.test"}))
        .await;
    assert_eq!(maya["user"]["id"], "U_MAYA");
    app.error(
        "users.lookupByEmail",
        json!({"email": "missing@acme.test"}),
        "users_not_found",
    )
    .await;
    let ts = seed["incident_thread_ts"].as_str().unwrap();
    let permalink = app
        .success(
            "chat.getPermalink",
            json!({"channel": INCIDENTS, "message_ts": ts}),
        )
        .await;
    assert_eq!(
        permalink["permalink"],
        format!(
            "https://acme.slack.com/archives/{INCIDENTS}/p{}",
            ts.replace('.', "")
        )
    );

    let feedback = app
        .success(
            "chat.postEphemeral",
            json!({"channel": INCIDENTS, "user": "U_MAYA", "blocks": [{"type": "divider"}]}),
        )
        .await;
    app.error(
        "chat.getPermalink",
        json!({"channel": INCIDENTS, "message_ts": feedback["message_ts"]}),
        "message_not_found",
    )
    .await;
    assert_eq!(app.world.list("slack_messages").unwrap().len(), 6);
    app.error(
        "chat.postEphemeral",
        json!({"channel": INCIDENTS, "user": "U_UNKNOWN", "text": "not delivered"}),
        "user_not_found",
    )
    .await;
    app.error(
        "chat.postEphemeral",
        json!({"channel": "C_UNKNOWN", "user": "U_MAYA", "text": "not delivered"}),
        "channel_not_found",
    )
    .await;

    let request_as = |method: &str, user: &str, args: Value| {
        let mut req = json_request(&format!("/slack/api/{method}"), args);
        req.headers_mut().insert(
            header::AUTHORIZATION,
            format!("Bearer xoxp-{user}").parse().unwrap(),
        );
        req
    };
    let reaction = json!({"channel": INCIDENTS, "timestamp": ts, "name": "eyes"});
    app.success("reactions.add", reaction.clone()).await;
    app.error(
        "reactions.remove",
        json!({"channel": INCIDENTS, "timestamp": ts, "name": "check"}),
        "no_reaction",
    )
    .await;
    let (_, _, body) = app
        .send(request_as("reactions.add", "maya", reaction.clone()))
        .await;
    assert_eq!(body["ok"], true, "{body}");
    app.success("reactions.remove", reaction.clone()).await;
    app.error("reactions.remove", reaction, "no_reaction").await;
    let remaining = app
        .success(
            "reactions.get",
            json!({"channel": INCIDENTS, "timestamp": ts}),
        )
        .await;
    assert_eq!(
        remaining["message"]["reactions"],
        json!([{"name": "eyes", "users": ["U_MAYA"], "count": 1}])
    );

    let deletion = json!({"channel": INCIDENTS, "ts": ts});
    let (_, _, denied) = app
        .send(request_as("chat.delete", "eli", deletion.clone()))
        .await;
    assert_eq!(denied["error"], "cant_delete_message");
    let (_, _, deleted) = app
        .send(request_as("chat.delete", "U_MAYA", deletion.clone()))
        .await;
    assert_eq!(deleted, json!({"ok": true, "channel": INCIDENTS, "ts": ts}));
    app.error("chat.delete", deletion, "message_not_found")
        .await;
    app.error(
        "chat.getPermalink",
        json!({"channel": INCIDENTS, "message_ts": ts}),
        "message_not_found",
    )
    .await;
    let history = app
        .success("conversations.history", json!({"channel": INCIDENTS}))
        .await;
    assert_eq!(history["messages"].as_array().unwrap().len(), 1);
    let replies = app
        .success(
            "conversations.replies",
            json!({"channel": INCIDENTS, "ts": ts}),
        )
        .await;
    assert_eq!(replies["messages"].as_array().unwrap().len(), 2);
    assert!(app.world.list("slack_reactions").unwrap().is_empty());
    assert!(
        app.world
            .check_invariants(&SlackTwin)
            .unwrap()
            .iter()
            .all(|invariant| invariant.passed)
    );
    let reply_ts = &replies["messages"][0]["ts"];
    app.success("chat.delete", json!({"channel": INCIDENTS, "ts": reply_ts}))
        .await;
}

#[tokio::test]
async fn channels_persist_members_descriptions_and_dm_history() {
    let app = App::new();
    app.seed().await;
    let channel = app
        .success("conversations.create", json!({"name": "followup"}))
        .await;
    let id = &channel["channel"]["id"];
    app.error(
        "conversations.invite",
        json!({"channel": id, "users": "U_MAYA,U_UNKNOWN"}),
        "user_not_found",
    )
    .await;
    let invited = app
        .success(
            "conversations.invite",
            json!({"channel": id, "users": "U_MAYA,U_ELI"}),
        )
        .await;
    assert_eq!(invited["channel"]["num_members"], 3);
    app.error(
        "conversations.invite",
        json!({"channel": id, "users": "U_MAYA"}),
        "already_in_channel",
    )
    .await;
    let topic = app
        .success(
            "conversations.setTopic",
            json!({"channel": id, "topic": "Checkout follow-up"}),
        )
        .await;
    assert_eq!(topic["channel"]["topic"]["creator"], BOT);
    app.success(
        "conversations.setPurpose",
        json!({"channel": id, "purpose": "Track mitigations"}),
    )
    .await;
    let info = app
        .success("conversations.info", json!({"channel": id}))
        .await;
    assert_eq!(info["channel"]["topic"]["value"], "Checkout follow-up");
    assert_eq!(info["channel"]["purpose"]["value"], "Track mitigations");
    assert_eq!(info["channel"]["members"], json!([BOT, "U_ELI", "U_MAYA"]));

    let dm = app
        .success("conversations.open", json!({"users": "U_MAYA"}))
        .await;
    let dm_id = &dm["channel"]["id"];
    assert!(dm_id.as_str().unwrap().starts_with('D'));
    assert_eq!(dm["channel"]["is_im"], true);
    let mut req = json_request("/slack/api/conversations.open", json!({"users": BOT}));
    req.headers_mut()
        .insert(header::AUTHORIZATION, "Bearer xoxp-maya".parse().unwrap());
    let (_, _, reopened) = app.send(req).await;
    assert_eq!(reopened["channel"]["id"], *dm_id);
    assert_eq!(reopened["channel"]["user"], BOT);
    let listed = app
        .success("conversations.list", json!({"types": "im"}))
        .await;
    assert_eq!(listed["channels"][0]["id"], *dm_id);
    let public = app
        .success(
            "conversations.list",
            json!({"types": "public_channel,private_channel"}),
        )
        .await;
    assert!(
        public["channels"]
            .as_array()
            .unwrap()
            .iter()
            .all(|channel| channel["id"] != *dm_id)
    );
    let message = app
        .success(
            "chat.postMessage",
            json!({"channel": dm_id, "text": "Please review the reconciliation"}),
        )
        .await;
    let history = app
        .success("conversations.history", json!({"channel": dm_id}))
        .await;
    assert_eq!(history["messages"], json!([message["message"]]));
}

#[tokio::test]
async fn external_upload_handshake_and_modal_views_persist() {
    let app = App::new();
    app.seed().await;
    let mut reserve = json_request(
        "/slack/api/files.getUploadURLExternal",
        json!({"filename": "notes.txt", "length": 5}),
    );
    reserve
        .headers_mut()
        .insert(header::HOST, "127.0.0.1:12345".parse().unwrap());
    let (_, _, reserved) = app.send(reserve).await;
    let file_id = &reserved["file_id"];
    assert!(file_id.as_str().unwrap().starts_with('F'));
    let upload_url = reserved["upload_url"].as_str().unwrap();
    let path = upload_url
        .strip_prefix("http://127.0.0.1:12345/slack/")
        .unwrap();
    let complete =
        json!({"files": [{"id": file_id, "title": "Mitigations"}], "channel_id": INCIDENTS});
    app.error(
        "files.completeUploadExternal",
        complete.clone(),
        "file_not_found",
    )
    .await;
    app.error("files.info", json!({"file": file_id}), "file_not_found")
        .await;
    for (bytes, expected) in [
        ("short?", StatusCode::BAD_REQUEST),
        ("notes", StatusCode::OK),
    ] {
        let upload = Request::post(format!("/slack/{path}"))
            .body(Body::from(bytes))
            .unwrap();
        let receipt = app.router.clone().oneshot(upload).await.unwrap();
        assert_eq!(receipt.status(), expected);
        if expected == StatusCode::OK {
            assert_eq!(to_bytes(receipt.into_body(), 100).await.unwrap(), "OK - 5");
        }
    }
    let completed = app
        .success("files.completeUploadExternal", complete.clone())
        .await;
    app.error("files.completeUploadExternal", complete, "already_complete")
        .await;
    let info = app.success("files.info", json!({"file": file_id})).await;
    assert_eq!(info["file"], completed["files"][0]);
    assert_eq!(info["file"]["title"], "Mitigations");
    assert_eq!(info["file"]["channels"], json!([INCIDENTS]));
    assert_eq!(app.world.list("slack_files").unwrap()[0]["completed"], true);

    let modal = json!({"type": "modal", "title": {"type": "plain_text", "text": "Incident"}, "blocks": [{"type": "divider"}]});
    let opened = app
        .success(
            "views.open",
            json!({"trigger_id": "test.123", "view": modal.to_string()}),
        )
        .await;
    assert!(opened["view"]["id"].as_str().unwrap().starts_with('V'));
    assert_eq!(opened["view"]["title"], modal["title"]);
    let views = app.world.list("slack_views").unwrap();
    assert_eq!(views[0]["view"], opened["view"]);
    assert_eq!(views[0]["trigger_id"], "test.123");
    app.error(
        "views.open",
        json!({"trigger_id": "test.123", "view": {"type": "home"}}),
        "invalid_view",
    )
    .await;
}

#[tokio::test]
async fn incident_fixture_exposes_people_channels_and_thread_timeline() {
    let app = App::new();
    let fixture = app.seed().await;
    assert_eq!(fixture["incident_channel_id"], INCIDENTS);
    let thread_ts = &fixture["incident_thread_ts"];
    let users = app.success("users.list", json!({})).await;
    let members = users["members"].as_array().unwrap();
    assert_eq!(members.len(), 4);
    assert_eq!(
        members.iter().filter(|user| user["is_bot"] == true).count(),
        1
    );
    let bot = app.success("users.info", json!({"user": BOT})).await;
    assert_eq!(bot["user"]["profile"]["display_name"], "acme-bot");
    app.error("users.info", json!({"user": "U_UNKNOWN"}), "user_not_found")
        .await;

    let channels = app.success("conversations.list", json!({})).await;
    let names: Vec<_> = channels["channels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|channel| channel["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["incidents", "engineering", "triage"]);
    let info = app
        .success("conversations.info", json!({"channel": "#incidents"}))
        .await;
    assert_eq!(info["channel"]["id"], INCIDENTS);
    assert_eq!(info["channel"]["num_members"], 4);

    let first = app
        .success(
            "conversations.history",
            json!({"channel": INCIDENTS, "limit": "1"}),
        )
        .await;
    let first_page = first["messages"].as_array().unwrap();
    assert_eq!(first_page.len(), 1);
    assert!(
        first_page[0]["text"]
            .as_str()
            .unwrap()
            .contains("paused the retry job")
    );
    assert_eq!(first["has_more"], true);
    let next = app
        .success(
            "conversations.history",
            json!({"channel": INCIDENTS, "limit": 1,
        "cursor": first["response_metadata"]["next_cursor"]}),
        )
        .await;
    let second_page = next["messages"].as_array().unwrap();
    assert_eq!(second_page.len(), 1);
    assert_eq!(second_page[0]["ts"], *thread_ts);
    assert_eq!(second_page[0]["thread_ts"], *thread_ts);
    assert_eq!(second_page[0]["reply_count"], 2);
    assert_eq!(next["has_more"], false);
    assert_eq!(next["response_metadata"]["next_cursor"], "");
    app.error(
        "conversations.history",
        json!({"channel": INCIDENTS, "cursor": "wrong"}),
        "invalid_cursor",
    )
    .await;
    let bounded = app
        .success(
            "conversations.history",
            json!({"channel": INCIDENTS, "latest": thread_ts, "inclusive": true}),
        )
        .await;
    assert_eq!(bounded["messages"], next["messages"]);

    let replies = app
        .success(
            "conversations.replies",
            json!({"channel": INCIDENTS, "ts": thread_ts}),
        )
        .await;
    let thread = replies["messages"].as_array().unwrap();
    assert_eq!(thread.len(), 3);
    assert_eq!(thread[0]["ts"], *thread_ts);
    assert_eq!(thread[1]["thread_ts"], *thread_ts);
    assert!(
        thread[1]["text"]
            .as_str()
            .unwrap()
            .contains("PaymentIntent")
    );
    assert!(
        thread[2]["text"]
            .as_str()
            .unwrap()
            .contains("octocat/twingym-demo")
    );
    assert_eq!(thread[0]["latest_reply"], thread[2]["ts"]);

    let passes = app.world.check_invariants(&SlackTwin).unwrap();
    assert_eq!(passes.len(), 2);
    assert!(passes.iter().all(|result| result.passed));
    app.world
        .put(
            "slack_messages",
            "M_ORPHAN",
            &json!({"channel": "C_ABSENT", "ts": "1.0"}),
        )
        .unwrap();
    app.world
        .put(
            "slack_messages",
            "M_WRONG_THREAD",
            &json!({"channel": "C_ENGINEERING", "ts": "2.0", "thread_ts": thread_ts}),
        )
        .unwrap();
    let failures = app.world.check_invariants(&SlackTwin).unwrap();
    assert!(!failures[0].passed);
    assert_eq!(
        failures[0].offending_rows,
        [json!({"id": "M_ORPHAN", "channel": "C_ABSENT"})]
    );
    assert!(!failures[1].passed);
    assert_eq!(
        failures[1].offending_rows,
        [json!({"id": "M_WRONG_THREAD", "channel": "C_ENGINEERING", "thread_ts": thread_ts})]
    );
}

#[tokio::test]
async fn creates_updates_and_reacts_to_messages_without_crossing_threads() {
    let app = App::new();
    let seed = app.seed().await;
    let created = app
        .success(
            "conversations.create",
            json!({"name": "followups", "is_private": true}),
        )
        .await;
    let channel_id = &created["channel"]["id"];
    assert!(channel_id.as_str().unwrap().starts_with('C'));
    assert_eq!(created["channel"]["is_private"], true);
    let private = app
        .success("conversations.list", json!({"types": "private_channel"}))
        .await;
    assert_eq!(private["channels"], json!([created["channel"]]));
    app.error(
        "conversations.create",
        json!({"name": "followups"}),
        "name_taken",
    )
    .await;
    app.error(
        "conversations.create",
        json!({"name": "Bad Name!"}),
        "invalid_name",
    )
    .await;

    let root = app
        .success(
            "chat.postMessage",
            json!({"channel": "#followups", "text": "Open investigation"}),
        )
        .await;
    let parent_ts = &root["ts"];
    assert_eq!(root["channel"], *channel_id);
    let blocks =
        json!([{"type": "section", "text": {"type": "mrkdwn", "text": "*Status:* ready"}}]);
    let reply = app
        .success(
            "chat.postMessage",
            json!({"channel": channel_id, "thread_ts": parent_ts, "blocks": blocks}),
        )
        .await;
    let reply_ts = &reply["ts"];
    assert_ne!(reply_ts, parent_ts);
    assert_eq!(reply["message"]["blocks"], blocks);
    assert_eq!(reply["message"]["thread_ts"], *parent_ts);
    app.error(
        "chat.postMessage",
        json!({"channel": INCIDENTS, "text": "wrong channel", "thread_ts": parent_ts}),
        "thread_not_found",
    )
    .await;
    app.error(
        "chat.postMessage",
        json!({"channel": channel_id, "text": "nested thread", "thread_ts": reply_ts}),
        "thread_not_found",
    )
    .await;
    app.error(
        "chat.postMessage",
        json!({"channel": channel_id, "blocks": {"type": "section"}}),
        "invalid_blocks",
    )
    .await;
    app.error(
        "chat.postMessage",
        json!({"channel": channel_id}),
        "no_text",
    )
    .await;

    let updated = app
        .success(
            "chat.update",
            json!({"channel": channel_id, "ts": reply_ts, "text": "Reviewed"}),
        )
        .await;
    assert_eq!(updated["ts"], *reply_ts);
    assert_eq!(updated["message"]["edited"]["user"], BOT);
    assert!(updated["message"]["edited"]["ts"].as_str().unwrap() > reply_ts.as_str().unwrap());
    assert!(updated["message"].get("blocks").is_none());
    app.error(
        "chat.update",
        json!({"channel": INCIDENTS, "ts": seed["incident_thread_ts"], "text": "Not mine"}),
        "cant_update_message",
    )
    .await;

    let reaction = json!({"channel": channel_id, "timestamp": reply_ts, "name": "eyes"});
    app.success("reactions.add", reaction.clone()).await;
    app.error("reactions.add", reaction, "already_reacted")
        .await;
    let reacted = app
        .success(
            "reactions.get",
            json!({"channel": channel_id, "timestamp": reply_ts}),
        )
        .await;
    assert_eq!(reacted["type"], "message");
    assert_eq!(
        reacted["message"]["reactions"],
        json!([{"name": "eyes", "users": [BOT], "count": 1}])
    );
    assert_eq!(reacted["message"]["text"], "Reviewed");
    app.error(
        "reactions.get",
        json!({"channel": INCIDENTS, "timestamp": reply_ts}),
        "message_not_found",
    )
    .await;
    let history = app
        .success("conversations.history", json!({"channel": channel_id}))
        .await;
    assert_eq!(history["messages"].as_array().unwrap().len(), 1);
    assert_eq!(history["messages"][0]["reply_count"], 1);
    let replies = app
        .success(
            "conversations.replies",
            json!({"channel": channel_id, "ts": parent_ts}),
        )
        .await;
    assert_eq!(replies["messages"][1], reacted["message"]);
}

async fn receive(
    State(tx): State<mpsc::UnboundedSender<(HeaderMap, Value)>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> StatusCode {
    tx.send((headers, body)).unwrap();
    StatusCode::NO_CONTENT
}

#[tokio::test]
async fn delivers_slack_events_after_commit_even_if_the_response_fails() {
    let app = App::new();
    let seed = app.seed().await;
    let mut listener = None;
    for port in (5150..=5159).rev() {
        match TcpListener::bind(("127.0.0.1", port)).await {
            Ok(bound) => {
                listener = Some(bound);
                break;
            }
            Err(error) if error.kind() == ErrorKind::AddrInUse => continue,
            Err(error) => panic!("Slack webhook listener on {port}: {error}"),
        }
    }
    let listener = listener.expect("no local test port available in 5150-5159");
    let address = listener.local_addr().unwrap();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let receiver = Router::new().route("/events", post(receive)).with_state(tx);
    let server = tokio::spawn(async move { axum::serve(listener, receiver).await.unwrap() });
    let (status, _, body) = app
        .send(json_request(
            "/_twin/webhooks",
            json!({
                "service": "slack", "url": format!("http://{address}/events"),
                "events": ["message", "app_mention"], "secret": "slack-test-secret"
            }),
        ))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    let operations = SlackTwin.chaos_operations();
    assert_eq!(
        operations,
        [
            "POST /api/chat.postMessage",
            "POST /api/conversations.create",
            "POST /api/reactions.add"
        ]
    );
    app.world.set_chaos(
        "slack",
        ChaosConfig {
            rate_limit_prob: 1.0,
            latency_ms: 15,
            ..Default::default()
        },
    );
    let start = Instant::now();
    let (status, headers, body) = app
        .post(
            "chat.postMessage",
            json!({"channel": INCIDENTS, "text": "limited"}),
        )
        .await;
    assert!(start.elapsed() >= Duration::from_millis(15));
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(headers[header::RETRY_AFTER], "1");
    assert_eq!(body["error"], "ratelimited");
    assert_eq!(app.world.list("slack_messages").unwrap().len(), 6);
    assert!(
        app.world
            .webhook_deliveries(Some("slack"))
            .unwrap()
            .is_empty()
    );

    app.world.set_chaos(
        "slack",
        ChaosConfig {
            fail_after_commit_once: [(operations[0].to_owned(), 1), (operations[1].to_owned(), 1)]
                .into(),
            fail_after_commit: [(operations[2].to_owned(), 1.0)].into(),
            ..Default::default()
        },
    );
    app.error(
        "chat.postMessage",
        json!({"channel": "C_UNKNOWN", "text": "bad channel"}),
        "channel_not_found",
    )
    .await;
    let thread = &seed["incident_thread_ts"];
    let (status, _, body) = app
        .post(
            "chat.postMessage",
            json!({"channel": INCIDENTS, "thread_ts": thread,
        "text": "<@U01BOT00001> inspect checkout"}),
        )
        .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(body["error"], "internal_error");
    let later = app
        .success(
            "chat.postMessage",
            json!({"channel": INCIDENTS, "text": "unmentioned"}),
        )
        .await;
    let (status, _, _) = app
        .post("conversations.create", json!({"name": "committed"}))
        .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    app.error(
        "conversations.create",
        json!({"name": "committed"}),
        "name_taken",
    )
    .await;
    let (status, _, _) = app
        .post(
            "reactions.add",
            json!({"channel": INCIDENTS, "timestamp": later["ts"], "name": "eyes"}),
        )
        .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    let reaction = app
        .success(
            "reactions.get",
            json!({"channel": INCIDENTS, "timestamp": later["ts"]}),
        )
        .await;
    assert_eq!(reaction["message"]["reactions"][0]["count"], 1);

    let mut events = BTreeMap::new();
    for _ in 0..3 {
        let (headers, envelope) = timeout(Duration::from_secs(3), rx.recv())
            .await
            .expect("received webhook")
            .unwrap();
        assert!(
            headers["user-agent"]
                .to_str()
                .unwrap()
                .starts_with("Slackbot")
        );
        assert!(!headers.contains_key("x-twingym-service"));
        let event_type = envelope["event"]["type"].as_str().unwrap().to_owned();
        let signature = headers["x-slack-signature"].to_str().unwrap();
        assert_eq!(signature.strip_prefix("v0=").unwrap().len(), 64);
        let slack_ts: i64 = headers["x-slack-request-timestamp"]
            .to_str()
            .unwrap()
            .parse()
            .unwrap();
        let wall_now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        assert!(
            (wall_now - slack_ts).abs() <= 10,
            "x-slack-request-timestamp {slack_ts} should be near wall-clock {wall_now}"
        );
        assert_eq!(envelope["type"], "event_callback");
        assert_eq!(envelope["team_id"], TEAM);
        assert_eq!(envelope["event_time"], app.world.now());
        assert_eq!(envelope["event"]["channel"], INCIDENTS);
        assert_eq!(envelope["event"]["user"], BOT);
        assert_eq!(envelope["event"]["type"], event_type);
        assert_eq!(envelope["event"]["event_ts"], envelope["event"]["ts"]);
        let key = (
            event_type,
            envelope["event"]["text"].as_str().unwrap().to_owned(),
        );
        assert!(events.insert(key, envelope).is_none());
    }
    let text = "<@U01BOT00001> inspect checkout";
    let mention = &events[&("app_mention".into(), text.into())];
    let message = &events[&("message".into(), text.into())];
    assert_ne!(mention["event_id"], message["event_id"]);
    assert_eq!(mention["event"]["thread_ts"], *thread);
    assert_eq!(mention["event"]["ts"], message["event"]["ts"]);
    let replies = app
        .success(
            "conversations.replies",
            json!({"channel": INCIDENTS, "ts": thread}),
        )
        .await;
    assert_eq!(replies["messages"][3]["ts"], message["event"]["ts"]);
    let root = &events[&("message".into(), "unmentioned".into())];
    assert_eq!(root["event"]["ts"], later["ts"]);
    assert!(root["event"].get("thread_ts").is_none());
    timeout(Duration::from_secs(3), async {
        loop {
            let deliveries = app.world.webhook_deliveries(Some("slack")).unwrap();
            assert_eq!(deliveries.len(), 3);
            if deliveries
                .iter()
                .all(|delivery| delivery.delivered && delivery.attempts == 1)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("all webhooks marked delivered");
    server.abort();

    let log = app.world.request_log(Some("slack"), 0).unwrap();
    let faults: Vec<_> = log
        .iter()
        .filter_map(|entry| {
            entry
                .fault
                .as_ref()
                .map(|fault| (entry.status, fault.as_str()))
        })
        .collect();
    assert_eq!(
        faults,
        [
            (429, "rate_limit"),
            (500, "fail_after_commit"),
            (500, "fail_after_commit"),
            (500, "fail_after_commit")
        ]
    );
}
