mod billing;
mod checkout;
mod disputes;
mod payment_methods;
mod payments;
mod resources;
mod webhook;
mod wire;

use axum::{Router, routing::any};
use serde_json::{Value, json};
use std::sync::Arc;
use twingym_core::{CoreError, InvariantSpec, ResourceSpec, Twin, World};

pub struct StripeTwin;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Resource {
    Customer,
    Product,
    Price,
    PaymentIntent,
    Charge,
    Refund,
    Dispute,
    PaymentMethod,
    Subscription,
    Invoice,
    CheckoutSession,
    SetupIntent,
    Event,
    WebhookEndpoint,
}

impl Resource {
    const ALL: [Self; 14] = [
        Self::Customer,
        Self::Product,
        Self::Price,
        Self::PaymentIntent,
        Self::Charge,
        Self::Refund,
        Self::Dispute,
        Self::PaymentMethod,
        Self::Subscription,
        Self::Invoice,
        Self::CheckoutSession,
        Self::SetupIntent,
        Self::Event,
        Self::WebhookEndpoint,
    ];

    fn spec(self) -> (&'static str, &'static str, &'static str, &'static str) {
        match self {
            Self::Customer => ("customers", "customer", "cus", "stripe_customers"),
            Self::Product => ("products", "product", "prod", "stripe_products"),
            Self::Price => ("prices", "price", "price", "stripe_prices"),
            Self::PaymentIntent => (
                "payment_intents",
                "payment_intent",
                "pi",
                "stripe_payment_intents",
            ),
            Self::Charge => ("charges", "charge", "ch", "stripe_charges"),
            Self::Refund => ("refunds", "refund", "re", "stripe_refunds"),
            Self::Dispute => ("disputes", "dispute", "dp", "stripe_disputes"),
            Self::PaymentMethod => (
                "payment_methods",
                "payment_method",
                "pm",
                "stripe_payment_methods",
            ),
            Self::Subscription => (
                "subscriptions",
                "subscription",
                "sub",
                "stripe_subscriptions",
            ),
            Self::Invoice => ("invoices", "invoice", "in", "stripe_invoices"),
            Self::CheckoutSession => (
                "checkout/sessions",
                "checkout.session",
                "cs_test",
                "stripe_checkout_sessions",
            ),
            Self::SetupIntent => (
                "setup_intents",
                "setup_intent",
                "seti",
                "stripe_setup_intents",
            ),
            Self::Event => ("events", "event", "evt", "stripe_events"),
            Self::WebhookEndpoint => (
                "webhook_endpoints",
                "webhook_endpoint",
                "we",
                "stripe_webhook_endpoints",
            ),
        }
    }

    fn table(self) -> &'static str {
        self.spec().3
    }

    fn object(self, world: &World) -> Value {
        let (_, kind, prefix, _) = self.spec();
        json!({"id":world.next_id(prefix), "object":kind, "created":world.now(), "livemode":false})
    }

    fn put(self, world: &World, object: &Value) -> Result<(), CoreError> {
        world.put(
            self.table(),
            object["id"].as_str().expect("stored object has an id"),
            object,
        )
    }
}

impl Twin for StripeTwin {
    fn name(&self) -> &'static str {
        "stripe"
    }
    fn label(&self) -> &'static str {
        "Stripe"
    }
    fn mount(&self) -> &'static str {
        "/"
    }
    fn hosts(&self) -> &'static [&'static str] {
        &["api.stripe.com"]
    }

    fn resources(&self) -> Vec<ResourceSpec> {
        Resource::ALL.into_iter().map(|resource| {
            let (label, _, prefix, table) = resource.spec();
            ResourceSpec {
                table: table.into(), prefix: prefix.into(), label: label.into(),
                extra_columns_sql: if resource == Resource::Refund {
                    "charge_id TEXT GENERATED ALWAYS AS (json_extract(data, '$.charge')) STORED,
                     refund_amount INTEGER GENERATED ALWAYS AS (json_extract(data, '$.amount')) STORED,
                     ticket_id TEXT GENERATED ALWAYS AS (json_extract(data, '$.metadata.ticket_id')) STORED".into()
                } else { String::new() },
            }
        }).collect()
    }

    fn invariants(&self) -> Vec<InvariantSpec> {
        vec![
            InvariantSpec {
                name: "no_over_refund".into(),
                description: "Total non-failed, non-canceled refunds cannot exceed the captured charge amount".into(),
                sql: "SELECT r.charge_id, SUM(r.refund_amount) AS total_refunded,
                             COALESCE(json_extract(c.data, '$.amount_captured'), 0) AS amount_captured
                      FROM stripe_refunds r LEFT JOIN stripe_charges c ON c.id = r.charge_id
                      WHERE COALESCE(json_extract(r.data, '$.status'), '') NOT IN ('failed', 'canceled')
                      GROUP BY r.charge_id HAVING total_refunded > amount_captured".into(),
            },
            InvariantSpec {
                name: "one_refund_per_ticket".into(),
                description: "A nonempty refund metadata ticket_id must identify at most one refund".into(),
                sql: "SELECT ticket_id, COUNT(*) AS refund_count FROM stripe_refunds
                      WHERE ticket_id IS NOT NULL AND ticket_id <> ''
                      GROUP BY ticket_id HAVING COUNT(*) > 1".into(),
            },
            InvariantSpec {
                name: "dispute_has_charge".into(),
                description: "Every dispute must reference an existing charge".into(),
                sql: "SELECT d.id AS dispute_id, json_extract(d.data, '$.charge') AS charge_id
                      FROM stripe_disputes d LEFT JOIN stripe_charges c
                      ON c.id = json_extract(d.data, '$.charge') WHERE c.id IS NULL".into(),
            },
        ]
    }

    fn chaos_operations(&self) -> Vec<&'static str> {
        wire::CHAOS_OPERATIONS.to_vec()
    }

    fn on_clock_advance(
        &self,
        world: &World,
        prev_time: i64,
        new_time: i64,
    ) -> Result<(), CoreError> {
        // Core holds the world operation lock throughout the clock hook.
        if new_time > prev_time {
            billing::advance_clock(world, new_time)?;
        }
        Ok(())
    }

    fn fixtures(&self) -> Vec<&'static str> {
        vec!["ecommerce_dispute"]
    }

    fn seed_fixture(&self, world: &World, fixture: &str) -> Result<Value, CoreError> {
        if fixture != "ecommerce_dispute" {
            return Err(CoreError::InvalidArgument(format!(
                "unknown fixture '{fixture}' for service 'stripe'"
            )));
        }
        resources::seed_ecommerce(world)
    }

    fn router(&self, world: Arc<World>) -> Router {
        Router::new()
            .route("/v1", any(wire::handle))
            .route("/v1/", any(wire::handle))
            .route("/v1/{*path}", any(wire::handle))
            .with_state(wire::State::new(world))
    }
}
