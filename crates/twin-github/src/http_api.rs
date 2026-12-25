use crate::{branches, checks, contents, issues, model::*, pulls};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{FromRequest, OriginalUri, Path, Request, State, rejection::PathRejection},
    http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header, uri::Authority},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Arc};
use twingym_core::{CoreError, World};

const DOCS: &str = "https://docs.github.com/rest";
const API_VERSION: &str = "2022-11-28";
pub const CREATE_ISSUE: &str = "POST /repos/{owner}/{repo}/issues";
pub const CREATE_COMMENT: &str = "POST /repos/{owner}/{repo}/issues/{number}/comments";
pub const CREATE_PULL: &str = "POST /repos/{owner}/{repo}/pulls";
pub const MERGE_PULL: &str = "PUT /repos/{owner}/{repo}/pulls/{number}/merge";
pub type Result<T> = std::result::Result<T, ApiError>;

#[derive(Debug)]
pub struct ApiError {
    status: StatusCode,
    message: String,
    documentation_url: &'static str,
    errors: Option<Value>,
}

impl ApiError {
    pub fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
            documentation_url: DOCS,
            errors: None,
        }
    }

    pub fn invalid(field: &str, message: impl Into<String>) -> Self {
        let mut e = Self::new(StatusCode::UNPROCESSABLE_ENTITY, "Validation Failed");
        e.errors = Some(json!([{ "field": field, "code": "invalid", "message": message.into() }]));
        e
    }

    pub fn not_found() -> Self {
        Self::new(StatusCode::NOT_FOUND, "Not Found")
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut v = json!({ "message": self.message, "documentation_url": self.documentation_url, "status": self.status.as_u16().to_string() });
        if let Some(errors) = self.errors {
            v["errors"] = errors;
        }
        (self.status, Json(v)).into_response()
    }
}

impl From<CoreError> for ApiError {
    fn from(_: CoreError) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error")
    }
}

pub fn router(world: Arc<World>) -> Router {
    use axum::routing::post;
    Router::new()
        .route(
            "/health",
            get(|| async { Json(json!({"service": "github"})) }),
        )
        .route("/user", get(|| async { Json(user_profile()) }))
        .route(
            "/user/repos",
            post(endpoint(None, |cx| {
                Ok(created(create_repo(cx.world, &cx.body)?))
            })),
        )
        .route("/search/issues", get(endpoint(None, issues::search)))
        .route(
            "/repos/{owner}/{repo}",
            get(endpoint(None, issues::get_repo)),
        )
        .route(
            "/repos/{owner}/{repo}/branches",
            get(endpoint(None, branches::list)),
        )
        .route(
            "/repos/{owner}/{repo}/branches/{*branch}",
            get(endpoint(None, branches::get_branch)),
        )
        .route(
            "/repos/{owner}/{repo}/git/refs",
            post(endpoint(None, branches::create_ref)),
        )
        .route(
            "/repos/{owner}/{repo}/git/ref/{*ref}",
            get(endpoint(None, branches::get_ref)),
        )
        .route(
            "/repos/{owner}/{repo}/git/refs/{*ref}",
            axum::routing::delete(endpoint(None, branches::delete_ref)),
        )
        .route(
            "/repos/{owner}/{repo}/contents/{*path}",
            get(endpoint(None, contents::get_file)).put(endpoint(None, contents::put_file)),
        )
        .route(
            "/repos/{owner}/{repo}/issues",
            get(endpoint(None, issues::list)).post(endpoint(Some(CREATE_ISSUE), issues::create)),
        )
        .route(
            "/repos/{owner}/{repo}/issues/{number}",
            get(endpoint(None, issues::get_issue)).patch(endpoint(None, issues::update)),
        )
        .route(
            "/repos/{owner}/{repo}/issues/{number}/labels",
            get(endpoint(None, issues::issue_labels))
                .post(endpoint(None, issues::add_issue_labels))
                .delete(endpoint(None, issues::clear_issue_labels)),
        )
        .route(
            "/repos/{owner}/{repo}/issues/{number}/labels/{*name}",
            axum::routing::delete(endpoint(None, issues::remove_issue_label)),
        )
        .route(
            "/repos/{owner}/{repo}/issues/{number}/assignees",
            post(endpoint(None, issues::add_assignees))
                .delete(endpoint(None, issues::remove_assignees)),
        )
        .route(
            "/repos/{owner}/{repo}/issues/{number}/reactions",
            get(endpoint(None, issues::list_reactions)).post(endpoint(None, issues::add_reaction)),
        )
        .route(
            "/repos/{owner}/{repo}/issues/{number}/comments",
            get(endpoint(None, issues::list_comments))
                .post(endpoint(Some(CREATE_COMMENT), issues::create_comment)),
        )
        .route(
            "/repos/{owner}/{repo}/issues/comments/{id}",
            axum::routing::patch(endpoint(None, issues::update_comment))
                .delete(endpoint(None, issues::delete_comment)),
        )
        .route(
            "/repos/{owner}/{repo}/labels",
            get(endpoint(None, issues::list_labels)).post(endpoint(None, issues::create_label)),
        )
        .route(
            "/repos/{owner}/{repo}/pulls",
            get(endpoint(None, pulls::list)).post(endpoint(Some(CREATE_PULL), pulls::create)),
        )
        .route(
            "/repos/{owner}/{repo}/pulls/{number}",
            get(endpoint(None, pulls::get_pull)).patch(endpoint(None, pulls::update)),
        )
        .route(
            "/repos/{owner}/{repo}/pulls/{number}/files",
            get(endpoint(None, pulls::files)),
        )
        .route(
            "/repos/{owner}/{repo}/pulls/{number}/merge",
            get(endpoint(None, pulls::merge_status)).put(endpoint(Some(MERGE_PULL), pulls::merge)),
        )
        .route(
            "/repos/{owner}/{repo}/pulls/{number}/reviews",
            get(endpoint(None, pulls::list_reviews)).post(endpoint(None, pulls::create_review)),
        )
        .route(
            "/repos/{owner}/{repo}/pulls/{number}/reviews/{id}/comments",
            get(endpoint(None, pulls::review_comments)),
        )
        .route(
            "/repos/{owner}/{repo}/check-runs",
            post(endpoint(None, checks::create)),
        )
        .route(
            "/repos/{owner}/{repo}/check-runs/{id}",
            axum::routing::patch(endpoint(None, checks::update)),
        )
        .route(
            "/repos/{owner}/{repo}/commits/{reference}/check-runs",
            get(endpoint(None, checks::list)),
        )
        .fallback(|| async { ApiError::not_found() })
        .method_not_allowed_fallback(|| async {
            ApiError::new(StatusCode::METHOD_NOT_ALLOWED, "Method Not Allowed")
        })
        .layer(middleware::from_fn_with_state(world.clone(), protocol))
        .with_state(world)
}

#[derive(Clone, Copy)]
struct FaultTag(&'static str);

async fn protocol(State(world): State<Arc<World>>, req: Request, next: Next) -> Response {
    let method = req.method().as_str().to_string();
    let path = req
        .extensions()
        .get::<OriginalUri>()
        .map(|uri| uri.0.path().to_string())
        .unwrap_or_else(|| req.uri().path().to_string());
    let request_id = world.next_id("gh_req");
    let latency = world.chaos_latency_ms("github");
    if latency != 0 {
        tokio::time::sleep(std::time::Duration::from_millis(latency)).await;
    }
    let auth = authenticated(req.headers());
    let limit = if auth { "5000" } else { "60" };
    let read = matches!(*req.method(), Method::GET | Method::HEAD);
    let denied = (!read || req.uri().path() == "/user") && !auth;
    let limited = !denied && world.should_rate_limit("github");
    let mut response = if denied {
        ApiError::new(StatusCode::UNAUTHORIZED, "Requires authentication").into_response()
    } else if limited {
        ApiError::new(StatusCode::FORBIDDEN, "API rate limit exceeded").into_response()
    } else {
        next.run(req).await
    };
    let fault = if limited {
        Some("rate_limit")
    } else {
        response.extensions().get::<FaultTag>().map(|t| t.0)
    };
    let _ = world.record_request(
        "github",
        &method,
        &path,
        response.status().as_u16(),
        &request_id,
        false,
        fault,
    );
    let headers = response.headers_mut();
    headers.insert(
        "x-github-api-version",
        HeaderValue::from_static(API_VERSION),
    );
    headers.insert(
        "x-github-api-version-selected",
        HeaderValue::from_static(API_VERSION),
    );
    headers.insert("x-ratelimit-limit", HeaderValue::from_static(limit));
    headers.insert(
        "x-ratelimit-remaining",
        HeaderValue::from_static(if limited { "0" } else { limit }),
    );
    response
}

fn authenticated(headers: &HeaderMap) -> bool {
    let Some(value) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    let mut words = value.split_ascii_whitespace();
    words.next().is_some_and(|scheme| {
        scheme.eq_ignore_ascii_case("bearer") || scheme.eq_ignore_ascii_case("token")
    }) && words.next().is_some()
        && words.next().is_none()
}

type Endpoint = fn(&Context<'_>) -> Result<Response>;
type PathResult = std::result::Result<Path<HashMap<String, String>>, PathRejection>;
type EndpointFuture = std::pin::Pin<Box<dyn Future<Output = Result<Response>> + Send>>;

fn endpoint(
    operation: Option<&'static str>,
    handler: Endpoint,
) -> impl Fn(State<Arc<World>>, PathResult, Request) -> EndpointFuture + Clone {
    move |State(world), path, req| {
        Box::pin(async move {
            let Path(params) = path
                .map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "Invalid path parameters"))?;
            let uri = req
                .extensions()
                .get::<OriginalUri>()
                .map(|uri| uri.0.clone())
                .unwrap_or_else(|| req.uri().clone());
            let authority = uri.authority().cloned().or_else(|| {
                req.headers()
                    .get(header::HOST)?
                    .to_str()
                    .ok()?
                    .parse::<Authority>()
                    .ok()
            });
            let write = !matches!(*req.method(), Method::GET | Method::HEAD);
            let optional = matches!(*req.method(), Method::PUT | Method::DELETE);
            let body = if write {
                let bytes = Bytes::from_request(req, &())
                    .await
                    .map_err(|e| ApiError::new(e.status(), "Could not read request body"))?;
                if optional && bytes.is_empty() {
                    json!({})
                } else {
                    let body: Value = serde_json::from_slice(&bytes).map_err(|_| {
                        ApiError::new(StatusCode::BAD_REQUEST, "Problems parsing JSON")
                    })?;
                    if !body.is_object() {
                        return Err(ApiError::new(
                            StatusCode::BAD_REQUEST,
                            "Body must be a JSON object",
                        ));
                    }
                    body
                }
            } else {
                json!({})
            };
            tokio::task::spawn_blocking(move || {
                let _guard = world.lock_op();
                let cx = Context::new(&world, &params, &uri, authority.as_ref(), body)?;
                let response = handler(&cx)?;
                if operation.is_some_and(|key| world.should_fail_after_commit("github", key)) {
                    let mut err =
                        ApiError::new(StatusCode::BAD_GATEWAY, "Bad Gateway").into_response();
                    err.extensions_mut().insert(FaultTag("fail_after_commit"));
                    return Ok(err);
                }
                Ok(response)
            })
            .await
            .map_err(|_| {
                ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error")
            })?
        })
    }
}

pub struct Context<'a> {
    pub world: &'a World,
    params: &'a HashMap<String, String>,
    url: reqwest::Url,
    pub body: Value,
}

impl<'a> Context<'a> {
    fn new(
        world: &'a World,
        params: &'a HashMap<String, String>,
        uri: &Uri,
        authority: Option<&Authority>,
        body: Value,
    ) -> Result<Self> {
        let invalid = || ApiError::new(StatusCode::BAD_REQUEST, "Invalid request URL");
        let authority = authority
            .filter(|a| !a.host().is_empty() && !a.as_str().contains('@'))
            .ok_or_else(invalid)?;
        // The local listener speaks HTTP; host-routed GitHub clients use the
        // GitHub HTTPS origin. An absolute request target provides its own scheme.
        let scheme = uri.scheme_str().unwrap_or_else(|| {
            if authority.host().eq_ignore_ascii_case("api.github.com")
                && !uri.path().starts_with("/github/")
            {
                "https"
            } else {
                "http"
            }
        });
        if !matches!(scheme, "http" | "https") {
            return Err(invalid());
        }
        let url = reqwest::Url::parse(&format!(
            "{scheme}://{authority}{}",
            uri.path_and_query().map_or("/", |part| part.as_str())
        ))
        .map_err(|_| invalid())?;
        Ok(Self {
            world,
            params,
            url,
            body,
        })
    }

    pub fn repo(&self) -> Result<Repo> {
        Repo::get(self.world, self.param("owner")?, self.param("repo")?)
    }

    pub fn emit(&self, repo: &Repo, event: &str, mut payload: Value) -> Result<()> {
        payload["repository"] = repo.data.clone();
        payload["sender"] = user(LOGIN);
        self.world.emit_webhook("github", event, &payload)?;
        Ok(())
    }

    pub fn param(&self, key: &str) -> Result<&str> {
        self.params
            .get(key)
            .map(String::as_str)
            .ok_or_else(ApiError::not_found)
    }

    pub fn number(&self, key: &str) -> Result<u64> {
        self.param(key)?.parse().map_err(|_| ApiError::not_found())
    }

    pub fn query(&self, key: &str) -> Option<String> {
        self.url
            .query_pairs()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.into_owned())
    }

    pub fn state(&self) -> Result<String> {
        let state = self.query("state").unwrap_or_else(|| "open".into());
        if !matches!(state.as_str(), "open" | "closed" | "all") {
            return Err(ApiError::invalid("state", "must be open, closed, or all"));
        }
        Ok(state)
    }

    pub fn page(&self, values: Vec<Value>, envelope: Option<&str>) -> Result<Response> {
        self.paginate(values, |total, items| match envelope {
            Some(key) => json!({ "total_count": total, key: items }),
            None => json!(items),
        })
    }

    pub fn search_page(&self, values: Vec<Value>) -> Result<Response> {
        self.paginate(values, |total, items| {
            json!({ "total_count": total, "incomplete_results": false, "items": items })
        })
    }

    fn paginate(
        &self,
        values: Vec<Value>,
        format: impl FnOnce(usize, Vec<Value>) -> Value,
    ) -> Result<Response> {
        let parse = |key, default| {
            self.query(key).map_or(Ok(default), |v| {
                v.parse::<usize>()
                    .ok()
                    .filter(|&n| n > 0)
                    .ok_or_else(|| ApiError::invalid(key, "must be a positive integer"))
            })
        };
        let page = parse("page", 1)?;
        let per_page = parse("per_page", 30)?.min(100);
        let total = values.len();
        let last = total.div_ceil(per_page);
        let start = (page - 1).saturating_mul(per_page);
        let items: Vec<_> = values.into_iter().skip(start).take(per_page).collect();
        let mut response = ok(format(total, items));
        let mut links = Vec::new();
        let mut add = |n: usize, rel: &str| {
            let mut link = self.url.clone();
            link.query_pairs_mut()
                .clear()
                .extend_pairs(
                    self.url
                        .query_pairs()
                        .filter(|(k, _)| k != "page" && k != "per_page"),
                )
                .append_pair("per_page", &per_page.to_string())
                .append_pair("page", &n.to_string());
            links.push(format!("<{link}>; rel=\"{rel}\""));
        };
        if page > 1 && last > 0 {
            add((page - 1).min(last), "prev");
            add(1, "first");
        }
        if page < last {
            add(page + 1, "next");
            add(last, "last");
        }
        if !links.is_empty() {
            response.headers_mut().insert(
                header::LINK,
                HeaderValue::from_str(&links.join(", ")).map_err(|_| {
                    ApiError::new(StatusCode::BAD_REQUEST, "Invalid pagination URL")
                })?,
            );
        }
        Ok(response)
    }
}

pub fn ok(v: Value) -> Response {
    Json(v).into_response()
}

pub fn created(v: Value) -> Response {
    (StatusCode::CREATED, Json(v)).into_response()
}
