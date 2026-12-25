use axum::Router;
use axum::body::Bytes;
use axum::http::{HeaderMap, Method, Uri};
use serde_json::json;

/// Fake twin server that echoes what it received as JSON.
pub async fn start_echo_twin() -> String {
    async fn echo(
        method: Method,
        uri: Uri,
        headers: HeaderMap,
        body: Bytes,
    ) -> axum::Json<serde_json::Value> {
        let header = |name: &str| {
            headers
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
        };
        axum::Json(json!({
            "method": method.as_str(),
            "host": header("host"),
            "path": uri.path(),
            "query": uri.query(),
            "x_test": header("x-test"),
            "authorization": header("authorization"),
            "body": String::from_utf8_lossy(&body),
        }))
    }
    let app = Router::new().fallback(echo);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

pub fn hosts() -> Vec<String> {
    ["api.stripe.com", "api.github.com", "api.linear.app"]
        .map(String::from)
        .to_vec()
}
