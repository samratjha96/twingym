use crate::{
    Resource, payment_methods, payments,
    resources::{currency, list_object},
    webhook,
    wire::{Context, Error, Result, fields, flag, integer, metadata, record_event, required, text},
};
use serde_json::{Value, json};
use twingym_core::{CoreError, World};

const DAY: i64 = 86_400;
const RENEWAL_PERIOD: i64 = 30 * DAY;

pub(crate) fn subscription_object(
    world: &World,
    customer: &Value,
    currency: &str,
    status: &str,
) -> Value {
    let mut obj = Resource::Subscription.object(world);
    let items_url = format!(
        "/v1/subscription_items?subscription={}",
        obj["id"].as_str().unwrap()
    );
    let now = world.now();
    fields(
        &mut obj,
        json!({"billing_cycle_anchor":now,"cancel_at":null,"cancel_at_period_end":false,
        "canceled_at":null,"collection_method":"charge_automatically","currency":currency,"current_period_start":now,
        "current_period_end":now.saturating_add(RENEWAL_PERIOD),"customer":customer,"days_until_due":null,"default_payment_method":null,
        "description":null,"ended_at":null,"items":list_object(&items_url,vec![],false),"latest_invoice":null,
        "metadata":{},"start_date":now,"status":status,"trial_end":null,"trial_start":null}),
    );
    obj
}

pub(crate) fn subscription_item(world: &World, sub: &Value, price: &Value, quantity: i64) -> Value {
    json!({"id":world.next_id("si"),"object":"subscription_item","created":world.now(),"metadata":{},"price":price,
        "quantity":quantity,"subscription":sub["id"],"current_period_start":sub["current_period_start"],
        "current_period_end":sub["current_period_end"]})
}

pub(crate) fn subscribe(ctx: &mut Context<'_>, params: &Value) -> Result {
    let customer = ctx.get(
        Resource::Customer,
        required(params, "customer")?,
        "customer",
    )?;
    let raw_items = params["items"]
        .as_array()
        .filter(|items| !items.is_empty())
        .ok_or_else(|| Error::missing("items"))?;
    if raw_items.len() > 20 {
        return Err(Error::invalid_value("items"));
    }
    let mut items = Vec::new();
    let mut amount: i64 = 0;
    for (i, item) in raw_items.iter().enumerate() {
        let price_param = format!("items[{i}][price]");
        let price = ctx.get(
            Resource::Price,
            required(item, "price").map_err(|_| Error::missing(&price_param))?,
            &price_param,
        )?;
        if price["type"] != "recurring" || price["active"] != true {
            return Err(Error::invalid(
                "parameter_invalid_value",
                &price_param,
                "An active recurring price is required.",
            ));
        }
        if items.first().is_some_and(|(first, _): &(Value, i64)| {
            first["currency"] != price["currency"]
                || first["recurring"]["interval"] != price["recurring"]["interval"]
                || first["recurring"]["interval_count"] != price["recurring"]["interval_count"]
        }) {
            return Err(Error::invalid(
                "parameter_invalid_value",
                &price_param,
                "Prices must have the same currency and billing interval.",
            ));
        }
        let quantity = integer(item, "quantity")?.unwrap_or(1);
        if !(1..=999_999).contains(&quantity) {
            return Err(Error::invalid_value(&format!("items[{i}][quantity]")));
        }
        amount = amount.saturating_add(
            price["unit_amount"]
                .as_i64()
                .unwrap_or_default()
                .saturating_mul(quantity),
        );
        if amount > 99_999_999 {
            return Err(Error::invalid_value("items"));
        }
        items.push((price, quantity));
    }
    let currency = items[0].0["currency"].as_str().unwrap();
    let behavior = text(params, "payment_behavior")?.unwrap_or("allow_incomplete");
    if !matches!(
        behavior,
        "allow_incomplete" | "default_incomplete" | "error_if_incomplete"
    ) {
        return Err(Error::invalid_value("payment_behavior"));
    }
    let collection = text(params, "collection_method")?.unwrap_or("charge_automatically");
    let due = due_days(params, collection)?;
    let default_method = text(params, "default_payment_method")?;
    let method =
        default_method.or_else(|| customer["invoice_settings"]["default_payment_method"].as_str());
    let trial_days = integer(params, "trial_period_days")?;
    if trial_days.is_some_and(|days| !(1..=730).contains(&days)) {
        return Err(Error::invalid_value("trial_period_days"));
    }
    let method_obj = method
        .map(|id| payment_methods::for_customer(ctx, id, "default_payment_method", &customer["id"]))
        .transpose()?;
    let automatic = collection == "charge_automatically";
    let pay_now = trial_days.is_none()
        && automatic
        && behavior != "default_incomplete"
        && method_obj
            .as_ref()
            .is_some_and(|method| !payment_methods::will_decline(method));
    if trial_days.is_none()
        && amount > 0
        && automatic
        && !pay_now
        && behavior == "error_if_incomplete"
    {
        return Err(Error::decline("default_payment_method"));
    }
    let paid = amount == 0 || pay_now;
    let status = if trial_days.is_some() {
        "trialing"
    } else if paid || !automatic {
        "active"
    } else {
        "incomplete"
    };
    let mut sub = subscription_object(ctx.world, &customer["id"], currency, status);
    sub["current_period_end"] = json!(ctx.world.now().saturating_add(period(&items[0].0)));
    if let Some(days) = trial_days {
        let now = ctx.world.now();
        let trial_end = now.saturating_add(days * DAY);
        fields(
            &mut sub,
            json!({"trial_start":now,"trial_end":trial_end,
            "current_period_end":trial_end,"billing_cycle_anchor":trial_end}),
        );
    }
    sub["items"]["data"] = json!(
        items
            .iter()
            .map(|(price, quantity)| subscription_item(ctx.world, &sub, price, *quantity))
            .collect::<Vec<_>>()
    );
    fields(
        &mut sub,
        json!({"collection_method":collection,"days_until_due":due,"default_payment_method":default_method,
        "description":text(params,"description")?,"metadata":metadata(params,&json!({}))?}),
    );
    if trial_days.is_some() {
        ctx.save(Resource::Subscription, &sub)?;
        ctx.event("customer.subscription.created", &sub)?;
        return Ok(sub);
    }
    let mut invoice = invoice_object(ctx.world, &customer, currency, collection);
    fields(
        &mut invoice,
        json!({"amount_due":amount,"amount_remaining":amount,"subtotal":amount,"total":amount,
        "subscription":sub["id"],"default_payment_method":method,"billing_reason":"subscription_create",
        "due_date":due.map(|days| ctx.world.now().saturating_add(days * 86_400))}),
    );
    sub["latest_invoice"] = invoice["id"].clone();
    ctx.save(Resource::Subscription, &sub)?;
    ctx.event("customer.subscription.created", &sub)?;
    ctx.save(Resource::Invoice, &invoice)?;
    ctx.event("invoice.created", &invoice)?;
    finalize_object(ctx, &mut invoice)?;
    if pay_now && amount > 0 {
        pay_with_method(ctx, &invoice, method)?;
    }
    Ok(sub)
}

pub(crate) fn update_subscription(ctx: &mut Context<'_>, id: &str, params: &Value) -> Result {
    let mut sub = ctx.get(Resource::Subscription, id, "id")?;
    if sub["status"] == "canceled" {
        return Err(Error::invalid(
            "subscription_canceled",
            "subscription",
            "A canceled subscription cannot be updated.",
        ));
    }
    sub["metadata"] = metadata(params, &sub["metadata"])?;
    if let Some(cancel) = flag(params, "cancel_at_period_end")? {
        sub["cancel_at_period_end"] = json!(cancel);
        sub["cancel_at"] = if cancel {
            sub["current_period_end"].clone()
        } else {
            Value::Null
        };
    }
    let method = text(params, "default_payment_method")?;
    if let Some(method) = method {
        sub["default_payment_method"] = if method.is_empty() {
            Value::Null
        } else {
            payment_methods::for_customer(ctx, method, "default_payment_method", &sub["customer"])?;
            json!(method)
        };
    }
    if let Some(updates) = params.get("items") {
        update_items(ctx, &mut sub, updates)?;
    }
    ctx.save(Resource::Subscription, &sub)?;
    ctx.event("customer.subscription.updated", &sub)?;
    Ok(sub)
}

fn update_items(ctx: &Context<'_>, sub: &mut Value, updates: &Value) -> Result<()> {
    let updates = updates
        .as_array()
        .ok_or_else(|| Error::invalid_value("items"))?;
    if updates.is_empty() || updates.len() > 20 {
        return Err(Error::invalid_value("items"));
    }
    let mut items = sub["items"]["data"].as_array().cloned().unwrap_or_default();
    for (i, update) in updates.iter().enumerate() {
        let id_param = format!("items[{i}][id]");
        let index = text(update, "id")?
            .map(|id| {
                items
                    .iter()
                    .position(|item| item["id"] == id)
                    .ok_or_else(|| Error::not_found("subscription_item", id, Some(&id_param)))
            })
            .transpose()?;
        if flag(update, "deleted")? == Some(true) {
            items.remove(index.ok_or_else(|| Error::missing(&id_param))?);
            continue;
        }
        let price_param = format!("items[{i}][price]");
        let price = text(update, "price")?
            .map(|id| {
                let price = ctx.get(Resource::Price, id, &price_param)?;
                if price["type"] != "recurring" || price["active"] != true {
                    return Err(Error::invalid_value(&price_param));
                }
                Ok(price)
            })
            .transpose()?;
        let quantity = integer(update, "quantity")?;
        if quantity.is_some_and(|quantity| !(1..=999_999).contains(&quantity)) {
            return Err(Error::invalid_value(&format!("items[{i}][quantity]")));
        }
        if let Some(index) = index {
            let item = &mut items[index];
            if let Some(price) = price {
                if price["id"] != item["price"]["id"] {
                    item["quantity"] = json!(1);
                }
                item["price"] = price;
            }
            if let Some(quantity) = quantity {
                item["quantity"] = json!(quantity);
            }
        } else {
            let price = price.ok_or_else(|| Error::missing(&price_param))?;
            items.push(subscription_item(
                ctx.world,
                sub,
                &price,
                quantity.unwrap_or(1),
            ));
        }
    }
    let first = items.first().ok_or_else(|| Error::invalid_value("items"))?;
    let first_price = &first["price"];
    if items.len() > 20
        || items.iter().any(|item| {
            let price = &item["price"];
            price["currency"] != sub["currency"]
                || price["recurring"]["interval"] != first_price["recurring"]["interval"]
                || price["recurring"]["interval_count"]
                    != first_price["recurring"]["interval_count"]
        })
        || items.iter().map(item_amount).sum::<i64>() > 99_999_999
    {
        return Err(Error::invalid_value("items"));
    }
    sub["items"]["data"] = json!(items);
    Ok(())
}

fn item_amount(item: &Value) -> i64 {
    item["price"]["unit_amount"]
        .as_i64()
        .unwrap_or_default()
        .saturating_mul(item["quantity"].as_i64().unwrap_or(1))
}

fn period(price: &Value) -> i64 {
    let interval = &price["recurring"];
    let days = match interval["interval"].as_str() {
        Some("day") => 1,
        Some("week") => 7,
        Some("year") => 365,
        _ => 30,
    };
    (days * DAY).saturating_mul(interval["interval_count"].as_i64().unwrap_or(1))
}

pub(crate) fn advance_clock(world: &World, new_time: i64) -> std::result::Result<(), CoreError> {
    let mut events = Vec::new();
    for mut sub in world.list(Resource::Subscription.table())? {
        if sub["status"] != "canceled"
            && sub["cancel_at_period_end"] == true
            && let Some(end) = sub["current_period_end"]
                .as_i64()
                .filter(|end| *end <= new_time)
        {
            mark_canceled(&mut sub, end);
            Resource::Subscription.put(world, &sub)?;
            events.push(record_event(
                world,
                "customer.subscription.deleted",
                &sub,
                None,
                None,
            )?);
            continue;
        }
        let trialing = sub["status"] == "trialing";
        let due = if trialing {
            "trial_end"
        } else if sub["status"] == "active" {
            "current_period_end"
        } else {
            continue;
        };
        let Some(start) = sub[due].as_i64().filter(|due| *due <= new_time) else {
            continue;
        };
        let Some(customer) = sub["customer"].as_str() else {
            continue;
        };
        let Some(customer) = world.get(Resource::Customer.table(), customer)? else {
            continue;
        };
        if customer["deleted"] == true {
            continue;
        }
        let end = start.saturating_add(period(&sub["items"]["data"][0]["price"]));
        let mut amount = 0_i64;
        if let Some(items) = sub["items"]["data"].as_array_mut() {
            for item in items {
                item["current_period_start"] = json!(start);
                item["current_period_end"] = json!(end);
                amount = amount.saturating_add(item_amount(item));
            }
        }
        let mut invoice = invoice_object(
            world,
            &customer,
            sub["currency"].as_str().unwrap_or("usd"),
            sub["collection_method"]
                .as_str()
                .unwrap_or("charge_automatically"),
        );
        let number = format!(
            "{}-0001",
            invoice["id"].as_str().unwrap().trim_start_matches("in_")
        );
        let method = sub["default_payment_method"]
            .as_str()
            .or_else(|| customer["invoice_settings"]["default_payment_method"].as_str());
        let declined = if invoice["collection_method"] == "charge_automatically"
            && amount > 0
            && let Some(method) = method
        {
            method == "pm_card_chargeDeclined"
                || world
                    .get(Resource::PaymentMethod.table(), method)?
                    .is_some_and(|method| payment_methods::will_decline(&method))
        } else {
            false
        };
        fields(
            &mut invoice,
            json!({"amount_due":amount,"amount_paid":if declined { 0 } else { amount },
            "amount_remaining":if declined { amount } else { 0 },"subtotal":amount,"total":amount,
            "subscription":sub["id"],"default_payment_method":sub["default_payment_method"],
            "billing_reason":"subscription_cycle","number":number,"paid":!declined,"status":if declined { "open" } else { "paid" },
            "period_start":start,"period_end":end,"status_transitions":{"finalized_at":world.now(),
            "paid_at":(!declined).then(|| world.now()),"marked_uncollectible_at":null,"voided_at":null}}),
        );
        if declined {
            record_attempt(&mut invoice);
            let mut intent =
                payments::intent_object(world, amount, invoice["currency"].as_str().unwrap());
            fields(
                &mut intent,
                json!({"customer":customer["id"],"invoice":invoice["id"],
                "last_payment_error":Error::decline("payment_method").body()["error"]}),
            );
            invoice["payment_intent"] = intent["id"].clone();
            Resource::PaymentIntent.put(world, &intent)?;
        }
        fields(
            &mut sub,
            json!({"current_period_start":start,"current_period_end":end,
            "status":if declined { "past_due" } else { "active" },"latest_invoice":invoice["id"]}),
        );
        Resource::Invoice.put(world, &invoice)?;
        Resource::Subscription.put(world, &sub)?;
        if trialing || declined {
            events.push(record_event(
                world,
                "customer.subscription.updated",
                &sub,
                None,
                None,
            )?);
        }
        let event = if declined {
            "invoice.payment_failed"
        } else {
            "invoice.paid"
        };
        events.push(record_event(world, event, &invoice, None, None)?);
    }
    if !events.is_empty() {
        webhook::Delivery::from_env().enqueue(world, events);
    }
    Ok(())
}

pub(crate) fn cancel_subscription(ctx: &mut Context<'_>, id: &str) -> Result {
    let mut sub = ctx.get(Resource::Subscription, id, "id")?;
    if sub["status"] != "canceled" {
        end_subscription(ctx, &mut sub)?;
    }
    Ok(sub)
}

pub(crate) fn end_subscription(ctx: &mut Context<'_>, sub: &mut Value) -> Result<()> {
    mark_canceled(sub, ctx.world.now());
    ctx.save(Resource::Subscription, sub)?;
    ctx.event("customer.subscription.deleted", sub)
}

fn mark_canceled(sub: &mut Value, timestamp: i64) {
    fields(
        sub,
        json!({"status":"canceled","canceled_at":timestamp,"ended_at":timestamp,"cancel_at":null,"cancel_at_period_end":false}),
    );
}

fn invoice_object(world: &World, customer: &Value, currency: &str, collection: &str) -> Value {
    let mut obj = Resource::Invoice.object(world);
    let lines_url = format!("/v1/invoices/{}/lines", obj["id"].as_str().unwrap());
    fields(
        &mut obj,
        json!({"amount_due":0,"amount_paid":0,"amount_remaining":0,"attempt_count":0,"attempted":false,
        "auto_advance":false,"billing_reason":"manual","collection_method":collection,"currency":currency,"customer":customer["id"],
        "customer_email":customer["email"],"customer_name":customer["name"],"default_payment_method":null,"description":null,
        "due_date":null,"footer":null,"hosted_invoice_url":null,"invoice_pdf":null,"lines":list_object(&lines_url,vec![],false),
        "metadata":{},"number":null,"paid":false,"payment_intent":null,"status":"draft","status_transitions":{
            "finalized_at":null,"marked_uncollectible_at":null,"paid_at":null,"voided_at":null},"subscription":null,"subtotal":0,"total":0}),
    );
    obj
}

fn due_days(params: &Value, method: &str) -> Result<Option<i64>> {
    let days = integer(params, "days_until_due")?;
    match method {
        "charge_automatically" if days.is_none() => Ok(None),
        "charge_automatically" => Err(Error::invalid_value("days_until_due")),
        "send_invoice" => {
            let days = days.ok_or_else(|| Error::missing("days_until_due"))?;
            if !(0..=365).contains(&days) {
                return Err(Error::invalid_value("days_until_due"));
            }
            Ok(Some(days))
        }
        _ => Err(Error::invalid_value("collection_method")),
    }
}

pub(crate) fn invoice(ctx: &mut Context<'_>, params: &Value) -> Result {
    let customer = ctx.get(
        Resource::Customer,
        required(params, "customer")?,
        "customer",
    )?;
    let currency = if params.get("currency").is_some() {
        currency(params)?
    } else {
        customer["currency"].as_str().unwrap_or("usd").to_owned()
    };
    let collection = text(params, "collection_method")?.unwrap_or("charge_automatically");
    let days = due_days(params, collection)?;
    let mut obj = invoice_object(ctx.world, &customer, &currency, collection);
    let payment_method = text(params, "default_payment_method")?;
    if let Some(method) = payment_method {
        payment_methods::for_customer(ctx, method, "default_payment_method", &customer["id"])?;
    }
    fields(
        &mut obj,
        json!({"auto_advance":flag(params,"auto_advance")?.unwrap_or(false),"default_payment_method":payment_method,
        "description":text(params,"description")?,"footer":text(params,"footer")?,"metadata":metadata(params,&json!({}))?,
        "due_date":days.map(|days| ctx.world.now().saturating_add(days * 86_400))}),
    );
    ctx.save(Resource::Invoice, &obj)?;
    ctx.event("invoice.created", &obj)?;
    Ok(obj)
}

pub(crate) fn finalize_invoice(ctx: &mut Context<'_>, id: &str) -> Result {
    let mut obj = ctx.get(Resource::Invoice, id, "id")?;
    if obj["status"] != "draft" {
        return Err(Error::invalid(
            "invoice_not_draft",
            "invoice",
            "Only draft invoices can be finalized.",
        ));
    }
    finalize_object(ctx, &mut obj)?;
    Ok(obj)
}

fn finalize_object(ctx: &mut Context<'_>, obj: &mut Value) -> Result<()> {
    let id = obj["id"].as_str().unwrap().to_owned();
    obj["status"] = json!("open");
    obj["number"] = json!(format!("{}-0001", id.trim_start_matches("in_")));
    obj["status_transitions"]["finalized_at"] = json!(ctx.world.now());
    let amount = obj["amount_due"].as_i64().unwrap_or_default();
    if amount > 0 {
        let mut intent =
            payments::intent_object(ctx.world, amount, obj["currency"].as_str().unwrap());
        intent["customer"] = obj["customer"].clone();
        intent["invoice"] = obj["id"].clone();
        obj["payment_intent"] = intent["id"].clone();
        ctx.save(Resource::PaymentIntent, &intent)?;
        ctx.event("payment_intent.created", &intent)?;
    }
    ctx.save(Resource::Invoice, obj)?;
    ctx.event("invoice.finalized", obj)?;
    if amount == 0 {
        mark_paid(ctx, obj, amount, false)?;
    }
    Ok(())
}

pub(crate) fn pay_invoice(ctx: &mut Context<'_>, id: &str, params: &Value) -> Result {
    let mut obj = ctx.get(Resource::Invoice, id, "id")?;
    match obj["status"].as_str() {
        Some("open") => (),
        Some("paid") => {
            return Err(Error::invalid(
                "invoice_already_paid",
                "invoice",
                "Invoice is already paid.",
            ));
        }
        _ => {
            return Err(Error::invalid(
                "invoice_invalid_state",
                "invoice",
                "Only open invoices can be paid.",
            ));
        }
    }
    let explicit = text(params, "payment_method")?;
    let out_of_band = flag(params, "paid_out_of_band")?.unwrap_or(false);
    let customer = ctx.get(Resource::Customer, required(&obj, "customer")?, "customer")?;
    if out_of_band {
        let amount = obj["amount_due"].as_i64().unwrap_or_default();
        mark_paid(ctx, &mut obj, amount, false)?;
        return Ok(obj);
    }
    let subscription = if obj["billing_reason"] == "subscription_cycle" {
        Some(ctx.get(
            Resource::Subscription,
            required(&obj, "subscription")?,
            "subscription",
        )?)
    } else {
        None
    };
    let method = explicit
        .or_else(|| {
            let source = subscription.as_ref().unwrap_or(&obj);
            source["default_payment_method"].as_str()
        })
        .or_else(|| customer["invoice_settings"]["default_payment_method"].as_str());
    pay_with_method(ctx, &obj, method)?;
    ctx.get(Resource::Invoice, id, "id")
}

fn pay_with_method(ctx: &mut Context<'_>, invoice: &Value, method: Option<&str>) -> Result<()> {
    let method = method.ok_or_else(|| Error::missing("payment_method"))?;
    payments::confirm(
        ctx,
        required(invoice, "payment_intent")?,
        &json!({"payment_method":method}),
    )?;
    Ok(())
}

pub(crate) fn invoice_for_payment(
    ctx: &Context<'_>,
    intent: &Value,
    amount: i64,
) -> Result<Option<Value>> {
    let Some(id) = intent["invoice"].as_str() else {
        return Ok(None);
    };
    let invoice = ctx.get(Resource::Invoice, id, "invoice")?;
    if invoice["status"] != "open"
        || invoice["payment_intent"] != intent["id"]
        || invoice["amount_remaining"] != amount
    {
        return Err(Error::invalid(
            "payment_intent_unexpected_state",
            "payment_intent",
            "This PaymentIntent can only pay the outstanding balance of its open invoice.",
        ));
    }
    Ok(Some(invoice))
}

// The PaymentIntent outcome, not the endpoint used to confirm it, updates the invoice.
pub(crate) fn invoice_payment_succeeded(
    ctx: &mut Context<'_>,
    mut invoice: Value,
    amount: i64,
) -> Result<()> {
    mark_paid(ctx, &mut invoice, amount, true)
}

pub(crate) fn invoice_payment_declined(ctx: &mut Context<'_>, mut invoice: Value) -> Result<()> {
    record_attempt(&mut invoice);
    ctx.save(Resource::Invoice, &invoice)?;
    ctx.event("invoice.payment_failed", &invoice)
}

fn record_attempt(invoice: &mut Value) {
    invoice["attempt_count"] = json!(
        invoice["attempt_count"]
            .as_i64()
            .unwrap_or_default()
            .saturating_add(1)
    );
    invoice["attempted"] = json!(true);
}

fn mark_paid(ctx: &mut Context<'_>, obj: &mut Value, amount: i64, attempted: bool) -> Result<()> {
    fields(
        obj,
        json!({"status":"paid","paid":true,"amount_paid":amount,"amount_remaining":0}),
    );
    if attempted {
        record_attempt(obj);
    }
    obj["status_transitions"]["paid_at"] = json!(ctx.world.now());
    ctx.save(Resource::Invoice, obj)?;
    if attempted {
        ctx.event("invoice.payment_succeeded", obj)?;
    }
    ctx.event("invoice.paid", obj)?;
    if let Some(id) = obj["subscription"].as_str() {
        let mut sub = ctx.get(Resource::Subscription, id, "subscription")?;
        if matches!(sub["status"].as_str(), Some("incomplete" | "past_due"))
            && sub["latest_invoice"] == obj["id"]
        {
            sub["status"] = json!("active");
            ctx.save(Resource::Subscription, &sub)?;
            ctx.event("customer.subscription.updated", &sub)?;
        }
    }
    Ok(())
}
