use crate::chaos::{ChaosConfig, ChaosState};
use crate::error::CoreError;
use crate::twin::{InvariantResult, ResourceSpec, Twin};
use rusqlite::{Connection, DatabaseName, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

pub const DEFAULT_INITIAL_TIME: i64 = 1_700_000_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequestLogEntry {
    pub seq: i64,
    pub service: String,
    pub method: String,
    pub path: String,
    pub status: u16,
    pub timestamp: i64,
    pub request_id: String,
    #[serde(default)]
    pub replayed: bool,
    #[serde(default)]
    pub fault: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IdempotencyRecord {
    pub service: String,
    pub credential: String,
    pub key: String,
    pub method: String,
    pub path: String,
    pub params_hash: String,
    pub status: u16,
    pub body: String,
    pub created_at: i64,
}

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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorldPod {
    pub version: u32,
    pub clock: i64,
    pub id_counter: u64,
    pub chaos: HashMap<String, ChaosState>,
    pub db_bytes: Vec<u8>,
}

struct WorldInner {
    conn: Connection,
    clock: i64,
    id_counter: u64,
    chaos: HashMap<String, ChaosState>,
    snapshots: HashMap<String, WorldPod>,
    snapshot_seq: u64,
    resources: Vec<ResourceSpec>,
}

pub struct World {
    op_lock: Mutex<()>,
    inner: Arc<Mutex<WorldInner>>,
}

impl World {
    pub fn new(twins: &[Arc<dyn Twin>]) -> Result<Self, CoreError> {
        Self::empty(
            twins.iter().flat_map(|twin| twin.resources()).collect(),
            DEFAULT_INITIAL_TIME,
        )
    }

    fn empty(resources: Vec<ResourceSpec>, clock: i64) -> Result<Self, CoreError> {
        let conn = Connection::open_in_memory()?;
        init_schema(&conn, &resources)?;
        Ok(Self {
            op_lock: Mutex::new(()),
            inner: Arc::new(Mutex::new(WorldInner {
                conn,
                clock,
                id_counter: 0,
                chaos: HashMap::new(),
                snapshots: HashMap::new(),
                snapshot_seq: 0,
                resources,
            })),
        })
    }

    pub fn lock_op(&self) -> std::sync::MutexGuard<'_, ()> {
        self.op_lock.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn now(&self) -> i64 {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).clock
    }

    pub fn advance_clock(&self, seconds: i64) -> Result<i64, CoreError> {
        let _op = self.lock_op();
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let next = guard
            .clock
            .checked_add(seconds)
            .ok_or_else(|| CoreError::InvalidArgument("clock overflow".to_string()))?;
        guard.clock = next;
        Ok(next)
    }

    pub fn next_id(&self, prefix: &str) -> String {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.id_counter = guard.id_counter.wrapping_add(1);
        format!("{prefix}_{:016x}", guard.id_counter)
    }

    pub fn next_seq(&self) -> u64 {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.id_counter = guard.id_counter.wrapping_add(1);
        guard.id_counter
    }

    pub fn put(&self, table: &str, id: &str, obj: &Value) -> Result<(), CoreError> {
        validate_ident(table)?;
        let guard = self.inner.lock().unwrap();
        let json = serde_json::to_string(obj)?;
        let sql = format!(
            "INSERT INTO {table} (id, data) VALUES (?1, ?2)
             ON CONFLICT(id) DO UPDATE SET data = excluded.data"
        );
        guard.conn.execute(&sql, params![id, json])?;
        Ok(())
    }

    pub fn get(&self, table: &str, id: &str) -> Result<Option<Value>, CoreError> {
        validate_ident(table)?;
        let guard = self.inner.lock().unwrap();
        let sql = format!("SELECT data FROM {table} WHERE id = ?1");
        let mut stmt = guard.conn.prepare(&sql)?;
        let mut rows = stmt.query(params![id])?;
        if let Some(row) = rows.next()? {
            let text: String = row.get(0)?;
            Ok(Some(serde_json::from_str(&text)?))
        } else {
            Ok(None)
        }
    }

    pub fn delete(&self, table: &str, id: &str) -> Result<bool, CoreError> {
        validate_ident(table)?;
        let guard = self.inner.lock().unwrap();
        let sql = format!("DELETE FROM {table} WHERE id = ?1");
        let changed = guard.conn.execute(&sql, params![id])?;
        Ok(changed > 0)
    }

    pub fn list(&self, table: &str) -> Result<Vec<Value>, CoreError> {
        validate_ident(table)?;
        let guard = self.inner.lock().unwrap();
        let sql = format!("SELECT data FROM {table} ORDER BY seq ASC");
        let mut stmt = guard.conn.prepare(&sql)?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(serde_json::from_str(&r?)?);
        }
        Ok(out)
    }

    pub fn get_idempotency(
        &self,
        service: &str,
        credential: &str,
        key: &str,
    ) -> Result<Option<IdempotencyRecord>, CoreError> {
        let guard = self.inner.lock().unwrap();
        let mut stmt = guard.conn.prepare(
            "SELECT method, path, params_hash, status, body, created_at
             FROM twin_idempotency
             WHERE service = ?1 AND credential = ?2 AND key = ?3",
        )?;
        let mut rows = stmt.query(params![service, credential, key])?;
        if let Some(row) = rows.next()? {
            Ok(Some(IdempotencyRecord {
                service: service.to_string(),
                credential: credential.to_string(),
                key: key.to_string(),
                method: row.get(0)?,
                path: row.get(1)?,
                params_hash: row.get(2)?,
                status: row.get::<_, i64>(3)? as u16,
                body: row.get(4)?,
                created_at: row.get(5)?,
            }))
        } else {
            Ok(None)
        }
    }

    pub fn save_idempotency(&self, rec: &IdempotencyRecord) -> Result<(), CoreError> {
        let guard = self.inner.lock().unwrap();
        guard.conn.execute(
            "INSERT INTO twin_idempotency (service, credential, key, method, path, params_hash, status, body, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(service, credential, key) DO UPDATE SET
               status = excluded.status, body = excluded.body, created_at = excluded.created_at",
            params![
                rec.service,
                rec.credential,
                rec.key,
                rec.method,
                rec.path,
                rec.params_hash,
                rec.status as i64,
                rec.body,
                rec.created_at
            ],
        )?;
        Ok(())
    }

    pub fn set_chaos(&self, service: &str, config: ChaosConfig) {
        let _op = self.lock_op();
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .chaos
            .insert(service.to_string(), ChaosState::new(config));
    }

    pub fn chaos_snapshot(&self, service: &str) -> ChaosState {
        let guard = self.inner.lock().unwrap();
        guard.chaos.get(service).cloned().unwrap_or_default()
    }

    pub fn should_rate_limit(&self, service: &str) -> bool {
        let mut guard = self.inner.lock().unwrap();
        guard
            .chaos
            .entry(service.to_string())
            .or_default()
            .should_rate_limit()
    }

    pub fn should_fail_after_commit(&self, service: &str, operation: &str) -> bool {
        let mut guard = self.inner.lock().unwrap();
        guard
            .chaos
            .entry(service.to_string())
            .or_default()
            .should_fail_after_commit(operation)
    }

    pub fn chaos_latency_ms(&self, service: &str) -> u64 {
        let guard = self.inner.lock().unwrap();
        guard
            .chaos
            .get(service)
            .map(|c| c.config.latency_ms)
            .unwrap_or(0)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_request(
        &self,
        service: &str,
        method: &str,
        path: &str,
        status: u16,
        request_id: &str,
        replayed: bool,
        fault: Option<&str>,
    ) -> Result<i64, CoreError> {
        let guard = self.inner.lock().unwrap();
        let ts = guard.clock;
        guard.conn.execute(
            "INSERT INTO twin_request_log (service, method, path, status, timestamp, request_id, replayed, fault)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                service,
                method,
                path,
                status as i64,
                ts,
                request_id,
                replayed as i64,
                fault
            ],
        )?;
        Ok(guard.conn.last_insert_rowid())
    }

    pub fn request_log(
        &self,
        service: Option<&str>,
        after_seq: i64,
    ) -> Result<Vec<RequestLogEntry>, CoreError> {
        let guard = self.inner.lock().unwrap();
        let (sql, has_svc) = match service {
            Some(_) => (
                "SELECT seq, service, method, path, status, timestamp, request_id, replayed, fault
                 FROM twin_request_log WHERE service = ?1 AND seq > ?2 ORDER BY seq ASC",
                true,
            ),
            None => (
                "SELECT seq, service, method, path, status, timestamp, request_id, replayed, fault
                 FROM twin_request_log WHERE seq > ?1 ORDER BY seq ASC",
                false,
            ),
        };
        let mut stmt = guard.conn.prepare(sql)?;
        let map_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<RequestLogEntry> {
            Ok(RequestLogEntry {
                seq: row.get(0)?,
                service: row.get(1)?,
                method: row.get(2)?,
                path: row.get(3)?,
                status: row.get::<_, i64>(4)? as u16,
                timestamp: row.get(5)?,
                request_id: row.get(6)?,
                replayed: row.get::<_, i64>(7)? != 0,
                fault: row.get(8)?,
            })
        };
        let mut out = Vec::new();
        if has_svc {
            for r in stmt.query_map(params![service.unwrap(), after_seq], map_row)? {
                out.push(r?);
            }
        } else {
            for r in stmt.query_map(params![after_seq], map_row)? {
                out.push(r?);
            }
        }
        Ok(out)
    }

    pub fn check_invariants(&self, twin: &dyn Twin) -> Result<Vec<InvariantResult>, CoreError> {
        let _op = self.lock_op();
        self.check_invariants_unlocked(twin)
    }

    pub(crate) fn check_invariants_unlocked(
        &self,
        twin: &dyn Twin,
    ) -> Result<Vec<InvariantResult>, CoreError> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut results = Vec::new();
        for inv in twin.invariants() {
            let mut stmt = guard.conn.prepare(&inv.sql)?;
            let col_names: Vec<String> =
                stmt.column_names().iter().map(|s| s.to_string()).collect();
            let mut rows = stmt.query([])?;
            let mut offending = Vec::new();
            while let Some(row) = rows.next()? {
                let mut map = serde_json::Map::new();
                for (i, name) in col_names.iter().enumerate() {
                    let val = match row.get_ref(i)? {
                        rusqlite::types::ValueRef::Null => Value::Null,
                        rusqlite::types::ValueRef::Integer(n) => Value::from(n),
                        rusqlite::types::ValueRef::Real(f) => Value::from(f),
                        rusqlite::types::ValueRef::Text(t) => {
                            Value::from(String::from_utf8_lossy(t).into_owned())
                        }
                        rusqlite::types::ValueRef::Blob(b) => Value::from(hex::encode(b)),
                    };
                    map.insert(name.clone(), val);
                }
                offending.push(Value::Object(map));
            }
            results.push(InvariantResult {
                name: inv.name,
                description: inv.description,
                passed: offending.is_empty(),
                offending_rows: offending,
            });
        }
        Ok(results)
    }

    fn export_pod_unlocked(&self) -> Result<WorldPod, CoreError> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let data = guard.conn.serialize(DatabaseName::Main)?;
        Ok(WorldPod {
            version: 1,
            clock: guard.clock,
            id_counter: guard.id_counter,
            chaos: guard.chaos.clone(),
            db_bytes: data.to_vec(),
        })
    }

    pub fn export_pod(&self) -> Result<WorldPod, CoreError> {
        let _op = self.lock_op();
        self.export_pod_unlocked()
    }

    pub fn import_pod(&self, pod: &WorldPod) -> Result<(), CoreError> {
        if pod.version != 1 {
            return Err(CoreError::InvalidArgument(format!(
                "unsupported pod version: {}",
                pod.version
            )));
        }
        if pod.id_counter > i64::MAX as u64 {
            return Err(CoreError::InvalidArgument(
                "pod id_counter out of range".to_string(),
            ));
        }
        let _op = self.lock_op();
        let fresh = deserialize_pod_database(&pod.db_bytes)?;
        let resources = self
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .resources
            .clone();
        validate_pod_database(&fresh, &resources)?;
        self.install_pod(pod, fresh);
        Ok(())
    }

    fn install_pod(&self, pod: &WorldPod, conn: Connection) {
        let chaos = pod.chaos.clone();
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.conn = conn;
        guard.clock = pod.clock;
        guard.id_counter = pod.id_counter;
        guard.chaos = chaos;
    }

    pub fn snapshot(&self) -> Result<String, CoreError> {
        let _op = self.lock_op();
        self.snapshot_unlocked()
    }

    pub(crate) fn snapshot_unlocked(&self) -> Result<String, CoreError> {
        let pod = self.export_pod_unlocked()?;
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.snapshot_seq += 1;
        let id = format!("snap_{:06}", guard.snapshot_seq);
        guard.snapshots.insert(id.clone(), pod);
        Ok(id)
    }

    pub fn restore(&self, snapshot_id: &str) -> Result<(), CoreError> {
        let _op = self.lock_op();
        let pod = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .snapshots
                .get(snapshot_id)
                .cloned()
                .ok_or_else(|| CoreError::NotFound {
                    resource: "snapshot".to_string(),
                    id: snapshot_id.to_string(),
                })?
        };
        // Snapshots are generated from the live database, not uploaded by clients.
        let conn = deserialize_pod_database(&pod.db_bytes)?;
        self.install_pod(&pod, conn);
        Ok(())
    }

    pub fn list_snapshots(&self) -> Vec<String> {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut keys: Vec<String> = guard.snapshots.keys().cloned().collect();
        keys.sort();
        keys
    }

    pub fn seed_service(&self, twin: &dyn Twin, fixture: &str) -> Result<Value, CoreError> {
        if !twin.fixtures().contains(&fixture) {
            return Err(CoreError::InvalidArgument(format!(
                "unknown fixture '{fixture}' for service '{}'",
                twin.name()
            )));
        }
        let _op = self.lock_op();
        let pod = self.export_pod_unlocked()?;
        let conn = deserialize_pod_database(&pod.db_bytes)?;
        let resources = self
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .resources
            .clone();
        let staged = Self {
            op_lock: Mutex::new(()),
            inner: Arc::new(Mutex::new(WorldInner {
                conn,
                clock: pod.clock,
                id_counter: pod.id_counter,
                chaos: pod.chaos,
                snapshots: HashMap::new(),
                snapshot_seq: 0,
                resources,
            })),
        };
        let seeded = twin.seed_fixture(&staged, fixture)?;
        let mut staged_inner = staged.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut live = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::swap(&mut live.conn, &mut staged_inner.conn);
        live.clock = staged_inner.clock;
        live.id_counter = staged_inner.id_counter;
        std::mem::swap(&mut live.chaos, &mut staged_inner.chaos);
        Ok(seeded)
    }

    pub fn reset(&self, initial_time: Option<i64>) -> Result<(), CoreError> {
        self.commit_reset(self.prepare_reset(initial_time)?);
        Ok(())
    }

    pub(crate) fn prepare_reset(&self, initial_time: Option<i64>) -> Result<Self, CoreError> {
        let resources = self
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .resources
            .clone();
        Self::empty(resources, initial_time.unwrap_or(DEFAULT_INITIAL_TIME))
    }

    pub(crate) fn commit_reset(&self, replacement: Self) {
        let _op = self.lock_op();
        let mut replacement = replacement.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut live = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        // Keep snapshot IDs unique across resets, even though the snapshots are cleared.
        replacement.snapshot_seq = live.snapshot_seq;
        std::mem::swap(&mut *live, &mut *replacement);
    }

    pub fn advance_clock_with_twins(
        &self,
        seconds: i64,
        twins: &[Arc<dyn Twin>],
    ) -> Result<i64, CoreError> {
        let _op = self.lock_op();
        let (prev_time, new_time) = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let prev = inner.clock;
            let next = prev
                .checked_add(seconds)
                .ok_or_else(|| CoreError::InvalidArgument("clock overflow".to_string()))?;
            inner.clock = next;
            (prev, next)
        };
        for twin in twins {
            twin.on_clock_advance(self, prev_time, new_time)?;
        }
        Ok(new_time)
    }

    pub fn register_webhook(
        &self,
        service: &str,
        url: &str,
        events: Vec<String>,
        secret: Option<String>,
    ) -> Result<WebhookSubscription, CoreError> {
        let parsed = validate_loopback_webhook_url(url)?;
        let _op = self.lock_op();
        let id = self.next_id("whsub");
        let created_at = self.now();
        let events_json = serde_json::to_string(&events)?;
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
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
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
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
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn delete_webhook(&self, id: &str) -> Result<bool, CoreError> {
        let _op = self.lock_op();
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let changed = inner
            .conn
            .execute("DELETE FROM twin_webhooks WHERE id = ?1", params![id])?;
        Ok(changed > 0)
    }

    pub fn webhook_deliveries(
        &self,
        service: Option<&str>,
    ) -> Result<Vec<WebhookDelivery>, CoreError> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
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
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn emit_webhook(
        &self,
        service: &str,
        event_type: &str,
        payload: &Value,
    ) -> Result<(), CoreError> {
        let subs = self.list_webhooks(Some(service))?;
        let matching: Vec<WebhookSubscription> = subs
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
        let mut pending: Vec<PendingWebhook> = Vec::new();
        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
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
                let seq = inner.conn.last_insert_rowid();
                pending.push(PendingWebhook {
                    seq,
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
                        params![if delivered { 1 } else { 0 }, item.seq],
                    );
                });
            }
        }
        Ok(())
    }
}

fn validate_loopback_webhook_url(url: &str) -> Result<reqwest::Url, CoreError> {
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
    use hmac::{Hmac, Mac};
    use sha2::Sha256;
    type HmacSha256 = Hmac<Sha256>;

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
        let sign = |msg: &str| -> String {
            let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("hmac key");
            mac.update(msg.as_bytes());
            hex::encode(mac.finalize().into_bytes())
        };
        let sig = sign(body);
        match service {
            "github" => headers.push(("x-hub-signature-256".to_string(), format!("sha256={sig}"))),
            "linear" => headers.push(("linear-signature".to_string(), sig)),
            "stripe" => {
                let s = sign(&format!("{timestamp}.{body}"));
                headers.push((
                    "stripe-signature".to_string(),
                    format!("t={timestamp},v1={s}"),
                ));
            }
            "slack" => {
                let s = sign(&format!("v0:{timestamp}:{body}"));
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

fn deserialize_pod_database(bytes: &[u8]) -> Result<Connection, CoreError> {
    let size = bytes.len();
    if size == 0 {
        return Err(CoreError::InvalidArgument("empty pod database".to_string()));
    }
    let mut conn = Connection::open_in_memory()?;
    conn.pragma_update(None, "trusted_schema", false)?;
    let raw = unsafe { rusqlite::ffi::sqlite3_malloc64(size as u64) } as *mut u8;
    let ptr = std::ptr::NonNull::new(raw)
        .ok_or_else(|| CoreError::InvalidArgument("sqlite3_malloc64 failed".to_string()))?;
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.as_ptr(), size);
        let owned = rusqlite::serialize::OwnedData::from_raw_nonnull(ptr, size);
        conn.deserialize(DatabaseName::Main, owned, false)?;
    }
    Ok(conn)
}

fn validate_pod_database(conn: &Connection, resources: &[ResourceSpec]) -> Result<(), CoreError> {
    fn schema(conn: &Connection) -> rusqlite::Result<Vec<[Option<String>; 4]>> {
        let mut stmt = conn.prepare(
            "SELECT type, name, tbl_name, sql FROM main.sqlite_schema ORDER BY type, name",
        )?;
        stmt.query_map([], |row| {
            Ok([row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?])
        })?
        .collect()
    }

    // Deserialization alone does not read the pages. Check the schema before
    // trusting any imported objects, and then check table and index integrity.
    let expected = Connection::open_in_memory()?;
    init_schema(&expected, resources)?;
    if schema(conn)? != schema(&expected)? {
        return Err(CoreError::InvalidArgument(
            "pod database schema does not match this world".to_string(),
        ));
    }
    let integrity: String =
        conn.query_row("PRAGMA main.integrity_check(1)", [], |row| row.get(0))?;
    if integrity != "ok" {
        return Err(CoreError::InvalidArgument(
            "pod database failed SQLite integrity check".to_string(),
        ));
    }
    Ok(())
}

fn init_schema(conn: &Connection, resources: &[ResourceSpec]) -> Result<(), CoreError> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS twin_idempotency (
            service TEXT NOT NULL,
            credential TEXT NOT NULL,
            key TEXT NOT NULL,
            method TEXT NOT NULL,
            path TEXT NOT NULL,
            params_hash TEXT NOT NULL,
            status INTEGER NOT NULL,
            body TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            PRIMARY KEY (service, credential, key)
        );
        CREATE TABLE IF NOT EXISTS twin_request_log (
            seq INTEGER PRIMARY KEY AUTOINCREMENT,
            service TEXT NOT NULL,
            method TEXT NOT NULL,
            path TEXT NOT NULL,
            status INTEGER NOT NULL,
            timestamp INTEGER NOT NULL,
            request_id TEXT NOT NULL,
            replayed INTEGER NOT NULL DEFAULT 0,
            fault TEXT
        );
        CREATE TABLE IF NOT EXISTS twin_outbox (
            seq INTEGER PRIMARY KEY AUTOINCREMENT,
            service TEXT NOT NULL,
            url TEXT NOT NULL,
            event_type TEXT NOT NULL,
            payload TEXT NOT NULL,
            headers TEXT NOT NULL,
            deliver_at INTEGER NOT NULL,
            attempts INTEGER NOT NULL DEFAULT 0,
            delivered INTEGER NOT NULL DEFAULT 0
        );
        CREATE TABLE IF NOT EXISTS twin_webhooks (
            id TEXT PRIMARY KEY,
            service TEXT NOT NULL,
            url TEXT NOT NULL,
            events TEXT NOT NULL,
            secret TEXT,
            created_at INTEGER NOT NULL
        );",
    )?;
    for res in resources {
        validate_ident(&res.table)?;
        let extra = if res.extra_columns_sql.trim().is_empty() {
            String::new()
        } else {
            format!(", {}", res.extra_columns_sql.trim())
        };
        let sql = format!(
            "CREATE TABLE IF NOT EXISTS {} (
                seq INTEGER PRIMARY KEY AUTOINCREMENT,
                id TEXT NOT NULL UNIQUE,
                data TEXT NOT NULL{}
            )",
            res.table, extra
        );
        conn.execute(&sql, [])?;
    }
    Ok(())
}

fn validate_ident(name: &str) -> Result<(), CoreError> {
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Err(CoreError::InvalidArgument(format!(
            "invalid SQL identifier: {name}"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::twin::ResourceSpec;

    struct DummyTwin;
    impl Twin for DummyTwin {
        fn name(&self) -> &'static str {
            "dummy"
        }
        fn label(&self) -> &'static str {
            "Dummy"
        }
        fn mount(&self) -> &'static str {
            "/dummy"
        }
        fn hosts(&self) -> &'static [&'static str] {
            &["api.dummy.test"]
        }
        fn resources(&self) -> Vec<ResourceSpec> {
            vec![ResourceSpec {
                table: "dummy_items".to_string(),
                prefix: "itm".to_string(),
                label: "Items".to_string(),
                extra_columns_sql: String::new(),
            }]
        }
        fn fixtures(&self) -> Vec<&'static str> {
            vec!["seeded", "fails_after_write"]
        }
        fn seed_fixture(&self, world: &World, fixture: &str) -> Result<Value, CoreError> {
            if !self.fixtures().contains(&fixture) {
                return Err(CoreError::InvalidArgument(fixture.into()));
            }
            let id = world.next_id("itm");
            let row = serde_json::json!({"id": id, "fixture": fixture});
            world.put("dummy_items", &id, &row)?;
            if fixture == "fails_after_write" {
                return Err(CoreError::InvalidArgument("seed failed".into()));
            }
            Ok(row)
        }
        fn router(&self, _world: Arc<World>) -> axum::Router {
            axum::Router::new()
        }
    }

    #[tokio::test]
    async fn reset_only_replaces_world_after_fixture_succeeds() {
        use axum::{
            body,
            http::{Request, StatusCode},
        };
        use serde_json::json;
        use tower::ServiceExt;

        let twins: Vec<Arc<dyn Twin>> = vec![Arc::new(DummyTwin)];
        let world = Arc::new(World::new(&twins).unwrap());
        let app = crate::app::build_app(world.clone(), twins, None);
        let post = |path, payload: Value| {
            let app = app.clone();
            async move {
                let request = Request::post(path)
                    .header("content-type", "application/json")
                    .body(body::Body::from(payload.to_string()))
                    .unwrap();
                let response = app.oneshot(request).await.unwrap();
                let status = response.status();
                let bytes = body::to_bytes(response.into_body(), 4096).await.unwrap();
                (status, serde_json::from_slice::<Value>(&bytes).unwrap())
            }
        };
        let original = json!({"id": "saved", "value": 1});
        world.put("dummy_items", "saved", &original).unwrap();
        let (status, snapshot) = post("/_twin/snapshot", json!({})).await;
        assert_eq!(status, StatusCode::OK);
        let current = json!({"id": "saved", "value": 2});

        for (payload, expected) in [
            (
                json!({"service": "dummy", "fixture": "bogus"}),
                StatusCode::BAD_REQUEST,
            ),
            (
                json!({"service": "missing", "fixture": "seeded"}),
                StatusCode::NOT_FOUND,
            ),
            (json!({"service": "missing"}), StatusCode::NOT_FOUND),
            (
                json!({"fixture": "fails_after_write"}),
                StatusCode::BAD_REQUEST,
            ),
        ] {
            world.put("dummy_items", "saved", &current).unwrap();
            let live_clock = world.advance_clock(60).unwrap();
            let (status, _) = post("/_twin/reset", payload.clone()).await;
            assert_eq!(status, expected, "{payload}");
            let live_rows = world.list("dummy_items").unwrap();
            let clock_after_reset = world.now();
            let (status, result) = post("/_twin/restore", snapshot.clone()).await;
            assert_eq!(status, StatusCode::OK, "{payload}: {result}");
            assert_eq!(live_rows, vec![current.clone()], "{payload}");
            assert_eq!(clock_after_reset, live_clock, "{payload}");
            assert_eq!(world.list("dummy_items").unwrap(), vec![original.clone()]);
            assert_eq!(world.now(), DEFAULT_INITIAL_TIME);
        }

        let (status, result) = post(
            "/_twin/reset",
            json!({"fixture": "seeded", "initial_time": 42}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(result["clock"], 42);
        assert_eq!(result["seeded"]["fixture"], "seeded");
        assert_eq!(
            world.list("dummy_items").unwrap(),
            vec![result["seeded"].clone()]
        );
        assert_eq!(
            post("/_twin/restore", snapshot).await.0,
            StatusCode::NOT_FOUND
        );
    }

    #[test]
    fn snapshot_restore_and_pod_roundtrip() {
        let twin: Arc<dyn Twin> = Arc::new(DummyTwin);
        let world = World::new(&[twin]).unwrap();
        let id = world.next_id("itm");
        world
            .put("dummy_items", &id, &serde_json::json!({"id": id, "v": 1}))
            .unwrap();
        let snap = world.snapshot().unwrap();

        world.advance_clock(3600).unwrap();
        world
            .put("dummy_items", &id, &serde_json::json!({"id": id, "v": 2}))
            .unwrap();
        assert_eq!(world.get("dummy_items", &id).unwrap().unwrap()["v"], 2);

        world.restore(&snap).unwrap();
        assert_eq!(world.now(), DEFAULT_INITIAL_TIME);
        assert_eq!(world.get("dummy_items", &id).unwrap().unwrap()["v"], 1);

        let pod = world.export_pod().unwrap();
        world.reset(None).unwrap();
        assert!(world.list("dummy_items").unwrap().is_empty());
        world.import_pod(&pod).unwrap();
        assert_eq!(world.get("dummy_items", &id).unwrap().unwrap()["v"], 1);
    }

    async fn control_request(
        app: &axum::Router,
        method: &str,
        path: &str,
        body: Value,
    ) -> (axum::http::StatusCode, Value) {
        use axum::body::{Body, to_bytes};
        use axum::http::Request;
        use tower::ServiceExt;

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    fn control_app() -> (axum::Router, Arc<World>) {
        let twins: Vec<Arc<dyn Twin>> = vec![Arc::new(DummyTwin)];
        let world = Arc::new(World::new(&twins).unwrap());
        (crate::app::build_app(world.clone(), twins, None), world)
    }

    #[tokio::test]
    async fn pod_import_rejects_bad_database_without_changing_world() {
        use axum::http::StatusCode;
        use serde_json::json;

        let (app, world) = control_app();
        let path = "/_twin/log";
        world
            .record_request("dummy", "GET", "/items", 200, "req_1", false, None)
            .unwrap();
        let before = control_request(&app, "GET", path, Value::Null).await;
        assert_eq!(before.0, StatusCode::OK);
        assert_eq!(before.1["entries"][0]["request_id"], "req_1");
        let (status, pod) = control_request(&app, "GET", "/_twin/pod/export", Value::Null).await;
        assert_eq!(status, StatusCode::OK);

        let incomplete = Connection::open_in_memory().unwrap();
        incomplete
            .execute_batch("CREATE TABLE unrelated (id INTEGER);")
            .unwrap();
        for db_bytes in [
            json!([1, 2, 3]),
            json!(incomplete.serialize(DatabaseName::Main).unwrap().to_vec()),
        ] {
            let mut bad = pod.clone();
            bad["db_bytes"] = db_bytes;
            bad["clock"] = json!(123);
            let (status, body) = control_request(&app, "POST", "/_twin/pod/import", bad).await;
            let after = control_request(&app, "GET", path, Value::Null).await;
            assert_eq!(
                (status, after),
                (StatusCode::BAD_REQUEST, before.clone()),
                "{body}"
            );
            assert_eq!(world.now(), DEFAULT_INITIAL_TIME);
        }

        world.advance_clock(60).unwrap();
        world
            .record_request("dummy", "GET", "/items", 200, "req_2", false, None)
            .unwrap();
        assert_eq!(
            control_request(&app, "POST", "/_twin/pod/import", pod).await,
            (
                StatusCode::OK,
                json!({"ok": true, "clock": DEFAULT_INITIAL_TIME})
            )
        );
        assert_eq!(
            control_request(&app, "GET", path, Value::Null).await,
            before
        );
    }

    #[tokio::test]
    async fn chaos_rejects_unknown_service() {
        use axum::http::StatusCode;
        use serde_json::json;

        let (app, world) = control_app();
        let path = "/_twin/chaos";
        for body in [
            json!({"latency_ms": 10}),
            json!({"service": "dummy", "latency_ms": 10}),
        ] {
            assert_eq!(
                control_request(&app, "POST", path, body).await,
                (StatusCode::OK, json!({"ok": true, "service": "dummy"}))
            );
            assert_eq!(world.chaos_latency_ms("dummy"), 10);
        }
        let unknown = json!({"service": "missing", "latency_ms": 10});
        assert_eq!(
            control_request(&app, "POST", path, unknown).await,
            (
                StatusCode::NOT_FOUND,
                json!({"error": "unknown service 'missing'"})
            )
        );
        assert_eq!(world.chaos_latency_ms("missing"), 0);

        let empty = crate::app::build_app(Arc::new(World::new(&[]).unwrap()), vec![], None);
        assert_eq!(
            control_request(&empty, "POST", path, json!({})).await,
            (StatusCode::NOT_FOUND, json!({"error": "no services"}))
        );
    }

    #[tokio::test]
    async fn invariants_reject_unknown_service() {
        use axum::http::StatusCode;
        use serde_json::json;

        let (app, _) = control_app();
        let path = "/_twin/invariants/check";
        for body in [json!({}), json!({"service": "dummy"})] {
            assert_eq!(
                control_request(&app, "POST", path, body).await,
                (StatusCode::OK, json!({"invariants": {"dummy": []}}))
            );
        }
        assert_eq!(
            control_request(&app, "POST", path, json!({"service": "missing"})).await,
            (
                StatusCode::NOT_FOUND,
                json!({"error": "unknown service 'missing'"})
            )
        );
    }

    #[tokio::test]
    async fn clock_overflow_returns_400_without_poisoning_world() {
        use axum::http::StatusCode;
        use serde_json::json;

        let (app, world) = control_app();
        let (status, _) = control_request(
            &app,
            "POST",
            "/_twin/clock/advance",
            json!({"seconds": i64::MAX}),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(world.now(), DEFAULT_INITIAL_TIME);
        let (health_status, health) =
            control_request(&app, "GET", "/_twin/health", Value::Null).await;
        assert_eq!(health_status, StatusCode::OK);
        assert_eq!(health["ok"], true);
    }

    #[tokio::test]
    async fn vendor_host_cannot_reach_control_plane_and_unknown_reset_fields_fail() {
        use axum::body::Body;
        use axum::http::{Request, StatusCode};
        use serde_json::json;
        use tower::ServiceExt;

        let (app, world) = control_app();
        world
            .put("dummy_items", "keep", &json!({"id": "keep"}))
            .unwrap();

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/_twin/reset")
                    .header("host", "api.dummy.test")
                    .header("content-type", "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        assert!(world.get("dummy_items", "keep").unwrap().is_some());

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/_twin/reset")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"fixtures":["seeded"]}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(resp.status().is_client_error());
        assert!(world.get("dummy_items", "keep").unwrap().is_some());

        let (status, _) = control_request(
            &app,
            "POST",
            "/_twin/seed",
            json!({"service": "dummy", "fixture": "seeded"}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(world.get("dummy_items", "keep").unwrap().is_some());
        assert_eq!(world.list("dummy_items").unwrap().len(), 2);

        // Cross-site browser POST to /_twin/reset is rejected with 403
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/_twin/reset")
                    .header("host", "127.0.0.1:5110")
                    .header("origin", "https://evil.example")
                    .header("sec-fetch-site", "cross-site")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        assert!(world.get("dummy_items", "keep").unwrap().is_some());

        // Unsupported pod version or u64::MAX id_counter is rejected
        let (_, mut pod) = control_request(&app, "GET", "/_twin/pod/export", Value::Null).await;
        pod["version"] = json!(999);
        assert_eq!(
            control_request(&app, "POST", "/_twin/pod/import", pod.clone())
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
        pod["version"] = json!(1);
        pod["id_counter"] = json!(u64::MAX);
        assert_eq!(
            control_request(&app, "POST", "/_twin/pod/import", pod)
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
    }
}
