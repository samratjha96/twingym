mod common;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use twingym_proxy::Proxy;

fn client(proxy: &Proxy) -> reqwest::Client {
    reqwest::Client::builder()
        .proxy(reqwest::Proxy::all(format!("http://{}", proxy.addr())).unwrap())
        .tls_built_in_root_certs(false)
        .add_root_certificate(reqwest::Certificate::from_pem(proxy.ca_pem().as_bytes()).unwrap())
        .build()
        .unwrap()
}

#[tokio::test]
async fn forwards_simulated_https_host_to_twin_with_original_request() {
    let twin = common::start_echo_twin().await;
    let proxy = Proxy::start(&twin, &common::hosts()).await.unwrap();
    let client = client(&proxy);

    for host in common::hosts() {
        let resp = client
            .post(format!("https://{host}/v1/customers?limit=3&email=a%40b.c"))
            .header("x-test", "kept")
            .header("authorization", "Bearer sk_test_123")
            .body("name=Ada")
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let echo: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(echo["method"], "POST");
        assert_eq!(echo["host"], host.as_str());
        assert_eq!(echo["path"], "/v1/customers");
        assert_eq!(echo["query"], "limit=3&email=a%40b.c");
        assert_eq!(echo["x_test"], "kept");
        assert_eq!(echo["authorization"], "Bearer sk_test_123");
        assert_eq!(echo["body"], "name=Ada");
    }
}

#[tokio::test]
async fn keeps_connection_alive_across_requests() {
    let twin = common::start_echo_twin().await;
    let proxy = Proxy::start(&twin, &common::hosts()).await.unwrap();
    let client = client(&proxy);
    for i in 0..3 {
        let echo: serde_json::Value = client
            .get(format!("https://api.github.com/repos/o/r/issues/{i}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(echo["path"], format!("/repos/o/r/issues/{i}"));
    }
}

#[tokio::test]
async fn forwards_plain_http_proxy_requests_for_simulated_hosts() {
    let twin = common::start_echo_twin().await;
    let proxy = Proxy::start(&twin, &common::hosts()).await.unwrap();
    let echo: serde_json::Value = client(&proxy)
        .get("http://api.linear.app/graphql?x=1")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(echo["host"], "api.linear.app");
    assert_eq!(echo["query"], "x=1");
}

async fn raw_connect(proxy: &Proxy, target: &str) -> String {
    let mut stream = tokio::net::TcpStream::connect(proxy.addr()).await.unwrap();
    stream
        .write_all(format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let mut buf = vec![0; 1024];
    let n = stream.read(&mut buf).await.unwrap();
    String::from_utf8_lossy(&buf[..n]).into_owned()
}

#[tokio::test]
async fn refuses_non_simulated_hosts_with_502() {
    let twin = common::start_echo_twin().await;
    let proxy = Proxy::start(&twin, &common::hosts()).await.unwrap();

    for target in [
        "example.com:443",
        "api.openai.com:443",
        "api.stripe.com:8443",
    ] {
        let reply = raw_connect(&proxy, target).await;
        assert!(reply.starts_with("HTTP/1.1 502"), "{target}: {reply}");
    }
    assert!(
        raw_connect(&proxy, "api.stripe.com:443")
            .await
            .starts_with("HTTP/1.1 200")
    );

    let client = client(&proxy);
    assert!(client.get("https://example.com/").send().await.is_err());
    let resp = client.get("http://example.com/").send().await.unwrap();
    assert_eq!(resp.status(), 502);
}

#[tokio::test]
async fn twin_down_returns_502() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let dead = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let proxy = Proxy::start(&dead, &common::hosts()).await.unwrap();
    let resp = client(&proxy)
        .get("https://api.stripe.com/v1/health")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 502);
}

async fn status_with_host(proxy: &Proxy, url: &str, host: &str) -> (u16, serde_json::Value) {
    let resp = client(proxy)
        .get(url)
        .header("host", host)
        .send()
        .await
        .unwrap();
    let status = resp.status().as_u16();
    let text = resp.text().await.unwrap();
    (
        status,
        serde_json::from_str(&text).unwrap_or(serde_json::Value::String(text)),
    )
}

#[tokio::test]
async fn rejects_host_header_that_contradicts_the_tunnel_or_proxy_target() {
    let twin = common::start_echo_twin().await;
    let proxy = Proxy::start(&twin, &common::hosts()).await.unwrap();

    for url in [
        "https://api.stripe.com/_twin/health",
        "http://api.stripe.com/_twin/health",
    ] {
        for bad in [
            "unknown.invalid",
            "api.github.com",
            "api.stripe.com:8443",
            "api.stripe.com.evil",
        ] {
            let (status, body) = status_with_host(&proxy, url, bad).await;
            assert_eq!(status, 502, "{url} with Host {bad}: {body}");
        }
    }

    // Case and the scheme's default port are normalized; the original value is preserved.
    let (status, echo) =
        status_with_host(&proxy, "https://api.stripe.com/v1/x", "API.Stripe.com:443").await;
    assert_eq!(status, 200);
    assert_eq!(echo["host"], "API.Stripe.com:443");
    let (status, echo) =
        status_with_host(&proxy, "http://api.stripe.com/v1/x", "api.stripe.com:80").await;
    assert_eq!(status, 200);
    assert_eq!(echo["host"], "api.stripe.com:80");
    let (status, _) =
        status_with_host(&proxy, "https://api.stripe.com/v1/x", "api.stripe.com").await;
    assert_eq!(status, 200);
}

#[tokio::test]
async fn refuses_plain_http_on_non_default_port() {
    let twin = common::start_echo_twin().await;
    let proxy = Proxy::start(&twin, &common::hosts()).await.unwrap();
    let resp = client(&proxy)
        .get("http://api.stripe.com:8080/v1/x")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 502);
}
