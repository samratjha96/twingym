use crate::{
    Resource, webhook,
    wire::{Context, Error, Result, fields, integer, metadata, required, text},
};
use serde_json::{Value, json};
use twingym_core::World;

pub(crate) fn card_object(world: &World, customer: &Value) -> Value {
    let mut obj = Resource::PaymentMethod.object(world);
    fields(
        &mut obj,
        json!({"type":"card","customer":customer,"metadata":{},"allow_redisplay":"unspecified",
        "billing_details":{"address":{"city":null,"country":null,"line1":null,"line2":null,"postal_code":null,"state":null},
        "email":null,"name":null,"phone":null},"card":{"brand":"visa","country":"US","funding":"credit",
        "exp_month":12,"exp_year":2050,"last4":"4242","checks":{"address_line1_check":null,
        "address_postal_code_check":null,"cvc_check":null},"networks":{"available":["visa"],"preferred":null},
        "three_d_secure_usage":{"supported":true},"wallet":null}}),
    );
    obj
}

pub(crate) fn create(ctx: &mut Context<'_>, params: &Value) -> Result {
    if required(params, "type")? != "card" {
        return Err(Error::invalid_value("type"));
    }
    let mut obj = card_object(ctx.world, &Value::Null);
    let card = &params["card"];
    let last4 = if let Some(token) = text(card, "token")? {
        match token {
            "tok_visa" => "4242",
            "tok_chargeDeclined" => {
                obj["declines"] = json!(true);
                "0002"
            }
            _ => return Err(Error::not_found("token", token, Some("card[token]"))),
        }
    } else {
        let number = required(card, "number").map_err(|_| Error::missing("card[number]"))?;
        if !(13..=19).contains(&number.len()) || !number.bytes().all(|b| b.is_ascii_digit()) {
            return Err(Error::invalid_value("card[number]"));
        }
        let month = integer(card, "exp_month")?.ok_or_else(|| Error::missing("card[exp_month]"))?;
        let year = integer(card, "exp_year")?.ok_or_else(|| Error::missing("card[exp_year]"))?;
        if !(1..=12).contains(&month) {
            return Err(Error::invalid_value("card[exp_month]"));
        }
        if !(0..=9999).contains(&year) {
            return Err(Error::invalid_value("card[exp_year]"));
        }
        obj["card"]["exp_month"] = json!(month);
        obj["card"]["exp_year"] = json!(if year < 100 { year + 2000 } else { year });
        let brand = match number.as_bytes()[0] {
            b'3' => "amex",
            b'4' => "visa",
            b'2' | b'5' => "mastercard",
            b'6' => "discover",
            _ => "unknown",
        };
        obj["card"]["brand"] = json!(brand);
        obj["card"]["networks"]["available"] = json!([brand]);
        if number == "4000000000000002" {
            obj["declines"] = json!(true);
        }
        &number[number.len() - 4..]
    };
    obj["card"]["last4"] = json!(last4);
    obj["metadata"] = metadata(params, &obj["metadata"])?;
    if let Some(details) = params.get("billing_details") {
        if !details.is_object() {
            return Err(Error::invalid_value("billing_details"));
        }
        for field in ["email", "name", "phone"] {
            if details.get(field).is_some() {
                obj["billing_details"][field] = json!(text(details, field)?);
            }
        }
        if let Some(address) = details.get("address") {
            if !address.is_object() && !address.is_null() {
                return Err(Error::invalid_value("billing_details[address]"));
            }
            for field in ["city", "country", "line1", "line2", "postal_code", "state"] {
                if address.get(field).is_some() {
                    obj["billing_details"]["address"][field] = json!(text(address, field)?);
                }
            }
        }
    }
    ctx.save(Resource::PaymentMethod, &obj)?;
    Ok(webhook::public_object(obj, Resource::PaymentMethod))
}

// Test aliases stay reusable; ordinary PaymentMethods have a persisted lifecycle.
fn usable(ctx: &Context<'_>, id: &str, param: &str) -> Result {
    let obj = match ctx.world.get(Resource::PaymentMethod.table(), id)? {
        Some(obj) => obj,
        None => {
            let last4 = match id {
                "pm_card_visa" => "4242",
                "pm_card_chargeDeclined" => "0002",
                _ => return Err(Error::not_found("payment_method", id, Some(param))),
            };
            let mut obj = card_object(ctx.world, &Value::Null);
            obj["id"] = json!(id);
            obj["card"]["last4"] = json!(last4);
            if id == "pm_card_chargeDeclined" {
                obj["declines"] = json!(true);
            }
            ctx.save(Resource::PaymentMethod, &obj)?;
            obj
        }
    };
    if obj["detached"] == true {
        return Err(Error::invalid(
            "payment_method_unexpected_state",
            param,
            "A detached PaymentMethod cannot be reused.",
        ));
    }
    Ok(obj)
}

pub(crate) fn for_customer(ctx: &Context<'_>, id: &str, param: &str, customer: &Value) -> Result {
    let obj = usable(ctx, id, param)?;
    if !obj["customer"].is_null() && obj["customer"] != *customer {
        return Err(Error::invalid(
            "payment_method_unexpected_state",
            param,
            "Use the customer that this PaymentMethod is attached to.",
        ));
    }
    Ok(obj)
}

pub(crate) fn will_decline(obj: &Value) -> bool {
    obj["declines"] == true || obj["card"]["last4"] == "0002"
}

pub(crate) fn attach(ctx: &mut Context<'_>, id: &str, params: &Value) -> Result {
    let customer = required(params, "customer")?;
    ctx.get(Resource::Customer, customer, "customer")?;
    let mut obj = usable(ctx, id, "payment_method")?;
    if obj["customer"] == customer {
        return Ok(webhook::public_object(obj, Resource::PaymentMethod));
    }
    if !obj["customer"].is_null() {
        return Err(Error::invalid(
            "payment_method_unexpected_state",
            "payment_method",
            "This PaymentMethod is already attached to another customer.",
        ));
    }
    if matches!(id, "pm_card_visa" | "pm_card_chargeDeclined") {
        obj["id"] = json!(ctx.world.next_id("pm"));
    }
    obj["customer"] = json!(customer);
    ctx.save(Resource::PaymentMethod, &obj)?;
    let obj = webhook::public_object(obj, Resource::PaymentMethod);
    ctx.event("payment_method.attached", &obj)?;
    Ok(obj)
}

pub(crate) fn detach(ctx: &mut Context<'_>, id: &str) -> Result {
    let mut obj = ctx.get(Resource::PaymentMethod, id, "id")?;
    let customer_id = obj["customer"].as_str().ok_or_else(|| {
        Error::invalid(
            "payment_method_unexpected_state",
            "payment_method",
            "This PaymentMethod is not attached to a customer.",
        )
    })?;
    if let Some(mut customer) = ctx.world.get(Resource::Customer.table(), customer_id)?
        && customer["invoice_settings"]["default_payment_method"] == id
    {
        customer["invoice_settings"]["default_payment_method"] = Value::Null;
        ctx.save(Resource::Customer, &customer)?;
    }
    obj["customer"] = Value::Null;
    obj["detached"] = json!(true);
    ctx.save(Resource::PaymentMethod, &obj)?;
    let obj = webhook::public_object(obj, Resource::PaymentMethod);
    ctx.event("payment_method.detached", &obj)?;
    Ok(obj)
}
