# TwinGym

Open-source, self-hosted LocalStack for SaaS and agent APIs.

TwinGym runs stateful, deterministic local twins of third-party APIs (Stripe, GitHub, Linear) inside a single static Rust binary (~28 MB Docker image) backed by an in-memory SQLite world engine. Your app, test suite, or AI agent talks to `https://api.stripe.com`, `https://api.github.com`, and `https://api.linear.app` with zero code changes while TwinGym intercepts traffic locally, tracks a shared virtual clock, injects reproducible faults, checks SQL business invariants, and snapshots or rewinds the entire world in milliseconds.

## Why TwinGym

- **Zero-code-change HTTPS interception (`twingym exec`)**: Generates an ephemeral local CA and TLS certificates on the fly, sets `HTTPS_PROXY` and CA bundle variables for your subprocess (`curl`, Python `requests`/`httpx`, Node `fetch`/`https`, Go `net/http`), routes simulated vendor hosts to TwinGym, and refuses all other hosts with `502` so tests never touch live vendors.
- **Deterministic multi-service worlds**: Stripe, GitHub, and Linear share one SQLite database, one virtual clock, and atomic `snapshot` / `restore` / `.pod` export and import.
- **Adversarial chaos and business invariants**: Inject seeded rate limits (`429`), latency, and `fail_after_commit` (`502` after the write succeeds) to test retry and idempotency logic, then run SQL invariants to catch over-refunds, orphaned comments, or broken references.
- **Native AI agent control (`twingym mcp` + Web Console)**: Ships a stdio MCP server (13 tools) for Claude Code, Codex, and OpenCode, an agent skill in `skills/twingym/SKILL.md`, and an embedded descriptor-driven Web Console at `http://127.0.0.1:5110/`.
- **Self-hosted ready**: Single static `FROM scratch` Docker image with `TWINGYM_ADMIN_TOKEN` control-plane authentication and an optional LocalStack AWS sidecar in `docker-compose.yml`.

## Quick start

### 1. Build and start the server

```sh
cargo build --release -p twingym-cli

./target/release/twingym serve \
  --seed stripe:ecommerce_dispute \
  --seed github:triage_repo \
  --seed linear:engineering_sprint
```

Open the Web Console at `http://127.0.0.1:5110/`.

### 2. Run unmodified commands against the twins

```sh
# Stripe (https://api.stripe.com)
twingym exec -- curl -s -u sk_test_local: https://api.stripe.com/v1/customers

# GitHub (https://api.github.com)
twingym exec -- curl -s -H "Authorization: Bearer ghp_local" \
  https://api.github.com/repos/octocat/twingym-demo/issues

# Linear GraphQL (https://api.linear.app)
twingym exec -- curl -s -XPOST https://api.linear.app/graphql \
  -H "Authorization: lin_api_local" \
  -H "Content-Type: application/json" \
  -d '{"query":"{ issues(first: 5) { nodes { identifier title } } }"}'
```

### 3. Connect a coding agent via MCP

```sh
# Claude Code
claude mcp add twingym -- twingym mcp

# Codex
codex mcp add twingym -- twingym mcp
```

See [skills/twingym/SKILL.md](skills/twingym/SKILL.md) for the full MCP tool table, OpenCode configuration, and agent testing recipes.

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
| **Stripe** (`twin-stripe`) | `api.stripe.com` | `/` | `ecommerce_dispute` | `/v1` customers, products, prices, payment intents, charges, refunds, subscriptions, invoices, events; form + JSON bodies; `Idempotency-Key` replay; signed webhooks; over-refund SQL invariants; opt-in live parity test |
| **GitHub** (`twin-github`) | `api.github.com` | `/github` | `triage_repo` | Repos, issues, labels, comments, pull requests, reviews, check runs, merge state machine, RFC 5988 `Link` pagination, SQL invariants |
| **Linear** (`twin-linear`) | `api.linear.app` | `/linear` | `engineering_sprint` | Stateful `/graphql` for teams, workflow states, cycles, projects, labels, issues, comments; Relay cursor pagination; query depth/fanout/fragment-cycle DoS bounds; SQL invariants |

## Control API (`/_twin/*`)

When `TWINGYM_ADMIN_TOKEN` is set, all control routes except `/_twin/health` require `X-TwinGym-Admin-Token`. Requests arriving with a simulated vendor `Host` header cannot access `/_twin/*`.

- `GET /_twin/health`
- `GET /_twin/services`
- `GET /_twin/state?service=<name>`
- `GET /_twin/log?service=<name>&after=<seq>`
- `POST /_twin/reset` (`{initial_time?, service?, fixture?, seeds?: [{service, fixture}]}`)
- `POST /_twin/seed` (`{service, fixture}`)
- `POST /_twin/snapshot` / `POST /_twin/restore`
- `POST /_twin/clock/advance` (`{seconds}`)
- `POST /_twin/chaos` (`{service, seed?, rate_limit_prob?, latency_ms?, fail_after_commit?, fail_after_commit_once?}`)
- `POST /_twin/invariants/check` (`{service?}`)
- `GET /_twin/pod/export` / `POST /_twin/pod/import`

## Workspace layout

- `crates/twingym-core`: Deterministic SQLite `World` engine, `Twin` trait, `ChaosEngine`, SQL invariant checker, `.pod` serialization, host router, and `/_twin/*` control plane.
- `crates/twingym-proxy`: Ephemeral local CA and HTTPS MITM intercept gateway (`twingym exec`).
- `crates/twingym-mcp`: Local stdio MCP server (`twingym mcp`) and embedded Web Console.
- `crates/twin-stripe`: Stateful Stripe `/v1` twin and opt-in live parity harness.
- `crates/twin-github`: Stateful GitHub REST twin.
- `crates/twin-linear`: Stateful Linear GraphQL twin.
- `crates/twingym-cli`: Unified `twingym` binary (`serve`, `exec`, `mcp`).

## Development

```sh
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

See [ROADMAP.md](ROADMAP.md) for the broader architecture and Twin Foundry roadmap.

## License

MIT
