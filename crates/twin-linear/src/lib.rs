mod fixture;
mod model;
mod mutation;
mod query;

use std::sync::Arc;

use async_graphql::{Request, Schema};
use axum::{
    Json, Router,
    extract::{State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::{Value, json};
use twingym_core::{CoreError, InvariantSpec, ResourceSpec, Twin, World};

use model::{COMMENTS, CYCLES, ISSUES, LABELS, PROJECTS, STATES, TEAMS, USERS};
use mutation::Mutation;
use query::Query;

pub struct LinearTwin;

const GRAPHQL_OPERATION: &str = "POST /graphql";

#[derive(Clone)]
struct Api {
    world: Arc<World>,
    schema: Schema<Query, Mutation, async_graphql::EmptySubscription>,
}

impl Twin for LinearTwin {
    fn name(&self) -> &'static str {
        "linear"
    }
    fn label(&self) -> &'static str {
        "Linear"
    }
    fn mount(&self) -> &'static str {
        "/linear"
    }
    fn hosts(&self) -> &'static [&'static str] {
        &["api.linear.app"]
    }
    fn resources(&self) -> Vec<ResourceSpec> {
        [
            (ISSUES, "lin", "Issues"),
            (TEAMS, "lin_team", "Teams"),
            (STATES, "lin_state", "Workflow States"),
            (PROJECTS, "lin_project", "Projects"),
            (CYCLES, "lin_cycle", "Cycles"),
            (LABELS, "lin_label", "Issue Labels"),
            (COMMENTS, "lin_comment", "Comments"),
            (USERS, "lin_user", "Users"),
        ]
        .into_iter()
        .map(|(table, prefix, label)| ResourceSpec {
            table: table.into(),
            prefix: prefix.into(),
            label: label.into(),
            extra_columns_sql: String::new(),
        })
        .collect()
    }
    fn chaos_operations(&self) -> Vec<&'static str> {
        vec![GRAPHQL_OPERATION]
    }
    fn fixtures(&self) -> Vec<&'static str> {
        vec!["engineering_sprint"]
    }
    fn seed_fixture(&self, world: &World, fixture: &str) -> Result<Value, CoreError> {
        match fixture {
            "engineering_sprint" => fixture::engineering_sprint(world),
            _ => Err(CoreError::InvalidArgument(format!(
                "unknown Linear fixture '{fixture}'"
            ))),
        }
    }
    fn invariants(&self) -> Vec<InvariantSpec> {
        vec![
            InvariantSpec {
                name: "comments_reference_existing_issue".into(),
                description: "Each comment references an existing issue".into(),
                sql: format!(
                    "SELECT c.id, c.data FROM {COMMENTS} c
                     LEFT JOIN {ISSUES} i ON i.id = json_extract(c.data, '$.issueId')
                     WHERE i.id IS NULL"
                ),
            },
            InvariantSpec {
                name: "issues_reference_valid_team_and_state".into(),
                description:
                    "Each issue references an existing team and a state belonging to that team"
                        .into(),
                sql: format!(
                    "SELECT i.id, i.data FROM {ISSUES} i
                     LEFT JOIN {TEAMS} t ON t.id = json_extract(i.data, '$.teamId')
                     LEFT JOIN {STATES} s ON s.id = json_extract(i.data, '$.stateId')
                       AND json_extract(s.data, '$.teamId') = t.id
                     WHERE t.id IS NULL OR s.id IS NULL"
                ),
            },
        ]
    }
    fn router(&self, world: Arc<World>) -> Router {
        let schema = Schema::build(Query, Mutation, async_graphql::EmptySubscription)
            .data(world.clone())
            .limit_depth(15)
            .limit_complexity(30_000)
            .finish();
        Router::new()
            .route(
                "/health",
                get(|| async { Json(json!({"service": "linear"})) }),
            )
            .route("/graphql", post(graphql))
            .with_state(Api { world, schema })
    }
}

fn authorized(headers: &HeaderMap) -> bool {
    let Some(value) = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
    let mut parts = value.split_ascii_whitespace();
    match parts.next() {
        Some(scheme) if scheme.eq_ignore_ascii_case("bearer") => {
            parts.next().is_some() && parts.next().is_none()
        }
        Some(_) => parts.next().is_none(),
        None => false,
    }
}

fn error_response(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(json!({"errors": [{"message": message, "extensions": {"code": code}}]})),
    )
        .into_response()
}

// Limit both halves of a composed input: a variable (or default value) can
// appear inside an inline literal. Count objects separately because GraphQL
// can coerce a single object to a list, omitting the explicit list brackets.
const MAX_INPUT_NESTING: u32 = 16;
const MAX_INPUT_OBJECTS: u32 = 8;

enum NestingError {
    Document,
    Input,
}

fn document_nesting(query: &str) -> Result<(), NestingError> {
    let mut bytes = query.as_bytes();
    let mut depth = 0u32;
    let mut argument_depth = None;
    let mut argument_objects = 0u32;
    let mut deep_input = false;
    while let Some((&byte, rest)) = bytes.split_first() {
        bytes = rest;
        match byte {
            b'{' | b'[' | b'(' => {
                depth += 1;
                if depth > 64 {
                    return Err(NestingError::Document);
                }
                if byte == b'(' && argument_depth.is_none() {
                    // Values and variable defaults both appear inside parentheses.
                    argument_depth = Some(depth);
                } else if let Some(start) = argument_depth {
                    argument_objects += u32::from(byte == b'{');
                    deep_input |=
                        depth > start + MAX_INPUT_NESTING || argument_objects > MAX_INPUT_OBJECTS;
                }
            }
            b'}' | b']' | b')' => {
                if byte == b')' && argument_depth == Some(depth) {
                    argument_depth = None;
                    argument_objects = 0;
                } else if byte == b'}' {
                    argument_objects = argument_objects.saturating_sub(1);
                }
                depth = depth.saturating_sub(1);
            }
            b'#' => {
                let end = bytes.iter().position(|&byte| matches!(byte, b'\r' | b'\n'));
                bytes = end.map_or(&[], |end| &bytes[end..]);
            }
            b'"' if bytes.starts_with(b"\"\"") => {
                bytes = &bytes[2..];
                while !bytes.is_empty() {
                    if let Some(rest) = bytes.strip_prefix(b"\\\"\"\"") {
                        bytes = rest;
                    } else if let Some(rest) = bytes.strip_prefix(b"\"\"\"") {
                        bytes = rest;
                        break;
                    } else {
                        bytes = &bytes[1..];
                    }
                }
            }
            b'"' => {
                while let Some((&byte, rest)) = bytes.split_first() {
                    bytes = rest;
                    if byte == b'"' {
                        break;
                    }
                    if byte == b'\\' && !bytes.is_empty() {
                        bytes = &bytes[1..];
                    }
                }
            }
            _ => {}
        }
    }
    if deep_input {
        Err(NestingError::Input)
    } else {
        Ok(())
    }
}

// async-graphql validates every fragment recursively, including unused ones,
// and expands repeated spreads before its complexity limit applies. Walk the
// document first: reject unknown spreads and cycles, count every selection with
// fragments expanded (memoized), and check the composed depth across fields,
// inline fragments and spreads before each descent so the walk itself, and
// async-graphql's later walks, stay within a bounded stack.
const MAX_FRAGMENTS: usize = 200;
const MAX_EXPANDED_SELECTIONS: u64 = 10_000;
// async-graphql itself rejects selection recursion deeper than 32.
const MAX_SELECTION_DEPTH: u32 = 32;

struct SelectionWalk<'a> {
    document: &'a async_graphql::parser::types::ExecutableDocument,
    // None marks a fragment whose walk is in progress.
    fragments: std::collections::HashMap<&'a str, Option<(u64, u32)>>,
}

impl<'a> SelectionWalk<'a> {
    /// Returns (expanded selection count, height) of `set` entered at `depth`.
    fn walk(
        &mut self,
        set: &'a async_graphql::parser::types::SelectionSet,
        depth: u32,
    ) -> Result<(u64, u32), &'static str> {
        use async_graphql::parser::types::Selection;
        if depth > MAX_SELECTION_DEPTH {
            return Err("GraphQL selection nesting is too deep");
        }
        let (mut cost, mut height) = (0u64, 0u32);
        for item in &set.items {
            let (child_cost, child_height) = match &item.node {
                Selection::Field(field) => self.walk(&field.node.selection_set.node, depth + 1)?,
                Selection::InlineFragment(inline) => {
                    self.walk(&inline.node.selection_set.node, depth + 1)?
                }
                Selection::FragmentSpread(spread) => {
                    let name = spread.node.fragment_name.node.as_str();
                    match self.fragments.get(name) {
                        Some(Some(known)) => *known,
                        Some(None) => return Err("GraphQL fragment spreads form a cycle"),
                        None => {
                            let Some((key, fragment)) = self.document.fragments.get_key_value(name)
                            else {
                                return Err("GraphQL document spreads an unknown fragment");
                            };
                            self.fragments.insert(key.as_str(), None);
                            let known = self.walk(&fragment.node.selection_set.node, depth + 1)?;
                            self.fragments.insert(key.as_str(), Some(known));
                            known
                        }
                    }
                }
            };
            if depth + 1 + child_height > MAX_SELECTION_DEPTH {
                return Err("GraphQL selection nesting is too deep");
            }
            height = height.max(child_height + 1);
            cost = cost.saturating_add(child_cost + 1);
            if cost > MAX_EXPANDED_SELECTIONS {
                return Err("Query is too complex.");
            }
        }
        Ok((cost, height))
    }
}

fn expanded_selections_allowed(query: &str) -> Result<(), &'static str> {
    let Ok(document) = async_graphql::parser::parse_query(query) else {
        return Ok(()); // async-graphql reports the syntax error.
    };
    if document.fragments.len() > MAX_FRAGMENTS {
        return Err("GraphQL document defines too many fragments");
    }
    let mut walk = SelectionWalk {
        document: &document,
        fragments: Default::default(),
    };
    let fragments = document
        .fragments
        .values()
        .map(|fragment| &fragment.node.selection_set.node);
    let operations = document
        .operations
        .iter()
        .map(|(_, operation)| &operation.node.selection_set.node);
    let mut total = 0u64;
    for set in operations.chain(fragments) {
        total = total.saturating_add(walk.walk(set, 0)?.0);
        if total > MAX_EXPANDED_SELECTIONS {
            return Err("Query is too complex.");
        }
    }
    Ok(())
}

fn input_nesting_allowed(value: &async_graphql::Value, containers: u32, objects: u32) -> bool {
    use async_graphql::Value::{List, Object};
    match value {
        List(items) => {
            containers > 0
                && items
                    .iter()
                    .all(|item| input_nesting_allowed(item, containers - 1, objects))
        }
        Object(fields) => {
            containers > 0
                && objects > 0
                && fields
                    .values()
                    .all(|value| input_nesting_allowed(value, containers - 1, objects - 1))
        }
        _ => true,
    }
}

async fn graphql(
    State(api): State<Api>,
    headers: HeaderMap,
    request: Result<Json<Request>, JsonRejection>,
) -> Response {
    let request_id = api.world.next_id("lin_req");
    let latency = api.world.chaos_latency_ms("linear");
    if latency != 0 {
        tokio::time::sleep(std::time::Duration::from_millis(latency)).await;
    }
    let record = |status: StatusCode, fault: Option<&str>| {
        let _ = api.world.record_request(
            "linear",
            "POST",
            "/graphql",
            status.as_u16(),
            &request_id,
            false,
            fault,
        );
    };
    if !authorized(&headers) {
        record(StatusCode::UNAUTHORIZED, None);
        return error_response(
            StatusCode::UNAUTHORIZED,
            "UNAUTHENTICATED",
            "Authentication required",
        );
    }
    if api.world.should_rate_limit("linear") {
        record(StatusCode::TOO_MANY_REQUESTS, Some("rate_limit"));
        return error_response(
            StatusCode::TOO_MANY_REQUESTS,
            "RATE_LIMITED",
            "Rate limit exceeded",
        );
    }
    let Json(request) = match request {
        Ok(request) => request,
        Err(error) => {
            record(error.status(), None);
            return error_response(
                error.status(),
                "BAD_REQUEST",
                "Invalid GraphQL request body",
            );
        }
    };
    let input_too_deep = match document_nesting(&request.query) {
        Err(NestingError::Document) => {
            record(StatusCode::OK, None);
            return error_response(
                StatusCode::OK,
                "GRAPHQL_VALIDATION_FAILED",
                "GraphQL document nesting is too deep",
            );
        }
        Err(NestingError::Input) => true,
        Ok(()) => !request
            .variables
            .values()
            .all(|value| input_nesting_allowed(value, MAX_INPUT_NESTING, MAX_INPUT_OBJECTS)),
    };
    if input_too_deep {
        record(StatusCode::OK, None);
        return error_response(
            StatusCode::OK,
            "BAD_USER_INPUT",
            "GraphQL input nesting is too deep",
        );
    }
    // Runs after `document_nesting`, which bounds selection-set recursion.
    if let Err(message) = expanded_selections_allowed(&request.query) {
        record(StatusCode::OK, None);
        return error_response(StatusCode::OK, "GRAPHQL_VALIDATION_FAILED", message);
    }
    let handle = tokio::runtime::Handle::current();
    let world = api.world.clone();
    let schema = api.schema.clone();
    let mut result = match tokio::task::spawn_blocking(move || {
        let _op = world.lock_op();
        handle.block_on(schema.execute(request))
    })
    .await
    {
        Ok(result) => result,
        Err(_) => {
            record(StatusCode::INTERNAL_SERVER_ERROR, None);
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "INTERNAL_SERVER_ERROR",
                "GraphQL execution failed",
            );
        }
    };
    for error in &mut result.errors {
        let extensions = error.extensions.get_or_insert_with(Default::default);
        match extensions.get("code") {
            Some(async_graphql::Value::String(code)) if code == mutation::POST_COMMIT_ERROR => {
                record(StatusCode::BAD_GATEWAY, Some("fail_after_commit"));
                return error_response(
                    StatusCode::BAD_GATEWAY,
                    mutation::POST_COMMIT_ERROR,
                    mutation::BAD_GATEWAY_MESSAGE,
                );
            }
            None => extensions.set("code", "GRAPHQL_VALIDATION_FAILED"),
            _ => {}
        }
    }
    record(StatusCode::OK, None);
    (StatusCode::OK, Json(result)).into_response()
}
