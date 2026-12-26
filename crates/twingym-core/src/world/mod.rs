mod pod;
mod schema;
#[cfg(test)]
mod tests;
mod webhooks;

pub use pod::WorldPod;
pub use webhooks::{WebhookDelivery, WebhookSubscription, sign_hmac_sha256, validate_webhook_url};

use crate::chaos::{ChaosConfig, ChaosState};
use crate::error::CoreError;
use crate::twin::{InvariantResult, ResourceSpec, Twin};
use pod::deserialize_pod_database;
use rusqlite::{Connection, params};
use schema::{init_schema, validate_ident};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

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

pub(super) struct WorldInner {
    pub(super) conn: Connection,
    pub(super) clock: i64,
    pub(super) id_counter: u64,
    pub(super) chaos: HashMap<String, ChaosState>,
    pub(super) snapshots: HashMap<String, WorldPod>,
    pub(super) snapshot_seq: u64,
    pub(super) resources: Vec<ResourceSpec>,
}

pub struct World {
    op_lock: Mutex<()>,
    pub(super) inner: Arc<Mutex<WorldInner>>,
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

    pub(super) fn inner_lock(&self) -> MutexGuard<'_, WorldInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn lock_op(&self) -> MutexGuard<'_, ()> {
        self.op_lock.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn now(&self) -> i64 {
        self.inner_lock().clock
    }

    pub fn advance_clock(&self, seconds: i64) -> Result<i64, CoreError> {
        let _op = self.lock_op();
        let mut guard = self.inner_lock();
        let next = guard
            .clock
            .checked_add(seconds)
            .ok_or_else(|| CoreError::InvalidArgument("clock overflow".to_string()))?;
        guard.clock = next;
        Ok(next)
    }

    pub fn next_id(&self, prefix: &str) -> String {
        let mut guard = self.inner_lock();
        guard.id_counter = guard.id_counter.wrapping_add(1);
        format!("{prefix}_{:016x}", guard.id_counter)
    }

    pub fn next_seq(&self) -> u64 {
        let mut guard = self.inner_lock();
        guard.id_counter = guard.id_counter.wrapping_add(1);
        guard.id_counter
    }

    pub fn put(&self, table: &str, id: &str, obj: &Value) -> Result<(), CoreError> {
        validate_ident(table)?;
        let guard = self.inner_lock();
        let json = serde_json::to_string(obj)?;
        let sql = format!(
            "INSERT INTO {table} (id, data) VALUES (?1, ?2)
             ON CONFLICT(id) DO UPDATE SET data = excluded.data"
        );
        guard.conn.execute(&sql, params![id, json])?;
        Ok(())
    }

    pub fn put_as<T: Serialize>(&self, table: &str, id: &str, obj: &T) -> Result<(), CoreError> {
        self.put(table, id, &serde_json::to_value(obj)?)
    }

    pub fn get(&self, table: &str, id: &str) -> Result<Option<Value>, CoreError> {
        validate_ident(table)?;
        let guard = self.inner_lock();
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

    pub fn get_as<T: DeserializeOwned>(
        &self,
        table: &str,
        id: &str,
    ) -> Result<Option<T>, CoreError> {
        self.get(table, id)?
            .map(serde_json::from_value)
            .transpose()
            .map_err(Into::into)
    }

    pub fn delete(&self, table: &str, id: &str) -> Result<bool, CoreError> {
        validate_ident(table)?;
        let guard = self.inner_lock();
        let sql = format!("DELETE FROM {table} WHERE id = ?1");
        let changed = guard.conn.execute(&sql, params![id])?;
        Ok(changed > 0)
    }

    pub fn list(&self, table: &str) -> Result<Vec<Value>, CoreError> {
        validate_ident(table)?;
        let guard = self.inner_lock();
        let sql = format!("SELECT data FROM {table} ORDER BY seq ASC");
        let mut stmt = guard.conn.prepare(&sql)?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(serde_json::from_str(&r?)?);
        }
        Ok(out)
    }

    pub fn list_as<T: DeserializeOwned>(&self, table: &str) -> Result<Vec<T>, CoreError> {
        self.list(table)?
            .into_iter()
            .map(serde_json::from_value)
            .collect::<Result<Vec<_>, _>>()
            .map_err(Into::into)
    }

    pub fn get_idempotency(
        &self,
        service: &str,
        credential: &str,
        key: &str,
    ) -> Result<Option<IdempotencyRecord>, CoreError> {
        let guard = self.inner_lock();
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
        let guard = self.inner_lock();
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
        self.inner_lock()
            .chaos
            .insert(service.to_string(), ChaosState::new(config));
    }

    pub fn chaos_snapshot(&self, service: &str) -> ChaosState {
        self.inner_lock()
            .chaos
            .get(service)
            .cloned()
            .unwrap_or_default()
    }

    pub fn should_rate_limit(&self, service: &str) -> bool {
        self.inner_lock()
            .chaos
            .entry(service.to_string())
            .or_default()
            .should_rate_limit()
    }

    pub fn should_fail_after_commit(&self, service: &str, operation: &str) -> bool {
        self.inner_lock()
            .chaos
            .entry(service.to_string())
            .or_default()
            .should_fail_after_commit(operation)
    }

    pub fn chaos_latency_ms(&self, service: &str) -> u64 {
        self.inner_lock()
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
        let guard = self.inner_lock();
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
        let guard = self.inner_lock();
        let sql = match service {
            Some(_) => {
                "SELECT seq, service, method, path, status, timestamp, request_id, replayed, fault
                 FROM twin_request_log WHERE service = ?1 AND seq > ?2 ORDER BY seq ASC"
            }
            None => {
                "SELECT seq, service, method, path, status, timestamp, request_id, replayed, fault
                 FROM twin_request_log WHERE seq > ?1 ORDER BY seq ASC"
            }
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
        let rows = match service {
            Some(svc) => stmt
                .query_map(params![svc, after_seq], map_row)?
                .collect::<Result<Vec<_>, _>>()?,
            None => stmt
                .query_map(params![after_seq], map_row)?
                .collect::<Result<Vec<_>, _>>()?,
        };
        Ok(rows)
    }

    pub fn check_invariants(&self, twin: &dyn Twin) -> Result<Vec<InvariantResult>, CoreError> {
        let _op = self.lock_op();
        self.check_invariants_unlocked(twin)
    }

    pub(crate) fn check_invariants_unlocked(
        &self,
        twin: &dyn Twin,
    ) -> Result<Vec<InvariantResult>, CoreError> {
        let guard = self.inner_lock();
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
        let resources = self.inner_lock().resources.clone();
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
        let mut staged_inner = staged.inner_lock();
        let mut live = self.inner_lock();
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
        let resources = self.inner_lock().resources.clone();
        Self::empty(resources, initial_time.unwrap_or(DEFAULT_INITIAL_TIME))
    }

    pub(crate) fn commit_reset(&self, replacement: Self) {
        let _op = self.lock_op();
        let mut replacement = replacement.inner_lock();
        let mut live = self.inner_lock();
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
            let mut inner = self.inner_lock();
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
}
