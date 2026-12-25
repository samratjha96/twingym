#[path = "support/live.rs"]
mod live;
mod support;

use reqwest::{RequestBuilder, StatusCode};
use serde_json::{Value, json};
use std::{
    future::Future,
    sync::{Mutex, OnceLock},
};
use support::{Api, Server, id, json_response, send};
use tokio::runtime::Runtime;

const KEY: &str = "sk_test_conformance";
static TEST_LOCK: Mutex<()> = Mutex::new(());
static HARNESS: OnceLock<(Runtime, Server)> = OnceLock::new();

struct Trace {
    server: &'static Server,
    api: Api,
}

fn run<F: Future<Output = ()>>(trace: impl FnOnce(Trace) -> F) {
    // Run independent traces against one loopback listener, resetting state between them.
    let _serial = TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let (runtime, server) = HARNESS.get_or_init(|| {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let server = runtime.block_on(Server::start(5134));
        (runtime, server)
    });
    runtime.block_on(async {
        let api = Api::new(&server.base, KEY);
        ctrl(&api, "/_twin/reset", json!({})).await;
        trace(Trace { server, api }).await;
    });
}

macro_rules! trace {
    ($name:ident, |$t:ident| $body:block) => {
        #[test]
        fn $name() {
            run(|$t| async move $body);
        }
    };
}

async fn checked(req: RequestBuilder, status: StatusCode) -> Value {
    let response = send(req).await;
    assert!(
        response
            .headers()
            .get("request-id")
            .is_some_and(|v| !v.is_empty()),
        "missing Request-Id from {} ({})",
        response.url(),
        response.status()
    );
    json_response(response, status).await
}

async fn ok(req: RequestBuilder) -> Value {
    checked(req, StatusCode::OK).await
}

async fn error(req: RequestBuilder, status: StatusCode, kind: &str) -> Value {
    let body = checked(req, status).await;
    let error = &body["error"];
    assert_eq!(error["type"], kind, "{body}");
    assert!(
        error["message"]
            .as_str()
            .is_some_and(|message| !message.is_empty())
    );
    error.clone()
}

fn list_ids(body: &Value, path: &str) -> Vec<String> {
    assert_eq!(body["object"], "list");
    assert_eq!(body["url"], path);
    body["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| id(v).into())
        .collect()
}

async fn customer(api: &Api) -> Value {
    ok(api.form("/v1/customers", &[("email", "buyer@example.test")])).await
}

async fn price(api: &Api, product: &str, recurring: bool) -> Value {
    let mut fields = vec![
        ("product", product),
        ("currency", "usd"),
        ("unit_amount", "900"),
    ];
    if recurring {
        fields.push(("recurring[interval]", "month"));
    }
    ok(api.form("/v1/prices", &fields)).await
}

async fn product(api: &Api, name: &str) -> Value {
    ok(api.form("/v1/products", &[("name", name)])).await
}

async fn payment(api: &Api, amount: &str) -> Value {
    ok(api.form(
        "/v1/payment_intents",
        &[("amount", amount), ("currency", "usd")],
    ))
    .await
}

async fn charge(api: &Api, amount: &str) -> String {
    let paid = ok(api.form(
        "/v1/payment_intents",
        &[
            ("amount", amount),
            ("currency", "usd"),
            ("payment_method", "pm_card_visa"),
            ("confirm", "true"),
        ],
    ))
    .await;
    assert_eq!(paid["status"], "succeeded");
    paid["latest_charge"].as_str().unwrap().to_string()
}

async fn subscription(api: &Api) -> (Value, String, String) {
    let customer = id(&customer(api).await).to_string();
    let plan = product(api, "Monthly plan").await;
    let price = id(&price(api, id(&plan), true).await).to_string();
    let sub = ok(api.form(
        "/v1/subscriptions",
        &[
            ("customer", &customer),
            ("items[0][price]", &price),
            ("default_payment_method", "pm_card_visa"),
        ],
    ))
    .await;
    (sub, customer, price)
}

async fn invoice(api: &Api, customer: &str) -> Value {
    ok(api.form("/v1/invoices", &[("customer", customer)])).await
}

async fn ctrl(api: &Api, path: &str, body: Value) -> Value {
    json_response(
        send(api.request("POST", path).json(&body)).await,
        StatusCode::OK,
    )
    .await
}

async fn invariants(api: &Api) -> Value {
    ctrl(api, "/_twin/invariants/check", json!({"service":"stripe"})).await
}

fn invariant<'a>(report: &'a Value, name: &str) -> &'a Value {
    report["invariants"]["stripe"]
        .as_array()
        .unwrap()
        .iter()
        .find(|result| result["name"] == name)
        .unwrap_or_else(|| panic!("missing invariant {name}: {report}"))
}

trace!(accepts_basic_auth, |t| {
    let result = ok(t
        .api
        .request("POST", "/v1/customers")
        .basic_auth(KEY, Some(""))
        .form(&[("name", "Basic buyer")]))
    .await;
    assert_eq!(result["name"], "Basic buyer");
    assert!(id(&result).starts_with("cus_"));
});

trace!(missing_and_invalid_credentials_cannot_write, |t| {
    for request in [
        t.api.request("POST", "/v1/customers"),
        t.api
            .request("POST", "/v1/customers")
            .bearer_auth("sk_live_not_a_test_key"),
        t.api
            .request("POST", "/v1/customers")
            .header("authorization", "Basic invalid!"),
    ] {
        let response = send(request.form(&[("name", "Unauthorized")])).await;
        assert!(
            response
                .headers()
                .get("request-id")
                .is_some_and(|id| !id.is_empty())
        );
        let body = json_response(response, StatusCode::UNAUTHORIZED).await;
        assert!(
            body["error"]["type"]
                .as_str()
                .is_some_and(|kind| !kind.is_empty())
        );
        assert!(
            body["error"]["message"]
                .as_str()
                .is_some_and(|message| !message.is_empty())
        );
    }
    let list = ok(t.api.stripe("GET", "/v1/customers")).await;
    assert!(list_ids(&list, "/v1/customers").is_empty());
});

trace!(request_ids_identify_independent_requests, |t| {
    let mut ids = Vec::new();
    for _ in 0..2 {
        let r = send(t.api.stripe("GET", "/v1/customers")).await;
        assert_eq!(r.status(), StatusCode::OK);
        let id = r.headers()["request-id"].to_str().unwrap();
        assert!(!id.is_empty());
        ids.push(id.to_owned());
    }
    assert_ne!(ids[0], ids[1]);
});

trace!(form_round_trips_brackets_and_escaped_values, |t| {
    let customer = ok(t.api.form(
        "/v1/customers",
        &[
            ("email", "buyer+stripe@example.test"),
            ("metadata[ticket_id]", "ticket 1&2"),
            ("metadata[note]", "ready=✓"),
        ],
    ))
    .await;
    let got = ok(t
        .api
        .stripe("GET", &format!("/v1/customers/{}", id(&customer))))
    .await;
    assert_eq!(got["object"], "customer");
    assert_eq!(got["email"], "buyer+stripe@example.test");
    assert_eq!(
        got["metadata"],
        json!({"ticket_id":"ticket 1&2","note":"ready=✓"})
    );
});

trace!(json_object_persists_nested_metadata, |t| {
    let customer = ok(t.api.stripe("POST", "/v1/customers").json(&json!({
        "email": "json@example.test", "metadata": {"source": "json"},
    })))
    .await;
    let got = ok(t
        .api
        .stripe("GET", &format!("/v1/customers/{}", id(&customer))))
    .await;
    assert_eq!(got["email"], "json@example.test");
    assert_eq!(got["metadata"]["source"], "json");
});

trace!(customer_update_keeps_unspecified_fields, |t| {
    let first = customer(&t.api).await;
    let path = format!("/v1/customers/{}", id(&first));
    let updated = ok(t.api.form(&path, &[("name", "Updated buyer")])).await;
    let got = ok(t.api.stripe("GET", &path)).await;
    assert_eq!(id(&updated), id(&first));
    assert_eq!(got["name"], "Updated buyer");
    assert_eq!(got["email"], first["email"]);
});

trace!(
    customer_delete_leaves_tombstone_but_excludes_it_from_list,
    |t| {
        let deleted = customer(&t.api).await;
        let remaining = customer(&t.api).await;
        let path = format!("/v1/customers/{}", id(&deleted));
        let tombstone = ok(t.api.stripe("DELETE", &path)).await;
        assert_eq!(
            tombstone,
            json!({"id":id(&deleted), "object":"customer", "deleted":true})
        );
        assert_eq!(ok(t.api.stripe("GET", &path)).await, tombstone);
        let page = ok(t.api.stripe("GET", "/v1/customers")).await;
        assert_eq!(list_ids(&page, "/v1/customers"), [id(&remaining)]);
    }
);

trace!(missing_resource_returns_stripe_error, |t| {
    let err = error(
        t.api.stripe("GET", "/v1/customers/cus_does_not_exist"),
        StatusCode::NOT_FOUND,
        "invalid_request_error",
    )
    .await;
    assert_eq!(err["code"], "resource_missing");
});

trace!(
    customer_cursor_pages_are_newest_first_without_duplicates,
    |t| {
        let first = customer(&t.api).await;
        let second = customer(&t.api).await;
        let third = customer(&t.api).await;
        let page = ok(t.api.stripe("GET", "/v1/customers?limit=2")).await;
        assert_eq!(list_ids(&page, "/v1/customers"), [id(&third), id(&second)]);
        assert_eq!(page["has_more"], true);
        let path = format!("/v1/customers?limit=2&starting_after={}", id(&second));
        let last = ok(t.api.stripe("GET", &path)).await;
        assert_eq!(list_ids(&last, "/v1/customers"), [id(&first)]);
        assert_eq!(last["has_more"], false);
    }
);

trace!(product_is_retrievable_and_appears_in_listing, |t| {
    let created = product(&t.api, "Limited edition").await;
    let got = ok(t
        .api
        .stripe("GET", &format!("/v1/products/{}", id(&created))))
    .await;
    assert_eq!(got["object"], "product");
    assert_eq!(got["name"], "Limited edition");
    assert_eq!(got["active"], true);
    let products = ok(t.api.stripe("GET", "/v1/products")).await;
    assert_eq!(list_ids(&products, "/v1/products"), [id(&created)]);
});

trace!(generated_product_id_cannot_overwrite_a_custom_id, |t| {
    let snapshot = ctrl(&t.api, "/_twin/snapshot", json!({})).await;
    product(&t.api, "First generated product").await;
    let second = product(&t.api, "Second generated product").await;
    ctrl(&t.api, "/_twin/restore", snapshot).await;
    let custom = ok(t.api.form(
        "/v1/products",
        &[("id", id(&second)), ("name", "Custom product")],
    ))
    .await;
    let generated = product(&t.api, "New generated product").await;
    assert_ne!(id(&generated), id(&custom));
    let persisted = ok(t
        .api
        .stripe("GET", &format!("/v1/products/{}", id(&custom))))
    .await;
    assert_eq!(persisted["name"], "Custom product");
});

trace!(one_time_price_references_its_product, |t| {
    let p = product(&t.api, "One-time item").await;
    let created = price(&t.api, id(&p), false).await;
    let got = ok(t.api.stripe("GET", &format!("/v1/prices/{}", id(&created)))).await;
    assert_eq!(got["object"], "price");
    assert_eq!(got["product"], id(&p));
    assert_eq!(got["unit_amount"], 900);
    assert_eq!(got["currency"], "usd");
    assert_eq!(got["type"], "one_time");
});

trace!(recurring_price_brackets_build_monthly_terms_and_list, |t| {
    let p = product(&t.api, "Membership").await;
    let recurring = price(&t.api, id(&p), true).await;
    let one_time = price(&t.api, id(&p), false).await;
    let page = ok(t.api.stripe("GET", "/v1/prices")).await;
    assert_eq!(
        list_ids(&page, "/v1/prices"),
        [id(&one_time), id(&recurring)]
    );
    let got = &page["data"][1];
    assert_eq!(got["type"], "recurring");
    assert_eq!(got["recurring"]["interval"], "month");
});

trace!(price_creation_rejects_missing_product_reference, |t| {
    let bad = error(
        t.api.form(
            "/v1/prices",
            &[
                ("product", "prod_missing"),
                ("currency", "usd"),
                ("unit_amount", "900"),
            ],
        ),
        StatusCode::NOT_FOUND,
        "invalid_request_error",
    )
    .await;
    assert_eq!(bad["code"], "resource_missing");
    let prices = ok(t.api.stripe("GET", "/v1/prices")).await;
    assert!(list_ids(&prices, "/v1/prices").is_empty());
});

trace!(payment_intent_enforces_minimum_amount, |t| {
    let err = error(
        t.api.form(
            "/v1/payment_intents",
            &[("amount", "49"), ("currency", "usd")],
        ),
        StatusCode::BAD_REQUEST,
        "invalid_request_error",
    )
    .await;
    assert_eq!(err["code"], "amount_too_small");
    assert_eq!(err["param"], "amount");
    let minimum = payment(&t.api, "50").await;
    assert_eq!(minimum["amount"], 50);
});

trace!(unconfirmed_intent_round_trips_without_a_charge, |t| {
    let intent = payment(&t.api, "500").await;
    let got = ok(t
        .api
        .stripe("GET", &format!("/v1/payment_intents/{}", id(&intent))))
    .await;
    assert_eq!(got["object"], "payment_intent");
    assert_eq!(got["status"], "requires_payment_method");
    assert_eq!(got["latest_charge"], Value::Null);
    let charges = ok(t.api.stripe("GET", "/v1/charges")).await;
    assert!(list_ids(&charges, "/v1/charges").is_empty());
});

trace!(
    confirm_visa_links_captured_charge_to_intent_and_customer,
    |t| {
        let customer = customer(&t.api).await;
        let intent = ok(t.api.form(
            "/v1/payment_intents",
            &[
                ("customer", id(&customer)),
                ("amount", "750"),
                ("currency", "usd"),
            ],
        ))
        .await;
        let path = format!("/v1/payment_intents/{}/confirm", id(&intent));
        let paid = ok(t.api.form(&path, &[("payment_method", "pm_card_visa")])).await;
        assert_eq!(id(&paid), id(&intent));
        assert_eq!(paid["status"], "succeeded");
        let charge_id = paid["latest_charge"].as_str().unwrap();
        let receipt = ok(t.api.stripe("GET", &format!("/v1/charges/{charge_id}"))).await;
        assert_eq!(receipt["object"], "charge");
        assert_eq!(receipt["customer"], id(&customer));
        assert_eq!(receipt["payment_intent"], id(&intent));
        assert_eq!(receipt["amount"], 750);
        assert_eq!(receipt["captured"], true);
        let charges = ok(t.api.stripe("GET", "/v1/charges")).await;
        assert_eq!(list_ids(&charges, "/v1/charges"), [charge_id]);
    }
);

trace!(confirm_decline_is_a_card_error_and_does_not_succeed, |t| {
    let intent = payment(&t.api, "500").await;
    let path = format!("/v1/payment_intents/{}", id(&intent));
    let err = error(
        t.api.form(
            &format!("{path}/confirm"),
            &[("payment_method", "pm_card_chargeDeclined")],
        ),
        StatusCode::PAYMENT_REQUIRED,
        "card_error",
    )
    .await;
    assert_eq!(err["code"], "card_declined");
    let stored = ok(t.api.stripe("GET", &path)).await;
    assert_eq!(stored["status"], "requires_payment_method");
    assert_eq!(stored["amount_received"], 0);
});

trace!(manual_capture_reuses_the_authorized_charge, |t| {
    let authorized = ok(t.api.form(
        "/v1/payment_intents",
        &[
            ("amount", "850"),
            ("currency", "usd"),
            ("payment_method", "pm_card_visa"),
            ("capture_method", "manual"),
            ("confirm", "true"),
        ],
    ))
    .await;
    assert_eq!(authorized["status"], "requires_capture");
    assert_eq!(authorized["amount_capturable"], 850);
    let charge = authorized["latest_charge"].as_str().unwrap();
    let path = format!("/v1/charges/{charge}");
    assert_eq!(ok(t.api.stripe("GET", &path)).await["captured"], false);
    let captured = ok(t.api.form(
        &format!("/v1/payment_intents/{}/capture", id(&authorized)),
        &[],
    ))
    .await;
    assert_eq!(captured["status"], "succeeded");
    assert_eq!(captured["amount_received"], 850);
    assert_eq!(captured["latest_charge"], charge);
    assert_eq!(ok(t.api.stripe("GET", &path)).await["captured"], true);
    let list = ok(t.api.stripe("GET", "/v1/charges")).await;
    assert_eq!(list_ids(&list, "/v1/charges"), [charge]);
});

trace!(capture_before_authorization_is_rejected, |t| {
    let intent = payment(&t.api, "500").await;
    let path = format!("/v1/payment_intents/{}", id(&intent));
    error(
        t.api.form(&format!("{path}/capture"), &[]),
        StatusCode::BAD_REQUEST,
        "invalid_request_error",
    )
    .await;
    let stored = ok(t.api.stripe("GET", &path)).await;
    assert_eq!(stored["status"], "requires_payment_method");
});

trace!(cancel_is_persisted_and_blocks_confirmation, |t| {
    let intent = payment(&t.api, "500").await;
    let path = format!("/v1/payment_intents/{}", id(&intent));
    let canceled = ok(t.api.form(
        &format!("{path}/cancel"),
        &[("cancellation_reason", "requested_by_customer")],
    ))
    .await;
    assert_eq!(canceled["status"], "canceled");
    assert_eq!(ok(t.api.stripe("GET", &path)).await["status"], "canceled");
    error(
        t.api.form(
            &format!("{path}/confirm"),
            &[("payment_method", "pm_card_visa")],
        ),
        StatusCode::BAD_REQUEST,
        "invalid_request_error",
    )
    .await;
    let charges = ok(t.api.stripe("GET", "/v1/charges")).await;
    assert!(list_ids(&charges, "/v1/charges").is_empty());
});

trace!(
    partial_refund_retains_charge_balance_and_is_retrievable,
    |t| {
        let charge = charge(&t.api, "1000").await;
        let refund = ok(t
            .api
            .form("/v1/refunds", &[("charge", &charge), ("amount", "275")]))
        .await;
        assert_eq!(refund["object"], "refund");
        assert_eq!(refund["status"], "succeeded");
        let got = ok(t.api.stripe("GET", &format!("/v1/refunds/{}", id(&refund)))).await;
        assert_eq!(got["amount"], 275);
        assert_eq!(got["charge"], charge);
        let got = ok(t.api.stripe("GET", &format!("/v1/charges/{charge}"))).await;
        assert_eq!(got["amount"], 1000);
        assert_eq!(got["amount_refunded"], 275);
        assert_eq!(got["refunded"], false);
    }
);

trace!(
    amountless_refund_returns_the_remainder_and_marks_fully_refunded,
    |t| {
        let charge = charge(&t.api, "1000").await;
        let first = ok(t
            .api
            .form("/v1/refunds", &[("charge", &charge), ("amount", "250")]))
        .await;
        let rest = ok(t.api.form("/v1/refunds", &[("charge", &charge)])).await;
        assert_eq!(rest["amount"], 750);
        let refunded = ok(t.api.stripe("GET", &format!("/v1/charges/{charge}"))).await;
        assert_eq!(refunded["amount_refunded"], 1000);
        assert_eq!(refunded["refunded"], true);
        let page = ok(t.api.stripe("GET", "/v1/refunds")).await;
        assert_eq!(list_ids(&page, "/v1/refunds"), [id(&rest), id(&first)]);
    }
);

trace!(cumulative_over_refund_rejects_without_writing, |t| {
    let charge = charge(&t.api, "1000").await;
    let first = ok(t
        .api
        .form("/v1/refunds", &[("charge", &charge), ("amount", "600")]))
    .await;
    error(
        t.api
            .form("/v1/refunds", &[("charge", &charge), ("amount", "401")]),
        StatusCode::BAD_REQUEST,
        "invalid_request_error",
    )
    .await;
    let page = ok(t.api.stripe("GET", "/v1/refunds")).await;
    assert_eq!(list_ids(&page, "/v1/refunds"), [id(&first)]);
    let got = ok(t.api.stripe("GET", &format!("/v1/charges/{charge}"))).await;
    assert_eq!(got["amount_refunded"], 600);
    let report = invariants(&t.api).await;
    assert_eq!(invariant(&report, "no_over_refund")["passed"], true);
});

trace!(subscription_item_references_recurring_price, |t| {
    let (sub, customer, price) = subscription(&t.api).await;
    let got = ok(t
        .api
        .stripe("GET", &format!("/v1/subscriptions/{}", id(&sub))))
    .await;
    assert_eq!(got["object"], "subscription");
    assert_eq!(got["status"], "active");
    assert_eq!(got["customer"], customer);
    assert_eq!(got["items"]["data"].as_array().unwrap().len(), 1);
    assert_eq!(got["items"]["data"][0]["price"]["id"], price);
    let list = ok(t.api.stripe("GET", "/v1/subscriptions")).await;
    assert_eq!(list_ids(&list, "/v1/subscriptions"), [id(&sub)]);
});

trace!(subscription_with_no_payment_method_is_incomplete, |t| {
    let customer = customer(&t.api).await;
    let plan = product(&t.api, "Monthly plan").await;
    let price = price(&t.api, id(&plan), true).await;
    let sub = ok(t.api.form(
        "/v1/subscriptions",
        &[
            ("customer", id(&customer)),
            ("items[0][price]", id(&price)),
            ("payment_behavior", "default_incomplete"),
        ],
    ))
    .await;
    assert_eq!(sub["status"], "incomplete");
});

trace!(cancelled_subscription_remains_retrievable, |t| {
    let (sub, _, _) = subscription(&t.api).await;
    let path = format!("/v1/subscriptions/{}", id(&sub));
    let canceled = ok(t.api.stripe("DELETE", &path)).await;
    assert_eq!(id(&canceled), id(&sub));
    assert_eq!(canceled["status"], "canceled");
    assert_eq!(ok(t.api.stripe("GET", &path)).await["status"], "canceled");
});

trace!(invoice_is_draft_and_lists_under_the_customer, |t| {
    let first = customer(&t.api).await;
    let second = customer(&t.api).await;
    let created = invoice(&t.api, id(&first)).await;
    let other = invoice(&t.api, id(&second)).await;
    let path = format!("/v1/invoices/{}", id(&created));
    let got = ok(t.api.stripe("GET", &path)).await;
    assert_eq!(got["object"], "invoice");
    assert_eq!(got["status"], "draft");
    assert_eq!(got["customer"], id(&first));
    assert_ne!(id(&other), id(&created));
    let page = ok(t
        .api
        .stripe("GET", &format!("/v1/invoices?customer={}", id(&first))))
    .await;
    assert_eq!(list_ids(&page, "/v1/invoices"), [id(&created)]);
});

trace!(draft_invoice_cannot_be_paid, |t| {
    let customer = customer(&t.api).await;
    let invoice = invoice(&t.api, id(&customer)).await;
    let path = format!("/v1/invoices/{}", id(&invoice));
    error(
        t.api.form(&format!("{path}/pay"), &[]),
        StatusCode::BAD_REQUEST,
        "invalid_request_error",
    )
    .await;
    assert_eq!(ok(t.api.stripe("GET", &path)).await["status"], "draft");
});

trace!(finalizing_a_zero_due_invoice_marks_it_paid, |t| {
    let customer = customer(&t.api).await;
    let invoice = invoice(&t.api, id(&customer)).await;
    let path = format!("/v1/invoices/{}", id(&invoice));
    let paid = ok(t.api.form(&format!("{path}/finalize"), &[])).await;
    assert_eq!(id(&paid), id(&invoice));
    assert_eq!(paid["status"], "paid");
    assert_eq!(paid["amount_remaining"], 0);
    assert_eq!(ok(t.api.stripe("GET", &path)).await["status"], "paid");
});

async fn open_subscription_invoice(api: &Api) -> (Value, String, Value) {
    let customer = customer(api).await;
    let plan = product(api, "Monthly plan").await;
    let price = price(api, id(&plan), true).await;
    let sub = ok(api.form(
        "/v1/subscriptions",
        &[
            ("customer", id(&customer)),
            ("items[0][price]", id(&price)),
            ("payment_behavior", "default_incomplete"),
        ],
    ))
    .await;
    assert_eq!(sub["status"], "incomplete");
    let invoice_id = sub["latest_invoice"]
        .as_str()
        .expect("first subscription invoice");
    let path = format!("/v1/invoices/{invoice_id}");
    let before = ok(api.stripe("GET", &path)).await;
    assert_eq!(before["status"], "open");
    assert_eq!(before["amount_due"], 900);
    (sub, path, before)
}

async fn invoice_events(api: &Api, kind: &str, invoice: &Value) -> usize {
    let events = ok(api.stripe("GET", &format!("/v1/events?type={kind}"))).await;
    events["data"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|event| event["data"]["object"]["id"] == invoice["id"])
        .count()
}

trace!(pay_open_subscription_invoice_activates_subscription, |t| {
    let (sub, path, before) = open_subscription_invoice(&t.api).await;
    let paid = ok(t.api.form(
        &format!("{path}/pay"),
        &[("payment_method", "pm_card_visa")],
    ))
    .await;
    assert_eq!(id(&paid), id(&before));
    assert_eq!(paid["status"], "paid");
    assert_eq!(paid["attempt_count"], 1);
    assert_eq!(paid["amount_paid"], 900);
    assert_eq!(paid["amount_remaining"], 0);
    let stored = ok(t.api.stripe("GET", &path)).await;
    assert_eq!(stored["status"], "paid");
    let stored = ok(t
        .api
        .stripe("GET", &format!("/v1/subscriptions/{}", id(&sub))))
    .await;
    assert_eq!(stored["status"], "active");
});

trace!(
    confirm_invoice_intent_settles_invoice_without_duplicate_pay,
    |t| {
        let (sub, path, before) = open_subscription_invoice(&t.api).await;
        let intent_id = before["payment_intent"].as_str().unwrap();
        let visa = &[("payment_method", "pm_card_visa")];
        let intent = ok(t
            .api
            .form(&format!("/v1/payment_intents/{intent_id}/confirm"), visa))
        .await;
        assert_eq!(intent["status"], "succeeded");
        let paid = ok(t.api.stripe("GET", &path)).await;
        assert_eq!(paid["status"], "paid");
        assert_eq!(paid["amount_paid"], 900);
        assert_eq!(paid["amount_remaining"], 0);
        assert_eq!(paid["attempt_count"], 1);
        let stored = ok(t
            .api
            .stripe("GET", &format!("/v1/subscriptions/{}", id(&sub))))
        .await;
        assert_eq!(stored["status"], "active");
        for _ in 0..2 {
            let response = error(
                t.api
                    .form(&format!("{path}/pay"), visa)
                    .header("Idempotency-Key", "already-paid"),
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
            )
            .await;
            assert_eq!(response["code"], "invoice_already_paid");
        }
        assert_eq!(ok(t.api.stripe("GET", &path)).await, paid);
        assert_eq!(invoice_events(&t.api, "invoice.paid", &paid).await, 1);
        assert_eq!(
            invoice_events(&t.api, "invoice.payment_succeeded", &paid).await,
            1
        );
        assert_eq!(
            invoice_events(&t.api, "invoice.payment_failed", &paid).await,
            0
        );
    }
);

trace!(invoice_payment_intent_cannot_be_canceled, |t| {
    let (_, path, before) = open_subscription_invoice(&t.api).await;
    let intent_path = format!(
        "/v1/payment_intents/{}",
        before["payment_intent"].as_str().unwrap()
    );
    let intent = ok(t.api.stripe("GET", &intent_path)).await;
    let response = error(
        t.api.form(&format!("{intent_path}/cancel"), &[]),
        StatusCode::BAD_REQUEST,
        "invalid_request_error",
    )
    .await;
    assert_eq!(response["code"], "payment_intent_unexpected_state");
    assert_eq!(ok(t.api.stripe("GET", &intent_path)).await, intent);
    assert_eq!(ok(t.api.stripe("GET", &path)).await, before);
    let canceled = ok(t
        .api
        .stripe("GET", "/v1/events?type=payment_intent.canceled"))
    .await;
    assert_eq!(canceled["data"], json!([]));
    let paid = ok(t.api.form(
        &format!("{path}/pay"),
        &[("payment_method", "pm_card_visa")],
    ))
    .await;
    assert_eq!(paid["status"], "paid");
});

trace!(declined_invoice_pay_can_be_retried_with_visa, |t| {
    let (_, path, before) = open_subscription_invoice(&t.api).await;
    let decline = error(
        t.api.form(
            &format!("{path}/pay"),
            &[("payment_method", "pm_card_chargeDeclined")],
        ),
        StatusCode::PAYMENT_REQUIRED,
        "card_error",
    )
    .await;
    assert_eq!(decline["code"], "card_declined");
    let open = ok(t.api.stripe("GET", &path)).await;
    assert_eq!(open["status"], "open");
    assert_eq!(open["attempted"], true);
    assert_eq!(open["attempt_count"], 1);
    let paid = ok(t.api.form(
        &format!("{path}/pay"),
        &[("payment_method", "pm_card_visa")],
    ))
    .await;
    assert_eq!(paid["status"], "paid");
    assert_eq!(paid["attempt_count"], 2);
    assert_eq!(
        invoice_events(&t.api, "invoice.payment_failed", &before).await,
        1
    );
    assert_eq!(
        invoice_events(&t.api, "invoice.payment_succeeded", &before).await,
        1
    );
});

trace!(
    non_decline_confirmation_error_never_records_an_invoice_attempt,
    |t| {
        let (_, path, before) = open_subscription_invoice(&t.api).await;
        let intent_id = before["payment_intent"].as_str().unwrap();
        let mut intent = ok(t
            .api
            .stripe("GET", &format!("/v1/payment_intents/{intent_id}")))
        .await;
        // Simulate an older imported pod with a canceled invoice-owned intent.
        intent["status"] = json!("canceled");
        t.server
            .world
            .put("stripe_payment_intents", intent_id, &intent)
            .unwrap();
        for _ in 0..2 {
            let response = error(
                t.api
                    .form(
                        &format!("{path}/pay"),
                        &[("payment_method", "pm_card_visa")],
                    )
                    .header("Idempotency-Key", "invalid-invoice-intent"),
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
            )
            .await;
            assert_eq!(response["code"], "payment_intent_unexpected_state");
        }
        assert_eq!(ok(t.api.stripe("GET", &path)).await, before);
        assert_eq!(
            invoice_events(&t.api, "invoice.payment_failed", &before).await,
            0
        );
    }
);

trace!(
    out_of_band_paid_invoice_cannot_be_charged_by_confirming_its_intent,
    |t| {
        let (_, path, before) = open_subscription_invoice(&t.api).await;
        let paid = ok(t
            .api
            .form(&format!("{path}/pay"), &[("paid_out_of_band", "true")]))
        .await;
        assert_eq!(paid["status"], "paid");
        let intent_id = before["payment_intent"].as_str().unwrap();
        let response = error(
            t.api.form(
                &format!("/v1/payment_intents/{intent_id}/confirm"),
                &[("payment_method", "pm_card_visa")],
            ),
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
        )
        .await;
        assert_eq!(response["code"], "payment_intent_unexpected_state");
        assert_eq!(ok(t.api.stripe("GET", &path)).await, paid);
        let charges = ok(t
            .api
            .stripe("GET", &format!("/v1/charges?payment_intent={intent_id}")))
        .await;
        assert_eq!(charges["data"], json!([]));
    }
);

trace!(events_list_contains_the_mutated_customer_snapshot, |t| {
    let customer = customer(&t.api).await;
    let events = ok(t.api.stripe("GET", "/v1/events")).await;
    assert_eq!(list_ids(&events, "/v1/events").len(), 1);
    let event = &events["data"][0];
    assert_eq!(event["object"], "event");
    assert_eq!(event["type"], "customer.created");
    assert_eq!(event["data"]["object"]["id"], id(&customer));
    assert_eq!(event["data"]["object"]["email"], customer["email"]);
});

trace!(idempotent_replay_canonicalizes_form_field_order, |t| {
    let original = ok(t
        .api
        .form(
            "/v1/customers",
            &[("name", "Replay"), ("metadata[ticket_id]", "r1")],
        )
        .header("idempotency-key", "same-form"))
    .await;
    let retry = send(
        t.api
            .form(
                "/v1/customers",
                &[("metadata[ticket_id]", "r1"), ("name", "Replay")],
            )
            .header("idempotency-key", "same-form"),
    )
    .await;
    assert_eq!(retry.headers()["idempotent-replayed"], "true");
    assert_eq!(json_response(retry, StatusCode::OK).await, original);
    let page = ok(t.api.stripe("GET", "/v1/customers")).await;
    assert_eq!(list_ids(&page, "/v1/customers"), [id(&original)]);
});

trace!(idempotency_replays_across_body_formats, |t| {
    let charge = charge(&t.api, "1000").await;
    let original = ok(t
        .api
        .form("/v1/refunds", &[("charge", &charge), ("amount", "200")])
        .header("idempotency-key", "cross-format"))
    .await;
    let replay = send(
        t.api
            .stripe("POST", "/v1/refunds")
            .json(&json!({"charge":charge,"amount":200}))
            .header("idempotency-key", "cross-format"),
    )
    .await;
    assert_eq!(replay.headers()["idempotent-replayed"], "true");
    assert_eq!(json_response(replay, StatusCode::OK).await, original);
});

trace!(idempotency_keys_are_scoped_to_credentials, |t| {
    let key = "same-key-different-credentials";
    let original = ok(t
        .api
        .form("/v1/customers", &[("name", "First")])
        .header("idempotency-key", key))
    .await;
    let other = Api::new(&t.server.base, "sk_test_other");
    let response = send(
        other
            .form("/v1/customers", &[("name", "Second")])
            .header("idempotency-key", key),
    )
    .await;
    assert!(!response.headers().contains_key("idempotent-replayed"));
    let second = json_response(response, StatusCode::OK).await;
    assert_ne!(id(&original), id(&second));
    assert_eq!(second["name"], "Second");
});

trace!(idempotency_mismatch_leaves_original_write_intact, |t| {
    let write = |name| {
        t.api
            .form("/v1/customers", &[("name", name)])
            .header("idempotency-key", "mismatch")
    };
    let original = ok(write("First")).await;
    error(
        write("Different"),
        StatusCode::BAD_REQUEST,
        "idempotency_error",
    )
    .await;
    let page = ok(t.api.stripe("GET", "/v1/customers")).await;
    assert_eq!(list_ids(&page, "/v1/customers"), [id(&original)]);
    assert_eq!(page["data"][0]["name"], "First");
});

trace!(
    idempotency_key_cannot_be_reused_for_a_different_endpoint,
    |t| {
        let key = "mismatched-endpoint";
        ok(t.api
            .form("/v1/customers", &[("name", "Same parameters")])
            .header("idempotency-key", key))
        .await;
        error(
            t.api
                .form("/v1/products", &[("name", "Same parameters")])
                .header("idempotency-key", key),
            StatusCode::BAD_REQUEST,
            "idempotency_error",
        )
        .await;
        let page = ok(t.api.stripe("GET", "/v1/products")).await;
        assert!(list_ids(&page, "/v1/products").is_empty());
    }
);

trace!(
    idempotency_expires_on_the_virtual_clock_and_records_new_params,
    |t| {
        let write = |name| {
            t.api
                .form("/v1/customers", &[("name", name)])
                .header("idempotency-key", "expires")
        };
        let original = ok(write("First")).await;
        ctrl(&t.api, "/_twin/clock/advance", json!({"seconds": 86399})).await;
        let retry = send(write("First")).await;
        assert_eq!(retry.headers()["idempotent-replayed"], "true");
        assert_eq!(json_response(retry, StatusCode::OK).await, original);
        ctrl(&t.api, "/_twin/clock/advance", json!({"seconds": 2})).await;
        let expired = send(write("Second")).await;
        assert!(!expired.headers().contains_key("idempotent-replayed"));
        let second = json_response(expired, StatusCode::OK).await;
        assert_ne!(id(&second), id(&original));
        assert_eq!(second["name"], "Second");
        let retry = send(write("Second")).await;
        assert_eq!(retry.headers()["idempotent-replayed"], "true");
        assert_eq!(json_response(retry, StatusCode::OK).await, second);
    }
);

trace!(
    rate_limit_blocks_commit_and_allows_retry_after_clearing_chaos,
    |t| {
        let write = || {
            t.api
                .form("/v1/customers", &[("name", "Retry")])
                .header("idempotency-key", "rate-limited")
        };
        ctrl(
            &t.api,
            "/_twin/chaos",
            json!({"service":"stripe", "rate_limit_prob":1}),
        )
        .await;
        error(write(), StatusCode::TOO_MANY_REQUESTS, "rate_limit_error").await;
        ctrl(
            &t.api,
            "/_twin/chaos",
            json!({"service":"stripe", "rate_limit_prob":0}),
        )
        .await;
        let page = ok(t.api.stripe("GET", "/v1/customers")).await;
        assert!(list_ids(&page, "/v1/customers").is_empty());
        let retry = send(write()).await;
        assert!(!retry.headers().contains_key("idempotent-replayed"));
        assert_eq!(json_response(retry, StatusCode::OK).await["name"], "Retry");
    }
);

trace!(
    refund_502_occurs_after_commit_and_replays_without_double_refunding,
    |t| {
        let charge = charge(&t.api, "1000").await;
        ctrl(
            &t.api,
            "/_twin/chaos",
            json!({
                "service":"stripe", "fail_after_commit_once":{"POST /v1/refunds":1},
            }),
        )
        .await;
        let refund = || {
            t.api
                .form("/v1/refunds", &[("charge", &charge), ("amount", "200")])
                .header("idempotency-key", "lost-response")
        };
        checked(refund(), StatusCode::BAD_GATEWAY).await;
        let committed = ok(t.api.stripe("GET", "/v1/refunds")).await;
        assert_eq!(list_ids(&committed, "/v1/refunds").len(), 1);
        assert_eq!(committed["data"][0]["amount"], 200);
        let retry = send(refund()).await;
        assert_eq!(retry.headers()["idempotent-replayed"], "true");
        assert_eq!(
            json_response(retry, StatusCode::OK).await,
            committed["data"][0]
        );
        assert_eq!(ok(t.api.stripe("GET", "/v1/refunds")).await, committed);
        let got = ok(t.api.stripe("GET", &format!("/v1/charges/{charge}"))).await;
        assert_eq!(got["amount_refunded"], 200);
    }
);

trace!(
    snapshot_restores_charge_refunds_virtual_clock_and_idempotency,
    |t| {
        let charge = charge(&t.api, "1000").await;
        let before = json_response(
            send(t.api.request("GET", "/_twin/health")).await,
            StatusCode::OK,
        )
        .await;
        let snap = ctrl(&t.api, "/_twin/snapshot", json!({})).await;
        let write = || {
            t.api
                .form("/v1/refunds", &[("charge", &charge), ("amount", "125")])
                .header("idempotency-key", "rewind-refund")
        };
        ctrl(&t.api, "/_twin/clock/advance", json!({"seconds": 600})).await;
        let refund = ok(write()).await;
        let path = format!("/v1/charges/{charge}");
        assert_eq!(ok(t.api.stripe("GET", &path)).await["amount_refunded"], 125);
        let restored = ctrl(
            &t.api,
            "/_twin/restore",
            json!({"snapshot_id":snap["snapshot_id"]}),
        )
        .await;
        assert_eq!(restored["clock"], before["clock"]);
        error(
            t.api.stripe("GET", &format!("/v1/refunds/{}", id(&refund))),
            StatusCode::NOT_FOUND,
            "invalid_request_error",
        )
        .await;
        assert_eq!(ok(t.api.stripe("GET", &path)).await["amount_refunded"], 0);
        let repeat = send(write()).await;
        assert!(!repeat.headers().contains_key("idempotent-replayed"));
        assert_eq!(
            json_response(repeat, StatusCode::OK).await["created"],
            before["clock"]
        );
        assert_eq!(ok(t.api.stripe("GET", &path)).await["amount_refunded"], 125);
    }
);

trace!(
    duplicate_ticket_invariant_reports_valid_refunds_on_different_charges,
    |t| {
        let first = charge(&t.api, "1000").await;
        let second = charge(&t.api, "1000").await;
        let refund = |charge| {
            t.api.form(
                "/v1/refunds",
                &[
                    ("charge", charge),
                    ("amount", "200"),
                    ("metadata[ticket_id]", "duplicate-ticket"),
                ],
            )
        };
        ok(refund(&first)).await;
        let healthy = invariants(&t.api).await;
        assert_eq!(invariant(&healthy, "one_refund_per_ticket")["passed"], true);
        ok(refund(&second)).await;
        let report = invariants(&t.api).await;
        let duplicate = invariant(&report, "one_refund_per_ticket");
        assert_eq!(duplicate["passed"], false);
        assert!(!duplicate["offending_rows"].as_array().unwrap().is_empty());
        assert_eq!(invariant(&report, "no_over_refund")["passed"], true);
    }
);

trace!(sql_detects_over_refund_even_if_api_guard_is_bypassed, |t| {
    let charge = charge(&t.api, "1000").await;
    let refund = ok(t
        .api
        .form("/v1/refunds", &[("charge", &charge), ("amount", "600")]))
    .await;
    let healthy = invariants(&t.api).await;
    assert_eq!(invariant(&healthy, "no_over_refund")["passed"], true);
    // Simulate a corrupt imported refund rather than asking the guarded API to write it.
    let mut corrupt = refund;
    corrupt["id"] = json!("re_imported");
    t.server
        .world
        .put("stripe_refunds", "re_imported", &corrupt)
        .unwrap();
    let report = invariants(&t.api).await;
    let over = invariant(&report, "no_over_refund");
    assert_eq!(over["passed"], false);
    assert!(!over["offending_rows"].as_array().unwrap().is_empty());
    assert_eq!(invariant(&report, "one_refund_per_ticket")["passed"], true);
});

trace!(ecommerce_fixture_is_deterministic_and_cross_linked, |t| {
    let seed = || {
        ctrl(
            &t.api,
            "/_twin/reset",
            json!({"service":"stripe", "fixture":"ecommerce_dispute"}),
        )
    };
    seed().await;
    let customers = ok(t.api.stripe("GET", "/v1/customers?limit=100")).await;
    let ids = list_ids(&customers, "/v1/customers");
    assert_eq!(ids.len(), 20);
    let charges = ok(t.api.stripe("GET", "/v1/charges?limit=100")).await;
    let subscriptions = ok(t.api.stripe("GET", "/v1/subscriptions?limit=100")).await;
    assert_eq!(list_ids(&charges, "/v1/charges").len(), 20);
    assert_eq!(list_ids(&subscriptions, "/v1/subscriptions").len(), 20);
    for id in &ids {
        let charge = charges["data"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["customer"] == *id)
            .expect("fixture charge for customer");
        assert_eq!(charge["amount"], 4500);
        let sub = subscriptions["data"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["customer"] == *id)
            .expect("fixture subscription for customer");
        assert_eq!(sub["status"], "active");
    }
    seed().await;
    let repeated = ok(t.api.stripe("GET", "/v1/customers?limit=100")).await;
    assert_eq!(list_ids(&repeated, "/v1/customers"), ids);
});

trace!(
    disputes_stage_submit_and_close_with_charge_references,
    |t| {
        ctrl(
            &t.api,
            "/_twin/reset",
            json!({"service":"stripe","fixture":"ecommerce_dispute"}),
        )
        .await;
        let healthy = invariants(&t.api).await;
        assert_eq!(invariant(&healthy, "dispute_has_charge")["passed"], true);
        let disputes = ok(t.api.stripe(
            "GET",
            "/v1/disputes?status=needs_response&expand[]=data.charge",
        ))
        .await;
        let ids = list_ids(&disputes, "/v1/disputes");
        assert_eq!(ids.len(), 2);
        let charge = &disputes["data"][0]["charge"];
        assert_eq!(charge["object"], "charge");
        assert_eq!(charge["disputed"], true);
        assert_eq!(
            charge["payment_intent"],
            disputes["data"][0]["payment_intent"]
        );
        let path = format!("/v1/disputes/{}", ids[0]);
        let staged = ok(t.api.form(
            &path,
            &[
                ("evidence[customer_email_address]", "buyer@example.test"),
                ("metadata[ticket]", "T-123"),
                ("submit", "false"),
                ("expand[]", "charge"),
            ],
        ))
        .await;
        assert_eq!(staged["status"], "needs_response");
        assert_eq!(staged["charge"], *charge);
        let submitted = ok(t.api.form(&path, &[("submit", "true")])).await;
        assert_eq!(submitted["status"], "under_review");
        assert_eq!(
            submitted["evidence"]["customer_email_address"],
            "buyer@example.test"
        );
        assert_eq!(submitted["evidence_details"]["submission_count"], 1);
        assert_eq!(submitted["metadata"]["ticket"], "T-123");
        assert_eq!(submitted["charge"], charge["id"]);
        assert_eq!(ok(t.api.stripe("GET", &path)).await, submitted);
        let closed = ok(t.api.form(&format!("/v1/disputes/{}/close", ids[1]), &[])).await;
        assert_eq!(closed["status"], "lost");
        error(
            t.api.form(&format!("/v1/disputes/{}/close", ids[1]), &[]),
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
        )
        .await;
        error(
            t.api.stripe("GET", "/v1/disputes/dp_missing"),
            StatusCode::NOT_FOUND,
            "invalid_request_error",
        )
        .await;

        let mut corrupt = submitted;
        corrupt["charge"] = json!("ch_missing");
        t.server
            .world
            .put("stripe_disputes", &ids[0], &corrupt)
            .unwrap();
        let report = invariants(&t.api).await;
        let link = invariant(&report, "dispute_has_charge");
        assert_eq!(link["passed"], false);
        assert_eq!(link["offending_rows"][0]["dispute_id"], ids[0]);
    }
);

trace!(payment_methods_attach_expand_charge_and_detach, |t| {
    ctrl(
        &t.api,
        "/_twin/reset",
        json!({"service":"stripe","fixture":"ecommerce_dispute"}),
    )
    .await;
    let seeded = ok(t
        .api
        .stripe("GET", "/v1/payment_methods?type=card&limit=100"))
    .await;
    assert_eq!(list_ids(&seeded, "/v1/payment_methods").len(), 20);
    assert!(
        seeded["data"]
            .as_array()
            .unwrap()
            .iter()
            .all(|pm| pm["customer"].is_string())
    );
    let buyer = customer(&t.api).await;
    let buyer_id = id(&buyer);
    let method = ok(t.api.form(
        "/v1/payment_methods",
        &[
            ("type", "card"),
            ("card[token]", "tok_visa"),
            ("billing_details[name]", "Test Buyer"),
        ],
    ))
    .await;
    assert_eq!(method["card"]["last4"], "4242");
    assert_eq!(method["billing_details"]["name"], "Test Buyer");
    assert!(method["customer"].is_null());
    let pm = id(&method);
    let path = format!("/v1/payment_methods/{pm}");
    let attached = ok(t
        .api
        .form(&format!("{path}/attach"), &[("customer", buyer_id)]))
    .await;
    assert_eq!(attached["customer"], buyer_id);
    assert_eq!(ok(t.api.stripe("GET", &path)).await, attached);
    let other = customer(&t.api).await;
    error(
        t.api
            .form(&format!("{path}/attach"), &[("customer", id(&other))]),
        StatusCode::BAD_REQUEST,
        "invalid_request_error",
    )
    .await;
    error(
        t.api.form(
            "/v1/payment_intents",
            &[
                ("currency", "usd"),
                ("amount", "900"),
                ("customer", id(&other)),
                ("payment_method", pm),
            ],
        ),
        StatusCode::BAD_REQUEST,
        "invalid_request_error",
    )
    .await;
    let list = ok(t.api.stripe(
        "GET",
        &format!("/v1/payment_methods?type=card&customer={buyer_id}"),
    ))
    .await;
    assert_eq!(list_ids(&list, "/v1/payment_methods"), [pm]);

    let expanded = ok(t.api.form(
        &format!("/v1/customers/{buyer_id}?expand[]=invoice_settings.default_payment_method"),
        &[("invoice_settings[default_payment_method]", pm)],
    ))
    .await;
    assert_eq!(
        expanded["invoice_settings"]["default_payment_method"],
        attached
    );
    let intent = ok(t.api.form(
        "/v1/payment_intents",
        &[
            ("currency", "usd"),
            ("amount", "900"),
            ("customer", buyer_id),
            ("payment_method", pm),
            ("confirm", "true"),
            ("expand[]", "latest_charge"),
            ("expand[]", "customer"),
        ],
    ))
    .await;
    assert_eq!(intent["status"], "succeeded");
    assert_eq!(intent["customer"]["id"], buyer_id);
    assert_eq!(intent["latest_charge"]["payment_method"], pm);
    let refund = ok(t.api.form(
        "/v1/refunds",
        &[
            ("charge", id(&intent["latest_charge"])),
            ("expand[]", "charge.customer"),
        ],
    ))
    .await;
    assert_eq!(refund["charge"]["customer"]["id"], buyer_id);
    let raw_intent = ok(t
        .api
        .stripe("GET", &format!("/v1/payment_intents/{}", id(&intent))))
    .await;
    assert_eq!(raw_intent["latest_charge"], intent["latest_charge"]["id"]);
    assert_eq!(raw_intent["customer"], buyer_id);

    let detached = ok(t.api.form(&format!("{path}/detach"), &[])).await;
    assert!(detached["customer"].is_null());
    assert!(detached.get("detached").is_none());
    assert_eq!(ok(t.api.stripe("GET", &path)).await, detached);
    let reattach = error(
        t.api
            .form(&format!("{path}/attach"), &[("customer", buyer_id)]),
        StatusCode::BAD_REQUEST,
        "invalid_request_error",
    )
    .await;
    assert_eq!(reattach["code"], "payment_method_unexpected_state");
});

trace!(
    subscription_clock_bills_trial_and_renewal_and_delivers_webhooks,
    |t| {
        use axum::{Router, http::HeaderMap, routing::post};
        use tokio::{
            net::TcpListener,
            sync::mpsc,
            time::{Duration, timeout},
        };
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/events", listener.local_addr().unwrap());
        let (tx, mut rx) = mpsc::unbounded_channel();
        let app = Router::new().route(
            "/events",
            post(
                move |headers: HeaderMap, axum::Json(body): axum::Json<Value>| {
                    let tx = tx.clone();
                    async move {
                        tx.send((headers, body)).unwrap();
                    }
                },
            ),
        );
        let receiver = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        json_response(send(t.api.request("POST", "/_twin/webhooks").json(&json!({"service":"stripe","url":url,"events":["customer.subscription.created","customer.subscription.updated","invoice.paid"],"secret":"whsec_trial_test"}))).await, StatusCode::CREATED).await;

        let buyer = customer(&t.api).await;
        let plan = product(&t.api, "Trial plan").await;
        let price = price(&t.api, id(&plan), true).await;
        let trial = ok(t.api.form(
            "/v1/subscriptions",
            &[
                ("customer", id(&buyer)),
                ("items[0][price]", id(&price)),
                ("items[0][quantity]", "2"),
                ("trial_period_days", "7"),
                ("payment_behavior", "error_if_incomplete"),
            ],
        ))
        .await;
        let path = format!("/v1/subscriptions/{}?expand[]=latest_invoice", id(&trial));
        let trial_end = trial["trial_start"].as_i64().unwrap() + 7 * 86_400;
        assert_eq!(trial["status"], "trialing");
        assert_eq!(trial["trial_end"], trial_end);
        assert_eq!(trial["current_period_end"], trial_end);
        assert!(trial["latest_invoice"].is_null());
        assert_eq!(
            ok(t.api.stripe("GET", "/v1/charges")).await["data"],
            json!([])
        );
        assert_eq!(
            ok(t.api.stripe("GET", "/v1/invoices")).await["data"],
            json!([])
        );
        ctrl(
            &t.api,
            "/_twin/clock/advance",
            json!({"seconds": 7 * 86_400 - 1}),
        )
        .await;
        assert_eq!(ok(t.api.stripe("GET", &path)).await["status"], "trialing");
        ctrl(&t.api, "/_twin/clock/advance", json!({"seconds": 1})).await;
        let converted = ok(t.api.stripe("GET", &path)).await;
        assert_eq!(converted["status"], "active");
        assert_eq!(converted["current_period_start"], trial_end);
        assert_eq!(converted["current_period_end"], trial_end + 30 * 86_400);
        assert_eq!(converted["latest_invoice"]["status"], "paid");
        assert_eq!(converted["latest_invoice"]["amount_paid"], 1800);
        assert_eq!(converted["latest_invoice"]["subscription"], trial["id"]);

        ctrl(
            &t.api,
            "/_twin/clock/advance",
            json!({"seconds": 30 * 86_400}),
        )
        .await;
        let renewed = ok(t.api.stripe("GET", &path)).await;
        assert_eq!(
            renewed["current_period_start"],
            converted["current_period_end"]
        );
        assert_eq!(renewed["current_period_end"], trial_end + 60 * 86_400);
        assert_eq!(
            renewed["items"]["data"][0]["current_period_end"],
            renewed["current_period_end"]
        );
        assert_eq!(renewed["latest_invoice"]["status"], "paid");
        assert_ne!(
            renewed["latest_invoice"]["id"],
            converted["latest_invoice"]["id"]
        );
        ctrl(&t.api, "/_twin/clock/advance", json!({"seconds": 1})).await;
        assert_eq!(
            list_ids(
                &ok(t.api.stripe("GET", "/v1/invoices")).await,
                "/v1/invoices"
            )
            .len(),
            2
        );

        let mut deliveries = Vec::new();
        for _ in 0..4 {
            let (headers, payload) = timeout(Duration::from_secs(3), rx.recv())
                .await
                .unwrap()
                .unwrap();
            assert!(
                headers["user-agent"]
                    .to_str()
                    .unwrap()
                    .starts_with("Stripe/")
            );
            assert!(
                headers["stripe-signature"]
                    .to_str()
                    .unwrap()
                    .contains(",v1=")
            );
            let stored = ok(t.api.stripe("GET", &format!("/v1/events/{}", id(&payload)))).await;
            assert_eq!(stored, payload);
            deliveries.push(payload);
        }
        assert!(
            deliveries
                .iter()
                .any(|event| event["type"] == "customer.subscription.updated"
                    && event["data"]["object"]["status"] == "active")
        );
        assert!(
            deliveries
                .iter()
                .any(|event| event["type"] == "customer.subscription.created"
                    && event["data"]["object"] == trial)
        );
        for sub in [&converted, &renewed] {
            assert!(
                deliveries
                    .iter()
                    .any(|event| event["type"] == "invoice.paid"
                        && event["data"]["object"] == sub["latest_invoice"])
            );
        }
        receiver.abort();
    }
);

trace!(customer_search_and_scoped_payment_methods, |t| {
    let buyer = ok(t.api.form(
        "/v1/customers",
        &[
            ("email", "buyer+ops@example.test"),
            ("name", "O'Neil AND Co"),
            ("metadata[team]", "billing"),
        ],
    ))
    .await;
    let other = ok(t.api.form(
        "/v1/customers",
        &[
            ("email", "buyer+ops@example.test"),
            ("name", "O'Neil AND Co"),
            ("metadata[team]", "support"),
        ],
    ))
    .await;
    let search = |query: &str| {
        t.api
            .stripe("GET", "/v1/customers/search")
            .query(&[("query", query)])
    };
    let matches = ok(search(r#"email:'BUYER+ops@example.test' AND name:'O\'Neil AND Co' AND metadata["team"]:'billing'"#)).await;
    assert_eq!(matches["object"], "search_result");
    assert_eq!(matches["has_more"], false);
    assert_eq!(matches["data"], json!([buyer]));
    let malformed = error(
        search("email:'unclosed"),
        StatusCode::BAD_REQUEST,
        "invalid_request_error",
    )
    .await;
    assert_eq!(malformed["param"], "query");

    let attached = ok(t.api.form(
        "/v1/payment_methods/pm_card_visa/attach",
        &[("customer", id(&buyer))],
    ))
    .await;
    ok(t.api.form(
        "/v1/payment_methods/pm_card_visa/attach",
        &[("customer", id(&other))],
    ))
    .await;
    let methods = format!("/v1/customers/{}/payment_methods", id(&buyer));
    assert_eq!(
        list_ids(&ok(t.api.stripe("GET", &methods)).await, &methods),
        [id(&attached)]
    );
    let cards = ok(t.api.stripe("GET", &format!("{methods}?type=card"))).await;
    assert_eq!(cards["data"], json!([attached]));
    assert_eq!(
        ok(t.api.stripe("GET", &format!("{methods}?type=sepa_debit"))).await["data"],
        json!([])
    );
    ok(t.api
        .stripe("DELETE", &format!("/v1/customers/{}", id(&buyer))))
    .await;
    assert_eq!(
        ok(search("metadata['team']:'billing'")).await["data"],
        json!([])
    );
    error(
        t.api.stripe("GET", &methods),
        StatusCode::NOT_FOUND,
        "invalid_request_error",
    )
    .await;
});

trace!(checkout_sessions_and_setup_intent_confirmation, |t| {
    let buyer = customer(&t.api).await;
    let product = product(&t.api, "Checkout product").await;
    let one_time = price(&t.api, id(&product), false).await;
    let recurring = price(&t.api, id(&product), true).await;
    for (mode, price) in [
        ("payment", Some(&one_time)),
        ("subscription", Some(&recurring)),
        ("setup", None),
    ] {
        let mut form = vec![
            ("mode", mode),
            ("customer", id(&buyer)),
            (
                "success_url",
                "https://example.test/success?session_id={CHECKOUT_SESSION_ID}",
            ),
            ("cancel_url", "https://example.test/cancel"),
        ];
        if let Some(price) = price {
            form.extend([
                ("line_items[0][price]", id(price)),
                ("line_items[0][quantity]", "3"),
            ]);
        }
        let session = ok(t.api.form("/v1/checkout/sessions", &form)).await;
        assert!(id(&session).starts_with("cs_test_"));
        assert_eq!(session["object"], "checkout.session");
        assert_eq!(session["status"], "open");
        assert_eq!(session["mode"], mode);
        assert_eq!(session["customer"], buyer["id"]);
        assert_eq!(session["cancel_url"], "https://example.test/cancel");
        assert_eq!(
            session["url"],
            format!("https://checkout.stripe.com/c/pay/{}", id(&session))
        );
        if let Some(price) = price {
            assert_eq!(session["line_items"]["data"][0]["price"]["id"], price["id"]);
            assert_eq!(session["amount_total"], 2700);
        } else {
            assert!(session["amount_total"].is_null());
            assert_eq!(session["line_items"]["data"], json!([]));
        }
        let path = format!("/v1/checkout/sessions/{}?expand[]=line_items", id(&session));
        assert_eq!(ok(t.api.stripe("GET", &path)).await, session);
    }
    assert_eq!(
        ok(t.api.stripe("GET", "/v1/charges")).await["data"],
        json!([])
    );

    let setup = ok(t.api.form(
        "/v1/setup_intents",
        &[("customer", id(&buyer)), ("usage", "off_session")],
    ))
    .await;
    let path = format!("/v1/setup_intents/{}", id(&setup));
    assert_eq!(setup["status"], "requires_payment_method");
    assert_eq!(ok(t.api.stripe("GET", &path)).await, setup);
    let confirm = format!("{path}/confirm");
    error(
        t.api
            .form(&confirm, &[("payment_method", "pm_card_chargeDeclined")]),
        StatusCode::PAYMENT_REQUIRED,
        "card_error",
    )
    .await;
    let failed = ok(t.api.stripe("GET", &path)).await;
    assert_eq!(failed["status"], "requires_payment_method");
    assert_eq!(failed["last_setup_error"]["code"], "card_declined");
    let succeeded = ok(t.api.form(&confirm, &[("payment_method", "pm_card_visa")])).await;
    assert_eq!(succeeded["status"], "succeeded");
    let methods = format!("/v1/customers/{}/payment_methods", id(&buyer));
    let methods = list_ids(&ok(t.api.stripe("GET", &methods)).await, &methods);
    assert_eq!(methods, [succeeded["payment_method"].as_str().unwrap()]);
    assert_eq!(ok(t.api.stripe("GET", &path)).await, succeeded);
});

trace!(refund_expansion_and_multi_currency_balance, |t| {
    let pay = |currency, capture| {
        t.api.form(
            "/v1/payment_intents",
            &[
                ("amount", "1000"),
                ("currency", currency),
                ("payment_method", "pm_card_visa"),
                ("capture_method", capture),
                ("confirm", "true"),
            ],
        )
    };
    let usd = ok(pay("usd", "automatic")).await;
    ok(pay("eur", "automatic")).await;
    let authorization = ok(pay("usd", "manual")).await;
    assert_eq!(authorization["status"], "requires_capture");
    let refund = ok(t.api.form(
        "/v1/refunds",
        &[("payment_intent", id(&usd)), ("amount", "350")],
    ))
    .await;
    let charge = usd["latest_charge"].as_str().unwrap();
    let charge_path = format!("/v1/charges/{charge}");
    assert!(
        ok(t.api.stripe("GET", &charge_path))
            .await
            .get("refunds")
            .is_none()
    );
    let expanded_charge = ok(t
        .api
        .stripe("GET", &format!("{charge_path}?expand[]=refunds")))
    .await;
    let expanded_intent = ok(t.api.stripe(
        "GET",
        &format!(
            "/v1/payment_intents/{}?expand[]=refunds&expand[]=latest_charge.refunds",
            id(&usd)
        ),
    ))
    .await;
    assert_eq!(expanded_charge["refunds"]["data"], json!([refund]));
    assert_eq!(expanded_intent["refunds"]["data"], json!([refund]));
    assert_eq!(expanded_intent["latest_charge"], expanded_charge);
    let balance = ok(t.api.stripe("GET", "/v1/balance")).await;
    assert_eq!(balance["object"], "balance");
    assert_eq!(balance["pending"], json!([]));
    assert_eq!(
        balance["available"],
        json!([
            {"currency":"eur","amount":1000,"source_types":{"card":1000}},
            {"currency":"usd","amount":650,"source_types":{"card":650}},
        ])
    );
});

trace!(renewal_decline_retry_and_period_end_cancellation, |t| {
    use axum::{Router, http::HeaderMap, routing::post};
    use tokio::{
        net::TcpListener,
        sync::mpsc,
        time::{Duration, timeout},
    };

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/events", listener.local_addr().unwrap());
    let (tx, mut rx) = mpsc::unbounded_channel();
    let app = Router::new().route(
        "/events",
        post(
            move |headers: HeaderMap, axum::Json(event): axum::Json<Value>| async move {
                tx.send((headers, event)).unwrap();
            },
        ),
    );
    let receiver = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    json_response(send(t.api.request("POST", "/_twin/webhooks").json(&json!({
        "service":"stripe", "url":url, "events":["invoice.payment_failed", "customer.subscription.deleted"],
        "secret":"whsec_dunning_test"
    }))).await, StatusCode::CREATED).await;

    let plan = product(&t.api, "Monthly plan").await;
    let price = price(&t.api, id(&plan), true).await;
    let buyer = customer(&t.api).await;
    let buyer_path = format!("/v1/customers/{}", id(&buyer));
    ok(t.api.form(
        &buyer_path,
        &[("invoice_settings[default_payment_method]", "pm_card_visa")],
    ))
    .await;
    let create = || {
        t.api.form(
            "/v1/subscriptions",
            &[("customer", id(&buyer)), ("items[0][price]", id(&price))],
        )
    };
    let sub = ok(create()).await;
    let scheduled = ok(create()).await;
    let immediate = ok(create()).await;
    let sub_path = format!("/v1/subscriptions/{}", id(&sub));
    let scheduled_path = format!("/v1/subscriptions/{}", id(&scheduled));
    let immediate_path = format!("/v1/subscriptions/{}", id(&immediate));
    let canceled = ok(t.api.stripe("DELETE", &immediate_path)).await;
    assert_eq!(canceled["status"], "canceled");
    assert_eq!(canceled["canceled_at"], immediate["created"]);
    assert_eq!(ok(t.api.stripe("DELETE", &immediate_path)).await, canceled);
    let scheduled = ok(t
        .api
        .form(&scheduled_path, &[("cancel_at_period_end", "true")]))
    .await;
    assert_eq!(scheduled["status"], "active");
    assert_eq!(scheduled["cancel_at"], scheduled["current_period_end"]);

    let item_id = id(&sub["items"]["data"][0]);
    let updated = ok(t.api.form(
        &sub_path,
        &[
            ("items[0][id]", item_id),
            ("items[0][quantity]", "2"),
            ("metadata[owner]", "billing"),
        ],
    ))
    .await;
    assert_eq!(updated["items"]["data"][0]["id"], item_id);
    assert_eq!(updated["items"]["data"][0]["quantity"], 2);
    assert_eq!(updated["metadata"]["owner"], "billing");
    let update_events = ok(t
        .api
        .stripe("GET", "/v1/events?type=customer.subscription.updated"))
    .await;
    assert_eq!(update_events["data"][0]["data"]["object"], updated);
    ok(t.api.form(
        &buyer_path,
        &[(
            "invoice_settings[default_payment_method]",
            "pm_card_chargeDeclined",
        )],
    ))
    .await;

    ctrl(
        &t.api,
        "/_twin/clock/advance",
        json!({"seconds":30*86_400-1}),
    )
    .await;
    assert_eq!(
        ok(t.api.stripe("GET", &scheduled_path)).await["status"],
        "active"
    );
    ctrl(&t.api, "/_twin/clock/advance", json!({"seconds":1})).await;
    let renewed = ok(t
        .api
        .stripe("GET", &format!("{sub_path}?expand[]=latest_invoice")))
    .await;
    let failed = &renewed["latest_invoice"];
    assert_eq!(renewed["status"], "past_due");
    assert_eq!(failed["status"], "open");
    assert_eq!(failed["attempt_count"], 1);
    assert_eq!(failed["amount_remaining"], 1800);
    assert_eq!(failed["amount_paid"], 0);
    let ended = ok(t.api.stripe("GET", &scheduled_path)).await;
    assert_eq!(ended["status"], "canceled");
    assert_eq!(ended["ended_at"], scheduled["current_period_end"]);
    assert_eq!(ended["latest_invoice"], scheduled["latest_invoice"]);
    assert_eq!(
        ok(t.api.stripe("GET", "/v1/invoices")).await["data"]
            .as_array()
            .unwrap()
            .len(),
        4
    );

    let mut objects = Vec::new();
    for _ in 0..3 {
        let (headers, event) = timeout(Duration::from_secs(3), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(
            headers["stripe-signature"]
                .to_str()
                .unwrap()
                .contains(",v1=")
        );
        assert!(
            headers["user-agent"]
                .to_str()
                .unwrap()
                .starts_with("Stripe/")
        );
        assert_eq!(
            ok(t.api.stripe("GET", &format!("/v1/events/{}", id(&event)))).await,
            event
        );
        objects.push(event["data"]["object"].clone());
    }
    assert!(objects.contains(failed));
    assert!(objects.contains(&ended));
    assert!(objects.contains(&canceled));
    receiver.abort();

    let updated = ok(t
        .api
        .form(&sub_path, &[("default_payment_method", "pm_card_visa")]))
    .await;
    assert_eq!(updated["default_payment_method"], "pm_card_visa");
    let paid = ok(t.api.form(&format!("/v1/invoices/{}/pay", id(failed)), &[])).await;
    assert_eq!(paid["status"], "paid");
    assert_eq!(paid["attempt_count"], 2);
    assert_eq!(ok(t.api.stripe("GET", &sub_path)).await["status"], "active");
});

trace!(
    chaos_validates_templates_and_replays_committed_confirmation,
    |t| {
        let invalid = json_response(send(t.api.request("POST", "/_twin/chaos").json(&json!({"service":"stripe","fail_after_commit_once":{"POST /v1/payment_intents/pi_example/confirm":1}}))).await, StatusCode::BAD_REQUEST).await;
        for operation in [
            "POST /v1/refunds",
            "POST /v1/payment_intents",
            "POST /v1/payment_intents/{id}/confirm",
            "POST /v1/subscriptions",
            "POST /v1/customers",
            "POST /v1/disputes/{id}",
            "POST /v1/payment_methods/{id}/attach",
        ] {
            assert!(
                invalid["valid_operations"]
                    .as_array()
                    .unwrap()
                    .contains(&json!(operation))
            );
        }
        let pay = payment(&t.api, "900").await;
        ctrl(&t.api, "/_twin/chaos", json!({"service":"stripe","fail_after_commit_once":{"POST /v1/payment_intents/{id}/confirm":1}})).await;
        let path = format!("/v1/payment_intents/{}/confirm", id(&pay));
        let confirm = || {
            t.api
                .form(&path, &[("payment_method", "pm_card_visa")])
                .header("Idempotency-Key", "confirm-once")
        };
        error(confirm(), StatusCode::BAD_GATEWAY, "api_error").await;
        let persisted = ok(t
            .api
            .stripe("GET", &format!("/v1/payment_intents/{}", id(&pay))))
        .await;
        assert_eq!(persisted["status"], "succeeded");
        let response = send(confirm()).await;
        assert_eq!(response.headers()["idempotent-replayed"], "true");
        assert_eq!(json_response(response, StatusCode::OK).await, persisted);
        assert_eq!(
            list_ids(&ok(t.api.stripe("GET", "/v1/charges")).await, "/v1/charges").len(),
            1
        );
    }
);
