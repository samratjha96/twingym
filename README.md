# TwinGym

Open-source, self-hosted LocalStack for SaaS and agent APIs.

TwinGym runs stateful, deterministic local twins of third-party APIs (**Stripe**, **GitHub**, **Linear**, **Slack**) inside a single static Rust binary (~28 MB Docker image) backed by an in-memory SQLite world engine. Your app, test suite, or event-driven AI agent talks to `https://api.stripe.com`, `https://api.github.com`, `https://api.linear.app`, and `https://slack.com` with zero code changes while TwinGym intercepts traffic locally, delivers signed webhooks to local loopback agents, advances a shared virtual clock (driving trials and subscription renewals), injects reproducible faults, checks SQL business invariants, and snapshots or rewinds the entire world in milliseconds.

## Why TwinGym

- **Zero-code-change HTTPS interception (`twingym exec`)**: Generates an ephemeral local CA and TLS certificates on the fly, sets `HTTPS_PROXY` and CA bundle variables for your subprocess (`curl`, Python `requests`/`httpx`, Node `fetch`/`https`, Go `net/http`), routes simulated vendor hosts to TwinGym, and refuses all other hosts with `502` so tests never touch live vendors.
- **Event-driven webhooks for AI agents (`/_twin/webhooks`)**: Subscribe any local loopback callback (`http://127.0.0.1:<port>/webhook`) to domain events emitted by Linear (`Issue`, `Comment`), GitHub (`issues`, `issue_comment`, `pull_request`, `pull_request_review`), Slack (`message`, `app_mention`), and Stripe (`invoice.paid`, `charge.refunded`, etc.) with service-native HMAC signatures. Build and test event-driven agentic bots without enterprise accounts or sandboxes.
- **Deterministic multi-service worlds**: Stripe, GitHub, Linear, and Slack share one SQLite database, one virtual clock (with clock-driven Stripe trial expiry and subscription renewal), and atomic `snapshot` / `restore` / `.pod` export and import.
- **Adversarial chaos and business invariants**: `GET /_twin/services` advertises exact `chaos_operations` keys and `POST /_twin/chaos` rejects unknown operation names with `400`. Inject seeded rate limits (`429`), latency, and `fail_after_commit` (`502` after the write succeeds), then run SQL invariants to catch over-refunds, orphaned comments, broken thread parents, or invalid references.
- **Native AI agent control (MCP `2026-07-28` + Web Console)**: Ships a stateless MCP `2026-07-28` server (16 tools with `server/discover`, tool annotations, and `structuredContent`) over both stdio (`twingym mcp`) and Streamable HTTP (`POST /_twin/mcp`), an agent skill in `skills/twingym/SKILL.md`, and an embedded descriptor-driven Web Console at `http://127.0.0.1:5110/`.
- **Self-hosted ready**: Single static `FROM scratch` Docker image with `TWINGYM_ADMIN_TOKEN` control-plane authentication and an optional LocalStack AWS sidecar in `docker-compose.yml`.

## Quick start

### 1. Build and start the server

```sh
cargo build --release -p twingym-cli

./target/release/twingym serve \
  --seed stripe:ecommerce_dispute \
  --seed github:triage_repo \
  --seed linear:engineering_sprint \
  --seed slack:incident_room
```

(Or run `cargo install --path crates/twingym-cli` to put `twingym` on your `PATH`.)

Open the Web Console at `http://127.0.0.1:5110/`.

### 2. Run unmodified commands against the twins

```sh
# Stripe (https://api.stripe.com)
./target/release/twingym exec -- curl -s -u sk_test_local: https://api.stripe.com/v1/customers

# GitHub (https://api.github.com)
./target/release/twingym exec -- curl -s -H "Authorization: Bearer ghp_local" \
  https://api.github.com/repos/octocat/twingym-demo/issues

# Linear GraphQL (https://api.linear.app)
./target/release/twingym exec -- curl -s -XPOST https://api.linear.app/graphql \
  -H "Authorization: lin_api_local" \
  -H "Content-Type: application/json" \
  -d '{"query":"{ issues(first: 5) { nodes { identifier title assignee { name } } } }"}'

# Slack Web API (https://slack.com)
./target/release/twingym exec -- curl -s -H "Authorization: Bearer xoxb-local" \
  https://slack.com/api/conversations.list
```

### 3. Connect a coding agent via MCP

```sh
# Claude Code
claude mcp add twingym -- ./target/release/twingym mcp

# Codex
codex mcp add twingym -- ./target/release/twingym mcp
```

See [skills/twingym/SKILL.md](skills/twingym/SKILL.md) for the full 16-tool MCP table, OpenCode configuration, webhook recipes, and fault-injection examples.

### 4. Self-host with Docker

```sh
export TWINGYM_ADMIN_TOKEN=$(openssl rand -hex 24)
docker compose up -d --build                  # TwinGym on :5110
docker compose --profile aws up -d --build    # TwinGym + LocalStack on :4566
```

See [twingym.yaml.example](twingym.yaml.example) for the deployment reference.

## Built-in twins

| Service | Host | Mount | Fixtures | Highlights |
|---|---|---|---|---|
| **Stripe** (`twin-stripe`) | `api.stripe.com` | `/` | `ecommerce_dispute` | `/v1` customers & `/customers/search`, products, prices, payment intents, charges, refunds (`charge_disputed` guard), disputes, payment methods, subscriptions (update/cancel/dunning `past_due`), checkout sessions, setup intents, `/v1/balance`, invoices, events; `expand[]`; clock-driven billing; idempotency; signed webhooks; SQL invariants |
| **GitHub** (`twin-github`) | `api.github.com` | `/github` | `triage_repo` | `/user`, `/search/issues` (`in:title`), repos, `git/refs` & branches, `contents/{path}` read/write with Git blob SHAs, issues (`since=`, labels, assignees, reactions), comments, pull requests (branch validation, inline review comments, check/review merge guards), reviews, check runs, RFC 5988 `Link` pagination, signed webhooks, SQL invariants |
| **Linear** (`twin-linear`) | `api.linear.app` | `/linear` | `engineering_sprint` | Stateful `/graphql` for `viewer`, users, teams, workflow states, cycles, projects, labels, issues (`assignee`, `estimate`, `dueDate`), comments; `cycle`/`project`/`assignee` filters; Relay cursor pagination; query depth/fanout/fragment-cycle DoS bounds; signed `Issue`/`Comment` webhooks; SQL invariants |
| **Slack** (`twin-slack`) | `slack.com`, `api.slack.com` | `/slack` | `incident_room` | `auth.test`, `users.list`/`info`/`lookupByEmail`, `conversations.list`/`info`/`create`/`invite`/`setTopic`/`setPurpose`/`open` (DMs)/`history`/`replies`, `chat.postMessage`/`update`/`delete`/`getPermalink`/`postEphemeral`, `reactions.add`/`remove`/`get`, `files.getUploadURLExternal`/`completeUploadExternal`/`info`, `views.open`, human `xoxp-*` tokens, signed Events API webhooks, SQL invariants |

## Control API (`/_twin/*`)

When `TWINGYM_ADMIN_TOKEN` is set, all control routes except `/_twin/health` require `X-TwinGym-Admin-Token`. Requests arriving with a simulated vendor `Host` header cannot access `/_twin/*`.

- `GET /_twin/health`
- `GET /_twin/services` (includes `fixtures`, `resources`, `chaos_operations`, `invariants`)
- `GET /_twin/state?service=<name>`
- `GET /_twin/log?service=<name>&after=<seq>`
- `POST /_twin/reset` (`{initial_time?, service?, fixture?, seeds?: [{service, fixture}]}`)
- `POST /_twin/seed` (`{service, fixture}`)
- `POST /_twin/snapshot` / `POST /_twin/restore`
- `POST /_twin/clock/advance` (`{seconds}`)
- `POST /_twin/chaos` (`{service, seed?, rate_limit_prob?, latency_ms?, fail_after_commit?, fail_after_commit_once?}`)
- `POST /_twin/invariants/check` (`{service?}`)
- `POST /_twin/webhooks` (`{service, url, events?, secret?}`) / `GET /_twin/webhooks` / `DELETE /_twin/webhooks/{id}`
- `GET /_twin/webhooks/deliveries?service=<name>`
- `GET /_twin/pod/export` / `POST /_twin/pod/import`
- `POST /_twin/mcp` (stateless Streamable HTTP MCP `2026-07-28` endpoint)

## Workspace layout

- `crates/twingym-core`: Deterministic SQLite `World` engine, `Twin` trait, `ChaosEngine`, SQL invariant checker, loopback webhook outbox, `.pod` serialization, host router, and `/_twin/*` control plane.
- `crates/twingym-proxy`: Ephemeral local CA and HTTPS MITM intercept gateway (`twingym exec`).
- `crates/twingym-mcp`: Stateless MCP `2026-07-28` server (stdio `twingym mcp` + Streamable HTTP `POST /_twin/mcp`, 16 tools) and embedded Web Console.
- `crates/twin-stripe`: Stateful Stripe `/v1` twin and opt-in live parity harness.
- `crates/twin-github`: Stateful GitHub REST twin.
- `crates/twin-linear`: Stateful Linear GraphQL twin.
- `crates/twin-slack`: Stateful Slack Web API & Events API twin.
- `crates/twingym-cli`: Unified `twingym` binary (`serve`, `exec`, `mcp`).

## Development

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

See [ROADMAP.md](ROADMAP.md) for the broader architecture and Twin Foundry roadmap.

## License

MIT
