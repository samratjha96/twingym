use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use std::{collections::BTreeSet, io::ErrorKind, sync::Arc, time::Duration};
use tokio::{
    net::TcpListener,
    sync::{Semaphore, SemaphorePermit},
    task::JoinHandle,
};
use twin_linear::LinearTwin;
use twingym_core::{ChaosConfig, Twin, World, build_app};

// The test count can exceed the worktree's reserved loopback port range.
static LOOPBACK: Semaphore = Semaphore::const_new(1);

struct TestServer {
    world: Arc<World>,
    url: String,
    client: Client,
    server: JoinHandle<()>,
    _port_permit: SemaphorePermit<'static>,
}

impl TestServer {
    async fn start() -> Self {
        let port_permit = LOOPBACK.acquire().await.unwrap();
        let twin = Arc::new(LinearTwin);
        let twins: Vec<Arc<dyn Twin>> = vec![twin.clone()];
        let world = Arc::new(World::new(&twins).unwrap());
        twin.seed_fixture(&world, "engineering_sprint").unwrap();

        let app = build_app(world.clone(), twins, None);
        let mut listener = None;
        for port in 5150..=5159 {
            match TcpListener::bind(("127.0.0.1", port)).await {
                Ok(bound) => {
                    listener = Some(bound);
                    break;
                }
                Err(error) if error.kind() == ErrorKind::AddrInUse => continue,
                Err(error) => panic!("could not bind Linear test server on port {port}: {error}"),
            }
        }
        let listener = listener.expect("no available Linear test port in 5150-5159");
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        Self {
            world,
            url: format!("http://{address}/linear/graphql"),
            client: Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(5))
                .build()
                .unwrap(),
            server,
            _port_permit: port_permit,
        }
    }

    async fn post(&self, authorization: Option<&str>, payload: Value) -> (StatusCode, Value) {
        let mut request = self.client.post(&self.url).json(&payload);
        if let Some(authorization) = authorization {
            request = request.header("Authorization", authorization);
        }
        let response = request.send().await.expect("POST /linear/graphql");
        let status = response.status();
        let text = response.text().await.unwrap();
        let body = serde_json::from_str(&text)
            .unwrap_or_else(|error| panic!("expected JSON for HTTP {status}: {error}; {text}"));
        (status, body)
    }

    async fn graphql(&self, query: &str, variables: Value) -> Value {
        data(
            self.post(
                Some("fixture-key"),
                json!({ "query": query, "variables": variables }),
            )
            .await,
        )
    }

    async fn issue(&self, id: &Value) -> Value {
        self.graphql(ISSUE, json!({ "id": id })).await["issue"].clone()
    }

    async fn create_issue(&self, input: Value) -> Value {
        let data = self.graphql(ISSUE_CREATE, json!({ "input": input })).await;
        assert_eq!(data["issueCreate"]["success"], true, "{data}");
        data["issueCreate"]["issue"].clone()
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.server.abort();
    }
}

fn data((status, body): (StatusCode, Value)) -> Value {
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.get("errors").is_none(), "{body}");
    assert!(body["data"].is_object(), "{body}");
    body["data"].clone()
}

fn assert_error(
    (status, body): (StatusCode, Value),
    expected_status: StatusCode,
    expected_code: Option<&str>,
) {
    assert_eq!(status, expected_status, "{body}");
    let errors = body["errors"].as_array().expect("GraphQL errors array");
    assert!(!errors.is_empty(), "{body}");
    for error in errors {
        assert!(
            error["message"]
                .as_str()
                .is_some_and(|message| !message.is_empty()),
            "{body}"
        );
        let code = error["extensions"]["code"]
            .as_str()
            .expect("GraphQL error code");
        if let Some(expected_code) = expected_code {
            assert_eq!(code, expected_code, "{body}");
        } else {
            assert!(!code.is_empty(), "{body}");
        }
    }
}

fn nodes(connection: &Value) -> &[Value] {
    connection["nodes"].as_array().expect("Relay nodes array")
}

fn find_node<'a>(connection: &'a Value, field: &str, expected: &str) -> &'a Value {
    nodes(connection)
        .iter()
        .find(|node| node[field] == expected)
        .unwrap_or_else(|| panic!("no node with {field} = {expected}: {connection}"))
}

fn identifiers(connection: &Value) -> BTreeSet<&str> {
    nodes(connection)
        .iter()
        .map(|node| node["identifier"].as_str().expect("issue identifier"))
        .collect()
}

fn id(node: &Value) -> &str {
    node["id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .expect("node ID")
}

const FIXTURE: &str = r#"
    query Fixture($key: String!) {
        viewer { id name }
        teams { nodes { id key } }
        engineering: team(id: $key) { id key }
        workflowStates { nodes { id name type team { id } } }
        projects { nodes { id name } }
        cycles { nodes { id isActive team { id } } }
        issueLabels { nodes { id name } }
    }
"#;

const ISSUE: &str = r#"
    query IssueById($id: String!) {
        issue(id: $id) {
            id identifier title priority
            team { id key }
            state { id name type }
            labels { nodes { id name } }
            comments { nodes { id body } }
            project { id name }
            cycle { id isActive }
        }
    }
"#;

const ISSUE_CREATE: &str = r#"
    mutation Create($input: IssueCreateInput!) {
        issueCreate(input: $input) { success issue { id identifier title } }
    }
"#;

#[tokio::test]
async fn selects_named_operation_and_reads_fixture_with_bearer_auth() {
    let server = TestServer::start().await;
    let fixture = data(
        server
            .post(
                Some("Bearer fixture-key"),
                json!({
                    "query": format!("query Unselected {{ viewer {{ id }} }} {FIXTURE}"),
                    "operationName": "Fixture",
                    "variables": { "key": "ENG" }
                }),
            )
            .await,
    );

    let team = &fixture["engineering"];
    assert_eq!(team["key"], "ENG");
    assert_eq!(team, find_node(&fixture["teams"], "key", "ENG"));
    assert!(!id(&fixture["viewer"]).is_empty());
    assert!(
        fixture["viewer"]["name"]
            .as_str()
            .is_some_and(|name| !name.is_empty())
    );

    for (name, kind) in [
        ("Backlog", "backlog"),
        ("Todo", "unstarted"),
        ("In Progress", "started"),
        ("Done", "completed"),
        ("Canceled", "canceled"),
    ] {
        let state = find_node(&fixture["workflowStates"], "name", name);
        assert_eq!(state["type"], kind);
        assert_eq!(state["team"]["id"], id(team));
    }

    let projects = nodes(&fixture["projects"]);
    let cycles = nodes(&fixture["cycles"]);
    assert_eq!(projects.len(), 1);
    assert_eq!(cycles.len(), 1);
    assert_eq!(cycles[0]["isActive"], true);
    assert_eq!(cycles[0]["team"]["id"], id(team));
    let bug = find_node(&fixture["issueLabels"], "name", "Bug");

    let issue = server.issue(&json!("ENG-1")).await;
    assert_eq!(issue["identifier"], "ENG-1");
    assert_eq!(issue["team"], *team);
    assert_eq!(issue["state"]["name"], "Todo");
    assert_eq!(issue["priority"], 2);
    assert_eq!(find_node(&issue["labels"], "name", "Bug"), bug);
    assert_eq!(issue["project"], projects[0]);
    assert_eq!(issue["cycle"]["id"], id(&cycles[0]));
    assert_eq!(issue["cycle"]["isActive"], true);
    let comments = nodes(&issue["comments"]);
    assert!(!comments.is_empty(), "{issue}");
    assert!(comments.iter().all(|comment| {
        !id(comment).is_empty()
            && comment["body"]
                .as_str()
                .is_some_and(|body| !body.is_empty())
    }));
    assert_eq!(server.issue(&issue["id"]).await, issue);

    let response = server
        .client
        .post(server.url.replace("/linear/graphql", "/graphql"))
        .header("Host", "api.linear.app")
        .header("Authorization", "fixture-key")
        .json(&json!({"query": "{ viewer { ...Identity } } fragment Identity on User { id name }"}))
        .send()
        .await
        .unwrap();
    let status = response.status();
    assert_eq!(
        data((status, response.json().await.unwrap()))["viewer"],
        fixture["viewer"]
    );
}

const ISSUE_PAGE: &str = r#"
    query IssuePage($first: Int!, $after: String, $filter: IssueFilter) {
        issues(first: $first, after: $after, filter: $filter) {
            nodes {
                identifier priority
                state { name type }
                labels { nodes { name } }
            }
            pageInfo { hasNextPage endCursor }
        }
    }
"#;

#[tokio::test]
async fn paginates_and_filters_issues() {
    let server = TestServer::start().await;

    let all = server.graphql(ISSUE_PAGE, json!({ "first": 20 })).await;
    let all = &all["issues"];
    let expected: BTreeSet<_> = (1..=10).map(|number| format!("ENG-{number}")).collect();
    assert_eq!(nodes(all).len(), 10);
    assert_eq!(
        identifiers(all),
        expected.iter().map(String::as_str).collect::<BTreeSet<_>>()
    );

    let first = server.graphql(ISSUE_PAGE, json!({ "first": 3 })).await;
    let first = &first["issues"];
    assert_eq!(nodes(first).len(), 3);
    assert_eq!(first["pageInfo"]["hasNextPage"], true);
    let cursor = first["pageInfo"]["endCursor"]
        .as_str()
        .expect("first page cursor");
    assert!(!cursor.is_empty());

    let last = server
        .graphql(ISSUE_PAGE, json!({ "first": 7, "after": cursor }))
        .await;
    let last = &last["issues"];
    assert_eq!(nodes(last).len(), 7);
    assert_eq!(last["pageInfo"]["hasNextPage"], false);
    assert_eq!(
        nodes(first).iter().chain(nodes(last)).collect::<Vec<_>>(),
        nodes(all).iter().collect::<Vec<_>>()
    );

    let todo = |issue: &Value| issue["state"]["name"] == "Todo";
    let unstarted = |issue: &Value| issue["state"]["type"] == "unstarted";
    let priority_two = |issue: &Value| issue["priority"] == 2;
    let bug = |issue: &Value| {
        nodes(&issue["labels"])
            .iter()
            .any(|label| label["name"] == "Bug")
    };
    let compound =
        |issue: &Value| todo(issue) && unstarted(issue) && priority_two(issue) && bug(issue);
    type IssuePredicate<'a> = &'a dyn Fn(&Value) -> bool;
    let cases: [(Value, IssuePredicate<'_>); 5] = [
        (json!({ "state": { "name": { "eq": "Todo" } } }), &todo),
        (
            json!({ "state": { "type": { "eq": "unstarted" } } }),
            &unstarted,
        ),
        (json!({ "priority": { "eq": 2 } }), &priority_two),
        (
            json!({ "labels": { "some": { "name": { "eq": "Bug" } } } }),
            &bug,
        ),
        (
            json!({
                "team": { "key": { "eq": "ENG" } },
                "state": { "name": { "eq": "Todo" }, "type": { "eq": "unstarted" } },
                "priority": { "eq": 2 },
                "labels": { "some": { "name": { "eq": "Bug" } } }
            }),
            &compound,
        ),
    ];
    for (filter, matches) in cases {
        let expected: Vec<_> = nodes(all).iter().filter(|issue| matches(issue)).collect();
        assert!(
            !expected.is_empty() && expected.len() < nodes(all).len(),
            "{filter}"
        );
        let filtered = server
            .graphql(ISSUE_PAGE, json!({ "first": 20, "filter": filter }))
            .await;
        assert_eq!(
            nodes(&filtered["issues"]).iter().collect::<Vec<_>>(),
            expected,
            "{filter}"
        );
        assert_eq!(filtered["issues"]["pageInfo"]["hasNextPage"], false);
    }
}

#[tokio::test]
async fn persists_projects_and_the_issue_lifecycle() {
    let server = TestServer::start().await;
    let fixture = server.graphql(FIXTURE, json!({ "key": "ENG" })).await;
    let team = id(&fixture["engineering"]);
    let cycle = id(&nodes(&fixture["cycles"])[0]);
    let todo = id(find_node(&fixture["workflowStates"], "name", "Todo"));
    let done = id(find_node(&fixture["workflowStates"], "name", "Done"));
    let bug = id(find_node(&fixture["issueLabels"], "name", "Bug"));

    let created_project = server
        .graphql(
            r#"mutation CreateProject($input: ProjectCreateInput!) {
                projectCreate(input: $input) {
                    success project { id name teams { nodes { id key } } }
                }
            }"#,
            json!({ "input": { "name": "Release tracker", "teamIds": [team] } }),
        )
        .await;
    assert_eq!(created_project["projectCreate"]["success"], true);
    let project = &created_project["projectCreate"]["project"];
    assert_eq!(project["name"], "Release tracker");
    assert_eq!(
        nodes(&project["teams"]),
        &[json!({ "id": team, "key": "ENG" })]
    );
    let project = json!({ "id": id(project), "name": project["name"] });
    let projects = server
        .graphql("{ projects { nodes { id name } } }", json!({}))
        .await;
    assert_eq!(
        find_node(&projects["projects"], "name", "Release tracker"),
        &project
    );

    let issue = server
        .create_issue(json!({
            "teamId": team,
            "title": "Verify release notes",
            "stateId": todo,
            "projectId": id(&project),
            "cycleId": cycle,
            "priority": 1
        }))
        .await;
    assert_eq!(issue["identifier"], "ENG-11");
    let issue_id = id(&issue);
    let stored = server.issue(&issue["id"]).await;
    assert_eq!(stored["title"], "Verify release notes");
    assert_eq!(stored["team"]["id"], team);
    assert_eq!(stored["state"]["id"], todo);
    assert_eq!(stored["project"], project);
    assert_eq!(stored["cycle"]["id"], cycle);
    assert_eq!(stored["priority"], 1);
    assert!(nodes(&stored["labels"]).is_empty());
    assert!(nodes(&stored["comments"]).is_empty());

    let updated = server
        .graphql(
            r#"mutation Update($id: String!, $input: IssueUpdateInput!) {
                issueUpdate(id: $id, input: $input) { success issue { id title priority state { id } } }
            }"#,
            json!({
                "id": "ENG-11",
                "input": { "title": "Publish release notes", "stateId": done, "priority": 3 }
            }),
        )
        .await;
    assert_eq!(
        updated["issueUpdate"],
        json!({ "success": true, "issue": {
            "id": issue_id, "title": "Publish release notes", "priority": 3, "state": { "id": done }
        } })
    );
    let stored = server.issue(&issue["id"]).await;
    assert_eq!(stored["title"], "Publish release notes");
    assert_eq!(stored["priority"], 3);
    assert_eq!(stored["state"]["id"], done);
    assert_eq!(stored["project"], project);
    assert_eq!(stored["cycle"]["id"], cycle);

    let comment = server
        .graphql(
            r#"mutation Comment($input: CommentCreateInput!) {
                commentCreate(input: $input) { success comment { id body } }
            }"#,
            json!({ "input": { "issueId": issue_id, "body": "Reviewed for release." } }),
        )
        .await;
    assert_eq!(comment["commentCreate"]["success"], true);
    let comment = &comment["commentCreate"]["comment"];
    assert_eq!(comment["body"], "Reviewed for release.");
    assert!(!id(comment).is_empty());
    let stored = server.issue(&issue["id"]).await;
    assert_eq!(nodes(&stored["comments"]), std::slice::from_ref(comment));

    let added = server
        .graphql(
            r#"mutation Add($id: String!, $labelId: String!) {
                issueAddLabel(id: $id, labelId: $labelId) { success }
            }"#,
            json!({ "id": issue_id, "labelId": bug }),
        )
        .await;
    assert_eq!(added["issueAddLabel"]["success"], true);
    let stored = server.issue(&issue["id"]).await;
    assert_eq!(
        nodes(&stored["labels"]),
        &[json!({ "id": bug, "name": "Bug" })]
    );

    let removed = server
        .graphql(
            r#"mutation Remove($id: String!, $labelId: String!) {
                issueRemoveLabel(id: $id, labelId: $labelId) { success }
            }"#,
            json!({ "id": issue_id, "labelId": bug }),
        )
        .await;
    assert_eq!(removed["issueRemoveLabel"]["success"], true);
    assert!(nodes(&server.issue(&issue["id"]).await["labels"]).is_empty());

    let deleted = server
        .graphql(
            r#"mutation Delete($id: String!) { issueDelete(id: $id) { success } }"#,
            json!({ "id": issue_id }),
        )
        .await;
    assert_eq!(deleted["issueDelete"]["success"], true);
    assert_error(
        server
            .post(
                Some("fixture-key"),
                json!({ "query": ISSUE, "variables": { "id": issue_id } }),
            )
            .await,
        StatusCode::OK,
        Some("NOT_FOUND"),
    );
    assert!(
        server
            .world
            .get("linear_comments", id(comment))
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn returns_graphql_error_envelopes() {
    let server = TestServer::start().await;
    let viewer = json!({ "query": "{ viewer { id } }" });
    for authorization in [None, Some(""), Some("Bearer")] {
        assert_error(
            server.post(authorization, viewer.clone()).await,
            StatusCode::UNAUTHORIZED,
            Some("UNAUTHENTICATED"),
        );
    }

    for payload in [
        json!({ "query": "{ viewer {" }),
        json!({ "query": "{ viewer { unknownField } }" }),
        json!({ "query": ISSUE, "variables": { "id": 42 } }),
        json!({ "query": "{ viewer { id } }", "operationName": "Absent" }),
    ] {
        assert_error(
            server.post(Some("fixture-key"), payload).await,
            StatusCode::OK,
            None,
        );
    }

    assert_error(
        server
            .post(
                Some("fixture-key"),
                json!({ "query": ISSUE, "variables": { "id": "ENG-999" } }),
            )
            .await,
        StatusCode::OK,
        Some("NOT_FOUND"),
    );
}

#[tokio::test]
async fn bounds_document_nesting_without_counting_string_or_comment_delimiters() {
    let server = TestServer::start().await;
    let filter = "{and:[".repeat(36) + "{}" + &"]}".repeat(36);
    let query = format!("{{ issues(filter: {filter}) {{ nodes {{ id }} }} }}");
    let (status, body) = server
        .post(Some("fixture-key"), json!({"query": query}))
        .await;
    assert_eq!(
        body["errors"][0]["message"],
        "GraphQL document nesting is too deep"
    );
    assert_error(
        (status, body),
        StatusCode::OK,
        Some("GRAPHQL_VALIDATION_FAILED"),
    );

    let delimiters = "{([".repeat(30);
    let query = format!(
        r#"
        # {delimiters}
        mutation {{
            issueCreate(input: {{teamId: "ENG", title: "{delimiters}\"", description: """{delimiters}\"""{delimiters}"""}}) {{
                issue {{ title description }}
            }}
        }}
    "#
    );
    let result = server.graphql(&query, json!({})).await;
    assert_eq!(
        result["issueCreate"]["issue"]["title"],
        format!("{delimiters}\"")
    );
    let description = result["issueCreate"]["issue"]["description"]
        .as_str()
        .unwrap();
    assert!(description.starts_with(&delimiters));
    assert!(description.ends_with(&format!("\"\"\"{delimiters}")));
}

fn nested_issue_filter_payload(depth: usize, inline: bool) -> Value {
    if inline {
        let filter = "{and:[".repeat(depth) + "{}" + &"]}".repeat(depth);
        json!({"query": format!("{{ issues(filter:{filter}){{nodes{{identifier}}}} }}")})
    } else {
        let filter = (0..depth).fold(json!({}), |sub, _| json!({"and": [sub]}));
        json!({
            "query": "query($f:IssueFilter){ issues(filter:$f){nodes{identifier}} }",
            "variables": {"f": filter},
        })
    }
}

async fn assert_issue_filter_nesting_is_bounded(depth: usize, inline: bool) {
    let server = TestServer::start().await;
    for rejected in [depth, 8] {
        assert_error(
            server
                .post(Some("k"), nested_issue_filter_payload(rejected, inline))
                .await,
            StatusCode::OK,
            Some("BAD_USER_INPUT"),
        );
        let viewer = data(
            server
                .post(Some("k"), json!({"query": "{viewer{id}}"}))
                .await,
        );
        assert!(!id(&viewer["viewer"]).is_empty());
    }
    let accepted = data(
        server
            .post(Some("k"), nested_issue_filter_payload(7, inline))
            .await,
    );
    assert_eq!(nodes(&accepted["issues"]).len(), 10);
}

#[tokio::test]
async fn rejects_variable_issue_filter_at_depth_24() {
    assert_issue_filter_nesting_is_bounded(24, false).await;
}

#[tokio::test]
async fn rejects_inline_issue_filter_at_depth_25() {
    assert_issue_filter_nesting_is_bounded(25, true).await;
}

#[tokio::test]
async fn rejects_variable_issue_filter_at_depth_62() {
    assert_issue_filter_nesting_is_bounded(62, false).await;
}

#[tokio::test]
async fn bounds_issue_filter_objects_with_list_coercion_and_variable_defaults() {
    let server = TestServer::start().await;
    let implicit_list = |depth| "{or:".repeat(depth) + "{}" + &"}".repeat(depth);
    let query = |depth| {
        format!(
            "query($f:IssueFilter={}){{issues(filter:$f){{nodes{{identifier}}}}}}",
            implicit_list(depth)
        )
    };
    assert_error(
        server.post(Some("k"), json!({"query": query(8)})).await,
        StatusCode::OK,
        Some("BAD_USER_INPUT"),
    );
    let accepted = server.graphql(&query(7), json!({})).await;
    assert_eq!(nodes(&accepted["issues"]).len(), 10);

    // A variable default and the inline input using it each get a budget.
    let filter = "{and:[".repeat(8) + "$f" + &"]}".repeat(8);
    let query = format!(
        "query($f:IssueFilter={}){{issues(filter:{filter}){{nodes{{identifier}}}}}}",
        implicit_list(7)
    );
    let composed = server.graphql(&query, json!({})).await;
    assert_eq!(nodes(&composed["issues"]).len(), 10);
}

fn error_message((status, body): &(StatusCode, Value)) -> &str {
    assert_eq!(*status, StatusCode::OK, "{body}");
    body["errors"][0]["message"]
        .as_str()
        .expect("error message")
}

fn fragment_chain(selection: &str, links: usize) -> String {
    let mut query = format!("{{viewer{{{selection}}}}}");
    for link in 0..links {
        query += &format!(" fragment F{link} on User {{...F{}}}", link + 1);
    }
    query + &format!(" fragment F{links} on User {{id}}")
}

async fn assert_viewer_alive(server: &TestServer) {
    let viewer = data(
        server
            .post(Some("k"), json!({"query": "{viewer{id}}"}))
            .await,
    );
    assert!(!id(&viewer["viewer"]).is_empty());
}

#[tokio::test]
async fn rejects_long_unused_fragment_chain_before_validation() {
    let server = TestServer::start().await;
    let rejected = server
        .post(Some("k"), json!({"query": fragment_chain("id", 10_000)}))
        .await;
    assert_error(
        rejected.clone(),
        StatusCode::OK,
        Some("GRAPHQL_VALIDATION_FAILED"),
    );
    assert_eq!(
        error_message(&rejected),
        "GraphQL document defines too many fragments"
    );
    assert_viewer_alive(&server).await;

    // Under the caps, async-graphql's own validation reports the unused chain.
    let unused = server
        .post(Some("k"), json!({"query": fragment_chain("id", 12)}))
        .await;
    assert_error(
        unused.clone(),
        StatusCode::OK,
        Some("GRAPHQL_VALIDATION_FAILED"),
    );
    assert!(
        error_message(&unused).contains("never used"),
        "{:?}",
        unused.1
    );
    assert_viewer_alive(&server).await;

    let used = data(
        server
            .post(Some("k"), json!({"query": fragment_chain("...F0", 20)}))
            .await,
    );
    assert!(!id(&used["viewer"]).is_empty());
}

fn repeated_spreads(width: usize) -> String {
    repeated_spreads_ending_in(width, "id")
}

fn repeated_spreads_ending_in(width: usize, terminal: &str) -> String {
    let mut query = "{viewer{...F0}}".to_string();
    for level in 0..9 {
        query += &format!(" fragment F{level} on User {{");
        query += &format!(" ...F{}", level + 1).repeat(width);
        query += "}";
    }
    query + &format!(" fragment F9 on User {{{terminal}}}")
}

#[tokio::test]
async fn rejects_repeated_spread_expansion_without_stalling_other_requests() {
    let server = TestServer::start().await;
    let started = std::time::Instant::now();
    let (rejected, ()) = tokio::join!(
        server.post(Some("k"), json!({"query": repeated_spreads(8)})),
        async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert_viewer_alive(&server).await;
        }
    );
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_error(
        rejected.clone(),
        StatusCode::OK,
        Some("GRAPHQL_VALIDATION_FAILED"),
    );
    assert_eq!(error_message(&rejected), "Query is too complex.");
    assert_error(
        server
            .post(Some("k"), json!({"query": repeated_spreads(3)}))
            .await,
        StatusCode::OK,
        Some("GRAPHQL_VALIDATION_FAILED"),
    );
    assert_viewer_alive(&server).await;

    // 2^9 = 512 expanded selections of a shared fragment stay accepted.
    let accepted = data(
        server
            .post(Some("k"), json!({"query": repeated_spreads(2)}))
            .await,
    );
    assert!(!id(&accepted["viewer"]).is_empty());
}

async fn assert_rejected_while_viewer_answers(server: &TestServer, query: String, message: &str) {
    let started = std::time::Instant::now();
    let (rejected, ()) = tokio::join!(server.post(Some("k"), json!({ "query": query })), async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_viewer_alive(server).await;
    });
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_error(
        rejected.clone(),
        StatusCode::OK,
        Some("GRAPHQL_VALIDATION_FAILED"),
    );
    assert_eq!(error_message(&rejected), message);
    assert_viewer_alive(server).await;
}

#[tokio::test]
async fn rejects_unknown_and_cyclic_spreads_before_expansion() {
    let server = TestServer::start().await;
    assert_rejected_while_viewer_answers(
        &server,
        repeated_spreads_ending_in(8, "...Missing"),
        "GraphQL document spreads an unknown fragment",
    )
    .await;
    assert_rejected_while_viewer_answers(
        &server,
        repeated_spreads_ending_in(8, "...F0"),
        "GraphQL fragment spreads form a cycle",
    )
    .await;
    // The same shape with a shared, defined terminal fragment stays accepted.
    let accepted = data(
        server
            .post(Some("k"), json!({"query": repeated_spreads_ending_in(2, "...Leaf") + " fragment Leaf on User {id name}"}))
            .await,
    );
    assert!(!id(&accepted["viewer"]).is_empty());
}

fn wrapped_fragment_chain(wrappers: usize, last: &str) -> String {
    let mut query = "{viewer{...F0}}".to_string();
    for link in 0..199 {
        query += &format!(" fragment F{link} on User {{");
        query += &"... on User {".repeat(wrappers);
        query += &format!("...F{}", link + 1);
        query += &"}".repeat(wrappers + 1);
    }
    query + &format!(" fragment F199 on User {{{last}}}")
}

#[tokio::test]
async fn bounds_composed_depth_across_fragments_and_inline_wrappers() {
    let server = TestServer::start().await;
    for last in ["id", "...F0"] {
        assert_rejected_while_viewer_answers(
            &server,
            wrapped_fragment_chain(48, last),
            "GraphQL selection nesting is too deep",
        )
        .await;
    }
    let composed = |wrappers: usize| {
        let wrap = |inner: &str| "... on User {".repeat(wrappers) + inner + &"}".repeat(wrappers);
        format!(
            "{{viewer{{...A}}}} fragment A on User {{{}}} fragment B on User {{{}}}",
            wrap("...B"),
            wrap("id")
        )
    };
    // Two spreads with 13 inline wrappers each stay accepted; 20 each do not.
    let accepted = data(
        server
            .post(Some("k"), json!({ "query": composed(13) }))
            .await,
    );
    assert!(!id(&accepted["viewer"]).is_empty());
    assert_rejected_while_viewer_answers(
        &server,
        composed(20),
        "GraphQL selection nesting is too deep",
    )
    .await;
}

#[tokio::test]
async fn rate_limit_prevents_writes_and_post_commit_fault_preserves_them() {
    let server = TestServer::start().await;
    let fixture = server.graphql(FIXTURE, json!({ "key": "ENG" })).await;
    let team = id(&fixture["engineering"]);
    let todo = id(find_node(&fixture["workflowStates"], "name", "Todo"));
    let input = json!({ "teamId": team, "stateId": todo, "title": "Persist through chaos" });
    let payload = json!({ "query": ISSUE_CREATE, "variables": { "input": input } });

    server.world.set_chaos(
        "linear",
        ChaosConfig {
            rate_limit_prob: 1.0,
            ..ChaosConfig::default()
        },
    );
    assert_error(
        server.post(Some("fixture-key"), payload.clone()).await,
        StatusCode::TOO_MANY_REQUESTS,
        Some("RATE_LIMITED"),
    );

    server.world.set_chaos(
        "linear",
        ChaosConfig {
            fail_after_commit_once: [("issueCreate".to_owned(), 1)].into(),
            ..ChaosConfig::default()
        },
    );
    let before = server.graphql(ISSUE_PAGE, json!({ "first": 20 })).await;
    assert_eq!(nodes(&before["issues"]).len(), 10);
    let (status, body) = server.post(Some("fixture-key"), json!({
        "query": "mutation($input:IssueCreateInput!, $other:IssueCreateInput!) { a:issueCreate(input:$input){success} b:issueCreate(input:$other){success} }",
        "variables": {"input": input, "other": {"teamId": team, "title": "Other write"}},
    })).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(
        body,
        json!({"errors": [{"message": "Bad Gateway", "extensions": {"code": "BAD_GATEWAY"}}]})
    );

    let committed = server.issue(&json!("ENG-11")).await;
    assert_eq!(committed["title"], input["title"]);
    assert_eq!(committed["team"]["id"], team);
    assert_eq!(server.issue(&json!("ENG-12")).await["title"], "Other write");
    let next = server
        .create_issue(json!({ "teamId": team, "stateId": todo, "title": "Next issue" }))
        .await;
    assert_eq!(next["identifier"], "ENG-13");
    let after = server.graphql(ISSUE_PAGE, json!({ "first": 20 })).await;
    assert_eq!(nodes(&after["issues"]).len(), 13);
}

#[tokio::test]
async fn snapshot_restores_issue_data_and_per_team_numbering() {
    let server = TestServer::start().await;
    let fixture = server.graphql(FIXTURE, json!({ "key": "ENG" })).await;
    let engineering = id(&fixture["engineering"]);
    let todo = id(find_node(&fixture["workflowStates"], "name", "Todo"));
    let design = "00000000-0000-4000-8000-000000000001";
    let design_todo = "00000000-0000-4000-8000-000000000002";
    let timestamp = "2026-01-01T00:00:00Z";

    server
        .world
        .put(
            "linear_teams",
            design,
            &json!({
                "id": design, "key": "DES", "name": "Design", "issueCount": 0,
                "createdAt": timestamp, "updatedAt": timestamp
            }),
        )
        .unwrap();
    server
        .world
        .put(
            "linear_workflow_states",
            design_todo,
            &json!({
                "id": design_todo, "teamId": design, "name": "Todo", "type": "unstarted",
                "color": "#888888", "position": 0.0, "createdAt": timestamp, "updatedAt": timestamp
            }),
        )
        .unwrap();

    let before = server.graphql(ISSUE_PAGE, json!({ "first": 20 })).await;
    let snapshot = server.world.snapshot().unwrap();
    let eng_input = json!({ "teamId": engineering, "stateId": todo, "title": "Engineering task" });
    let des_input = json!({ "teamId": design, "stateId": design_todo, "title": "Design task" });
    let eng_issue = server.create_issue(eng_input.clone()).await;
    let des_issue = server.create_issue(des_input.clone()).await;
    let des_second = server.create_issue(des_input.clone()).await;
    let eng_second = server.create_issue(eng_input.clone()).await;
    assert_eq!(eng_issue["identifier"], "ENG-11");
    assert_eq!(eng_second["identifier"], "ENG-12");
    assert_eq!(des_issue["identifier"], "DES-1");
    assert_eq!(des_second["identifier"], "DES-2");

    for (field, value) in [("key", "DES"), ("id", design)] {
        let mut team_filter = json!({});
        team_filter[field] = json!({ "eq": value });
        let filtered = server
            .graphql(
                ISSUE_PAGE,
                json!({ "first": 20, "filter": { "team": team_filter } }),
            )
            .await;
        assert_eq!(nodes(&filtered["issues"]).len(), 2);
        assert_eq!(
            identifiers(&filtered["issues"]),
            BTreeSet::from(["DES-1", "DES-2"])
        );
    }

    server.world.restore(&snapshot).unwrap();
    let restored = server.graphql(ISSUE_PAGE, json!({ "first": 20 })).await;
    assert_eq!(restored, before);
    assert_eq!(server.issue(&json!("ENG-1")).await["identifier"], "ENG-1");
    for issue in [eng_issue, des_issue, eng_second, des_second] {
        assert_error(
            server
                .post(
                    Some("fixture-key"),
                    json!({ "query": ISSUE, "variables": { "id": issue["identifier"] } }),
                )
                .await,
            StatusCode::OK,
            Some("NOT_FOUND"),
        );
    }
    assert_eq!(server.create_issue(des_input).await["identifier"], "DES-1");
    assert_eq!(server.create_issue(eng_input).await["identifier"], "ENG-11");
}

#[tokio::test]
async fn concurrent_creates_keep_unique_numbers_and_invalid_writes_do_not_consume_them() {
    let server = TestServer::start().await;
    let invalid = json!({"teamId": "ENG", "title": "Out of range", "priority": 5});
    assert_error(
        server
            .post(
                Some("fixture-key"),
                json!({"query": ISSUE_CREATE, "variables": {"input": invalid}}),
            )
            .await,
        StatusCode::OK,
        Some("BAD_USER_INPUT"),
    );
    let (one, two, three) = tokio::join!(
        server.create_issue(json!({"teamId": "ENG", "title": "Concurrent one"})),
        server.create_issue(json!({"teamId": "ENG", "title": "Concurrent two"})),
        server.create_issue(json!({"teamId": "ENG", "title": "Concurrent three"})),
    );
    assert_eq!(
        [&one, &two, &three]
            .map(|issue| issue["identifier"].as_str().unwrap())
            .into_iter()
            .collect::<BTreeSet<_>>(),
        BTreeSet::from(["ENG-11", "ENG-12", "ENG-13"]),
    );
    assert_eq!(server.issue(&one["id"]).await["state"]["name"], "Backlog");
}

#[tokio::test]
async fn rejects_nested_connection_fanout_but_accepts_the_same_shape_with_small_pages() {
    let server = TestServer::start().await;
    let query = r#"
        query Fanout($first: Int!) {
            issues(first: $first) { nodes {
                comments(first: $first) { nodes { issue {
                    comments(first: $first) { nodes { body } }
                } } }
            } }
        }
    "#;
    assert_error(
        server
            .post(
                Some("fixture-key"),
                json!({"query": query, "variables": {"first": 250}}),
            )
            .await,
        StatusCode::OK,
        Some("GRAPHQL_VALIDATION_FAILED"),
    );
    let accepted = server.graphql(query, json!({"first": 1})).await;
    let issue = &nodes(&accepted["issues"])[0];
    let comment = &nodes(&issue["comments"])[0];
    assert!(
        !nodes(&comment["issue"]["comments"])[0]["body"]
            .as_str()
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn sql_invariants_detect_orphaned_comments_and_invalid_issue_references() {
    let server = TestServer::start().await;
    let issue = server.issue(&json!("ENG-1")).await;
    let issue_id = id(&issue);
    let comment_id = id(&nodes(&issue["comments"])[0]);

    let check = |comment_passes: bool, issue_passes: bool| {
        let results = server.world.check_invariants(&LinearTwin).unwrap();
        for (name, passed, offending_id) in [
            (
                "comments_reference_existing_issue",
                comment_passes,
                comment_id,
            ),
            (
                "issues_reference_valid_team_and_state",
                issue_passes,
                issue_id,
            ),
        ] {
            let result = results
                .iter()
                .find(|result| result.name == name)
                .expect(name);
            assert_eq!(result.passed, passed, "{result:?}");
            if passed {
                assert!(result.offending_rows.is_empty(), "{result:?}");
            } else {
                assert_eq!(result.offending_rows.len(), 1, "{result:?}");
                assert_eq!(result.offending_rows[0]["id"], offending_id);
            }
        }
    };
    check(true, true);

    let comment_row = server
        .world
        .get("linear_comments", comment_id)
        .unwrap()
        .unwrap();
    let mut orphan = comment_row.clone();
    orphan["issueId"] = json!("00000000-0000-4000-8000-000000000099");
    server
        .world
        .put("linear_comments", comment_id, &orphan)
        .unwrap();
    check(false, true);
    server
        .world
        .put("linear_comments", comment_id, &comment_row)
        .unwrap();

    let issue_row = server
        .world
        .get("linear_issues", issue_id)
        .unwrap()
        .unwrap();
    for field in ["teamId", "stateId"] {
        let mut invalid = issue_row.clone();
        invalid[field] = json!("00000000-0000-4000-8000-000000000099");
        server
            .world
            .put("linear_issues", issue_id, &invalid)
            .unwrap();
        check(true, false);
    }
    server
        .world
        .put("linear_issues", issue_id, &issue_row)
        .unwrap();
    check(true, true);
}
