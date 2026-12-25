# Stripe twin

Run `cargo run --bin twingym -- serve --port 5130` from the workspace. Authenticate Stripe requests with a synthetic `sk_test_` key using Bearer auth or Basic auth (`curl -u sk_test_local:`). Both Stripe form bodies and JSON objects work. The twin never sends payment traffic to Stripe.

- For an immediate card payment, create a PaymentIntent with `payment_method=pm_card_visa` and `confirm=true`. Use `latest_charge` to retrieve the charge or create a refund. `pm_card_chargeDeclined` exercises a 402 decline. Manual capture first authorizes the charge; it is not refundable until captured.
- Refund retries with the same `Idempotency-Key` and inputs replay for 24 hours of virtual time. Configure `fail_after_commit_once` for `POST /v1/refunds` through `/_twin/chaos` to exercise the committed-but-502 case. `/_twin/invariants/check` checks refund totals and duplicate `metadata[ticket_id]` values. Duplicate tickets are reported as an invariant violation rather than rejected by the API.
- Reset with `{"service":"stripe","fixture":"ecommerce_dispute"}` at `/_twin/reset` for 20 customers with $45 charges and active subscriptions. Pause Stripe traffic before taking or restoring a snapshot or resetting the world.
- Find customers with `GET /v1/customers/search`. Pass a `query` such as `email:'buyer@example.test' AND metadata['team']:'billing'`. List a customer's attached cards with `GET /v1/customers/{id}/payment_methods?type=card`.
- Standalone invoices start as drafts. Finalize a draft with `POST /v1/invoices/{id}/finalize`. An invoice with no balance becomes paid.
- Advance the virtual clock at `/_twin/clock/advance` to process one renewal per due subscription. A declined default card leaves the invoice `open`, moves the subscription to `past_due`, and emits `invoice.payment_failed`. To recover, update the default card and pay the `latest_invoice` at `POST /v1/invoices/{id}/pay`. Set `cancel_at_period_end=true` to cancel at the next boundary without billing again, or use `DELETE /v1/subscriptions/{id}` to cancel immediately.
- Create a Checkout Session at `POST /v1/checkout/sessions` in `payment`, `subscription`, or `setup` mode. Sessions stay `open`. The returned URL is a fixture and does not host a checkout page. To save a card to a customer, create a SetupIntent at `POST /v1/setup_intents`, then confirm it at `POST /v1/setup_intents/{id}/confirm`.
- Use `expand[]=refunds` on Charges or PaymentIntents to retrieve related refunds. `GET /v1/balance` reports captured successful charges less successful refunds by currency. Simulated successful renewals do not create charges or increase this balance.

## Webhooks

Register an endpoint with `POST /v1/webhook_endpoints`, passing `url` and `enabled_events[]`, and save the `secret` from the creation response. For delivery, start the server with `TWINGYM_STRIPE_WEBHOOK_ORIGIN` set to an explicit numeric loopback origin such as `http://127.0.0.1:5131`. Only that origin receives deliveries; no DNS, proxy, or redirects are used. With no allowed origin, events are still recorded and queryable via `/v1/events`. Event creation uses virtual time; signature freshness uses wall time so regular Stripe verifiers accept deliveries. Destinations are best-effort, asynchronous test sinks with bounded concurrency and no delivery retries. These signing secrets are deterministic fixtures, not production secrets.

## Tests

`cargo test -p twin-stripe` runs offline conformance over loopback HTTP. The live differential is opt-in because it creates Stripe Test Mode objects. With `STRIPE_TEST_API_KEY` set to a test-only secret key in the environment, run:

```sh
cargo test -p twin-stripe --test conformance live_stripe_parity -- --ignored --nocapture
```
