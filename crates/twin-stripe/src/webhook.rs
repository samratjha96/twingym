use crate::{
    Resource,
    wire::{Context, Error, Result, fields, metadata, required, text},
};
use hmac::{Hmac, Mac};
use reqwest::{Client, Url};
use serde_json::{Value, json};
use sha2::Sha256;
use std::{
    net::IpAddr,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::sync::Semaphore;
use twingym_core::World;

pub(crate) fn public_object(mut obj: Value, resource: Resource) -> Value {
    match resource {
        Resource::WebhookEndpoint => {
            obj.as_object_mut().unwrap().remove("secret");
        }
        Resource::PaymentMethod => {
            let fields = obj.as_object_mut().unwrap();
            fields.remove("detached");
            fields.remove("declines");
        }
        _ => (),
    }
    obj
}

pub(crate) fn register(ctx: &Context<'_>, params: &Value) -> Result {
    let url = endpoint_url(required(params, "url")?).ok_or_else(|| Error::invalid_value("url"))?;
    let events = params["enabled_events"]
        .as_array()
        .filter(|values| !values.is_empty())
        .ok_or_else(|| Error::missing("enabled_events"))?;
    if events.len() > 100
        || events.iter().any(|event| {
            !event.as_str().is_some_and(|name| {
                name == "*"
                    || (name.contains('.')
                        && name.len() <= 100
                        && name
                            .bytes()
                            .all(|b| b.is_ascii_lowercase() || matches!(b, b'.' | b'_')))
            })
        })
    {
        return Err(Error::invalid_value("enabled_events"));
    }
    if ctx.world.list(Resource::WebhookEndpoint.table())?.len() >= 16 {
        return Err(Error::invalid(
            "webhook_limit_reached",
            "url",
            "At most 16 webhook endpoints can be registered.",
        ));
    }
    let mut obj = Resource::WebhookEndpoint.object(ctx.world);
    fields(
        &mut obj,
        json!({"url":url.as_str(),"enabled_events":events,"status":"enabled", "application":null,
        "api_version":text(params,"api_version")?,"description":text(params,"description")?,
        "metadata":metadata(params,&json!({}))?,"secret":ctx.world.next_id("whsec")}),
    );
    ctx.save(Resource::WebhookEndpoint, &obj)?;
    Ok(obj)
}

fn endpoint_url(value: &str) -> Option<Url> {
    let url = Url::parse(value).ok()?;
    (matches!(url.scheme(), "http" | "https")
        && url.host().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none())
    .then_some(url)
}

fn approved_origin(value: &str) -> Option<String> {
    let url = endpoint_url(value)?;
    let ip: IpAddr = url.host_str()?.trim_matches(['[', ']']).parse().ok()?;
    (ip.is_loopback() && url.path() == "/" && url.query().is_none())
        .then(|| url.origin().ascii_serialization())
}

#[derive(Clone)]
pub(crate) struct Delivery(Option<Arc<Sink>>);

struct Sink {
    origin: String,
    client: Client,
    permits: Arc<Semaphore>,
}

impl Delivery {
    pub(crate) fn from_env() -> Self {
        Self::for_origin(&std::env::var("TWINGYM_STRIPE_WEBHOOK_ORIGIN").unwrap_or_default())
    }

    fn for_origin(value: &str) -> Self {
        let sink = approved_origin(value).and_then(|origin| {
            let client = Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(2))
                .build()
                .ok()?;
            Some(Arc::new(Sink {
                origin,
                client,
                permits: Arc::new(Semaphore::new(32)),
            }))
        });
        Self(sink)
    }

    pub(crate) fn enqueue(&self, world: &World, events: Vec<Value>) {
        let Some(sink) = &self.0 else {
            return;
        };
        if events.is_empty() {
            return;
        }
        let Ok(permit) = sink.permits.clone().try_acquire_owned() else {
            return;
        };
        let Ok(endpoints) = world.list(Resource::WebhookEndpoint.table()) else {
            return;
        };
        let endpoints: Vec<_> = endpoints
            .into_iter()
            .filter_map(|obj| {
                let url = endpoint_url(obj["url"].as_str()?)?;
                if url.origin().ascii_serialization() != sink.origin || obj["status"] != "enabled" {
                    return None;
                }
                Some((
                    url,
                    obj["secret"].as_str()?.to_owned(),
                    obj["enabled_events"].as_array()?.clone(),
                ))
            })
            .collect();
        if endpoints.is_empty() {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let sink = sink.clone();
        runtime.spawn(async move {
            let _permit = permit;
            for event in events {
                let payload = event.to_string();
                for (url, secret, types) in &endpoints {
                    if types
                        .iter()
                        .any(|kind| kind == "*" || kind == &event["type"])
                    {
                        // Signature freshness is checked against the receiver's wall clock, even
                        // when the event itself comes from a rewound virtual clock.
                        let timestamp = delivery_timestamp();
                        let _ = sink
                            .client
                            .post(url.clone())
                            .header("Stripe-Signature", signature(secret, timestamp, &payload))
                            .header("Content-Type", "application/json")
                            .body(payload.clone())
                            .send()
                            .await;
                    }
                }
            }
        });
    }
}

fn delivery_timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn signature(secret: &str, timestamp: u64, payload: &str) -> String {
    let mut mac =
        Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key length");
    mac.update(format!("{timestamp}.{payload}").as_bytes());
    format!(
        "t={timestamp},v1={}",
        hex::encode(mac.finalize().into_bytes())
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, routing::post};
    use std::sync::Mutex;
    use tokio::{sync::oneshot, time::timeout};
    use twingym_core::Twin;

    #[tokio::test]
    async fn signed_webhook_filters_events_and_sends_exact_payload() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:5132")
            .await
            .unwrap();
        let (tx, rx) = oneshot::channel();
        let tx = Arc::new(Mutex::new(Some(tx)));
        let app = Router::new().route(
            "/hook",
            post(move |headers: axum::http::HeaderMap, body: String| {
                let tx = tx.clone();
                async move {
                    tx.lock()
                        .unwrap()
                        .take()
                        .unwrap()
                        .send((headers, body))
                        .unwrap();
                }
            }),
        );
        let server = tokio::spawn(async {
            axum::serve(listener, app).await.unwrap();
        });
        let world = World::new(&[Arc::new(crate::StripeTwin) as Arc<dyn Twin>]).unwrap();
        let origin = "http://127.0.0.1:5132";
        let mut endpoint = Resource::WebhookEndpoint.object(&world);
        fields(
            &mut endpoint,
            json!({"url":format!("{origin}/hook"),"secret":"whsec_test","status":"enabled","enabled_events":["customer.created"]}),
        );
        Resource::WebhookEndpoint.put(&world, &endpoint).unwrap();
        let delivery = Delivery::for_origin(origin);
        let event = json!({"type":"customer.created","created":1700000000});
        let launched = delivery_timestamp();
        delivery.enqueue(
            &world,
            vec![json!({"type":"customer.updated"}), event.clone()],
        );
        let (headers, body) = timeout(Duration::from_secs(3), rx).await.unwrap().unwrap();
        assert_eq!(body, event.to_string());
        let (timestamp, signature) = headers["Stripe-Signature"]
            .to_str()
            .unwrap()
            .strip_prefix("t=")
            .unwrap()
            .split_once(",v1=")
            .unwrap();
        let timestamp: u64 = timestamp.parse().unwrap();
        assert!((launched..=delivery_timestamp()).contains(&timestamp));
        let mut verifier = Hmac::<Sha256>::new_from_slice(b"whsec_test").unwrap();
        verifier.update(format!("{timestamp}.{body}").as_bytes());
        verifier
            .verify_slice(&hex::decode(signature).unwrap())
            .unwrap();
        server.abort();
    }

    #[test]
    fn only_explicit_ip_loopback_origins_can_be_enabled() {
        for invalid in [
            "https://example.com",
            "http://localhost:5132",
            "http://127.0.0.1:5132/path",
            "http://127.0.0.1:5132/?query",
            "http://user@127.0.0.1:5132",
        ] {
            assert!(
                Delivery::for_origin(invalid).0.is_none(),
                "enabled {invalid}"
            );
        }
        assert!(Delivery::for_origin("http://[::1]:5132").0.is_some());
    }
}
