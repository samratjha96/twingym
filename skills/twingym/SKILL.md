---
name: twingym
description: Test code that calls SaaS APIs (Stripe, GitHub, Linear, and other TwinGym twins) against a local, deterministic simulation instead of the real vendor. Use when you need to run an app or test suite without live credentials, seed fixtures, inject rate limits or post-commit failures, check data invariants, advance time, or snapshot and rewind state. Drives the `twingym` CLI and its `twingym mcp` control tools.
---

# TwinGym

TwinGym runs local "twins" of vendor APIs in one process. Your code talks to
them through its normal SDK; you inspect and steer the simulated world through
the `/_twin/*` control API, most easily via the `twingym mcp` tools.

## 1. Boot

```sh
twingym serve                          # http://127.0.0.1:5110
twingym serve --port 5120 --bind 127.0.0.1
twingym serve --seed stripe:ecommerce_dispute --seed github:triage_repo --seed linear:engineering_sprint
TWINGYM_ADMIN_TOKEN=dev twingym serve  # require X-TwinGym-Admin-Token on /_twin/*
```

Run it in the background and wait for `GET /_twin/health` to return `{"ok":true}`.
The Web Console is at `http://127.0.0.1:5110/`.

## 2. Point code at the twins

`twingym exec` runs a command with the twins' vendor hosts (`api.stripe.com`,
`api.github.com`, `api.linear.app`) routed to TwinGym:

```sh
twingym exec -- npm test
twingym exec --twin-url http://127.0.0.1:5120 -- python app.py
```

The `--` is required. If your HTTP client ignores proxy environment variables,
point the SDK's base URL at the twin's `mount` from `list_services` instead
(`http://127.0.0.1:5110/` for Stripe, `http://127.0.0.1:5110/github`,
`http://127.0.0.1:5110/linear`).

## 3. Register the MCP tools

`twingym mcp` is a stdio MCP server. It needs `twingym serve` already running.
Add `--twin-url` when not on the default port and `--admin-token` (or
`TWINGYM_ADMIN_TOKEN`) when the server requires one.

Claude Code:

```sh
claude mcp add twingym -- twingym mcp
claude mcp add twingym -e TWINGYM_ADMIN_TOKEN=dev -- twingym mcp --twin-url http://127.0.0.1:5120
```

Codex:

```sh
codex mcp add twingym -- twingym mcp
```

or in `~/.codex/config.toml`:

```toml
[mcp_servers.twingym]
command = "twingym"
args = ["mcp", "--twin-url", "http://127.0.0.1:5110"]
```

OpenCode, in `opencode.json`:

```json
{
  "mcp": {
    "twingym": {
      "type": "local",
      "command": ["twingym", "mcp", "--twin-url", "http://127.0.0.1:5110"],
      "environment": { "TWINGYM_ADMIN_TOKEN": "dev" }
    }
  }
}
```

## 4. Tools

| Tool | Use |
|---|---|
| `list_services` | Twins, their resource tables, fixture names, invariants. Call first. |
| `get_state` `{service}` | Rows per resource, clock, chaos, snapshot ids, invariant results. |
| `get_request_log` `{service?, after?}` | Requests served. Page with the last `seq` as `after`. |
| `reset_world` `{service?, fixture?, initial_time?}` | Wipe everything (data, chaos, snapshots); optionally seed a fixture. |
| `seed_fixture` `{service, fixture}` | Seed one service's fixture into the current world without wiping other services. |
| `snapshot` / `restore` `{snapshot_id}` | Save and rewind the whole world, clock included. |
| `advance_clock` `{seconds}` | 3600 = 1h, 86400 = 1d. Drives trials, expiries, retries. |
| `set_chaos` `{service, seed, rate_limit_prob, latency_ms, fail_after_commit, fail_after_commit_once}` | Replaces that service's fault config. `{service}` alone turns chaos off. |
| `check_invariants` `{service?}` | Pass/fail per invariant with offending rows. |
| `export_pod` / `import_pod` `{path}` | Save or load the whole world as a portable `.pod` JSON file. |
| `state_diff` `{snapshot_id?, service?}` | Rows added/removed/changed since a snapshot taken through these tools, or since the previous `state_diff`. The first call only sets the baseline. |

Tool failures (bad args, 4xx/5xx from TwinGym, server down) come back with
`isError: true` and the HTTP status and body. A `401` means the admin token is
missing or wrong.

## 5. Recipes

**Seed, run, verify.**
`list_services` to read fixture names, `reset_world {service, fixture}`, run
the code under `twingym exec`, then `check_invariants` and `get_request_log`.
Never guess fixture names; use the ones `list_services` returns.

**Prove a change touched only what it should.**
`state_diff {}` to set a baseline, run one operation, `state_diff {}` again.

**Retry and idempotency under faults.**
`snapshot`, then `set_chaos {service, seed: 1, fail_after_commit_once: {"<operation>": 1}}`
so the next call commits and then errors. Run the code, then `check_invariants`
and `state_diff {snapshot_id}` to confirm exactly one write. Use
`rate_limit_prob` for 429s and `latency_ms` for timeouts. A fixed `seed`
makes faults reproducible.

**Time travel.**
`snapshot`, `advance_clock {seconds: 86400}`, exercise renewals or expiries,
then `restore {snapshot_id}` to try again from the same moment.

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
curl -s -XPOST localhost:5110/_twin/seed -H 'content-type: application/json' -d '{"service":"stripe","fixture":"ecommerce_dispute"}'
curl -s -XPOST localhost:5110/_twin/snapshot
curl -s -XPOST localhost:5110/_twin/restore -H 'content-type: application/json' -d '{"snapshot_id":"snap_000001"}'
curl -s -XPOST localhost:5110/_twin/clock/advance -H 'content-type: application/json' -d '{"seconds":3600}'
curl -s -XPOST localhost:5110/_twin/chaos -H 'content-type: application/json' -d '{"service":"stripe","rate_limit_prob":0.2}'
curl -s -XPOST localhost:5110/_twin/invariants/check -H 'content-type: application/json' -d '{}'
curl -s localhost:5110/_twin/pod/export > world.pod
curl -s -XPOST localhost:5110/_twin/pod/import -H 'content-type: application/json' --data-binary @world.pod
```

Add `-H "X-TwinGym-Admin-Token: $TWINGYM_ADMIN_TOKEN"` when a token is set.
