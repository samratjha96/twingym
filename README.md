# TwinGym

Open-source, self-hosted LocalStack for SaaS & Agent APIs.

TwinGym runs deterministic, stateful API twins (Stripe, GitHub, Linear, and more) in a single static Rust binary with instant snapshot/rewind, adversarial chaos injection, SQL business invariants, zero-code-change HTTPS interception (`twingym exec`), and a local MCP server (`twingym mcp`) for AI coding agents.

See [ROADMAP.md](ROADMAP.md) for the full architecture, Twin Foundry vision, and phase plan.

## Quick start

```sh
cargo run --bin twingym -- serve --port 5110
```

## Workspace layout

- `crates/twingym-core`: Deterministic SQLite WorldEngine, `Twin` trait, ChaosEngine, SQL invariants, `.pod` snapshots, and `/_twin/*` control plane.
- `crates/twingym-proxy`: Local CA and HTTPS intercept gateway (`twingym exec`).
- `crates/twingym-mcp`: Local stdio MCP server (`twingym mcp`), `twingym grid` eval runner, and embedded web console.
- `crates/twin-stripe`: Stateful Stripe `/v1` twin and live differential parity harness.
- `crates/twin-github`: Stateful GitHub REST twin (issues, PRs, reviews, comments, checks).
- `crates/twin-linear`: Stateful Linear GraphQL twin (issues, comments, cycles, projects, labels).
- `crates/twingym-cli`: Unified `twingym` binary.
