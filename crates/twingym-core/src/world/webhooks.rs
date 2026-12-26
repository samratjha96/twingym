use super::World;
use crate::error::CoreError;
use hmac::{Hmac, Mac};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::Sha256;
use std::sync::Arc;

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebhookSubscription {
    pub id: String,
    pub service: String,
    pub url: String,
    #[serde(default)]
    pub events: Vec<String>,
    #[serde(default)]
    pub secret: Option<String>,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebhookDelivery {
    pub seq: i64,
    pub service: String,
    pub url: String,
    pub event_type: String,
    pub payload: Value,
    pub headers: Value,
    pub deliver_at: i64,
    pub attempts: i64,
    pub delivered: bool,
}

impl World {
    pub fn register_webhook(
        &self,
        service: &str,
        url: &str,
        events: Vec<String>,
        secret: Option<String>,
    ) -> Result<WebhookSubscription, CoreError> {
        let parsed = validate_webhook_url(url)?;
        let _op = self.lock_op();
        let id = self.next_id("whsub");
        let created_at = self.now();
        let events_json = serde_json::to_string(&events)?;
        let inner = self.inner_lock();
        inner.conn.execute(
            "INSERT INTO twin_webhooks (id, service, url, events, secret, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                id,
                service,
                parsed.as_str(),
                events_json,
                secret,
                created_at
            ],
        )?;
        Ok(WebhookSubscription {
            id,
            service: service.to_string(),
            url: parsed.to_string(),
            events,
            secret,
            created_at,
        })
    }

    pub fn list_webhooks(
        &self,
        service: Option<&str>,
    ) -> Result<Vec<WebhookSubscription>, CoreError> {
        let inner = self.inner_lock();
        let (sql, bound): (&str, Vec<&str>) = match service {
            Some(s) => (
                "SELECT id, service, url, events, secret, created_at FROM twin_webhooks WHERE service = ?1 ORDER BY rowid ASC",
                vec![s],
            ),
            None => (
                "SELECT id, service, url, events, secret, created_at FROM twin_webhooks ORDER BY rowid ASC",
                vec![],
            ),
        };
        let mut stmt = inner.conn.prepare(sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(bound), |r| {
            let events_str: String = r.get(3)?;
            Ok(WebhookSubscription {
                id: r.get(0)?,
                service: r.get(1)?,
                url: r.get(2)?,
                events: serde_json::from_str(&events_str).unwrap_or_default(),
                secret: r.get(4)?,
                created_at: r.get(5)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    pub fn delete_webhook(&self, id: &str) -> Result<bool, CoreError> {
        let _op = self.lock_op();
        let inner = self.inner_lock();
        let changed = inner
            .conn
            .execute("DELETE FROM twin_webhooks WHERE id = ?1", params![id])?;
        Ok(changed > 0)
    }

    pub fn webhook_deliveries(
        &self,
        service: Option<&str>,
    ) -> Result<Vec<WebhookDelivery>, CoreError> {
        let inner = self.inner_lock();
        let (sql, bound): (&str, Vec<&str>) = match service {
            Some(s) => (
                "SELECT seq, service, url, event_type, payload, headers, deliver_at, attempts, delivered
                 FROM twin_outbox WHERE service = ?1 ORDER BY seq ASC",
                vec![s],
            ),
            None => (
                "SELECT seq, service, url, event_type, payload, headers, deliver_at, attempts, delivered
                 FROM twin_outbox ORDER BY seq ASC",
                vec![],
            ),
        };
        let mut stmt = inner.conn.prepare(sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(bound), |r| {
            let payload_str: String = r.get(4)?;
            let headers_str: String = r.get(5)?;
            let delivered: i64 = r.get(8)?;
            Ok(WebhookDelivery {
                seq: r.get(0)?,
                service: r.get(1)?,
                url: r.get(2)?,
                event_type: r.get(3)?,
                payload: serde_json::from_str(&payload_str).unwrap_or(Value::Null),
                headers: serde_json::from_str(&headers_str).unwrap_or(Value::Null),
                deliver_at: r.get(6)?,
                attempts: r.get(7)?,
                delivered: delivered != 0,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    pub fn emit_webhook(
        &self,
        service: &str,
        event_type: &str,
        payload: &Value,
    ) -> Result<(), CoreError> {
        let matching: Vec<WebhookSubscription> = self
            .list_webhooks(Some(service))?
            .into_iter()
            .filter(|s| s.events.is_empty() || s.events.iter().any(|e| e == event_type || e == "*"))
            .collect();
        if matching.is_empty() {
            return Ok(());
        }
        let now = self.now();
        let sign_ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(now);
        let body_str = serde_json::to_string(payload)?;
        struct PendingWebhook {
            seq: i64,
            url: String,
            headers: Vec<(String, String)>,
        }
        let mut pending = Vec::with_capacity(matching.len());
        {
            let mut inner = self.inner_lock();
            for sub in matching {
                inner.id_counter = inner.id_counter.wrapping_add(1);
                let delivery_id = format_delivery_uuid(sign_ts as u64, inner.id_counter);
                let headers = build_webhook_headers(
                    service,
                    event_type,
                    sign_ts,
                    &delivery_id,
                    &body_str,
                    sub.secret.as_deref(),
                );
                let headers_map: serde_json::Map<String, Value> = headers
                    .iter()
                    .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                    .collect();
                let headers_json = serde_json::to_string(&Value::Object(headers_map))?;
                inner.conn.execute(
                    "INSERT INTO twin_outbox (service, url, event_type, payload, headers, deliver_at, attempts, delivered)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, 0)",
                    params![service, sub.url, event_type, body_str, headers_json, now],
                )?;
                pending.push(PendingWebhook {
                    seq: inner.conn.last_insert_rowid(),
                    url: sub.url,
                    headers,
                });
            }
        }
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            for item in pending {
                let inner = Arc::clone(&self.inner);
                let body = body_str.clone();
                handle.spawn(async move {
                    let delivered = deliver_loopback_webhook(&item.url, &item.headers, body).await;
                    let guard = inner.lock().unwrap_or_else(|e| e.into_inner());
                    let _ = guard.conn.execute(
                        "UPDATE twin_outbox SET attempts = attempts + 1, delivered = ?1 WHERE seq = ?2",
                        params![i32::from(delivered), item.seq],
                    );
                });
            }
        }
        Ok(())
    }
}

pub fn validate_webhook_url(url: &str) -> Result<reqwest::Url, CoreError> {
    let parsed = reqwest::Url::parse(url)
        .map_err(|e| CoreError::InvalidArgument(format!("invalid webhook url: {e}")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(CoreError::InvalidArgument(
            "webhook url must use http or https".to_string(),
        ));
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| CoreError::InvalidArgument("webhook url missing host".to_string()))?;
    let trimmed = host.trim_start_matches('[').trim_end_matches(']');
    if trimmed.eq_ignore_ascii_case("localhost") {
        return Ok(parsed);
    }
    if let Ok(ip) = trimmed.parse::<std::net::IpAddr>()
        && ip.is_loopback()
    {
        return Ok(parsed);
    }
    if let Ok(allowed) = std::env::var("TWINGYM_ALLOW_WEBHOOK_HOSTS")
        && allowed
            .split(',')
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .any(|h| h.eq_ignore_ascii_case(trimmed))
    {
        return Ok(parsed);
    }
    Err(CoreError::InvalidArgument(
        "webhook url must target localhost, a loopback IP (127.0.0.1 or ::1), or a host listed in TWINGYM_ALLOW_WEBHOOK_HOSTS"
            .to_string(),
    ))
}

pub fn sign_hmac_sha256(secret: &str, message: &str) -> String {
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("hmac key");
    mac.update(message.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

fn format_delivery_uuid(ts: u64, counter: u64) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64)
        .unwrap_or(0);
    let hi = (ts << 32) ^ (nanos << 12) ^ counter.rotate_left(17);
    let lo = counter.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ nanos.rotate_left(29);
    let a = (hi >> 32) as u32;
    let b = ((hi >> 16) & 0xffff) as u16;
    let c = ((hi & 0x0fff) | 0x4000) as u16;
    let d = (((lo >> 48) & 0x3fff) | 0x8000) as u16;
    let e = lo & 0xffff_ffff_ffff;
    format!("{a:08x}-{b:04x}-{c:04x}-{d:04x}-{e:012x}")
}

fn build_webhook_headers(
    service: &str,
    event_type: &str,
    timestamp: i64,
    delivery_id: &str,
    body: &str,
    secret: Option<&str>,
) -> Vec<(String, String)> {
    let user_agent = match service {
        "github" => "GitHub-Hookshot/760256b",
        "stripe" => "Stripe/1.0 (+https://stripe.com/docs/webhooks)",
        "slack" => "Slackbot 1.0 (+https://api.slack.com/robots)",
        "linear" => "Linear-Webhook/1.0",
        _ => "Webhook-Dispatcher/1.0",
    };
    let mut headers = vec![
        ("content-type".to_string(), "application/json".to_string()),
        ("user-agent".to_string(), user_agent.to_string()),
    ];
    if service == "github" {
        headers.push(("x-github-event".to_string(), event_type.to_string()));
        headers.push(("x-github-delivery".to_string(), delivery_id.to_string()));
    } else if service == "linear" {
        headers.push(("linear-event".to_string(), event_type.to_string()));
        headers.push(("linear-delivery".to_string(), delivery_id.to_string()));
    }
    if let Some(secret) = secret {
        let sig = sign_hmac_sha256(secret, body);
        match service {
            "github" => headers.push(("x-hub-signature-256".to_string(), format!("sha256={sig}"))),
            "linear" => headers.push(("linear-signature".to_string(), sig)),
            "stripe" => {
                let s = sign_hmac_sha256(secret, &format!("{timestamp}.{body}"));
                headers.push((
                    "stripe-signature".to_string(),
                    format!("t={timestamp},v1={s}"),
                ));
            }
            "slack" => {
                let s = sign_hmac_sha256(secret, &format!("v0:{timestamp}:{body}"));
                headers.push((
                    "x-slack-request-timestamp".to_string(),
                    timestamp.to_string(),
                ));
                headers.push(("x-slack-signature".to_string(), format!("v0={s}")));
            }
            _ => {}
        }
    }
    headers
}

async fn deliver_loopback_webhook(url: &str, headers: &[(String, String)], body: String) -> bool {
    let Ok(client) = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(5))
        .build()
    else {
        return false;
    };
    let mut req = client.post(url).body(body);
    for (k, v) in headers {
        req = req.header(k.as_str(), v.as_str());
    }
    matches!(req.send().await, Ok(resp) if resp.status().is_success())
}
