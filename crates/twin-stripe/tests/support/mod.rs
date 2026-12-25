use reqwest::{Client, RequestBuilder, Response, StatusCode, redirect::Policy};
use serde_json::Value;
use std::{sync::Arc, time::Duration};
use tokio::{net::TcpListener, task::JoinHandle};
use twin_stripe::StripeTwin;
use twingym_core::{Twin, World, build_app};

pub struct Server {
    pub base: String,
    pub world: Arc<World>,
    task: JoinHandle<()>,
}

impl Server {
    pub async fn start(port: u16) -> Self {
        let twins: Vec<Arc<dyn Twin>> = vec![Arc::new(StripeTwin)];
        let world = Arc::new(World::new(&twins).expect("create isolated Stripe world"));
        let app = build_app(world.clone(), twins, None);
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port))
            .await
            .unwrap_or_else(|error| panic!("bind Stripe proof port {port}: {error}"));
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            base: format!("http://127.0.0.1:{port}"),
            world,
            task,
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub struct Api {
    client: Client,
    base: String,
    key: String,
}

impl Api {
    pub fn new(base: &str, key: &str) -> Self {
        Self {
            client: Client::builder()
                .no_proxy()
                .redirect(Policy::none())
                .timeout(Duration::from_secs(10))
                .build()
                .expect("build HTTP client"),
            base: base.to_string(),
            key: key.to_string(),
        }
    }

    pub fn request(&self, method: &str, path: &str) -> RequestBuilder {
        self.client
            .request(method.parse().unwrap(), format!("{}{path}", self.base))
    }

    pub fn stripe(&self, method: &str, path: &str) -> RequestBuilder {
        self.request(method, path).bearer_auth(&self.key)
    }

    pub fn form(&self, path: &str, form: &[(&str, &str)]) -> RequestBuilder {
        self.stripe("POST", path).form(form)
    }
}

pub async fn send(request: RequestBuilder) -> Response {
    request.send().await.expect("HTTP request failed")
}

pub async fn json_response(response: Response, expected: StatusCode) -> Value {
    let status = response.status();
    let body: Value = response.json().await.expect("expected JSON response");
    assert_eq!(status, expected, "unexpected Stripe response: {body}");
    body
}

pub fn id(body: &Value) -> &str {
    body["id"].as_str().expect("Stripe object id")
}
