use crate::{
    Resource, payment_methods,
    resources::{currency, list_object},
    wire::{Context, Error, Result, fields, integer, metadata, required, text},
};
use serde_json::{Value, json};

pub(crate) fn create_session(ctx: &mut Context<'_>, params: &Value) -> Result {
    let mode = required(params, "mode")?;
    if !matches!(mode, "payment" | "subscription" | "setup") {
        return Err(Error::invalid_value("mode"));
    }
    let customer = optional_customer(ctx, params)?;
    let success_url = required(params, "success_url")?;
    let cancel_url = text(params, "cancel_url")?;
    for (key, url) in [
        ("success_url", Some(success_url)),
        ("cancel_url", cancel_url),
    ] {
        if url.is_some_and(|url| {
            url.split_once("://")
                .is_none_or(|(scheme, rest)| !matches!(scheme, "http" | "https") || rest.is_empty())
        }) {
            return Err(Error::invalid_value(key));
        }
    }
    let mut session_currency = text(params, "currency")?
        .map(|_| currency(params))
        .transpose()?;
    let mut line_items = Vec::new();
    let mut total = 0_i64;
    let mut recurring = false;
    if let Some(raw) = params.get("line_items") {
        let items = raw
            .as_array()
            .ok_or_else(|| Error::invalid_value("line_items"))?;
        if mode == "setup" || items.len() > 100 {
            return Err(Error::invalid_value("line_items"));
        }
        for (i, item) in items.iter().enumerate() {
            let prefix = format!("line_items[{i}]");
            let price_param = format!("{prefix}[price]");
            let (price, amount, item_currency, is_recurring) =
                match (text(item, "price")?, item.get("price_data")) {
                    (Some(id), None) => {
                        let price = ctx.get(Resource::Price, id, &price_param)?;
                        if price["active"] != true {
                            return Err(Error::invalid_value(&price_param));
                        }
                        let amount = price["unit_amount"].as_i64().unwrap_or_default();
                        let currency = price["currency"].as_str().unwrap_or("usd").to_owned();
                        let is_recurring = price["type"] == "recurring";
                        (price, amount, currency, is_recurring)
                    }
                    (None, Some(data)) => {
                        let amount = integer(data, "unit_amount")?
                            .filter(|amount| (0..=99_999_999).contains(amount))
                            .ok_or_else(|| {
                                Error::invalid_value(&format!("{prefix}[price_data][unit_amount]"))
                            })?;
                        let currency = currency(data)?;
                        let is_recurring = data["recurring"].is_object();
                        (data.clone(), amount, currency, is_recurring)
                    }
                    (None, None) => return Err(Error::missing(&price_param)),
                    (Some(_), Some(_)) => return Err(Error::invalid_value(&price_param)),
                };
            if mode == "payment" && is_recurring
                || session_currency
                    .as_ref()
                    .is_some_and(|currency| *currency != item_currency)
            {
                return Err(Error::invalid_value(&price_param));
            }
            session_currency = Some(item_currency);
            recurring |= is_recurring;
            let quantity = integer(item, "quantity")?.unwrap_or(1);
            if !(1..=999_999).contains(&quantity) {
                return Err(Error::invalid_value(&format!("{prefix}[quantity]")));
            }
            let amount = amount.saturating_mul(quantity);
            total = total.saturating_add(amount);
            if total > 99_999_999 {
                return Err(Error::invalid_value("line_items"));
            }
            line_items.push(json!({"object":"item","price":price,"quantity":quantity,"currency":session_currency,
                "amount_subtotal":amount,"amount_total":amount,"amount_discount":0,"amount_tax":0}));
        }
    }
    if mode != "setup" && line_items.is_empty() {
        return Err(Error::missing("line_items"));
    }
    if mode == "subscription" && !recurring {
        return Err(Error::invalid_value("line_items"));
    }
    let mut obj = Resource::CheckoutSession.object(ctx.world);
    let id = obj["id"].as_str().unwrap().to_owned();
    let total = (mode != "setup").then_some(total);
    for line in &mut line_items {
        line["id"] = json!(ctx.world.next_id("li"));
    }
    fields(
        &mut obj,
        json!({"mode":mode,"status":"open","payment_status":"unpaid","customer":customer,
        "customer_email":text(params,"customer_email")?,"client_reference_id":text(params,"client_reference_id")?,
        "success_url":success_url,"cancel_url":cancel_url,"currency":session_currency,"amount_total":total,"amount_subtotal":total,
        "line_items":list_object(&format!("/v1/checkout/sessions/{id}/line_items"),line_items,false),
        "payment_intent":null,"setup_intent":null,"subscription":null,"metadata":metadata(params,&json!({}))?,
        "expires_at":ctx.world.now().saturating_add(86_400),"url":format!("https://checkout.stripe.com/c/pay/{id}")}),
    );
    ctx.save(Resource::CheckoutSession, &obj)?;
    Ok(obj)
}

pub(crate) fn create_setup_intent(ctx: &mut Context<'_>, params: &Value) -> Result {
    let customer = json!(optional_customer(ctx, params)?);
    let method = text(params, "payment_method")?;
    if let Some(method) = method {
        payment_methods::for_customer(ctx, method, "payment_method", &customer)?;
    }
    let usage = text(params, "usage")?.unwrap_or("off_session");
    if !matches!(usage, "on_session" | "off_session") {
        return Err(Error::invalid_value("usage"));
    }
    let mut obj = Resource::SetupIntent.object(ctx.world);
    let secret = format!(
        "{}_secret_{:016x}",
        obj["id"].as_str().unwrap(),
        ctx.world.next_seq()
    );
    let status = if method.is_some() {
        "requires_confirmation"
    } else {
        "requires_payment_method"
    };
    fields(
        &mut obj,
        json!({"customer":customer,"payment_method":method,"status":status,"usage":usage,
        "client_secret":secret,"description":text(params,"description")?,"metadata":metadata(params,&json!({}))?,
        "payment_method_types":["card"],"last_setup_error":null,"next_action":null,"mandate":null}),
    );
    ctx.save(Resource::SetupIntent, &obj)?;
    ctx.event("setup_intent.created", &obj)?;
    Ok(obj)
}

pub(crate) fn confirm_setup_intent(ctx: &mut Context<'_>, id: &str, params: &Value) -> Result {
    let mut obj = ctx.get(Resource::SetupIntent, id, "id")?;
    if !matches!(
        obj["status"].as_str(),
        Some("requires_confirmation" | "requires_payment_method")
    ) {
        return Err(Error::invalid(
            "setup_intent_unexpected_state",
            "setup_intent",
            "This SetupIntent cannot be confirmed in its current state.",
        ));
    }
    let method = text(params, "payment_method")?
        .or_else(|| obj["payment_method"].as_str())
        .ok_or_else(|| Error::missing("payment_method"))?;
    let payment_method =
        payment_methods::for_customer(ctx, method, "payment_method", &obj["customer"])?;
    if payment_methods::will_decline(&payment_method) {
        fields(
            &mut obj,
            json!({"status":"requires_payment_method","payment_method":null,
            "last_setup_error":Error::decline("payment_method").body()["error"]}),
        );
        ctx.save(Resource::SetupIntent, &obj)?;
        ctx.event("setup_intent.setup_failed", &obj)?;
        return Err(Error::decline("payment_method"));
    }
    obj["payment_method"] = if let Some(customer) = obj["customer"].as_str() {
        payment_methods::attach(ctx, method, &json!({"customer":customer}))?["id"].clone()
    } else {
        payment_method["id"].clone()
    };
    obj["status"] = json!("succeeded");
    obj["last_setup_error"] = Value::Null;
    ctx.save(Resource::SetupIntent, &obj)?;
    ctx.event("setup_intent.succeeded", &obj)?;
    Ok(obj)
}

fn optional_customer<'a>(ctx: &Context<'_>, params: &'a Value) -> Result<Option<&'a str>> {
    let customer = text(params, "customer")?;
    if let Some(id) = customer {
        ctx.get(Resource::Customer, id, "customer")?;
    }
    Ok(customer)
}
