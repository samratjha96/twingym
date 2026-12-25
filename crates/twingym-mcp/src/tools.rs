//! MCP tools: thin wrappers over the `/_twin/*` control API.

use crate::diff::{self, Capture};
use reqwest::Method;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::time::Duration;

const ADMIN_HEADER: &str = "X-TwinGym-Admin-Token";

/// Tool failure payload, returned to the agent with `isError: true`.
type ToolResult = Result<Value, Value>;

pub fn definitions() -> Value {
    let service = json!({"type": "string", "description": "Service name from list_services, e.g. \"stripe\"."});
    let ro = json!({"readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false});
    let write = json!({"readOnlyHint": false, "destructiveHint": false, "idempotentHint": false, "openWorldHint": false});
    let write_idem = json!({"readOnlyHint": false, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false});
    let destructive = json!({"readOnlyHint": false, "destructiveHint": true, "idempotentHint": false, "openWorldHint": false});
    json!([
        tool(
            "list_services",
            "List Services",
            "List simulated services with their resources, fixtures, chaos_operations and invariants.",
            json!({}),
            &[],
            &ro
        ),
        tool(
            "get_state",
            "Get Service State",
            "Current resource rows, clock, chaos, snapshots and invariant results for one service.",
            json!({"service": service}),
            &[],
            &ro
        ),
        tool(
            "get_request_log",
            "Get Request Log",
            "Requests the twins have served, oldest first. Pass the last seen seq as `after` to page.",
            json!({"service": service, "after": {"type": "integer", "description": "Only entries with seq greater than this."}}),
            &[],
            &ro
        ),
        tool(
            "reset_world",
            "Reset World",
            "Wipe all state, chaos, snapshots and webhooks. Optionally seed a fixture for a service and set the clock.",
            json!({
                "service": service,
                "fixture": {"type": "string", "description": "Fixture name from list_services."},
                "initial_time": {"type": "integer", "description": "Unix seconds for the reset clock."},
            }),
            &[],
            &destructive
        ),
        tool(
            "seed_fixture",
            "Seed Fixture",
            "Seed a service fixture into the current world without wiping other services.",
            json!({
                "service": service,
                "fixture": {"type": "string", "description": "Fixture name from list_services."},
            }),
            &["service", "fixture"],
            &write
        ),
        tool(
            "snapshot",
            "Create Snapshot",
            "Save the whole world in memory. Returns a snapshot_id for restore and state_diff.",
            json!({}),
            &[],
            &write
        ),
        tool(
            "restore",
            "Restore Snapshot",
            "Rewind the whole world (data, clock, chaos) to a snapshot.",
            json!({"snapshot_id": {"type": "string"}}),
            &["snapshot_id"],
            &destructive
        ),
        tool(
            "advance_clock",
            "Advance Virtual Clock",
            "Move the simulated clock forward. 3600 is one hour, 86400 one day. Drives Stripe trials and subscription renewals.",
            json!({"seconds": {"type": "integer"}}),
            &["seconds"],
            &write
        ),
        tool(
            "set_chaos",
            "Configure Chaos",
            "Replace a service's fault injection config. Omitted fields reset to off; pass only `service` to clear chaos.",
            json!({
                "service": service,
                "seed": {"type": "integer", "minimum": 0, "description": "RNG seed for reproducible faults."},
                "rate_limit_prob": {"type": "number", "minimum": 0, "maximum": 1, "description": "Probability of a 429 per request."},
                "latency_ms": {"type": "integer", "minimum": 0, "description": "Added latency per request."},
                "fail_after_commit": {"type": "object", "additionalProperties": {"type": "number", "minimum": 0, "maximum": 1}, "description": "Operation name from list_services.chaos_operations to probability of failing after the write commits."},
                "fail_after_commit_once": {"type": "object", "additionalProperties": {"type": "integer", "minimum": 0}, "description": "Operation name from list_services.chaos_operations to number of next calls that fail after commit."},
                "webhook_delay_secs": {"type": "integer", "minimum": 0},
                "duplicate_webhooks": {"type": "boolean"},
            }),
            &[],
            &write_idem
        ),
        tool(
            "check_invariants",
            "Check Invariants",
            "Run each service's invariants. Failing ones list their offending rows.",
            json!({"service": service}),
            &[],
            &ro
        ),
        tool(
            "export_pod",
            "Export World Pod",
            "Save the whole world to a portable .pod JSON file.",
            json!({"path": {"type": "string", "description": "New file to create, relative to the MCP server's working directory. Existing paths are refused."}}),
            &["path"],
            &write
        ),
        tool(
            "import_pod",
            "Import World Pod",
            "Load a .pod file written by export_pod, replacing the whole world.",
            json!({"path": {"type": "string"}}),
            &["path"],
            &destructive
        ),
        tool(
            "state_diff",
            "Diff World State",
            "Rows added, removed and changed since a baseline: the given snapshot_id (taken via this server's snapshot tool) or else the previous state_diff call. The first call only sets the baseline.",
            json!({"snapshot_id": {"type": "string"}, "service": service}),
            &[],
            &ro
        ),
        tool(
            "register_webhook",
            "Register Webhook",
            "Subscribe a local loopback URL (127.0.0.1 or ::1) to domain webhook events emitted by a twin.",
            json!({
                "service": service,
                "url": {"type": "string", "description": "Loopback webhook target URL, e.g. http://127.0.0.1:9000/webhook."},
                "events": {"type": "array", "items": {"type": "string"}, "description": "Optional event type filter; omit or pass [] for all events."},
                "secret": {"type": "string", "description": "Optional HMAC signing secret."},
            }),
            &["service", "url"],
            &write
        ),
        tool(
            "list_webhooks",
            "List Webhooks",
            "List registered webhook subscriptions (secrets redacted), optionally filtered by service.",
            json!({"service": service}),
            &[],
            &ro
        ),
        tool(
            "webhook_deliveries",
            "List Webhook Deliveries",
            "Inspect webhook deliveries recorded in the outbox, optionally filtered by service.",
            json!({"service": service}),
            &[],
            &ro
        ),
    ])
}

fn tool(
    name: &str,
    title: &str,
    description: &str,
    properties: Value,
    required: &[&str],
    annotations: &Value,
) -> Value {
    json!({
        "name": name,
        "title": title,
        "description": description,
        "inputSchema": {
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false,
        },
        "annotations": annotations,
    })
}

fn input_schema(name: &str) -> Option<Value> {
    definitions()
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == name)
        .map(|t| t["inputSchema"].clone())
}

pub fn exists(name: &str) -> bool {
    input_schema(name).is_some()
}

/// Check `value` against the subset of JSON Schema the tool definitions use:
/// type, minimum, maximum, required, properties and additionalProperties.
fn check(schema: &Value, value: &Value, at: &str) -> Result<(), String> {
    let kind = schema["type"].as_str().unwrap_or("any");
    let ok = match kind {
        "string" => value.is_string(),
        "integer" => value.is_i64() || value.is_u64(),
        "number" => value.is_number(),
        "boolean" => value.is_boolean(),
        "array" => value.is_array(),
        "object" => value.is_object(),
        _ => true,
    };
    if !ok {
        return Err(format!("`{at}` must be of type {kind}"));
    }
    if let Some(n) = value.as_f64() {
        if let Some(min) = schema["minimum"].as_f64()
            && n < min
        {
            return Err(format!("`{at}` must be >= {min}"));
        }
        if let Some(max) = schema["maximum"].as_f64()
            && n > max
        {
            return Err(format!("`{at}` must be <= {max}"));
        }
    }
    let Value::Object(map) = value else {
        return Ok(());
    };
    for key in schema["required"].as_array().into_iter().flatten() {
        if let Some(key) = key.as_str()
            && !map.contains_key(key)
        {
            return Err(format!("missing required argument `{key}`"));
        }
    }
    for (key, v) in map {
        let path = if at.is_empty() {
            key.clone()
        } else {
            format!("{at}.{key}")
        };
        match (
            schema["properties"].get(key),
            &schema["additionalProperties"],
        ) {
            (Some(sub), _) => check(sub, v, &path)?,
            (None, extra @ Value::Object(_)) => check(extra, v, &path)?,
            (None, Value::Bool(false)) => return Err(format!("unknown argument `{path}`")),
            (None, _) => {}
        }
    }
    Ok(())
}

/// HTTP client for one TwinGym server plus the in-process `state_diff` baselines.
pub struct Control {
    http: reqwest::Client,
    base_url: String,
    admin_token: Option<String>,
    last_capture: Option<Capture>,
    snapshot_captures: HashMap<String, Capture>,
}

impl Control {
    pub fn new(base_url: &str, admin_token: Option<String>) -> anyhow::Result<Self> {
        Ok(Self {
            // Never follow redirects: the admin token must only reach `base_url`.
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(30))
                .redirect(reqwest::redirect::Policy::none())
                .build()?,
            base_url: base_url.trim_end_matches('/').to_string(),
            admin_token: admin_token.filter(|t| !t.is_empty()),
            last_capture: None,
            snapshot_captures: HashMap::new(),
        })
    }

    pub async fn call(&mut self, name: &str, args: &Value) -> ToolResult {
        let schema = input_schema(name).ok_or_else(|| err(format!("unknown tool: {name}")))?;
        check(&schema, args, "").map_err(err)?;
        match name {
            "list_services" => self.get("/services", &[]).await,
            "get_state" => {
                let q = opt_str(args, "service")?.map(|s| ("service", s));
                self.get("/state", q.as_slice()).await
            }
            "get_request_log" => {
                let mut q = Vec::new();
                if let Some(s) = opt_str(args, "service")? {
                    q.push(("service", s));
                }
                if let Some(after) = opt_i64(args, "after")? {
                    q.push(("after", after.to_string()));
                }
                self.get("/log", &q).await
            }
            "reset_world" => {
                let out = self.post("/reset", args.clone()).await?;
                // Reset wipes the server's snapshots, so their baselines are gone too.
                self.snapshot_captures.clear();
                Ok(out)
            }
            "seed_fixture" => {
                let service = req_str(args, "service")?;
                let fixture = req_str(args, "fixture")?;
                self.post("/seed", json!({"service": service, "fixture": fixture}))
                    .await
            }
            "snapshot" => {
                let out = self.post("/snapshot?include_state=true", json!({})).await?;
                if let Some(id) = out["snapshot_id"].as_str() {
                    if let (Some(clock), Some(svcs)) =
                        (out["clock"].as_i64(), out["services"].as_object())
                    {
                        let mut services = BTreeMap::new();
                        for (svc, tables_val) in svcs {
                            let mut tables = BTreeMap::new();
                            if let Some(obj) = tables_val.as_object() {
                                for (table, rows) in obj {
                                    tables.insert(
                                        table.clone(),
                                        rows.as_array().cloned().unwrap_or_default(),
                                    );
                                }
                            }
                            services.insert(svc.clone(), tables);
                        }
                        self.snapshot_captures
                            .insert(id.to_string(), Capture { clock, services });
                    }
                    Ok(json!({"snapshot_id": id}))
                } else {
                    Ok(out)
                }
            }
            "restore" => {
                let id = req_str(args, "snapshot_id")?;
                self.post("/restore", json!({"snapshot_id": id})).await
            }
            "advance_clock" => {
                let seconds = opt_i64(args, "seconds")?.ok_or_else(|| missing("seconds"))?;
                self.post("/clock/advance", json!({"seconds": seconds}))
                    .await
            }
            "set_chaos" => self.post("/chaos", args.clone()).await,
            "check_invariants" => self.post("/invariants/check", args.clone()).await,
            "export_pod" => {
                let path = req_str(args, "path")?;
                let pod = self.get("/pod/export", &[]).await?;
                let bytes = serde_json::to_vec(&pod).map_err(|e| err(e.to_string()))?;
                // create_new (O_EXCL) refuses any existing path, symlinks and FIFOs
                // included, so an export never clobbers or blocks on a file.
                OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&path)
                    .and_then(|mut f| f.write_all(&bytes))
                    .map_err(|e| err(format!("create {path}: {e}")))?;
                Ok(json!({"path": path, "bytes": bytes.len(), "clock": pod["clock"]}))
            }
            "import_pod" => {
                let path = req_str(args, "path")?;
                let text =
                    read_regular_file(&path).map_err(|e| err(format!("read {path}: {e}")))?;
                let pod: Value = serde_json::from_str(&text)
                    .map_err(|e| err(format!("{path} is not a pod JSON file: {e}")))?;
                self.post("/pod/import", pod).await
            }
            "state_diff" => {
                let service = opt_str(args, "service")?;
                let snapshot_id = opt_str(args, "snapshot_id")?;
                let current = self.capture().await?;
                if let Some(s) = &service
                    && !current.services.contains_key(s)
                {
                    return Err(err(format!("unknown service `{s}`; see list_services")));
                }
                let (baseline, label) = match &snapshot_id {
                    Some(id) => {
                        let b = self.snapshot_captures.get(id).cloned().ok_or_else(|| {
                            err(format!(
                                "no baseline for {id}; take it with this server's snapshot tool"
                            ))
                        })?;
                        (b, id.clone())
                    }
                    None => match self.last_capture.take() {
                        Some(b) => (b, "previous state_diff".to_string()),
                        None => {
                            let summary = current.summary();
                            self.last_capture = Some(current);
                            return Ok(json!({"baseline_set": summary}));
                        }
                    },
                };
                let mut out = diff::diff(&baseline, &current, service.as_deref());
                out["baseline"] = json!(label);
                self.last_capture = Some(current);
                Ok(out)
            }
            "register_webhook" => self.post("/webhooks", args.clone()).await,
            "list_webhooks" => {
                let q = opt_str(args, "service")?.map(|s| ("service", s));
                self.get("/webhooks", q.as_slice()).await
            }
            "webhook_deliveries" => {
                let q = opt_str(args, "service")?.map(|s| ("service", s));
                self.get("/webhooks/deliveries", q.as_slice()).await
            }
            _ => Err(err(format!("unknown tool: {name}"))),
        }
    }

    /// Read every service's resource rows.
    async fn capture(&self) -> Result<Capture, Value> {
        let services = self.get("/services", &[]).await?;
        let mut capture = Capture::default();
        for svc in services["services"].as_array().into_iter().flatten() {
            let Some(name) = svc["name"].as_str() else {
                continue;
            };
            let state = self.get("/state", &[("service", name.to_string())]).await?;
            capture.clock = state["clock"].as_i64().unwrap_or(capture.clock);
            let tables: BTreeMap<String, Vec<Value>> = state["resources"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(t, rows)| (t.clone(), rows.as_array().cloned().unwrap_or_default()))
                .collect();
            capture.services.insert(name.to_string(), tables);
        }
        Ok(capture)
    }

    async fn get(&self, path: &str, query: &[(&str, String)]) -> ToolResult {
        self.send(self.request(Method::GET, path).query(query))
            .await
    }

    async fn post(&self, path: &str, body: Value) -> ToolResult {
        self.send(self.request(Method::POST, path).json(&body))
            .await
    }

    fn request(&self, method: Method, path: &str) -> reqwest::RequestBuilder {
        let req = self
            .http
            .request(method, format!("{}/_twin{path}", self.base_url));
        match &self.admin_token {
            Some(token) => req.header(ADMIN_HEADER, token),
            None => req,
        }
    }

    async fn send(&self, req: reqwest::RequestBuilder) -> ToolResult {
        let resp = req
            .send()
            .await
            .map_err(|e| err(format!("TwinGym unreachable at {}: {e}", self.base_url)))?;
        let status = resp.status();
        let text = resp.text().await.map_err(|e| err(e.to_string()))?;
        let body = serde_json::from_str(&text).unwrap_or(Value::String(text));
        if status.is_success() {
            Ok(body)
        } else {
            Err(json!({"status": status.as_u16(), "body": body}))
        }
    }
}

/// Read a regular file without following a final symlink or blocking on a FIFO
/// or device.
fn read_regular_file(path: &str) -> std::io::Result<String> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    let mut text = String::new();
    file.read_to_string(&mut text)?;
    Ok(text)
}

fn err(message: impl Into<String>) -> Value {
    json!({"error": message.into()})
}

fn missing(key: &str) -> Value {
    err(format!("missing required argument `{key}`"))
}

fn opt_str(args: &Value, key: &str) -> Result<Option<String>, Value> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(err(format!("`{key}` must be a string"))),
    }
}

fn req_str(args: &Value, key: &str) -> Result<String, Value> {
    opt_str(args, key)?.ok_or_else(|| missing(key))
}

fn opt_i64(args: &Value, key: &str) -> Result<Option<i64>, Value> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_i64()
            .map(Some)
            .ok_or_else(|| err(format!("`{key}` must be an integer"))),
    }
}
