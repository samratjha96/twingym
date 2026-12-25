use reqwest::{Client, Method, Response, Url, header};
use serde_json::{Value, json};
use std::{collections::BTreeSet, io::ErrorKind, sync::Arc, time::Duration};
use tokio::{net::TcpListener, task::JoinHandle};
use twin_github::GitHubTwin;
use twingym_core::{Twin, World, build_app};

const REPO: &str = "/repos/octocat/twingym-demo";
const ISSUES: &str = "/repos/octocat/twingym-demo/issues";
const PULLS: &str = "/repos/octocat/twingym-demo/pulls";
const API: &str = "https://api.github.com";
const BEARER: &str = "Bearer opaque-local-token";
const TOKEN: &str = "token another-opaque-token";
const COMMENTS_INVARIANT: &str = "comments_reference_existing_issue";
const MERGE_INVARIANT: &str = "merged_prs_have_merge_sha";

struct Server {
    origin: String,
    client: Client,
    world: Arc<World>,
    task: JoinHandle<()>,
}

impl Server {
    async fn start() -> Self {
        let mut listener = None;
        for port in 5140..=5149 {
            match TcpListener::bind(("127.0.0.1", port)).await {
                Ok(bound) => {
                    listener = Some(bound);
                    break;
                }
                Err(err) if err.kind() == ErrorKind::AddrInUse => continue,
                Err(err) => panic!("could not bind loopback port {port}: {err}"),
            }
        }
        // Keep the bound socket through startup so parallel tests cannot race for it.
        let listener = listener.expect("no available loopback port in 5140..=5149");
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let twins: Vec<Arc<dyn Twin>> = vec![Arc::new(GitHubTwin)];
        let world = Arc::new(World::new(&twins).unwrap());
        let app = build_app(world.clone(), twins, None);
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        Self {
            origin,
            client,
            world,
            task,
        }
    }

    async fn request(
        &self,
        method: Method,
        path: &str,
        auth: Option<&str>,
        body: Option<Value>,
    ) -> Response {
        let mut req = self
            .client
            .request(method.clone(), format!("{}{path}", self.origin));
        if let Some(auth) = auth {
            req = req.header(header::AUTHORIZATION, auth);
        }
        if let Some(body) = body {
            req = req.json(&body);
        }
        req.send()
            .await
            .unwrap_or_else(|e| panic!("{method} {path}: {e}"))
    }

    async fn get(&self, path: &str) -> Value {
        expect_json(
            self.request(Method::GET, &format!("/github{path}"), None, None)
                .await,
            200,
        )
        .await
    }

    async fn write(&self, method: Method, path: &str, body: Value, status: u16) -> Value {
        expect_json(
            self.request(method, &format!("/github{path}"), Some(BEARER), Some(body))
                .await,
            status,
        )
        .await
    }

    async fn control(&self, path: &str, body: Value) -> Value {
        expect_json(
            self.request(Method::POST, &format!("/_twin{path}"), None, Some(body))
                .await,
            200,
        )
        .await
    }

    async fn create_repo(&self, name: &str) -> Value {
        self.write(
            Method::POST,
            "/user/repos",
            json!({"name": name, "description": "REST integration"}),
            201,
        )
        .await
    }

    async fn create_issue(&self, path: &str, title: &str) -> Value {
        self.write(Method::POST, path, json!({"title": title}), 201)
            .await
    }

    async fn seed(&self) {
        let reset = self
            .control(
                "/reset",
                json!({"service": "github", "fixture": "triage_repo"}),
            )
            .await;
        assert_eq!(reset["ok"], true);
    }

    async fn invariants(&self) -> Value {
        self.control("/invariants/check", json!({"service": "github"}))
            .await["invariants"]["github"]
            .clone()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn expect_json(response: Response, status: u16) -> Value {
    let url = response.url().clone();
    let actual = response.status().as_u16();
    let body = response.text().await.unwrap();
    assert_eq!(actual, status, "{url}: {body}");
    serde_json::from_str(&body).unwrap_or_else(|e| panic!("{url}: {e}: {body}"))
}

fn items(value: &Value) -> &[Value] {
    value
        .as_array()
        .unwrap_or_else(|| panic!("expected array, got {value}"))
}

fn numbers(value: &Value) -> BTreeSet<u64> {
    items(value)
        .iter()
        .map(|item| item["number"].as_u64().unwrap())
        .collect()
}

fn no_internal_keys(value: &Value) {
    assert!(value.get("repo_key").is_none(), "{value}");
    assert!(value.get("issue_key").is_none(), "{value}");
}

#[tokio::test]
async fn issue_labels_and_comments_round_trip_and_stay_repo_scoped() {
    let server = Server::start().await;
    let repo = server.create_repo("twingym-demo").await;
    assert_eq!(repo["full_name"], "octocat/twingym-demo");
    assert_eq!(repo["owner"]["login"], "octocat");
    assert_eq!(repo["url"], format!("{API}{REPO}"));
    assert_eq!(server.get(REPO).await["id"], repo["id"]);
    server.create_repo("other").await;

    let labels = format!("{REPO}/labels");
    for (name, color) in [("needs triage", "d73a4a"), ("bug", "ffcc00")] {
        let label = server
            .write(
                Method::POST,
                &labels,
                json!({"name": name, "color": color, "description": "routing label"}),
                201,
            )
            .await;
        assert_eq!(label["name"], name);
        assert_eq!(label["color"], color);
        assert_eq!(label["description"], "routing label");
    }
    let listed = server.get(&labels).await;
    let names: BTreeSet<_> = items(&listed)
        .iter()
        .map(|label| label["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, BTreeSet::from(["bug", "needs triage"]));
    assert_eq!(server.get("/repos/octocat/other/labels").await, json!([]));

    let first = server
        .write(
            Method::POST,
            ISSUES,
            json!({"title": "Report", "body": "Original", "labels": ["bug", "needs triage"]}),
            201,
        )
        .await;
    let second = server.create_issue(ISSUES, "Unlabeled").await;
    let other = server
        .create_issue("/repos/octocat/other/issues", "Separate counter")
        .await;
    assert_eq!(
        [&first["number"], &second["number"], &other["number"]],
        [&json!(1), &json!(2), &json!(1)]
    );
    assert_ne!(first["id"], other["id"]);
    assert_eq!(first["body"], "Original");
    assert_eq!(first["state"], "open");
    assert_eq!(first["user"]["login"], "octocat");
    assert_eq!(first["url"], format!("{API}{ISSUES}/1"));
    no_internal_keys(&first);
    assert_eq!(
        numbers(
            &server
                .get(&format!("{ISSUES}?labels=bug,needs%20triage"))
                .await
        ),
        BTreeSet::from([1])
    );

    let issue_path = format!("{ISSUES}/1");
    let comments = format!("{issue_path}/comments");
    let comment = server
        .write(
            Method::POST,
            &comments,
            json!({"body": "Investigating"}),
            201,
        )
        .await;
    let id = comment["id"].as_u64().unwrap();
    let comment_path = format!("{ISSUES}/comments/{id}");
    assert_eq!(comment["url"], format!("{API}{comment_path}"));
    assert_eq!(comment["issue_url"], first["url"]);
    no_internal_keys(&comment);
    assert_eq!(server.get(&comments).await, json!([comment]));
    assert_eq!(server.get(&format!("{ISSUES}/2/comments")).await, json!([]));
    server
        .write(
            Method::PATCH,
            &format!("/repos/octocat/other/issues/comments/{id}"),
            json!({"body": "Wrong repo"}),
            404,
        )
        .await;

    let edited = server
        .write(
            Method::PATCH,
            &comment_path,
            json!({"body": "Found the cause"}),
            200,
        )
        .await;
    assert_eq!(edited["id"], id);
    assert_eq!(edited["body"], "Found the cause");
    no_internal_keys(&edited);
    assert_eq!(server.get(&comments).await, json!([edited]));
    assert_eq!(server.get(&issue_path).await["comments"], 1);
    let deleted = server
        .request(
            Method::DELETE,
            &format!("/github{comment_path}"),
            Some(BEARER),
            None,
        )
        .await;
    assert_eq!(deleted.status().as_u16(), 204);
    assert!(deleted.bytes().await.unwrap().is_empty());
    assert_eq!(server.get(&comments).await, json!([]));
    assert_eq!(server.get(&issue_path).await["comments"], 0);
    server
        .write(
            Method::PATCH,
            &comment_path,
            json!({"body": "Already gone"}),
            404,
        )
        .await;

    let changed = server.write(Method::PATCH, &issue_path, json!({
        "title": "Fixed", "body": "Verified", "state": "closed", "labels": ["needs triage"], "assignees": ["octocat"]
    }), 200).await;
    assert_eq!(changed["id"], first["id"]);
    assert_eq!(changed["title"], "Fixed");
    assert_eq!(changed["body"], "Verified");
    assert_eq!(changed["state"], "closed");
    assert_eq!(items(&changed["labels"]).len(), 1);
    assert_eq!(changed["labels"][0]["name"], "needs triage");
    assert_eq!(items(&changed["assignees"]).len(), 1);
    assert_eq!(changed["assignees"][0]["login"], "octocat");
    assert_eq!(server.get(&issue_path).await, changed);
    for (query, expected) in [
        ("", vec![2]),
        ("?state=open", vec![2]),
        ("?state=closed", vec![1]),
        ("?state=all", vec![1, 2]),
        ("?state=all&labels=bug", vec![]),
        ("?state=all&labels=needs%20triage", vec![1]),
    ] {
        assert_eq!(
            numbers(&server.get(&format!("{ISSUES}{query}")).await),
            expected.into_iter().collect(),
            "{query}"
        );
    }
}

#[tokio::test]
async fn pull_review_check_and_merge_follow_the_github_lifecycle() {
    let server = Server::start().await;
    server.create_repo("twingym-demo").await;
    server.create_issue(ISSUES, "Issue before pull").await;
    let pull = server.write(Method::POST, PULLS, json!({"title": "Fix triage", "body": "Patch", "head": "feature/triage", "base": "main"}), 201).await;
    assert_eq!(pull["number"], 2);
    assert_eq!(pull["state"], "open");
    assert_eq!(pull["head"]["ref"], "feature/triage");
    assert_eq!(pull["base"]["ref"], "main");
    let sha = pull["head"]["sha"].as_str().unwrap();
    assert_synthetic_sha(sha);
    assert_synthetic_sha(pull["base"]["sha"].as_str().unwrap());
    // Persisted refs must resolve to the same IDs after a rebuild or toolchain change.
    assert_eq!(sha, "b53f487310c525de23e3c7f78bac1de519b3c87f");
    assert_ne!(&sha[..7], &pull["base"]["sha"].as_str().unwrap()[..7]);
    no_internal_keys(&pull);
    let path = format!("{PULLS}/2");
    let merge = format!("{path}/merge");
    assert_eq!(server.get(&path).await["id"], pull["id"]);
    assert_eq!(numbers(&server.get(PULLS).await), BTreeSet::from([2]));
    assert_eq!(
        server.get(&format!("{ISSUES}/2")).await["pull_request"]["url"],
        format!("{API}{path}")
    );
    let on_pull = server
        .write(
            Method::POST,
            &format!("{ISSUES}/2/comments"),
            json!({"body": "Issue-style PR comment"}),
            201,
        )
        .await;
    assert_eq!(on_pull["issue_url"], format!("{API}{ISSUES}/2"));
    assert_eq!(
        server.create_issue(ISSUES, "Issue after pull").await["number"],
        3
    );

    let reviews = format!("{path}/reviews");
    let review = server
        .write(
            Method::POST,
            &reviews,
            json!({"event": "APPROVE", "body": "Looks good", "commit_id": sha}),
            200,
        )
        .await;
    assert_eq!(review["state"], "APPROVED");
    assert_eq!(review["body"], "Looks good");
    assert_eq!(review["commit_id"], sha);
    assert_eq!(review["user"]["login"], "octocat");
    assert_eq!(server.get(&reviews).await, json!([review]));

    let checks = format!("{REPO}/check-runs");
    let check = server
        .write(
            Method::POST,
            &checks,
            json!({"name": "ci", "head_sha": sha, "status": "in_progress"}),
            201,
        )
        .await;
    assert_eq!(check["status"], "in_progress");
    assert_eq!(check["head_sha"], sha);
    let id = check["id"].as_u64().unwrap();
    let completed = server
        .write(
            Method::PATCH,
            &format!("{checks}/{id}"),
            json!({"status": "completed", "conclusion": "success"}),
            200,
        )
        .await;
    assert_eq!(completed["id"], id);
    assert_eq!(completed["status"], "completed");
    assert_eq!(completed["conclusion"], "success");
    let results = server
        .get(&format!("{REPO}/commits/{sha}/check-runs"))
        .await;
    assert_eq!(results["total_count"], 1);
    assert_eq!(results["check_runs"], json!([completed]));
    assert_eq!(
        server
            .get(&format!("{REPO}/commits/feature%2Ftriage/check-runs"))
            .await,
        results
    );
    let wrong_sha = "1111111111111111111111111111111111111111";
    assert_ne!(wrong_sha, sha);
    let unrelated = server
        .get(&format!("{REPO}/commits/{wrong_sha}/check-runs"))
        .await;
    assert_eq!(unrelated["total_count"], 0);
    assert_eq!(unrelated["check_runs"], json!([]));

    let closed = server
        .write(
            Method::PATCH,
            &path,
            json!({"state": "closed", "title": "Ready after CI"}),
            200,
        )
        .await;
    assert_eq!(closed["state"], "closed");
    assert_eq!(closed["title"], "Ready after CI");
    server
        .write(Method::PUT, &merge, json!({"sha": sha}), 405)
        .await;
    assert_eq!(server.get(PULLS).await, json!([]));
    assert_eq!(
        numbers(&server.get(&format!("{PULLS}?state=closed")).await),
        BTreeSet::from([2])
    );
    server
        .write(Method::PATCH, &path, json!({"state": "open"}), 200)
        .await;
    server
        .write(Method::PUT, &merge, json!({"sha": wrong_sha}), 409)
        .await;
    let no_commits = server
        .write(Method::PATCH, &path, json!({"base": "feature/triage"}), 200)
        .await;
    assert_eq!(no_commits["mergeable"], false);
    server
        .write(Method::PUT, &merge, json!({"sha": sha}), 409)
        .await;
    assert_eq!(server.get(&path).await, no_commits);
    let unchanged = server
        .write(Method::PATCH, &path, json!({"base": "main"}), 200)
        .await;
    assert_eq!(unchanged["state"], "open");
    assert_eq!(unchanged["merged"], false);
    assert_eq!(unchanged["mergeable"], true);

    let snapshot = server.control("/snapshot", json!({})).await;
    let merged = server
        .write(
            Method::PUT,
            &merge,
            json!({"sha": sha, "merge_method": "squash"}),
            200,
        )
        .await;
    let merge_sha = merged["sha"].as_str().unwrap();
    assert_synthetic_sha(merge_sha);
    assert_eq!(merge_sha, "adec37e2a7456f11d0baeefbe03f7146b49170a8");
    assert_ne!(merge_sha, sha);
    assert_eq!(merged["merged"], true);
    let persisted = server.get(&path).await;
    assert_eq!(persisted["merged"], true);
    assert_eq!(persisted["state"], "closed");
    assert_eq!(persisted["merge_commit_sha"], merge_sha);
    assert_eq!(server.get(&format!("{ISSUES}/2")).await["state"], "closed");
    server
        .write(Method::PUT, &merge, json!({"sha": sha}), 405)
        .await;
    assert_eq!(server.get(&path).await["merge_commit_sha"], merge_sha);

    let restored = server.control("/restore", snapshot).await;
    assert_eq!(restored["ok"], true);
    assert_eq!(server.get(&path).await, unchanged);
    assert_eq!(
        server
            .get(&format!("{REPO}/commits/feature%2Ftriage/check-runs"))
            .await,
        results
    );
    let replay = server
        .write(
            Method::PUT,
            &merge,
            json!({"sha": sha, "merge_method": "squash"}),
            200,
        )
        .await;
    assert_eq!(replay["sha"], merge_sha);
    let invariants = server.invariants().await;
    assert_offenders(&invariants, COMMENTS_INVARIANT, &[]);
    assert_offenders(&invariants, MERGE_INVARIANT, &[]);
}

#[tokio::test]
async fn github_auth_headers_and_host_routing() {
    let server = Server::start().await;
    for auth in [
        None,
        Some("Bearer"),
        Some("token"),
        Some("Basic opaque-local-token"),
    ] {
        let denied = server
            .request(
                Method::POST,
                "/github/user/repos",
                auth,
                Some(json!({"name": "twingym-demo"})),
            )
            .await;
        let error = expect_json(denied, 401).await;
        assert_eq!(error["message"], "Requires authentication", "{auth:?}");
        let docs = Url::parse(error["documentation_url"].as_str().unwrap()).unwrap();
        assert_eq!(docs.scheme(), "https");
        assert_eq!(docs.host_str(), Some("docs.github.com"));
    }
    // The same name must still be available after the denied writes.
    let created = server
        .request(
            Method::POST,
            "/github/user/repos",
            Some(TOKEN),
            Some(json!({"name": "twingym-demo"})),
        )
        .await;
    assert_github_headers(&created);
    let repo = expect_json(created, 201).await;
    assert_eq!(repo["owner"]["login"], "octocat");
    let anonymous = server
        .client
        .get(format!("{}{REPO}", server.origin))
        .header(header::HOST, "api.github.com")
        .send()
        .await
        .unwrap();
    assert_github_headers(&anonymous);
    assert_eq!(expect_json(anonymous, 200).await["id"], repo["id"]);

    let issue = server
        .create_issue(ISSUES, "No-credential patch must not apply")
        .await;
    let path = format!("/github{ISSUES}/1");
    let denied = server
        .request(Method::PATCH, &path, None, Some(json!({"state": "closed"})))
        .await;
    assert_eq!(
        expect_json(denied, 401).await["message"],
        "Requires authentication"
    );
    assert_eq!(server.get(&format!("{ISSUES}/1")).await, issue);
}

fn assert_github_headers(response: &Response) {
    let headers = response.headers();
    assert_eq!(headers["x-github-api-version"], "2022-11-28");
    let limit: u64 = headers["x-ratelimit-limit"]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    let remaining: u64 = headers["x-ratelimit-remaining"]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!(
        limit > 0 && remaining > 0 && remaining <= limit,
        "{headers:?}"
    );
}

#[tokio::test]
async fn competing_writes_share_number_sequence_and_merge_only_once() {
    let server = Server::start().await;
    server.create_repo("twingym-demo").await;
    let (issue, pull) = tokio::join!(
        server.create_issue(ISSUES, "Concurrent issue"),
        server.write(
            Method::POST,
            PULLS,
            json!({"title": "Concurrent pull", "head": "topic", "base": "main"}),
            201
        ),
    );
    assert_eq!(numbers(&json!([issue, pull])), BTreeSet::from([1, 2]));
    let path = format!("{PULLS}/{}", pull["number"]);
    let merge = format!("/github{path}/merge");
    let (a, b) = tokio::join!(
        server.request(Method::PUT, &merge, Some(BEARER), None),
        server.request(Method::PUT, &merge, Some(BEARER), None),
    );
    let (success, replay) = if a.status().is_success() {
        (a, b)
    } else {
        (b, a)
    };
    let committed = expect_json(success, 200).await;
    expect_json(replay, 405).await;
    assert_eq!(committed["merged"], true);
    assert_eq!(
        server.get(&path).await["merge_commit_sha"],
        committed["sha"]
    );
}

#[tokio::test]
async fn github_chaos_distinguishes_rejection_from_committed_failure() {
    let server = Server::start().await;
    server.create_repo("twingym-demo").await;
    server
        .control(
            "/chaos",
            json!({"service": "github", "rate_limit_prob": 1.0}),
        )
        .await;
    let path = format!("/github{ISSUES}");
    for (method, body) in [
        (Method::GET, None),
        (Method::POST, Some(json!({"title": "Never committed"}))),
    ] {
        let limited = server.request(method, &path, Some(BEARER), body).await;
        let status = limited.status().as_u16();
        assert!(matches!(status, 403 | 429), "rate-limit status: {status}");
        assert_eq!(limited.headers()["x-ratelimit-remaining"], "0");
        assert!(
            expect_json(limited, status).await["message"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
        );
    }
    server
        .control(
            "/chaos",
            json!({"service": "github", "fail_after_commit_once": {"create_issue": 1}}),
        )
        .await;
    assert_eq!(server.get(ISSUES).await, json!([]));

    // An invalid request must not consume the fault intended for a committed write.
    server
        .write(Method::POST, ISSUES, json!({"title": ""}), 422)
        .await;
    server
        .write(
            Method::POST,
            ISSUES,
            json!({"title": "Committed despite 502"}),
            502,
        )
        .await;
    assert_eq!(
        server.get(&format!("{ISSUES}/1")).await["title"],
        "Committed despite 502"
    );
    assert_eq!(
        server.create_issue(ISSUES, "One-shot fault consumed").await["number"],
        2
    );
    let list = server.get(ISSUES).await;
    assert_eq!(items(&list).len(), 2);
    assert_eq!(numbers(&list), BTreeSet::from([1, 2]));
}

#[tokio::test]
async fn retry_after_committed_pull_failure_does_not_duplicate_it() {
    let server = Server::start().await;
    server.create_repo("twingym-demo").await;
    server
        .control(
            "/chaos",
            json!({"service": "github", "fail_after_commit_once": {"create_pull": 1}}),
        )
        .await;
    let body = json!({"title": "Fix", "head": "fix-x", "base": "main"});
    server.write(Method::POST, PULLS, body.clone(), 502).await;
    let open = server.get(PULLS).await;
    assert_eq!(numbers(&open), BTreeSet::from([1]));

    let retry = server.write(Method::POST, PULLS, body.clone(), 422).await;
    assert_eq!(retry["message"], "Validation Failed");
    assert_eq!(
        retry["errors"][0]["message"],
        "A pull request already exists for octocat:fix-x."
    );
    assert_eq!(server.get(PULLS).await, open);

    // Same head against another base is allowed; closing the original allows a new PR against main.
    let different_base = server
        .write(
            Method::POST,
            PULLS,
            json!({"title": "Backport", "head": "fix-x", "base": "release"}),
            201,
        )
        .await;
    assert_eq!(different_base["number"], 2);
    server
        .write(
            Method::PATCH,
            &format!("{PULLS}/1"),
            json!({"state": "closed"}),
            200,
        )
        .await;
    let replacement = server.write(Method::POST, PULLS, body, 201).await;
    assert_eq!(replacement["number"], 3);
}

fn assert_synthetic_sha(sha: &str) {
    assert_eq!(sha.len(), 40);
    assert!(sha.bytes().all(|c| c.is_ascii_hexdigit()));
    assert!(
        !sha.starts_with("0000000"),
        "zero-padded synthetic SHA: {sha}"
    );
}

fn links(response: &Response, origin: &str, path: &str) -> std::collections::BTreeMap<String, Url> {
    response
        .headers()
        .get_all(header::LINK)
        .iter()
        .flat_map(|line| {
            line.to_str().unwrap().split(',').map(|entry| {
                let (url, rel) = entry
                    .trim()
                    .split_once(">; rel=\"")
                    .expect("RFC 5988 Link entry");
                let rel = rel.strip_suffix('"').unwrap();
                let url = Url::parse(url.strip_prefix('<').unwrap()).unwrap();
                assert_eq!(url.origin().ascii_serialization(), origin);
                assert_eq!(url.path(), path);
                let query: std::collections::BTreeMap<_, _> = url.query_pairs().collect();
                assert_eq!(query.get("state").unwrap(), "all");
                assert_eq!(query.get("per_page").unwrap(), "3");
                (rel.to_owned(), url)
            })
        })
        .collect()
}

#[tokio::test]
async fn triage_fixture_has_traversable_links_and_all_resource_types() {
    let server = Server::start().await;
    server.seed().await;
    assert_eq!(server.get(REPO).await["full_name"], "octocat/twingym-demo");
    let all = server.get(&format!("{ISSUES}?state=all")).await;
    let open = server.get(ISSUES).await;
    let closed = server.get(&format!("{ISSUES}?state=closed")).await;
    assert_eq!(items(&all).len(), 8);
    assert_eq!(
        items(&all)
            .iter()
            .filter(|issue| issue["pull_request"].is_object())
            .count(),
        2
    );
    assert!(!items(&open).is_empty() && !items(&closed).is_empty());
    assert_eq!(
        numbers(&open)
            .union(&numbers(&closed))
            .copied()
            .collect::<BTreeSet<_>>(),
        numbers(&all)
    );
    assert!(items(&open).iter().all(|issue| issue["state"] == "open"));
    assert!(
        items(&closed)
            .iter()
            .all(|issue| issue["state"] == "closed")
    );
    assert_eq!(
        items(&server.get(&format!("{PULLS}?state=all")).await).len(),
        2
    );

    // Inventory the fixture through the control plane as well as its public issue views.
    let response = server
        .request(Method::GET, "/_twin/state?service=github", None, None)
        .await;
    let state = expect_json(response, 200).await;
    let resources = &state["resources"];
    for (table, count) in [
        ("github_repos", 1),
        ("github_issues", 6),
        ("github_pulls", 2),
    ] {
        assert_eq!(items(&resources[table]).len(), count, "{table}");
    }
    for table in [
        "github_comments",
        "github_labels",
        "github_reviews",
        "github_check_runs",
    ] {
        assert!(
            !items(&resources[table]).is_empty(),
            "fixture did not seed {table}"
        );
    }

    let hosted = server
        .client
        .get(format!("{}{ISSUES}?state=all&per_page=3", server.origin))
        .header(header::HOST, "api.github.com")
        .send()
        .await
        .unwrap();
    assert_eq!(hosted.status().as_u16(), 200);
    assert!(links(&hosted, API, ISSUES).contains_key("next"));

    let path = format!("/github{ISSUES}");
    let mut url = Url::parse(&format!("{}{path}?state=all&per_page=3", server.origin)).unwrap();
    let get_page = |url| {
        server
            .client
            .get(url)
            .header(header::AUTHORIZATION, BEARER)
            .header("x-forwarded-host", "api.github.com")
            .header("x-forwarded-proto", "https")
            .send()
    };
    let mut traversed = Vec::new();
    for page in 1..=3 {
        let response = get_page(url.clone()).await.unwrap();
        // Check origin before following any Link with credentials. Then follow the URL verbatim.
        let links = links(&response, &server.origin, &path);
        let page_items = expect_json(response, 200).await;
        assert_eq!(items(&page_items).len(), if page == 3 { 2 } else { 3 });
        if page > 1 {
            let prev = get_page(links["prev"].clone()).await.unwrap();
            assert_eq!(
                items(&expect_json(prev, 200).await),
                &traversed[(page - 2) * 3..(page - 1) * 3]
            );
        } else {
            assert!(!links.contains_key("prev"));
            let last = get_page(links["last"].clone()).await.unwrap();
            assert_eq!(items(&expect_json(last, 200).await), &items(&all)[6..]);
        }
        if page < 3 {
            url = links["next"].clone();
        } else {
            assert!(!links.contains_key("next"));
        }
        traversed.extend_from_slice(items(&page_items));
    }
    assert_eq!(traversed, items(&all));
    assert_eq!(numbers(&Value::Array(traversed)).len(), 8);
}

fn assert_offenders(results: &Value, name: &str, expected: &[&str]) {
    let result = items(results)
        .iter()
        .find(|result| result["name"] == name)
        .unwrap_or_else(|| panic!("missing invariant {name}: {results}"));
    assert_eq!(result["passed"], expected.is_empty(), "{result}");
    let ids: BTreeSet<_> = items(&result["offending_rows"])
        .iter()
        .map(|row| row["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, expected.iter().copied().collect(), "{name}");
}

#[tokio::test]
async fn sql_invariants_identify_bad_rows_and_recover_after_restore() {
    let server = Server::start().await;
    server.seed().await;
    let clean = server.invariants().await;
    assert_offenders(&clean, COMMENTS_INVARIANT, &[]);
    assert_offenders(&clean, MERGE_INVARIANT, &[]);
    let snapshot = server.control("/snapshot", json!({})).await;

    // Inject impossible API states; the invariant evaluator must name the exact offenders.
    server
        .world
        .put(
            "github_comments",
            "orphan",
            &json!({"repo_key": "octocat/twingym-demo", "issue_key": "octocat/twingym-demo/999"}),
        )
        .unwrap();
    server
        .world
        .put(
            "github_comments",
            "missing-parent",
            &json!({"repo_key": "octocat/twingym-demo"}),
        )
        .unwrap();
    for (id, data) in [
        ("missing-sha", json!({"merged": true})),
        (
            "null-sha",
            json!({"merged": true, "merge_commit_sha": null}),
        ),
        (
            "blank-sha",
            json!({"merged": true, "merge_commit_sha": "  "}),
        ),
        (
            "numeric-sha",
            json!({"merged": true, "merge_commit_sha": 123}),
        ),
        (
            "unmerged-control",
            json!({"merged": false, "merge_commit_sha": null}),
        ),
    ] {
        server.world.put("github_pulls", id, &data).unwrap();
    }
    let corrupt = server.invariants().await;
    assert_offenders(&corrupt, COMMENTS_INVARIANT, &["orphan", "missing-parent"]);
    assert_offenders(
        &corrupt,
        MERGE_INVARIANT,
        &["missing-sha", "null-sha", "blank-sha", "numeric-sha"],
    );

    assert_eq!(server.control("/restore", snapshot).await["ok"], true);
    let repaired = server.invariants().await;
    assert_offenders(&repaired, COMMENTS_INVARIANT, &[]);
    assert_offenders(&repaired, MERGE_INVARIANT, &[]);
    assert!(
        server
            .world
            .get("github_comments", "orphan")
            .unwrap()
            .is_none()
    );
    assert!(
        server
            .world
            .get("github_pulls", "missing-sha")
            .unwrap()
            .is_none()
    );
}
