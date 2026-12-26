mod expand;
mod form;

pub(crate) use form::{fields, flag, integer, metadata, required, text};

use crate::{Resource, billing, checkout, disputes, payment_methods, payments, resources, webhook};
use axum::{
    Json, body, extract,
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use expand::{expand, parse_expansions};
use form::{canonical, parse_body, parse_form};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{sync::Arc, time::Duration};
use twingym_core::{CoreError, IdempotencyRecord, World};

const SERVICE: &str = "stripe";
const TTL: i64 = 86_400;
pub(crate) const CHAOS_OPERATIONS: &[&str] = &[
    "POST /v1/customers",
    "POST /v1/customers/{id}",
    "POST /v1/products",
    "POST /v1/prices",
    "POST /v1/payment_intents",
    "POST /v1/payment_intents/{id}/confirm",
    "POST /v1/payment_intents/{id}/capture",
    "POST /v1/payment_intents/{id}/cancel",
    "POST /v1/refunds",
    "POST /v1/subscriptions",
    "POST /v1/subscriptions/{id}",
    "POST /v1/checkout/sessions",
    "POST /v1/setup_intents",
    "POST /v1/setup_intents/{id}/confirm",
    "POST /v1/invoices",
    "POST /v1/invoices/{id}/finalize",
    "POST /v1/invoices/{id}/pay",
    "POST /v1/disputes/{id}",
    "POST /v1/disputes/{id}/close",
    "POST /v1/payment_methods",
    "POST /v1/payment_methods/{id}/attach",
    "POST /v1/payment_methods/{id}/detach",
    "POST /v1/webhook_endpoints",
    "DELETE /v1/customers/{id}",
    "DELETE /v1/subscriptions/{id}",
];

fn chaos_operation(method: &Method, path: &str) -> Option<&'static str> {
    CHAOS_OPERATIONS.iter().copied().find(|op| {
        let (verb, template) = op.split_once(' ').unwrap();
        if verb != method.as_str() {
            return false;
        }
        if let Some((prefix, suffix)) = template.split_once("{id}") {
            return path
                .strip_prefix(prefix)
                .and_then(|tail| tail.strip_suffix(suffix))
                .is_some_and(|id| !id.is_empty() && !id.contains('/'));
        }
        path == template
    })
}

pub(crate) type Result<T = Value> = std::result::Result<T, Error>;

pub(crate) struct Error {
    status: StatusCode,
    kind: &'static str,
    code: Option<&'static str>,
    message: String,
    param: Option<String>,
}

impl Error {
    pub(super) fn new(
        status: StatusCode,
        kind: &'static str,
        code: Option<&'static str>,
        message: impl Into<String>,
        param: Option<&str>,
    ) -> Self {
        Self {
            status,
            kind,
            code,
            message: message.into(),
            param: param.map(str::to_owned),
        }
    }
    pub(crate) fn invalid(code: &'static str, param: &str, message: impl Into<String>) -> Self {
        Self::new(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            Some(code),
            message,
            Some(param),
        )
    }
    pub(crate) fn missing(param: &str) -> Self {
        Self::invalid(
            "parameter_missing",
            param,
            format!("Missing required param: {param}."),
        )
    }
    pub(crate) fn invalid_value(param: &str) -> Self {
        Self::invalid(
            "parameter_invalid_value",
            param,
            format!("Invalid value for {param}."),
        )
    }
    pub(crate) fn not_found(kind: &str, id: &str, param: Option<&str>) -> Self {
        Self::new(
            StatusCode::NOT_FOUND,
            "invalid_request_error",
            Some("resource_missing"),
            format!("No such {kind}: '{id}'"),
            param,
        )
    }
    pub(crate) fn decline(param: &str) -> Self {
        Self::new(
            StatusCode::PAYMENT_REQUIRED,
            "card_error",
            Some("card_declined"),
            "Your card was declined.",
            Some(param),
        )
    }
    fn auth() -> Self {
        Self::new(
            StatusCode::UNAUTHORIZED,
            "invalid_request_error",
            None,
            "A valid test API key is required. Authenticate with Bearer or HTTP Basic authentication.",
            None,
        )
    }
    fn route() -> Self {
        Self::new(
            StatusCode::NOT_FOUND,
            "invalid_request_error",
            None,
            "Unrecognized request URL or method.",
            None,
        )
    }
    pub(crate) fn body(self) -> Value {
        let mut error = json!({"type": self.kind, "message": self.message});
        if let Some(code) = self.code {
            error["code"] = json!(code);
        }
        if let Some(param) = self.param {
            error["param"] = json!(param);
        }
        if self.code == Some("card_declined") {
            error["decline_code"] = json!("generic_decline");
        }
        json!({"error": error})
    }
}

impl From<CoreError> for Error {
    fn from(_: CoreError) -> Self {
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "api_error",
            None,
            "An internal error occurred.",
            None,
        )
    }
}

#[derive(Clone)]
pub(crate) struct State {
    pub(crate) world: Arc<World>,
    deliveries: webhook::Delivery,
}

impl State {
    pub(crate) fn new(world: Arc<World>) -> Self {
        Self {
            world,
            deliveries: webhook::Delivery::from_env(),
        }
    }
}

pub(crate) struct Context<'a> {
    pub(crate) world: &'a World,
    request_id: &'a str,
    key: Option<&'a str>,
    events: Vec<Value>,
}

impl Context<'_> {
    pub(crate) fn save(&self, resource: Resource, object: &Value) -> Result<()> {
        Ok(resource.put(self.world, object)?)
    }

    pub(crate) fn get(&self, resource: Resource, id: &str, param: &str) -> Result {
        let object = self.world.get(resource.table(), id)?;
        object
            .filter(|obj| param == "id" || obj["deleted"] != true)
            .ok_or_else(|| Error::not_found(resource.spec().1, id, Some(param)))
    }

    pub(crate) fn event(&mut self, kind: &str, object: &Value) -> Result<()> {
        self.events.push(record_event(
            self.world,
            kind,
            object,
            Some(self.request_id),
            self.key,
        )?);
        Ok(())
    }
}

pub(crate) fn record_event(
    world: &World,
    kind: &str,
    object: &Value,
    request_id: Option<&str>,
    key: Option<&str>,
) -> std::result::Result<Value, CoreError> {
    let mut event = Resource::Event.object(world);
    fields(
        &mut event,
        json!({"type":kind, "api_version":"2024-06-20", "data":{"object":object},
        "pending_webhooks":0, "request":{"id":request_id,"idempotency_key":key}}),
    );
    Resource::Event.put(world, &event)?;
    world.emit_webhook(SERVICE, kind, &event)?;
    Ok(event)
}

pub(crate) async fn handle(
    extract::State(state): extract::State<State>,
    req: extract::Request,
) -> Response {
    let (parts, request_body) = req.into_parts();
    let credential = credential(&parts.headers);
    let request_id = state.world.next_id("req");
    let path = parts.uri.path();
    let mut replayed = false;
    let mut fault = None;
    let outcome = async {
        let credential = credential.ok_or_else(Error::auth)?;
        let latency = state.world.chaos_latency_ms(SERVICE);
        if latency != 0 {
            tokio::time::sleep(Duration::from_millis(latency)).await;
        }
        let query = parse_form(parts.uri.query().unwrap_or_default())?;
        let body = if parts.method == Method::POST {
            let bytes = body::to_bytes(request_body, 256 * 1024)
                .await
                .map_err(|_| {
                    Error::new(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        "invalid_request_error",
                        None,
                        "Request body is too large or unreadable.",
                        None,
                    )
                })?;
            parse_body(&parts.headers, &bytes)?
        } else {
            json!({})
        };
        let key = if parts.method == Method::POST {
            idempotency_key(&parts.headers)?
        } else {
            None
        };
        let mut ctx = Context {
            world: &state.world,
            request_id: &request_id,
            key,
            events: vec![],
        };
        let _serial = state.world.lock_op();
        let result = execute(
            &mut ctx,
            &parts.method,
            path,
            &query,
            &body,
            &credential,
            &mut replayed,
            &mut fault,
        );
        state.deliveries.enqueue(&state.world, ctx.events);
        result
    }
    .await;
    let (status, payload) = outcome.unwrap_or_else(|err| (err.status, err.body()));
    let _ = state.world.record_request(
        SERVICE,
        parts.method.as_str(),
        path,
        status.as_u16(),
        &request_id,
        replayed,
        fault,
    );
    let mut response = (status, Json(payload)).into_response();
    response
        .headers_mut()
        .insert("Request-Id", HeaderValue::from_str(&request_id).unwrap());
    if replayed {
        response
            .headers_mut()
            .insert("Idempotent-Replayed", HeaderValue::from_static("true"));
    }
    if status == StatusCode::TOO_MANY_REQUESTS {
        response
            .headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
    }
    response
}

#[allow(clippy::too_many_arguments)]
fn execute(
    ctx: &mut Context<'_>,
    method: &Method,
    path: &str,
    query: &Value,
    body: &Value,
    credential: &str,
    replayed: &mut bool,
    fault: &mut Option<&'static str>,
) -> Result<(StatusCode, Value)> {
    let now = ctx.world.now();
    let day = now.div_euclid(TTL);
    let current = format!("{credential}:{day}");
    let hash = ctx
        .key
        .map(|_| digest(canonical(&json!([query, body])).to_string()));
    if let (Some(key), Some(hash)) = (ctx.key, &hash) {
        for bucket in [&current, &format!("{credential}:{}", day - 1)] {
            if let Some(record) = ctx.world.get_idempotency(SERVICE, bucket, key)? {
                if now.saturating_sub(record.created_at) >= TTL {
                    continue;
                }
                if record.method != method.as_str()
                    || record.path != path
                    || &record.params_hash != hash
                {
                    return Err(Error::new(
                        StatusCode::BAD_REQUEST,
                        "idempotency_error",
                        None,
                        "Keys for idempotent requests can only be used with the same parameters and endpoint.",
                        None,
                    ));
                }
                *replayed = true;
                return Ok((
                    StatusCode::from_u16(record.status).map_err(|_| Error::route())?,
                    serde_json::from_str(&record.body).map_err(CoreError::from)?,
                ));
            }
        }
    }
    if ctx.world.should_rate_limit(SERVICE) {
        *fault = Some("rate_limit");
        return Err(Error::new(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limit_error",
            None,
            "Too many requests made to the API too quickly.",
            None,
        ));
    }
    let expansions = parse_expansions(query, body)?;
    let result = dispatch(ctx, method, path, query, body);
    let (status, payload) = match result {
        Ok(mut payload) => {
            for path in expansions {
                expand(ctx.world, &mut payload, &path)?;
            }
            (StatusCode::OK, payload)
        }
        Err(err) if err.status == StatusCode::PAYMENT_REQUIRED => (err.status, err.body()),
        Err(err) => return Err(err),
    };
    if let (Some(key), Some(hash)) = (ctx.key, hash) {
        ctx.world.save_idempotency(&IdempotencyRecord {
            service: SERVICE.into(),
            credential: current,
            key: key.into(),
            method: method.to_string(),
            path: path.into(),
            params_hash: hash,
            status: status.as_u16(),
            body: payload.to_string(),
            created_at: now,
        })?;
    }
    if status.is_success()
        && chaos_operation(method, path)
            .is_some_and(|operation| ctx.world.should_fail_after_commit(SERVICE, operation))
    {
        *fault = Some("fail_after_commit");
        return Err(Error::new(
            StatusCode::BAD_GATEWAY,
            "api_error",
            None,
            "The upstream server did not return a valid response.",
            None,
        ));
    }
    Ok((status, payload))
}

fn dispatch(
    ctx: &mut Context<'_>,
    method: &Method,
    path: &str,
    query: &Value,
    body: &Value,
) -> Result {
    let path = path.strip_prefix("/v1/").ok_or_else(Error::route)?;
    if method == Method::GET && path == "balance" {
        return payments::balance(ctx.world);
    }
    let mut parts = path.split('/');
    let first = parts.next().unwrap_or_default();
    let collection = if first == "checkout" && parts.next() == Some("sessions") {
        "checkout/sessions"
    } else {
        first
    };
    let resource = Resource::ALL
        .into_iter()
        .find(|r| r.spec().0 == collection)
        .ok_or_else(Error::route)?;
    let id = parts.next();
    let action = parts.next();
    if parts.next().is_some() || id == Some("") {
        return Err(Error::route());
    }
    match (method, resource, id, action) {
        (&Method::GET, Resource::Customer, Some("search"), None) => {
            resources::search_customers(ctx, query)
        }
        (&Method::GET, Resource::Customer, Some(id), Some("payment_methods")) => {
            resources::customer_payment_methods(ctx, id, query)
        }
        (&Method::GET, _, None, None) => resources::list(ctx, resource, query),
        (&Method::GET, _, Some(id), None) => Ok(webhook::public_object(
            ctx.get(resource, id, "id")?,
            resource,
        )),
        (&Method::POST, Resource::Customer, id, None) => resources::customer(ctx, id, body),
        (&Method::DELETE, Resource::Customer, Some(id), None) => {
            resources::delete_customer(ctx, id)
        }
        (&Method::POST, Resource::Product, None, None) => resources::product(ctx, body),
        (&Method::POST, Resource::Price, None, None) => resources::price(ctx, body),
        (&Method::POST, Resource::PaymentIntent, None, None) => payments::create_intent(ctx, body),
        (&Method::POST, Resource::PaymentIntent, Some(id), Some("confirm")) => {
            payments::confirm(ctx, id, body)
        }
        (&Method::POST, Resource::PaymentIntent, Some(id), Some("capture")) => {
            payments::capture(ctx, id, body)
        }
        (&Method::POST, Resource::PaymentIntent, Some(id), Some("cancel")) => {
            payments::cancel(ctx, id, body)
        }
        (&Method::POST, Resource::Refund, None, None) => payments::refund(ctx, body),
        (&Method::POST, Resource::Dispute, Some(id), None) => disputes::update(ctx, id, body),
        (&Method::POST, Resource::Dispute, Some(id), Some("close")) => disputes::close(ctx, id),
        (&Method::POST, Resource::PaymentMethod, None, None) => payment_methods::create(ctx, body),
        (&Method::POST, Resource::PaymentMethod, Some(id), Some("attach")) => {
            payment_methods::attach(ctx, id, body)
        }
        (&Method::POST, Resource::PaymentMethod, Some(id), Some("detach")) => {
            payment_methods::detach(ctx, id)
        }
        (&Method::POST, Resource::CheckoutSession, None, None) => {
            checkout::create_session(ctx, body)
        }
        (&Method::POST, Resource::SetupIntent, None, None) => {
            checkout::create_setup_intent(ctx, body)
        }
        (&Method::POST, Resource::SetupIntent, Some(id), Some("confirm")) => {
            checkout::confirm_setup_intent(ctx, id, body)
        }
        (&Method::POST, Resource::Subscription, None, None) => billing::subscribe(ctx, body),
        (&Method::POST, Resource::Subscription, Some(id), None) => {
            billing::update_subscription(ctx, id, body)
        }
        (&Method::DELETE, Resource::Subscription, Some(id), None) => {
            billing::cancel_subscription(ctx, id)
        }
        (&Method::POST, Resource::Invoice, None, None) => billing::invoice(ctx, body),
        (&Method::POST, Resource::Invoice, Some(id), Some("finalize")) => {
            billing::finalize_invoice(ctx, id)
        }
        (&Method::POST, Resource::Invoice, Some(id), Some("pay")) => {
            billing::pay_invoice(ctx, id, body)
        }
        (&Method::POST, Resource::WebhookEndpoint, None, None) => webhook::register(ctx, body),
        _ => Err(Error::route()),
    }
}

fn idempotency_key(headers: &HeaderMap) -> Result<Option<&str>> {
    headers
        .get("Idempotency-Key")
        .map(|value| {
            let key = value
                .to_str()
                .map_err(|_| Error::invalid_value("Idempotency-Key"))?;
            if key.is_empty() || key.len() > 255 {
                return Err(Error::invalid_value("Idempotency-Key"));
            }
            Ok(key)
        })
        .transpose()
}

fn credential(headers: &HeaderMap) -> Option<String> {
    let (scheme, value) = headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .split_once(' ')?;
    let decoded;
    let key = if scheme.eq_ignore_ascii_case("bearer") {
        value
    } else if scheme.eq_ignore_ascii_case("basic") {
        decoded = decode_basic(value)?;
        let (key, _) = std::str::from_utf8(&decoded).ok()?.split_once(':')?;
        key
    } else {
        return None;
    };
    let suffix = key.strip_prefix("sk_test_")?;
    (!suffix.is_empty()
        && suffix
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_'))
    .then(|| digest(key))
}

fn decode_basic(value: &str) -> Option<Vec<u8>> {
    let text = value.trim_end_matches('=');
    let padding = value.len() - text.len();
    if padding > 2 || (padding != 0 && !value.len().is_multiple_of(4)) || text.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let mut bits = 0;
    let mut buf = 0_u16;
    for c in text.bytes() {
        let n = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        buf = (buf << 6) | u16::from(n);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
    (buf & ((1 << bits) - 1) == 0).then_some(out)
}

fn digest(value: impl AsRef<[u8]>) -> String {
    hex::encode(Sha256::digest(value))
}
