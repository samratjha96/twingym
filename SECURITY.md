# Security Policy

## Scope

TwinGym is designed for local development, CI pipelines, and isolated agent sandboxes. It is not intended to be exposed directly to the public internet.

Key security boundaries:

- **Control plane (`/_twin/*`):** Set `TWINGYM_ADMIN_TOKEN` whenever binding beyond loopback. Requests arriving with a simulated vendor `Host` header cannot reach `/_twin/*`, and cross-site browser mutations are rejected.
- **Webhook delivery:** By default, TwinGym only delivers webhooks to `localhost`, `127.0.0.1`, and `::1`. Non-loopback targets require explicit opt-in via `TWINGYM_ALLOW_WEBHOOK_HOSTS`.
- **Proxy interception (`twingym exec`):** `twingym exec` routes traffic via proxy environment variables (`HTTPS_PROXY`, `HTTP_PROXY`, `NODE_USE_ENV_PROXY`). Clients that ignore proxy env vars can connect directly to the network; use container or network egress isolation in CI when strict egress blocking is required.

## Reporting a Vulnerability

Please report security issues privately by emailing `samratjha96@gmail.com` with reproduction steps and affected version/commit. Do not open a public GitHub issue for undisclosed vulnerabilities.
