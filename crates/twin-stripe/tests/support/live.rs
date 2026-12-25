//! Optional Stripe Test Mode differential comparison. Run explicitly with
//! `cargo test -p twin-stripe --test conformance live_stripe_parity -- --ignored --nocapture`
//! and STRIPE_TEST_API_KEY set to a test secret key. Use an isolated test account:
//! the trace creates a test payment and refund that remain visible in that account.

use reqwest::RequestBuilder;
use serde_json::{Value, json};

use super::support::{Api, Server, send};

#[derive(Debug, PartialEq)]
struct Step {
    name: &'static str,
    status: u16,
    expected: u16,
    fields: Vec<(&'static str, Value)>,
}

async fn record(
    trace: &mut Vec<Step>,
    name: &'static str,
    req: RequestBuilder,
    expected: u16,
    fields: &[&'static str],
) -> (Value, bool) {
    let response = send(req).await;
    let status = response.status().as_u16();
    let replayed = response
        .headers()
        .get("idempotent-replayed")
        .is_some_and(|v| v == "true");
    let body: Value = response
        .json()
        .await
        .expect("expected JSON response from parity endpoint");
    // Only compare stable, allowlisted fields. Never print raw errors, generated IDs,
    // authorization headers or account-specific fields.
    let fields = if status >= 400 {
        &["/error/type", "/error/code", "/error/param"]
    } else {
        fields
    };
    trace.push(Step {
        name,
        status,
        expected,
        fields: fields
            .iter()
            .map(|path| (*path, body.pointer(path).cloned().unwrap_or(Value::Null)))
            .collect(),
    });
    (body, replayed)
}

async fn payment_and_refund(api: &Api, trace: &mut Vec<Step>, customer: &str) {
    let (intent, _) = record(
        trace,
        "intent create",
        api.form(
            "/v1/payment_intents",
            &[
                ("customer", customer),
                ("amount", "1000"),
                ("currency", "usd"),
                ("payment_method_types[]", "card"),
            ],
        ),
        200,
        &["/object", "/status", "/amount", "/currency", "/livemode"],
    )
    .await;
    let Some(intent_id) = intent["id"].as_str() else {
        return;
    };
    let (paid, _) = record(
        trace,
        "confirm visa",
        api.form(
            &format!("/v1/payment_intents/{intent_id}/confirm"),
            &[("payment_method", "pm_card_visa")],
        ),
        200,
        &["/object", "/status", "/amount_received"],
    )
    .await;
    let Some(charge_id) = paid["latest_charge"].as_str() else {
        return;
    };
    let (charge, _) = record(
        trace,
        "charge retrieve",
        api.stripe("GET", &format!("/v1/charges/{charge_id}")),
        200,
        &[
            "/object",
            "/amount",
            "/currency",
            "/captured",
            "/amount_refunded",
        ],
    )
    .await;
    trace.last_mut().unwrap().fields.push((
        "links to payment and customer",
        json!(charge["payment_intent"] == intent_id && charge["customer"] == customer),
    ));

    let key = format!("twingym-live-parity-{customer}");
    let refund_req = || {
        api.form("/v1/refunds", &[("charge", charge_id), ("amount", "200")])
            .header("idempotency-key", &key)
    };
    let (refund, _) = record(
        trace,
        "partial refund",
        refund_req(),
        200,
        &["/object", "/amount", "/currency", "/status"],
    )
    .await;
    let (retry, replayed) = record(
        trace,
        "partial refund retry",
        refund_req(),
        200,
        &["/object", "/amount", "/currency", "/status"],
    )
    .await;
    trace.last_mut().unwrap().fields.push((
        "same refund and replay header",
        json!(replayed && refund["id"].is_string() && refund["id"] == retry["id"]),
    ));
    record(
        trace,
        "charge after refund",
        api.stripe("GET", &format!("/v1/charges/{charge_id}")),
        200,
        &["/amount", "/amount_refunded", "/refunded"],
    )
    .await;

    record(
        trace,
        "decline",
        api.form(
            "/v1/payment_intents",
            &[
                ("amount", "1000"),
                ("currency", "usd"),
                ("payment_method_types[]", "card"),
                ("payment_method", "pm_card_chargeDeclined"),
                ("confirm", "true"),
            ],
        ),
        402,
        &[],
    )
    .await;
}

async fn flow(api: &Api) -> Vec<Step> {
    let mut trace = Vec::new();
    let (customer, _) = record(
        &mut trace,
        "customer create",
        api.form(
            "/v1/customers",
            &[
                ("email", "twingym-parity@example.test"),
                ("metadata[origin]", "twingym-differential-test"),
            ],
        ),
        200,
        &["/object", "/email", "/livemode", "/metadata/origin"],
    )
    .await;
    if let Some(id) = customer["id"].as_str() {
        payment_and_refund(api, &mut trace, id).await;
        record(
            &mut trace,
            "customer delete",
            api.stripe("DELETE", &format!("/v1/customers/{id}")),
            200,
            &["/object", "/deleted"],
        )
        .await;
    }
    trace
}

#[tokio::test]
#[ignore = "creates Stripe Test Mode objects; explicitly opt in with STRIPE_TEST_API_KEY"]
async fn live_stripe_parity() -> anyhow::Result<()> {
    let Ok(key) = std::env::var("STRIPE_TEST_API_KEY") else {
        eprintln!("Skipping live Stripe parity: STRIPE_TEST_API_KEY is unset.");
        return Ok(());
    };
    anyhow::ensure!(
        key.strip_prefix("sk_test_")
            .is_some_and(|suffix| !suffix.is_empty()),
        "STRIPE_TEST_API_KEY must be a Stripe test-mode secret key"
    );
    let server = Server::start(5135).await;
    let twin = flow(&Api::new(&server.base, super::KEY)).await;
    assert!(
        twin.len() == 9 && twin.iter().all(|step| step.status == step.expected),
        "local flow must succeed before contacting Stripe: {twin:#?}"
    );
    let live = flow(&Api::new("https://api.stripe.com", &key)).await;
    for (twin, live) in twin.iter().zip(&live) {
        assert_eq!(twin, live, "Stripe differential mismatch in {}", twin.name);
        println!("{}: HTTP {} matched", twin.name, twin.status);
    }
    assert_eq!(
        twin.len(),
        live.len(),
        "Stripe and twin completed different numbers of steps"
    );
    Ok(())
}
