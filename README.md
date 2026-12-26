<p align="center">
  <picture>
    <source srcset=".github/assets/logo-dark.svg" media="(prefers-color-scheme: dark)">
    <source srcset=".github/assets/logo-light.svg" media="(prefers-color-scheme: light)">
    <img src=".github/assets/logo-light.svg" alt="TwinGym logo">
  </picture>
</p>
<p align="center">A fully functional local SaaS stack. Run and test AI agents and apps offline without touching real services.</p>
<p align="center">
  <a href="./LICENSE"><img alt="License" src="https://img.shields.io/badge/license-MIT-blue?style=flat-square" /></a>
  <img alt="Rust" src="https://img.shields.io/badge/rust-edition%202024-orange?style=flat-square" />
  <img alt="MCP" src="https://img.shields.io/badge/MCP-2026--07--28-black?style=flat-square" />
  <img alt="Docker" src="https://img.shields.io/badge/docker-~30MB%20scratch-2496ED?style=flat-square" />
</p>

---

TwinGym runs stateful, deterministic local twins of **Stripe**, **GitHub**, **Linear**, and **Slack** inside a single static Rust binary backed by an in-memory SQLite world engine.

Your app, test suite, or autonomous agent talks to `https://api.stripe.com`, `https://api.github.com`, `https://api.linear.app`, and `https://slack.com` while TwinGym intercepts HTTPS locally, delivers signed webhooks with unique delivery IDs, advances a shared virtual clock, injects seeded faults, checks SQL business invariants, and snapshots or rewinds the entire world in milliseconds.

### Installation

```bash
# Build from source (requires Rust 1.85+)
cargo install --path crates/twingym-cli

# Or build a local release binary
cargo build --release -p twingym-cli

# Or run with Docker (~30 MB scratch image)
docker build -t twingym:local .
docker run -p 5110:5110 twingym:local
```

### Quick Start

Start the server with all four built-in fixtures seeded:

```bash
twingym serve \
  --seed stripe:ecommerce_dispute \
  --seed github:triage_repo \
  --seed linear:engineering_sprint \
  --seed slack:incident_room
```

Open the Web Console at `http://127.0.0.1:5110/`.

Run unmodified commands against the twins using `twingym exec`:

```bash
# Stripe (https://api.stripe.com)
twingym exec -- curl -s -u sk_test_local: https://api.stripe.com/v1/customers

# GitHub (https://api.github.com)
twingym exec -- curl -s -H "Authorization: Bearer ghp_local" \
  https://api.github.com/repos/octocat/twingym-demo/contents/README.md

# Linear GraphQL (https://api.linear.app)
twingym exec -- curl -s -XPOST https://api.linear.app/graphql \
  -H "Authorization: lin_api_local" \
  -H "Content-Type: application/json" \
  -d '{"query":"{ issues(first: 5) { nodes { identifier title assignee { name } } } }"}'

# Slack Web API (https://slack.com)
twingym exec -- curl -s -H "Authorization: Bearer xoxb-local" \
  https://slack.com/api/conversations.list
```

> [!TIP]
> `twingym exec` generates an ephemeral CA with AKI/SKI extensions (compatible with Python 3.13+, Node, Go, and curl), sets `HTTPS_PROXY` and CA bundle env vars, and refuses non-simulated hosts with `502`. Clients that ignore proxy env vars (such as `stripe-node`'s default `https.Agent`) can use a proxy-aware client (`Stripe.createFetchHttpClient()`) or point directly at the twin mount (`http://127.0.0.1:5110/`).

### Built-in Twins

| Service | Intercepted Hosts | Direct Mount | Fixture | Coverage |
| --- | --- | --- | --- | --- |
| **Stripe** | `api.stripe.com` | `/` | `ecommerce_dispute` | Customers & `/v1/customers/search`, products, prices, payment intents, charges, refunds (`charge_disputed` guard), disputes, payment methods, subscriptions (update, cancel, `cancel_at_period_end`, failing-card `past_due` dunning), checkout sessions, setup intents, `/v1/balance`, invoices, `expand[]`, idempotency replay, clock-driven billing, signed webhooks, SQL invariants |
| **GitHub** | `api.github.com` | `/github` | `triage_repo` | `/user`, `/search/issues` (`in:title`), repos, `git/refs` & branches, `contents/{path}` read/write with Git SHA-1 blob SHAs, issues (`since=`, labels, assignees, reactions), comments, pull requests (branch validation, inline review comments, check-run & `CHANGES_REQUESTED` merge guards), reviews, check runs, `Link` pagination, signed webhooks, SQL invariants |
| **Linear** | `api.linear.app` | `/linear` | `engineering_sprint` | Stateful `/graphql` for `viewer`, users, teams, workflow states, cycles, projects, labels, issues (`assignee`, `estimate`, `dueDate`), comments, `cycle`/`project`/`assignee` filters, Relay cursor pagination, query depth/fanout/fragment-cycle DoS bounds, signed `Issue`/`Comment` webhooks, SQL invariants |
| **Slack** | `slack.com`, `api.slack.com` | `/slack` | `incident_room` | `auth.test`, `users.list`/`info`/`lookupByEmail`, `conversations.list`/`info`/`create`/`invite`/`setTopic`/`setPurpose`/`open` (DMs)/`history`/`replies`, `chat.postMessage`/`update`/`delete`/`getPermalink`/`postEphemeral`, `reactions.add`/`remove`/`get`, `files.getUploadURLExternal`/`completeUploadExternal`/`info`, `views.open`, human `xoxp-*` tokens, signed Events API webhooks, SQL invariants |

### MCP Control Plane (`2026-07-28`)

TwinGym ships a stateless **MCP `2026-07-28`** server with 16 tools (`server/discover`, per-request protocol version negotiation, tool annotations, and `structuredContent`) over both **stdio** and **Streamable HTTP** (`POST /_twin/mcp`).

```bash
# Claude Code
claude mcp add twingym -- twingym mcp

# Codex
codex mcp add twingym -- twingym mcp
```

OpenCode (`opencode.json`):

```json
{
  "mcp": {
    "twingym": {
      "type": "local",
      "command": ["twingym", "mcp", "--twin-url", "http://127.0.0.1:5110"]
    }
  }
}
```

Or connect any Streamable HTTP MCP client directly to `http://127.0.0.1:5110/_twin/mcp`.

See [skills/twingym/SKILL.md](./skills/twingym/SKILL.md) for the full 16-tool reference, agent skill definition, webhook recipes, and fault-injection workflows.

### Webhooks, Chaos & Time Travel

Every twin shares one SQLite database, one virtual clock, and one control plane (`/_twin/*`):

- **Signed webhooks (`POST /_twin/webhooks`)**: Subscribe `localhost`, `127.0.0.1`, `::1`, or container hosts listed in `TWINGYM_ALLOW_WEBHOOK_HOSTS`. Outbound callbacks include unique UUID delivery IDs, vendor `User-Agent` headers, and wall-clock HMAC signatures compatible with official Stripe, GitHub, Linear, and Slack verifiers.
- **Seeded chaos (`POST /_twin/chaos`)**: Inject rate limits (`429`), latency, and post-commit failures (`502` after the database write commits) on any operation advertised by `GET /_twin/services`.
- **SQL invariants (`POST /_twin/invariants/check`)**: Detect over-refunds, duplicate ticket refunds, orphaned comments, broken thread parents, and invalid references.
- **Virtual clock (`POST /_twin/clock/advance`)**: Advance time to trigger Stripe trial conversions, monthly subscription renewals, `cancel_at_period_end`, failing-card dunning (`past_due`), and idempotency TTL expiration.
- **Snapshots & `.pod` files**: Snapshot/restore in memory (`/_twin/snapshot`, `/_twin/restore`) or export the entire multi-service world to a portable `.pod` file (`/_twin/pod/export`, `/_twin/pod/import`).

<details>
<summary>HTTP Control API Reference (<code>/_twin/*</code>)</summary>

When `TWINGYM_ADMIN_TOKEN` is set, all control routes except `/_twin/health` require `X-TwinGym-Admin-Token`. Requests arriving with a simulated vendor `Host` header cannot reach `/_twin/*`.

| Endpoint | Description |
| --- | --- |
| `GET /_twin/health` | Server health, clock, and loaded services |
| `GET /_twin/services` | Service descriptors (`fixtures`, `resources`, `chaos_operations`, `invariants`) |
| `GET /_twin/state?service=<name>` | Current rows, clock, chaos config, snapshots, and invariants |
| `GET /_twin/log?service=<name>&after=<seq>` | Request log paged by sequence number |
| `POST /_twin/reset` | Wipe world state, optionally seeding fixtures and setting `initial_time` |
| `POST /_twin/seed` | Seed one service fixture without wiping other services |
| `POST /_twin/snapshot` / `POST /_twin/restore` | Save and rewind in-memory world snapshots |
| `POST /_twin/clock/advance` | Advance shared virtual clock by `{seconds}` |
| `POST /_twin/chaos` | Configure seeded fault injection per service |
| `POST /_twin/invariants/check` | Run SQL invariants across one or all services |
| `POST /_twin/webhooks` / `GET /_twin/webhooks` / `DELETE /_twin/webhooks/{id}` | Manage webhook subscriptions (secrets redacted on list) |
| `GET /_twin/webhooks/deliveries?service=<name>` | Inspect persisted webhook outbox deliveries |
| `GET /_twin/pod/export` / `POST /_twin/pod/import` | Export or import portable `.pod` world files |
| `POST /_twin/mcp` | Stateless Streamable HTTP MCP `2026-07-28` endpoint |

</details>

### Self-Hosting

```bash
export TWINGYM_ADMIN_TOKEN=$(openssl rand -hex 24)
docker compose up -d --build                  # TwinGym on :5110
docker compose --profile aws up -d --build    # TwinGym + LocalStack on :4566
```

See [twingym.yaml.example](./twingym.yaml.example) for the deployment reference and [SECURITY.md](./SECURITY.md) for deployment boundaries.

### Architecture

- `crates/twingym-core`: SQLite `World` engine, `Twin` trait, `ChaosEngine`, SQL invariant runner, webhook outbox, `.pod` serialization, host router, and `/_twin/*` control plane
- `crates/twingym-proxy`: Ephemeral local CA and HTTPS MITM proxy (`twingym exec`)
- `crates/twingym-mcp`: Stateless MCP `2026-07-28` server (stdio + Streamable HTTP) and embedded Web Console
- `crates/twin-stripe`: Stateful Stripe `/v1` twin and opt-in live parity harness
- `crates/twin-github`: Stateful GitHub REST twin
- `crates/twin-linear`: Stateful Linear GraphQL twin
- `crates/twin-slack`: Stateful Slack Web API and Events API twin
- `crates/twingym-cli`: Unified `twingym` binary (`serve`, `exec`, `mcp`)

### Contributing

If you are interested in contributing to TwinGym, read [CONTRIBUTING.md](./CONTRIBUTING.md) before opening a pull request.

### License

[MIT](./LICENSE)
