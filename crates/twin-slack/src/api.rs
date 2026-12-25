use crate::{
    BOT_ID, BOT_USER, CHANNELS, CHAOS_OPERATIONS, SERVICE, TEAM_ID, USERS, VIEWS, channel_data,
    conversations, files, messages,
};
use axum::{
    Form, Json, Router,
    body::Bytes,
    extract::{FromRequest, OriginalUri, Path, Query, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::{Map, Value, json};
use std::{collections::HashMap, sync::Arc, time::Duration};
use twingym_core::{CoreError, World};

pub(crate) type Result<T> = std::result::Result<T, ApiError>;

#[derive(Debug)]
pub(crate) enum ApiError {
    Slack(&'static str),
    Internal,
}

impl From<CoreError> for ApiError {
    fn from(_: CoreError) -> Self {
        Self::Internal
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        match self {
            Self::Slack(code) => error(StatusCode::OK, code),
            Self::Internal => error(StatusCode::INTERNAL_SERVER_ERROR, "internal_error"),
        }
    }
}

fn error(status: StatusCode, code: &str) -> Response {
    (status, Json(json!({"ok": false, "error": code}))).into_response()
}

#[derive(Clone, Copy)]
struct Fault(&'static str);

pub(crate) fn router(world: Arc<World>) -> Router {
    Router::new()
        .route("/api/{method}", get(endpoint).post(endpoint))
        .route("/upload/{id}", post(files::receive))
        .layer(middleware::from_fn_with_state(world.clone(), protocol))
        .with_state(world)
}

async fn protocol(State(world): State<Arc<World>>, req: Request, next: Next) -> Response {
    let method = req.method().clone();
    let path = req
        .extensions()
        .get::<OriginalUri>()
        .map(|uri| &uri.0)
        .unwrap_or_else(|| req.uri())
        .path()
        .to_owned();
    let latency = world.chaos_latency_ms(SERVICE);
    if latency != 0 {
        tokio::time::sleep(Duration::from_millis(latency)).await;
    }
    let mut response = next.run(req).await;
    let request_id = world.next_id("slack_req");
    let _ = world.record_request(
        SERVICE,
        method.as_str(),
        &path,
        response.status().as_u16(),
        &request_id,
        false,
        response.extensions().get::<Fault>().map(|fault| fault.0),
    );
    response.headers_mut().insert(
        "x-slack-req-id",
        HeaderValue::from_str(&request_id).unwrap(),
    );
    response
}

async fn endpoint(
    State(world): State<Arc<World>>,
    Path(method): Path<String>,
    req: Request,
) -> Result<Response> {
    let verb = req.method().clone();
    if !matches!(verb, Method::GET | Method::POST) {
        return Ok(error(
            StatusCode::METHOD_NOT_ALLOWED,
            "method_not_supported",
        ));
    }
    let bearer = extract_bearer(req.headers());
    let upload_origin =
        (method == "files.getUploadURLExternal").then(|| files::upload_origin(&req));
    let params = Params::extract(req).await?;
    let token = bearer
        .or_else(|| {
            params
                .string("token")
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(str::to_owned)
        })
        .ok_or(ApiError::Slack("not_authed"))?;

    let _op = world.lock_op();
    if world.should_rate_limit(SERVICE) {
        let mut response = error(StatusCode::TOO_MANY_REQUESTS, "ratelimited");
        response
            .headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
        response.extensions_mut().insert(Fault("rate_limit"));
        return Ok(response);
    }
    let caller = resolve_caller(&world, &token)?;
    let result = match upload_origin {
        Some(origin) => files::get_upload_url(&world, &params, &caller, &origin?)?,
        None => call(&world, &method, &params, &caller)?,
    };
    if verb == Method::POST {
        let operation = format!("POST /api/{method}");
        if CHAOS_OPERATIONS.contains(&operation.as_str())
            && world.should_fail_after_commit(SERVICE, &operation)
        {
            let mut response = error(StatusCode::INTERNAL_SERVER_ERROR, "internal_error");
            response.extensions_mut().insert(Fault("fail_after_commit"));
            return Ok(response);
        }
    }
    Ok(Json(result).into_response())
}

fn extract_bearer(headers: &HeaderMap) -> Option<String> {
    let mut parts = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .split_ascii_whitespace();
    let scheme = parts.next()?;
    let token = parts.next()?;
    if scheme.eq_ignore_ascii_case("Bearer") && parts.next().is_none() && !token.is_empty() {
        Some(token.to_owned())
    } else {
        None
    }
}

fn resolve_caller(world: &World, token: &str) -> Result<String> {
    let Some(suffix) = token.strip_prefix("xoxp-") else {
        return Ok(BOT_USER.to_string());
    };
    let users = world.list(USERS)?;
    if !suffix.is_empty()
        && let Some(found) = users.iter().find(|u| {
            u["id"].as_str() == Some(suffix)
                || u["name"]
                    .as_str()
                    .is_some_and(|n| n.eq_ignore_ascii_case(suffix))
        })
        && let Some(id) = found["id"].as_str()
    {
        return Ok(id.to_string());
    }
    if let Some(human) = users
        .iter()
        .find(|u| u["is_bot"] != true && u["id"].as_str() != Some(BOT_USER))
        && let Some(id) = human["id"].as_str()
    {
        return Ok(id.to_string());
    }
    Ok("U_HUMAN".to_string())
}

pub(crate) struct Params(Map<String, Value>);

impl Params {
    async fn extract(mut req: Request) -> Result<Self> {
        type Strings = HashMap<String, String>;
        let invalid = |_| ApiError::Slack("invalid_arguments");
        let query = Query::<Strings>::try_from_uri(req.uri())
            .map_err(invalid)?
            .0;
        let mut params: Map<_, _> = query
            .into_iter()
            .map(|(k, v)| (k, Value::String(v)))
            .collect();
        let content_type = req
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .split(';')
            .next()
            .unwrap_or_default()
            .trim();
        if content_type.eq_ignore_ascii_case("application/x-www-form-urlencoded") {
            // Axum's Form reads the URI for GET requests; we already parsed the URI.
            *req.method_mut() = Method::POST;
            let Form(body) = Form::<Strings>::from_request(req, &())
                .await
                .map_err(|_| ApiError::Slack("invalid_form_data"))?;
            params.extend(body.into_iter().map(|(k, v)| (k, Value::String(v))));
        } else {
            let body = Bytes::from_request(req, &())
                .await
                .map_err(|_| ApiError::Slack("invalid_post_type"))?;
            if !body.is_empty() {
                let body = serde_json::from_slice::<Map<String, Value>>(&body)
                    .map_err(|_| ApiError::Slack("invalid_json"))?;
                params.extend(body);
            }
        }
        Ok(Self(params))
    }

    pub(crate) fn get(&self, name: &str) -> Option<&Value> {
        self.0.get(name)
    }

    pub(crate) fn string(&self, name: &str) -> Option<&str> {
        self.get(name).and_then(Value::as_str)
    }

    pub(crate) fn optional_string(&self, name: &str) -> Result<Option<&str>> {
        self.get(name)
            .map(|value| value.as_str().ok_or(ApiError::Slack("invalid_arguments")))
            .transpose()
    }

    pub(crate) fn required(&self, name: &str) -> Result<&str> {
        self.optional_string(name)?
            .filter(|v| !v.is_empty())
            .ok_or(ApiError::Slack("invalid_arguments"))
    }

    pub(crate) fn json(&self, name: &str, error: &'static str) -> Result<Value> {
        match self.get(name) {
            Some(Value::String(encoded)) => {
                serde_json::from_str(encoded).map_err(|_| ApiError::Slack(error))
            }
            Some(value) => Ok(value.clone()),
            None => Err(ApiError::Slack(error)),
        }
    }

    pub(crate) fn flag(&self, name: &str) -> bool {
        matches!(self.get(name), Some(Value::Bool(true))) || self.string(name) == Some("true")
    }

    pub(crate) fn page(&self, items: &mut Vec<Value>, key: &str) -> Result<String> {
        let limit = match self.get("limit") {
            None => 100,
            Some(value) => value
                .as_u64()
                .or_else(|| value.as_str()?.parse().ok())
                .filter(|n| *n > 0)
                .ok_or(ApiError::Slack("invalid_limit"))?
                .min(999) as usize,
        };
        if let Some(cursor) = self
            .optional_string("cursor")?
            .filter(|cursor| !cursor.is_empty())
        {
            let marker = cursor
                .strip_prefix("cursor_")
                .ok_or(ApiError::Slack("invalid_cursor"))?;
            let position = items
                .iter()
                .position(|item| item[key] == marker)
                .ok_or(ApiError::Slack("invalid_cursor"))?;
            items.drain(..=position);
        }
        let cursor = if items.len() > limit {
            let marker = items[limit - 1][key].as_str().unwrap();
            format!("cursor_{marker}")
        } else {
            String::new()
        };
        items.truncate(limit);
        Ok(cursor)
    }
}

fn call(world: &World, method: &str, params: &Params, caller: &str) -> Result<Value> {
    match method {
        "auth.test" => {
            if caller == BOT_USER {
                Ok(json!({
                    "ok": true, "url": "https://twingym.slack.com/", "team": "TwinGym", "user": "twingym-bot",
                    "team_id": TEAM_ID, "user_id": BOT_USER, "bot_id": BOT_ID
                }))
            } else {
                let user_name = world
                    .get(USERS, caller)?
                    .and_then(|u| u["name"].as_str().map(str::to_owned))
                    .unwrap_or_else(|| caller.to_lowercase());
                Ok(json!({
                    "ok": true, "url": "https://twingym.slack.com/", "team": "TwinGym", "user": user_name,
                    "team_id": TEAM_ID, "user_id": caller
                }))
            }
        }
        "users.list" => {
            let mut users = world.list(USERS)?;
            let cursor = params.page(&mut users, "id")?;
            Ok(json!({"ok": true, "members": users, "response_metadata": {"next_cursor": cursor}}))
        }
        "users.info" => {
            let user = world
                .get(USERS, params.required("user")?)?
                .ok_or(ApiError::Slack("user_not_found"))?;
            Ok(json!({"ok": true, "user": user}))
        }
        "users.lookupByEmail" => {
            let email = params.required("email")?;
            let user = world
                .list(USERS)?
                .into_iter()
                .find(|user| {
                    user["deleted"] != true
                        && user["profile"]["email"]
                            .as_str()
                            .is_some_and(|value| value.eq_ignore_ascii_case(email))
                })
                .ok_or(ApiError::Slack("users_not_found"))?;
            Ok(json!({"ok": true, "user": user}))
        }
        "conversations.list" => conversations::list(world, params, caller),
        "conversations.info" => {
            let channel = find_channel(world, params.required("channel")?)?;
            Ok(json!({"ok": true, "channel": channel}))
        }
        "conversations.create" => create_channel(world, params, caller),
        "conversations.invite" => conversations::invite(world, params),
        "conversations.setTopic" => conversations::set_description(world, params, caller, "topic"),
        "conversations.setPurpose" => {
            conversations::set_description(world, params, caller, "purpose")
        }
        "conversations.open" => conversations::open(world, params, caller),
        "conversations.history" => messages::history(world, params, false),
        "conversations.replies" => messages::history(world, params, true),
        "chat.postMessage" => messages::post(world, params, caller),
        "chat.postEphemeral" => messages::post_ephemeral(world, params),
        "chat.update" => messages::update(world, params, caller),
        "chat.delete" => messages::delete(world, params, caller),
        "chat.getPermalink" => messages::permalink(world, params),
        "reactions.add" => messages::add_reaction(world, params, caller),
        "reactions.remove" => messages::remove_reaction(world, params, caller),
        "reactions.get" => messages::get_reactions(world, params),
        "files.completeUploadExternal" => files::complete(world, params, caller),
        "files.info" => files::info(world, params),
        "views.open" => open_view(world, params, caller),
        _ => Err(ApiError::Slack("unknown_method")),
    }
}

pub(crate) fn find_channel(world: &World, value: &str) -> Result<Value> {
    if let Some(channel) = world.get(CHANNELS, value)? {
        return Ok(channel);
    }
    let name = value.strip_prefix('#').unwrap_or(value);
    world
        .list(CHANNELS)?
        .into_iter()
        .find(|channel| channel["name"] == name)
        .ok_or(ApiError::Slack("channel_not_found"))
}

fn create_channel(world: &World, params: &Params, caller: &str) -> Result<Value> {
    let name = params.required("name")?;
    if name.len() > 80
        || !name
            .bytes()
            .all(|ch| matches!(ch, b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_'))
    {
        return Err(ApiError::Slack("invalid_name"));
    }
    if world
        .list(CHANNELS)?
        .iter()
        .any(|channel| channel["name"] == name)
    {
        return Err(ApiError::Slack("name_taken"));
    }
    let id = world.next_id("C");
    let channel = channel_data(&id, name, params.flag("is_private"), caller, world.now());
    world.put(CHANNELS, &id, &channel)?;
    Ok(json!({"ok": true, "channel": channel}))
}

fn open_view(world: &World, params: &Params, caller: &str) -> Result<Value> {
    let trigger = params.required("trigger_id")?;
    let mut view = params.json("view", "invalid_view")?;
    if view["type"] != "modal" {
        return Err(ApiError::Slack("invalid_view"));
    }
    let id = world.next_id("V");
    view["id"] = json!(id);
    view["team_id"] = json!(TEAM_ID);
    view["root_view_id"] = json!(id);
    world.put(
        VIEWS,
        &id,
        &json!({"id": id, "trigger_id": trigger, "user": caller, "view": view}),
    )?;
    Ok(json!({"ok": true, "view": view}))
}
