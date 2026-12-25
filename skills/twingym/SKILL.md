---
name: twingym
description: Test code and event-driven AI agents that integrate with SaaS APIs (Stripe, GitHub, Linear, Slack, and other TwinGym twins) against a local, deterministic simulation instead of real vendors. Use when you need to run an app, agentic bot, or test suite without live credentials, register loopback webhooks, seed fixtures, inject rate limits or post-commit failures, check data invariants, advance virtual time, or snapshot and rewind state. Drives the `twingym` CLI and its `twingym mcp` control tools.
---

# TwinGym

TwinGym runs local stateful twins of vendor APIs (Stripe, GitHub, Linear, Slack)
in one process. Your code talks to them through its normal SDK; you inspect and
steer the simulated world through the `/_twin/*` control API, most easily via
the `twingym mcp` tools.

## 1. Boot

```sh
./target/release/twingym serve                          # http://127.0.0.1:5110
./target/release/twingym serve --port 5120 --bind 127.0.0.1
./target/release/twingym serve \
  --seed stripe:ecommerce_dispute \
  --seed github:triage_repo \
  --seed linear:engineering_sprint \
  --seed slack:incident_room
TWINGYM_ADMIN_TOKEN=dev ./target/release/twingym serve  # require X-TwinGym-Admin-Token on /_twin/*
```

Run it in the background and wait for `GET /_twin/health` to return `{"ok":true}`.
The Web Console is at `http://127.0.0.1:5110/`.

## 2. Point code at the twins

`twingym exec` runs a command with the twins' vendor hosts (`api.stripe.com`,
`api.github.com`, `api.linear.app`, `slack.com`, `api.slack.com`) routed to TwinGym:

```sh
./target/release/twingym exec -- npm test
./target/release/twingym exec --twin-url http://127.0.0.1:5120 -- python app.py
```

The `--` is required. Non-simulated external hosts fail with `502` for any
client that honors proxy environment variables (`curl`, Python 3.13+
`urllib`/`requests`/`httpx`, Go `net/http`, Node `fetch`/`https`). Clients that
bypass proxy env vars (for example `stripe-node`'s default `https.Agent`) must
either use a proxy-aware client (`Stripe.createFetchHttpClient()`) or point
their base URL at the twin's `mount` from `list_services`
(`http://127.0.0.1:5110/` for Stripe, `http://127.0.0.1:5110/github`,
`http://127.0.0.1:5110/linear`, `http://127.0.0.1:5110/slack`). For
`stripe-python`, pass `ca_bundle_path=os.environ["SSL_CERT_FILE"]` because its
bundled CA ignores `SSL_CERT_FILE`.

## 3. Register the MCP tools (MCP `2026-07-28`)

TwinGym implements stateless **MCP `2026-07-28`** (`server/discover`, per-request
`_meta["io.modelcontextprotocol/protocolVersion"]`, tool `title`/`annotations`,
and `structuredContent`) over both stdio (`twingym mcp`) and Streamable HTTP
(`POST http://127.0.0.1:5110/_twin/mcp`). Add `--twin-url` when not on the
default port and `--admin-token` (or `TWINGYM_ADMIN_TOKEN`) when the server
requires one.

Claude Code:

```sh
claude mcp add twingym -- ./target/release/twingym mcp
claude mcp add twingym -e TWINGYM_ADMIN_TOKEN=dev -- ./target/release/twingym mcp --twin-url http://127.0.0.1:5120
```

Codex:

```sh
codex mcp add twingym -- ./target/release/twingym mcp
```

OpenCode, in `opencode.json`:

```json
{
  "mcp": {
    "twingym": {
      "type": "local",
      "command": ["./target/release/twingym", "mcp", "--twin-url", "http://127.0.0.1:5110"],
      "environment": { "TWINGYM_ADMIN_TOKEN": "dev" }
    }
  }
}
```

## 4. Tools (16)

| Tool | Use |
|---|---|
| `list_services` | Twins, their resource tables, fixture names, valid `chaos_operations`, and invariants. Call first. |
| `get_state` `{service}` | Rows per resource, clock, chaos, snapshot ids, invariant results. |
| `get_request_log` `{service?, after?}` | Requests served. Page with the last `seq` as `after`. |
| `reset_world` `{service?, fixture?, initial_time?}` | Wipe everything (data, chaos, snapshots, webhooks); optionally seed a fixture. |
| `seed_fixture` `{service, fixture}` | Seed one service's fixture into the current world without wiping other services. |
| `snapshot` / `restore` `{snapshot_id}` | Save and rewind the whole world, clock included. |
| `advance_clock` `{seconds}` | 3600 = 1h, 86400 = 1d. Drives Stripe trial expiry, monthly subscription renewals, and idempotency TTLs. |
| `set_chaos` `{service, seed, rate_limit_prob, latency_ms, fail_after_commit, fail_after_commit_once}` | Replaces that service's fault config. Unknown operation names return HTTP `400` with `valid_operations`. `{service}` alone turns chaos off. |
| `check_invariants` `{service?}` | Pass/fail per invariant with offending rows. |
| `export_pod` / `import_pod` `{path}` | Save or load the whole world as a portable `.pod` JSON file. |
| `state_diff` `{snapshot_id?, service?}` | Rows added/removed/changed since a snapshot taken through these tools, or since the previous `state_diff`. The first call only sets the baseline. |
| `register_webhook` `{service, url, events?, secret?}` | Subscribe a loopback URL (`127.0.0.1` or `::1`) to real signed webhook deliveries from a twin. |
| `list_webhooks` `{service?}` | List registered webhook subscriptions. |
| `webhook_deliveries` `{service?}` | Inspect recorded webhook outbox deliveries and delivery status. |

Tool failures (bad args, 4xx/5xx from TwinGym, server down) come back with
`isError: true` and the HTTP status and body. A `401` means the admin token is
missing or wrong.

## 5. Recipes

**Seed, run, verify.**
Call `list_services` to read exact `fixtures` and `chaos_operations`, seed one
or more services via `seed_fixture`, run your code under `twingym exec`, then
call `check_invariants` and `get_request_log`.

**Event-driven agentic bots (webhooks).**
Start your local agent webhook server on `http://127.0.0.1:<port>/webhook`, then
subscribe it via `register_webhook`:
- Linear: `{"service": "linear", "url": "http://127.0.0.1:9000/linear", "events": ["Issue", "Comment"], "secret": "lin_sec"}`
- Slack: `{"service": "slack", "url": "http://127.0.0.1:9000/slack", "events": ["message", "app_mention"], "secret": "slack_sec"}`
- GitHub: `{"service": "github", "url": "http://127.0.0.1:9000/github", "events": ["issues", "pull_request"], "secret": "gh_sec"}`
- Stripe: `{"service": "stripe", "url": "http://127.0.0.1:9000/stripe", "events": ["invoice.paid", "charge.refunded"], "secret": "whsec_local"}`

Trigger a Linear `issueCreate` or Slack `<@U_TWINGYM_BOT>` message (use a
human user token like `Authorization: Bearer xoxp-U_ALICE` so the message is
authored by a human without `bot_id`), and TwinGym signs (with wall-clock
timestamps compatible with official Stripe, GitHub, Linear, and Slack verifiers)
and POSTs the event to your local bot immediately. Inspect `webhook_deliveries`
to verify every delivery and header; `list_webhooks` redacts secrets and reports
`has_secret`.

**Retry and idempotency under faults.**
Read `chaos_operations` from `list_services` (e.g. `"POST /v1/refunds"` for
Stripe, `"POST /repos/{owner}/{repo}/issues"` for GitHub, `"POST /graphql"` for
Linear, `"POST /api/chat.postMessage"` for Slack). Call `snapshot`, then:
`set_chaos {"service": "stripe", "seed": 1, "fail_after_commit_once": {"POST /v1/refunds": 1}}`.
Run the code, then call `check_invariants` and `state_diff {snapshot_id}` to
confirm exactly one write.

**Time travel (trials & subscription renewals).**
Create a Stripe subscription with `trial_period_days=7`, call `snapshot`, then
`advance_clock {"seconds": 604800}` to transition `trialing` -> `active` and
emit `invoice.paid`, or advance another 30 days (`2592000`) to bill the renewal
invoice. Call `restore {snapshot_id}` to replay from the same moment.

**Hand off a failing world.**
`export_pod {path: "repro.pod"}`; anyone can `import_pod` it to reproduce.
`export_pod` never overwrites: pick a new file name each time. Both tools
refuse symlinks and other non-regular files.

## 6. Without MCP

Every tool maps to the HTTP control API, for scripts and CI:

```sh
curl -s localhost:5110/_twin/services
curl -s 'localhost:5110/_twin/state?service=stripe'
curl -s 'localhost:5110/_twin/log?service=stripe&after=0'
curl -s -XPOST localhost:5110/_twin/reset -H 'content-type: application/json' -d '{}'
curl -s -XPOST localhost:5110/_twin/seed -H 'content-type: application/json' -d '{"service":"slack","fixture":"incident_room"}'
curl -s -XPOST localhost:5110/_twin/snapshot
curl -s -XPOST localhost:5110/_twin/restore -H 'content-type: application/json' -d '{"snapshot_id":"snap_000001"}'
curl -s -XPOST localhost:5110/_twin/clock/advance -H 'content-type: application/json' -d '{"seconds":604800}'
curl -s -XPOST localhost:5110/_twin/chaos -H 'content-type: application/json' -d '{"service":"stripe","fail_after_commit_once":{"POST /v1/refunds":1}}'
curl -s -XPOST localhost:5110/_twin/invariants/check -H 'content-type: application/json' -d '{}'
curl -s -XPOST localhost:5110/_twin/webhooks -H 'content-type: application/json' -d '{"service":"linear","url":"http://127.0.0.1:9000/webhook","events":["Issue","Comment"]}'
curl -s 'localhost:5110/_twin/webhooks/deliveries?service=linear'
curl -s localhost:5110/_twin/pod/export > world.pod
curl -s -XPOST localhost:5110/_twin/pod/import -H 'content-type: application/json' --data-binary @world.pod
```

Add `-H "X-TwinGym-Admin-Token: $TWINGYM_ADMIN_TOKEN"` when a token is set.
