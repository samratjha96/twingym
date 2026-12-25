//! Own test binary: the only test that mutates the process environment.
mod common;

use std::path::PathBuf;

#[tokio::test]
async fn run_exec_configures_child_env_returns_exit_code_and_cleans_up() {
    // SAFETY: the only test in this binary that touches the environment, before spawning.
    unsafe {
        std::env::set_var("NO_PROXY", "api.stripe.com");
        std::env::set_var("NODE_USE_ENV_PROXY", "0");
        std::env::set_var("TWINGYM_ADMIN_TOKEN", "do-not-leak-to-child");
    }
    let twin = common::start_echo_twin().await;
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("env.txt");
    let script = format!(
        "test -s \"$SSL_CERT_FILE\" || exit 9; \
         test -z \"${{TWINGYM_ADMIN_TOKEN:-}}\" || exit 10; \
         printf '%s\\n' \"$SSL_CERT_FILE\" \"$REQUESTS_CA_BUNDLE\" \"$NODE_EXTRA_CA_CERTS\" \"$CURL_CA_BUNDLE\" \
         \"$HTTPS_PROXY\" \"$HTTP_PROXY\" \"$NO_PROXY\" \"$no_proxy\" \"$NODE_USE_ENV_PROXY\" > {}; exit 7",
        out.display()
    );
    let code =
        twingym_proxy::run_exec(&twin, &common::hosts(), &["sh".into(), "-c".into(), script])
            .await
            .unwrap();
    assert_eq!(code, 7);

    let text = std::fs::read_to_string(&out).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    let ca = PathBuf::from(lines[0]);
    assert!(lines[1..4].iter().all(|l| *l == lines[0]));
    assert!(lines[4].starts_with("http://127.0.0.1:"));
    assert_eq!(lines[4], lines[5]);
    assert_eq!(lines[6], "localhost,127.0.0.1,::1");
    assert_eq!(lines[7], lines[6]);
    assert_eq!(
        lines[8], "1",
        "inherited NODE_USE_ENV_PROXY=0 must be overridden"
    );
    assert!(!ca.exists(), "CA file should be removed after exit");
    assert!(
        !ca.parent().unwrap().exists(),
        "CA dir should be removed after exit"
    );
}
