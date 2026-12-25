use crate::{
    BOT_ID, BOT_USER, CHANNELS, MESSAGES, TEAM_ID, USERS, channel_data, messages::new_message,
};
use serde_json::{Value, json};
use twingym_core::{CoreError, World};

pub(crate) fn incident_room(world: &World) -> Result<Value, CoreError> {
    let _op = world.lock_op();
    let channels = [
        (
            "C_INCIDENTS",
            "incidents",
            "Current production incidents and decisions",
        ),
        (
            "C_ENGINEERING",
            "engineering",
            "Engineering releases and follow-ups",
        ),
        (
            "C_TRIAGE",
            "triage",
            "Incoming issues and reproduction notes",
        ),
    ];
    let existing_channels = world.list(CHANNELS)?;
    for (id, name, _) in channels {
        if existing_channels
            .iter()
            .any(|channel| channel["id"] == id || channel["name"] == name)
        {
            return Err(CoreError::InvalidArgument(format!(
                "Slack channel #{name} already exists"
            )));
        }
    }
    let users = [
        (BOT_USER, "twingym-bot", "TwinGym Bot"),
        ("U_MAYA", "maya", "Maya Chen"),
        ("U_ELI", "eli", "Eli Reed"),
        ("U_PRIYA", "priya", "Priya Shah"),
    ];
    let now = world.now();
    for (id, name, real_name) in users {
        let is_bot = id == BOT_USER;
        let mut user = json!({
            "id": id, "team_id": TEAM_ID, "name": name, "real_name": real_name,
            "deleted": false, "is_bot": is_bot, "is_app_user": false,
            "profile": {"real_name": real_name, "display_name": name, "email": format!("{name}@twingym.test")}
        });
        if is_bot {
            user["profile"]["bot_id"] = json!(BOT_ID);
        }
        world.put(USERS, id, &user)?;
    }
    for (id, name, topic) in channels {
        let mut channel = channel_data(id, name, false, "U_MAYA", now.saturating_sub(3600));
        channel["topic"] =
            json!({"value": topic, "creator": "U_MAYA", "last_set": now.saturating_sub(3600)});
        channel["members"] = json!(users.map(|(id, _, _)| id));
        channel["num_members"] = json!(users.len());
        world.put(CHANNELS, id, &channel)?;
    }
    let root_ts = format!("{}.000100", now.saturating_sub(900));
    for (id, channel, user, text, ago, parent) in [
        (
            "M_CHECKOUT_INCIDENT",
            "C_INCIDENTS",
            "U_MAYA",
            "SEV-2: Checkout reports payment failed after the latest deploy. Support has three reports where the customer was charged but the order still says unpaid. Pause retries until we reconcile Stripe and order state.",
            900,
            None,
        ),
        (
            "M_CHECKOUT_STRIPE",
            "C_INCIDENTS",
            "U_PRIYA",
            "The sample PaymentIntent succeeded in Stripe, but our checkout handler timed out before acknowledging payment_intent.succeeded. Compare the Checkout Session and PaymentIntent before attempting any refunds.",
            720,
            Some(root_ts.as_str()),
        ),
        (
            "M_CHECKOUT_GITHUB",
            "C_INCIDENTS",
            "U_ELI",
            "I am checking the webhook handler in <https://github.com/octocat/twingym-demo|octocat/twingym-demo>. Track the retry-state fix in Linear and link the pull request here once it has a regression test.",
            600,
            Some(root_ts.as_str()),
        ),
        (
            "M_CHECKOUT_UPDATE",
            "C_INCIDENTS",
            "U_MAYA",
            "Status update: paused the retry job. Post reconciliation results in the checkout incident thread.",
            480,
            None,
        ),
        (
            "M_CHECKOUT_RELEASE",
            "C_ENGINEERING",
            "U_ELI",
            "Checkout deploy finished. Watch the order status and payment webhook queue during the rollout.",
            1200,
            None,
        ),
        (
            "M_CHECKOUT_REPORT",
            "C_TRIAGE",
            "U_PRIYA",
            "New support report: card charged, but the checkout receipt never appeared. Added to the incident for reconciliation.",
            960,
            None,
        ),
    ] {
        let ts = format!("{}.000100", now.saturating_sub(ago));
        let message = new_message(id, channel, user, text, &ts, parent);
        world.put(MESSAGES, id, &message)?;
    }
    Ok(json!({
        "fixture": "incident_room", "bot_user_id": BOT_USER, "users": users.len(),
        "channels": channels.len(), "messages": 6, "incident_channel_id": "C_INCIDENTS", "incident_thread_ts": root_ts
    }))
}
