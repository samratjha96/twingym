mod common;

fn scratch() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

#[tokio::test]
async fn run_exec_rejects_empty_command() {
    assert!(
        twingym_proxy::run_exec("http://127.0.0.1:1", &common::hosts(), &[])
            .await
            .is_err()
    );
}

#[tokio::test]
async fn curl_verifies_tls_through_run_exec() {
    if std::process::Command::new("curl")
        .arg("--version")
        .output()
        .is_err()
    {
        eprintln!("curl not installed; skipping");
        return;
    }
    let twin = common::start_echo_twin().await;
    let dir = scratch();
    let out = dir.path().join("body.json");
    let ok = twingym_proxy::run_exec(
        &twin,
        &common::hosts(),
        &[
            "curl",
            "-sf",
            "-o",
            out.to_str().unwrap(),
            "https://api.stripe.com/v1/health?x=1",
        ]
        .map(String::from),
    )
    .await
    .unwrap();
    assert_eq!(ok, 0);
    let echo: serde_json::Value = serde_json::from_slice(&std::fs::read(&out).unwrap()).unwrap();
    assert_eq!(echo["host"], "api.stripe.com");
    assert_eq!(echo["path"], "/v1/health");

    let refused = twingym_proxy::run_exec(
        &twin,
        &common::hosts(),
        &["curl", "-sf", "https://example.com/"].map(String::from),
    )
    .await
    .unwrap();
    assert_ne!(refused, 0, "non-simulated host must not be reachable");
}

/// Node ignores proxy variables unless NODE_USE_ENV_PROXY=1. Direct DNS for anything but
/// loopback is blocked, so a request only succeeds if it went through the proxy.
const NODE_PROBE: &str = r#"
const dns = require('node:dns');
const https = require('node:https');
const realLookup = dns.lookup;
dns.lookup = function (host, opts, cb) {
  if (typeof opts === 'function') cb = opts;
  if (['localhost', '127.0.0.1', '::1'].includes(host)) return realLookup.apply(this, arguments);
  process.nextTick(() => cb(new Error('BLOCKED direct DNS ' + host)));
};
(async () => {
  const res = await fetch('https://api.stripe.com/v1/health?via=fetch');
  const body = await res.json();
  if (res.status !== 200 || body.host !== 'api.stripe.com') throw new Error('fetch ' + JSON.stringify(body));
  await new Promise((resolve, reject) => {
    https.get('https://api.github.com/health?via=https', (r) => {
      let data = '';
      r.on('data', (c) => (data += c));
      r.on('end', () => {
        const echo = JSON.parse(data);
        if (r.statusCode === 200 && echo.host === 'api.github.com') resolve(); else reject(new Error(data));
      });
    }).on('error', reject);
  });
  console.log('node ok');
})().catch((e) => { console.error(String(e && e.cause || e)); process.exit(3); });
"#;

#[tokio::test]
async fn node_fetch_and_https_go_through_proxy() {
    if std::process::Command::new("node")
        .arg("--version")
        .output()
        .is_err()
    {
        eprintln!("node not installed; skipping");
        return;
    }
    let twin = common::start_echo_twin().await;
    let dir = scratch();
    let probe = dir.path().join("probe.cjs");
    std::fs::write(&probe, NODE_PROBE).unwrap();
    let code = twingym_proxy::run_exec(
        &twin,
        &common::hosts(),
        &["node".to_string(), probe.to_str().unwrap().to_string()],
    )
    .await
    .unwrap();
    assert_eq!(
        code, 0,
        "node requests must succeed via the proxy without direct DNS"
    );
}
