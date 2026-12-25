use crate::{
    Resource,
    wire::{Context, Error, Result, fields, flag, metadata},
};
use serde_json::{Value, json};
use twingym_core::World;

pub(crate) fn fixture_dispute(world: &World, charge: &Value, reason: &str, status: &str) -> Value {
    let mut dispute = Resource::Dispute.object(world);
    let submitted = status == "under_review";
    fields(
        &mut dispute,
        json!({"amount":charge["amount_captured"],"balance_transactions":[],"charge":charge["id"],
        "currency":charge["currency"],"evidence":if submitted {
            json!({"product_description":"Monthly membership","customer_communication":"file_fixture_receipt"})
        } else { json!({}) },"evidence_details":{"due_by":world.now().saturating_add(7 * 86_400),
        "has_evidence":submitted,"past_due":false,"submission_count":i64::from(submitted)},
        "is_charge_refundable":false,"metadata":{},"payment_intent":charge["payment_intent"],
        "reason":reason,"status":status}),
    );
    dispute
}

pub(crate) fn update(ctx: &mut Context<'_>, id: &str, params: &Value) -> Result {
    let mut dispute = ctx.get(Resource::Dispute, id, "id")?;
    let submit = flag(params, "submit")?;
    let evidence = params.get("evidence");
    if evidence.is_some() || submit == Some(true) {
        require_response(&dispute)?;
        if let Some(input) = evidence {
            for (key, value) in input
                .as_object()
                .ok_or_else(|| Error::invalid_value("evidence"))?
            {
                match value.as_str() {
                    Some("") => {
                        dispute["evidence"].as_object_mut().unwrap().remove(key);
                    }
                    Some(_) => dispute["evidence"][key] = value.clone(),
                    None => return Err(Error::invalid_value("evidence")),
                }
            }
        }
        let has_evidence = dispute["evidence"]
            .as_object()
            .is_some_and(|fields| !fields.is_empty());
        dispute["evidence_details"]["has_evidence"] = json!(has_evidence);
        if submit.unwrap_or(evidence.is_some()) {
            if !has_evidence {
                return Err(Error::missing("evidence"));
            }
            let review = if dispute["status"] == "warning_needs_response" {
                "warning_under_review"
            } else {
                "under_review"
            };
            dispute["status"] = json!(review);
            dispute["evidence_details"]["submission_count"] = json!(1);
        }
    }
    dispute["metadata"] = metadata(params, &dispute["metadata"])?;
    ctx.save(Resource::Dispute, &dispute)?;
    ctx.event("charge.dispute.updated", &dispute)?;
    Ok(dispute)
}

pub(crate) fn close(ctx: &mut Context<'_>, id: &str) -> Result {
    let mut dispute = ctx.get(Resource::Dispute, id, "id")?;
    require_response(&dispute)?;
    dispute["status"] = json!(if dispute["status"] == "warning_needs_response" {
        "warning_closed"
    } else {
        "lost"
    });
    ctx.save(Resource::Dispute, &dispute)?;
    ctx.event("charge.dispute.closed", &dispute)?;
    Ok(dispute)
}

fn require_response(dispute: &Value) -> Result<()> {
    if matches!(
        dispute["status"].as_str(),
        Some("needs_response" | "warning_needs_response")
    ) {
        return Ok(());
    }
    Err(Error::invalid(
        "dispute_invalid_state",
        "dispute",
        "This dispute is not awaiting a response.",
    ))
}
