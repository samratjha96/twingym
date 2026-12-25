use crate::{
    Resource, billing, payment_methods,
    resources::{currency, list_object},
    wire::{Context, Error, Result, fields, flag, integer, metadata, required, text},
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use twingym_core::World;

pub(crate) fn expanded_refunds(world: &World, key: &str, id: &Value) -> Result {
    let mut data: Vec<_> = world
        .list(Resource::Refund.table())?
        .into_iter()
        .rev()
        .filter(|refund| refund[key] == *id)
        .take(11)
        .collect();
    let has_more = data.len() > 10;
    data.truncate(10);
    let id = id.as_str().unwrap();
    Ok(list_object(
        &format!("/v1/refunds?{key}={id}"),
        data,
        has_more,
    ))
}

pub(crate) fn balance(world: &World) -> Result {
    let mut net = BTreeMap::<_, i64>::new();
    for (resource, field, sign) in [
        (Resource::Charge, "amount_captured", 1),
        (Resource::Refund, "amount", -1),
    ] {
        for obj in world.list(resource.table())? {
            if obj["status"] == "succeeded"
                && (resource != Resource::Charge || obj["captured"] == true)
                && let (Some(currency), Some(amount)) =
                    (obj["currency"].as_str(), obj[field].as_i64())
            {
                let balance = net.entry(currency.to_owned()).or_default();
                *balance = balance.saturating_add(amount.saturating_mul(sign));
            }
        }
    }
    let available: Vec<_> = net
        .into_iter()
        .map(|(currency, amount)| json!({"amount":amount,"currency":currency,"source_types":{"card":amount}}))
        .collect();
    Ok(json!({"object":"balance","livemode":false,"available":available,"pending":[]}))
}

pub(crate) fn intent_object(world: &World, amount: i64, currency: &str) -> Value {
    let mut obj = Resource::PaymentIntent.object(world);
    let secret = format!(
        "{}_secret_{:016x}",
        obj["id"].as_str().unwrap(),
        world.next_seq()
    );
    fields(
        &mut obj,
        json!({"amount":amount,"amount_capturable":0,"amount_details":{"tip":{}},"amount_received":0,
        "automatic_payment_methods":{"enabled":true,"allow_redirects":"always"},"canceled_at":null,"cancellation_reason":null,
        "capture_method":"automatic","client_secret":secret,"confirmation_method":"automatic","currency":currency,
        "customer":null,"description":null,"invoice":null,"last_payment_error":null,"latest_charge":null,"metadata":{},
        "next_action":null,"payment_method":null,"payment_method_types":["card"],"receipt_email":null,
        "setup_future_usage":null,"shipping":null,"statement_descriptor":null,"statement_descriptor_suffix":null,
        "status":"requires_payment_method","transfer_group":null}),
    );
    obj
}

pub(crate) fn create_intent(ctx: &mut Context<'_>, params: &Value) -> Result {
    let amount = integer(params, "amount")?.ok_or_else(|| Error::missing("amount"))?;
    if amount < 50 {
        return Err(Error::invalid(
            "amount_too_small",
            "amount",
            "Amount must be at least 50 minor units.",
        ));
    }
    if amount > 99_999_999 {
        return Err(Error::invalid(
            "amount_too_large",
            "amount",
            "Amount has too many digits.",
        ));
    }
    let currency = currency(params)?;
    let customer = text(params, "customer")?;
    if let Some(id) = customer {
        ctx.get(Resource::Customer, id, "customer")?;
    }
    let supplied_pm = text(params, "payment_method")?;
    if let Some(id) = supplied_pm {
        payment_methods::for_customer(ctx, id, "payment_method", &json!(customer))?;
    }
    let confirm_now = flag(params, "confirm")?.unwrap_or(false);
    if confirm_now && supplied_pm.is_none() {
        return Err(Error::missing("payment_method"));
    }
    let capture_method = text(params, "capture_method")?.unwrap_or("automatic");
    if !matches!(capture_method, "manual" | "automatic" | "automatic_async") {
        return Err(Error::invalid_value("capture_method"));
    }
    let confirmation_method = text(params, "confirmation_method")?.unwrap_or("automatic");
    if !matches!(confirmation_method, "manual" | "automatic") {
        return Err(Error::invalid_value("confirmation_method"));
    }
    let mut obj = intent_object(ctx.world, amount, &currency);
    obj["description"] = json!(text(params, "description")?);
    obj["receipt_email"] = json!(text(params, "receipt_email")?);
    obj["metadata"] = metadata(params, &obj["metadata"])?;
    obj["customer"] = json!(customer);
    obj["capture_method"] = json!(capture_method);
    obj["confirmation_method"] = json!(confirmation_method);
    if let Some(methods) = params.get("payment_method_types") {
        if methods != &json!(["card"]) {
            return Err(Error::invalid_value("payment_method_types"));
        }
        obj["automatic_payment_methods"] = Value::Null;
    }
    if let Some(id) = supplied_pm {
        obj["payment_method"] = json!(id);
        obj["status"] = json!("requires_confirmation");
    }
    ctx.save(Resource::PaymentIntent, &obj)?;
    ctx.event("payment_intent.created", &obj)?;
    if confirm_now {
        confirm_object(ctx, obj, supplied_pm.unwrap())
    } else {
        Ok(obj)
    }
}

pub(crate) fn charge_object(world: &World, intent: &Value, amount: i64, captured: bool) -> Value {
    let mut obj = Resource::Charge.object(world);
    let id = obj["id"].as_str().unwrap().to_owned();
    fields(
        &mut obj,
        json!({"amount":amount,"amount_captured":if captured { amount } else { 0 },"amount_refunded":0,
        "balance_transaction":if captured { Some(world.next_id("txn")) } else { None },"billing_details":{"address":null,"email":null,"name":null,"phone":null},
        "captured":captured,"currency":intent["currency"],"customer":intent["customer"],"description":intent["description"],
        "disputed":false,"failure_code":null,"failure_message":null,"invoice":intent["invoice"],"metadata":intent["metadata"],
        "outcome":{"network_status":"approved_by_network","risk_level":"normal","type":"authorized"},"paid":true,
        "payment_intent":intent["id"],"payment_method":intent["payment_method"],
        "payment_method_details":{"type":"card","card":{"brand":"visa","last4":"4242","funding":"credit","country":"US"}},
        "receipt_email":intent["receipt_email"],"receipt_number":null,"receipt_url":format!("https://pay.stripe.com/receipts/{id}"),
        "refunded":false,"status":"succeeded"}),
    );
    obj
}

pub(crate) fn confirm(ctx: &mut Context<'_>, id: &str, params: &Value) -> Result {
    let obj = ctx.get(Resource::PaymentIntent, id, "id")?;
    if !matches!(
        obj["status"].as_str(),
        Some("requires_payment_method" | "requires_confirmation")
    ) {
        return Err(unexpected_state("confirmed", &obj));
    }
    let method = text(params, "payment_method")?
        .or_else(|| obj["payment_method"].as_str())
        .ok_or_else(|| Error::missing("payment_method"))?;
    let method = method.to_owned();
    confirm_object(ctx, obj, &method)
}

fn unexpected_state(action: &str, obj: &Value) -> Error {
    Error::invalid(
        "payment_intent_unexpected_state",
        "payment_intent",
        format!(
            "This PaymentIntent cannot be {action} while it is in status {}.",
            obj["status"]
        ),
    )
}

fn confirm_object(ctx: &mut Context<'_>, mut obj: Value, method: &str) -> Result {
    let amount = obj["amount"].as_i64().unwrap();
    let invoice = billing::invoice_for_payment(ctx, &obj, amount)?;
    let method = payment_methods::for_customer(ctx, method, "payment_method", &obj["customer"])?;
    obj["payment_method"] = method["id"].clone();
    let declined = payment_methods::will_decline(&method);
    let captured = !declined && obj["capture_method"] != "manual";
    let mut charge = charge_object(ctx.world, &obj, amount, captured);
    charge["billing_details"] = method["billing_details"].clone();
    for field in [
        "brand",
        "last4",
        "funding",
        "country",
        "exp_month",
        "exp_year",
    ] {
        charge["payment_method_details"]["card"][field] = method["card"][field].clone();
    }
    obj["latest_charge"] = charge["id"].clone();
    if declined {
        fields(
            &mut charge,
            json!({"paid":false,"status":"failed","failure_code":"card_declined","failure_message":"Your card was declined.",
            "outcome":{"network_status":"declined_by_network","type":"issuer_declined"},"receipt_url":null}),
        );
        let error = Error::decline("payment_method");
        let last_error = Error::decline("payment_method").body()["error"].clone();
        fields(
            &mut obj,
            json!({"status":"requires_payment_method","payment_method":null,"last_payment_error":last_error}),
        );
        ctx.save(Resource::Charge, &charge)?;
        ctx.save(Resource::PaymentIntent, &obj)?;
        ctx.event("charge.failed", &charge)?;
        ctx.event("payment_intent.payment_failed", &obj)?;
        if let Some(invoice) = invoice {
            billing::invoice_payment_declined(ctx, invoice)?;
        }
        return Err(error);
    }
    obj["last_payment_error"] = Value::Null;
    if captured {
        obj["amount_received"] = json!(amount);
        obj["status"] = json!("succeeded");
    } else {
        obj["amount_capturable"] = json!(amount);
        obj["status"] = json!("requires_capture");
    }
    ctx.save(Resource::Charge, &charge)?;
    ctx.save(Resource::PaymentIntent, &obj)?;
    ctx.event("charge.succeeded", &charge)?;
    if captured {
        record_success(ctx, &obj, invoice, amount)?;
    } else {
        ctx.event("payment_intent.amount_capturable_updated", &obj)?;
    }
    Ok(obj)
}

fn record_success(
    ctx: &mut Context<'_>,
    intent: &Value,
    invoice: Option<Value>,
    amount: i64,
) -> Result<()> {
    ctx.event("payment_intent.succeeded", intent)?;
    if let Some(invoice) = invoice {
        billing::invoice_payment_succeeded(ctx, invoice, amount)?;
    }
    Ok(())
}

pub(crate) fn capture(ctx: &mut Context<'_>, id: &str, params: &Value) -> Result {
    let mut obj = ctx.get(Resource::PaymentIntent, id, "id")?;
    if obj["status"] != "requires_capture" {
        return Err(unexpected_state("captured", &obj));
    }
    let available = obj["amount_capturable"].as_i64().unwrap_or_default();
    let amount = integer(params, "amount_to_capture")?.unwrap_or(available);
    if amount <= 0 || amount > available {
        return Err(Error::invalid_value("amount_to_capture"));
    }
    let invoice = billing::invoice_for_payment(ctx, &obj, amount)?;
    let mut charge = ctx.get(Resource::Charge, required(&obj, "latest_charge")?, "charge")?;
    fields(
        &mut charge,
        json!({"amount_captured":amount,"captured":true,"balance_transaction":ctx.world.next_id("txn")}),
    );
    fields(
        &mut obj,
        json!({"amount_capturable":0,"amount_received":amount,"status":"succeeded"}),
    );
    ctx.save(Resource::Charge, &charge)?;
    ctx.save(Resource::PaymentIntent, &obj)?;
    ctx.event("charge.captured", &charge)?;
    record_success(ctx, &obj, invoice, amount)?;
    Ok(obj)
}

pub(crate) fn cancel(ctx: &mut Context<'_>, id: &str, params: &Value) -> Result {
    let mut obj = ctx.get(Resource::PaymentIntent, id, "id")?;
    if obj["invoice"].is_string() {
        return Err(Error::invalid(
            "payment_intent_unexpected_state",
            "payment_intent",
            "This PaymentIntent is owned by an invoice and cannot be canceled directly.",
        ));
    }
    if !matches!(
        obj["status"].as_str(),
        Some("requires_payment_method" | "requires_confirmation" | "requires_capture")
    ) {
        return Err(unexpected_state("canceled", &obj));
    }
    let reason = text(params, "cancellation_reason")?;
    if reason.is_some_and(|r| {
        !matches!(
            r,
            "duplicate" | "fraudulent" | "requested_by_customer" | "abandoned"
        )
    }) {
        return Err(Error::invalid_value("cancellation_reason"));
    }
    fields(
        &mut obj,
        json!({"status":"canceled","amount_capturable":0,"canceled_at":ctx.world.now(),"cancellation_reason":reason}),
    );
    ctx.save(Resource::PaymentIntent, &obj)?;
    ctx.event("payment_intent.canceled", &obj)?;
    Ok(obj)
}

pub(crate) fn refund(ctx: &mut Context<'_>, params: &Value) -> Result {
    let (charge_id, reference_param) =
        match (text(params, "charge")?, text(params, "payment_intent")?) {
            (Some(id), None) => (id.to_owned(), "charge"),
            (None, Some(id)) => {
                let intent = ctx.get(Resource::PaymentIntent, id, "payment_intent")?;
                let charge = intent["latest_charge"].as_str().ok_or_else(|| {
                    Error::invalid(
                        "charge_not_refundable",
                        "payment_intent",
                        "This PaymentIntent has no charge to refund.",
                    )
                })?;
                (charge.to_owned(), "payment_intent")
            }
            (None, None) => return Err(Error::missing("charge")),
            (Some(_), Some(_)) => {
                return Err(Error::invalid(
                    "parameters_exclusive",
                    "payment_intent",
                    "Supply either charge or payment_intent, not both.",
                ));
            }
        };
    let mut charge = ctx.get(Resource::Charge, &charge_id, reference_param)?;
    if charge["status"] != "succeeded" || charge["captured"] != true {
        return Err(Error::invalid(
            "charge_not_refundable",
            reference_param,
            "Only a captured charge can be refunded.",
        ));
    }
    let captured = charge["amount_captured"].as_i64().unwrap_or_default();
    let refunded = charge["amount_refunded"].as_i64().unwrap_or_default();
    let available = captured.saturating_sub(refunded);
    if available <= 0 {
        return Err(Error::invalid(
            "charge_already_refunded",
            reference_param,
            "Charge has already been refunded.",
        ));
    }
    let amount = integer(params, "amount")?.unwrap_or(available);
    if amount <= 0 {
        return Err(Error::invalid(
            "amount_too_small",
            "amount",
            "Refund amount must be positive.",
        ));
    }
    if amount > available {
        return Err(Error::invalid(
            "amount_too_large",
            "amount",
            "Refund amount exceeds the unrefunded amount on this charge.",
        ));
    }
    if charge["disputed"] == true
        || ctx
            .world
            .list(Resource::Dispute.table())?
            .iter()
            .any(|d| d["charge"].as_str() == Some(charge_id.as_str()))
    {
        return Err(Error::invalid(
            "charge_disputed",
            "charge",
            "This charge has been disputed and cannot be refunded.",
        ));
    }
    let reason = text(params, "reason")?;
    if reason.is_some_and(|r| !matches!(r, "duplicate" | "fraudulent" | "requested_by_customer")) {
        return Err(Error::invalid_value("reason"));
    }
    let mut refund = Resource::Refund.object(ctx.world);
    fields(
        &mut refund,
        json!({"amount":amount,"balance_transaction":ctx.world.next_id("txn"),"charge":charge_id,
        "currency":charge["currency"],"metadata":metadata(params, &json!({}))?,"payment_intent":charge["payment_intent"],
        "reason":reason,"receipt_number":null,"status":"succeeded","transfer_reversal":null,"source_transfer_reversal":null}),
    );
    fields(
        &mut charge,
        json!({"amount_refunded":refunded + amount,"refunded":amount == available}),
    );
    ctx.save(Resource::Refund, &refund)?;
    ctx.save(Resource::Charge, &charge)?;
    ctx.event("refund.created", &refund)?;
    ctx.event("charge.refunded", &charge)?;
    Ok(refund)
}
