# Contributing to TwinGym

The changes most likely to be accepted are:

- Vendor API parity fixes and missing endpoints on existing twins (`stripe`, `github`, `linear`, `slack`)
- New stateful SaaS twins implementing `twingym_core::Twin`
- Realistic fixtures and SQL business invariants
- Proxy, TLS, and webhook delivery fixes
- Documentation and test improvements

> [!NOTE]
> Keep PRs small, focused, and easy to verify.

## Development

TwinGym requires Rust 1.85+ (edition 2024).

```bash
# Build and run the server with all fixtures seeded
cargo run -p twingym-cli -- serve \
  --seed stripe:ecommerce_dispute \
  --seed github:triage_repo \
  --seed linear:engineering_sprint \
  --seed slack:incident_room
```

### Crates

- `crates/twingym-core`: SQLite world engine, `Twin` trait, chaos engine, SQL invariants, webhook outbox, `.pod` snapshots, host router, `/_twin/*` control plane
- `crates/twingym-proxy`: Ephemeral local CA and HTTPS MITM proxy (`twingym exec`)
- `crates/twingym-mcp`: Stateless MCP `2026-07-28` server (stdio + Streamable HTTP `POST /_twin/mcp`) and embedded Web Console
- `crates/twin-stripe`: Stateful Stripe `/v1` twin
- `crates/twin-github`: Stateful GitHub REST twin
- `crates/twin-linear`: Stateful Linear GraphQL twin
- `crates/twin-slack`: Stateful Slack Web API & Events API twin
- `crates/twingym-cli`: Unified `twingym` CLI (`serve`, `exec`, `mcp`)

### Verification

Run all checks before opening a pull request:

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

When adding or changing endpoints, include a real loopback HTTP test in the twin's `tests/` directory.

## Pull Requests

### Keep It Focused

- One logical change per PR.
- Explain what changed and why.
- Never include live vendor credentials or real customer data in fixtures or tests.

### Use Conventional Titles

Use `type(scope): summary`. Supported types are `feat`, `fix`, `docs`, `chore`, `refactor`, and `test`.

Examples:

- `feat(github): add branch protection checks`
- `fix(stripe): reject refunds on disputed charges`
- `docs: update MCP configuration examples`
