use crate::{
    Resource, billing, disputes, payment_methods, payments, webhook,
    wire::{Context, Error, Result, fields, flag, integer, metadata, required, text},
};
use serde_json::{Value, json};
use twingym_core::{CoreError, World};

pub(crate) fn list(ctx: &Context<'_>, resource: Resource, params: &Value) -> Result {
    let limit = integer(params, "limit")?.unwrap_or(10);
    if !(1..=100).contains(&limit) {
        return Err(Error::invalid_value("limit"));
    }
    let after = text(params, "starting_after")?;
    let before = text(params, "ending_before")?;
    if after.is_some() && before.is_some() {
        return Err(Error::invalid_value("ending_before"));
    }
    let (filters, active, status) = match resource {
        Resource::Customer => (&["email"][..], None, None),
        Resource::Product | Resource::Price => (&["product"][..], flag(params, "active")?, None),
        Resource::PaymentIntent | Resource::Charge | Resource::Subscription => (
            &["customer", "payment_intent"][..],
            None,
            text(params, "status")?,
        ),
        Resource::Invoice => (
            &["customer", "payment_intent", "subscription"][..],
            None,
            text(params, "status")?,
        ),
        Resource::Refund => (&["charge", "payment_intent"][..], None, None),
        Resource::Dispute => (
            &["charge", "payment_intent"][..],
            None,
            text(params, "status")?,
        ),
        Resource::PaymentMethod => (&["customer", "type"][..], None, None),
        Resource::CheckoutSession => (&["customer"][..], None, text(params, "status")?),
        Resource::SetupIntent => (&["customer", "payment_method"][..], None, None),
        Resource::Event => (&["type"][..], None, None),
        Resource::WebhookEndpoint => (&[][..], None, None),
    };
    let filters = filters
        .iter()
        .map(|key| Ok((*key, text(params, key)?)))
        .collect::<Result<Vec<_>>>()?;
    let rows = ctx.world.list(resource.table())?;
    let cursor = after
        .or(before)
        .map(|id| {
            rows.iter().position(|obj| obj["id"] == id).ok_or_else(|| {
                Error::not_found(
                    resource.spec().1,
                    id,
                    Some(if after.is_some() {
                        "starting_after"
                    } else {
                        "ending_before"
                    }),
                )
            })
        })
        .transpose()?;
    let mut objects: Vec<_> = rows
        .into_iter()
        .enumerate()
        .rev()
        .filter_map(|(i, obj)| {
            if after.is_some() && cursor.is_some_and(|cursor| i >= cursor)
                || before.is_some() && cursor.is_some_and(|cursor| i <= cursor)
                || obj["deleted"] == true
                || !filters
                    .iter()
                    .all(|(key, filter)| filter.is_none_or(|value| obj[*key] == value))
                || active.is_some_and(|value| obj["active"] != value)
                || status.is_some_and(|value| value != "all" && obj["status"] != value)
                || (resource == Resource::Subscription
                    && status.is_none()
                    && obj["status"] == "canceled")
            {
                return None;
            }
            Some(obj)
        })
        .collect();
    let limit = limit as usize;
    let has_more = objects.len() > limit;
    if before.is_some() && has_more {
        objects.drain(..objects.len() - limit);
    } else {
        objects.truncate(limit);
    }
    let data = objects
        .into_iter()
        .map(|obj| webhook::public_object(obj, resource))
        .collect();
    Ok(list_object(
        &format!("/v1/{}", resource.spec().0),
        data,
        has_more,
    ))
}

pub(crate) fn list_object(url: &str, data: Vec<Value>, has_more: bool) -> Value {
    json!({"object":"list", "data":data, "has_more":has_more, "url":url})
}

pub(crate) fn customer_payment_methods(ctx: &Context<'_>, id: &str, params: &Value) -> Result {
    ctx.get(Resource::Customer, id, "customer")?;
    let mut params = params.clone();
    params["customer"] = json!(id);
    let mut methods = list(ctx, Resource::PaymentMethod, &params)?;
    methods["url"] = json!(format!("/v1/customers/{id}/payment_methods"));
    Ok(methods)
}

pub(crate) fn search_customers(ctx: &Context<'_>, params: &Value) -> Result {
    let clauses =
        search_clauses(required(params, "query")?).ok_or_else(|| Error::invalid_value("query"))?;
    let data: Vec<_> = ctx
        .world
        .list(Resource::Customer.table())?
        .into_iter()
        .rev()
        .filter(|customer| {
            customer["deleted"] != true && clauses.iter().all(|clause| clause.matches(customer))
        })
        .collect();
    Ok(
        json!({"object":"search_result","url":"/v1/customers/search","data":data,"has_more":false,"next_page":null}),
    )
}

struct SearchClause<'a> {
    field: &'a str,
    key: Option<String>,
    value: String,
}

impl SearchClause<'_> {
    fn matches(&self, customer: &Value) -> bool {
        match &self.key {
            Some(key) => customer[self.field][key] == self.value,
            None => customer[self.field]
                .as_str()
                .is_some_and(|text| text.to_lowercase() == self.value.to_lowercase()),
        }
    }
}

fn search_clauses(mut query: &str) -> Option<Vec<SearchClause<'_>>> {
    let mut clauses = Vec::new();
    loop {
        query = query.trim_start();
        let field_len = query.find(|ch: char| !ch.is_ascii_alphabetic())?;
        let (field, rest) = query.split_at(field_len);
        query = rest.trim_start();
        let key = match field {
            "email" | "name" => None,
            "metadata" => {
                query = query.strip_prefix('[')?.trim_start();
                let key = search_literal(&mut query)?;
                query = query.trim_start().strip_prefix(']')?.trim_start();
                Some(key)
            }
            _ => return None,
        };
        query = query.strip_prefix(':')?.trim_start();
        let value = search_literal(&mut query)?;
        clauses.push(SearchClause { field, key, value });
        if query.trim().is_empty() {
            return Some(clauses);
        }
        if !query.starts_with(char::is_whitespace) {
            return None;
        }
        let rest = query.trim_start();
        let (operator, tail) = rest.split_at_checked(3)?;
        if !operator.eq_ignore_ascii_case("AND") || !tail.starts_with(char::is_whitespace) {
            return None;
        }
        query = tail;
    }
}

fn search_literal(query: &mut &str) -> Option<String> {
    let mut chars = query.chars();
    let quote = chars.next().filter(|ch| matches!(ch, '\'' | '"'))?;
    let mut text = String::new();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => text.push(chars.next()?),
            ch if ch == quote => {
                *query = chars.as_str();
                return Some(text);
            }
            ch => text.push(ch),
        }
    }
    None
}

fn customer_object(world: &World) -> Value {
    let mut obj = Resource::Customer.object(world);
    fields(
        &mut obj,
        json!({"address":null,"balance":0,"currency":null,"default_source":null,
        "delinquent":false,"description":null,"discount":null,"email":null,
        "invoice_prefix":null,"invoice_settings":{"custom_fields":null,"default_payment_method":null,"footer":null,"rendering_options":null},
        "metadata":{},"name":null,"next_invoice_sequence":1,"phone":null,"preferred_locales":[],"shipping":null,"tax_exempt":"none"}),
    );
    obj
}

pub(crate) fn customer(ctx: &mut Context<'_>, id: Option<&str>, params: &Value) -> Result {
    let mut obj = match id {
        Some(id) => ctx.get(Resource::Customer, id, "customer")?,
        None => customer_object(ctx.world),
    };
    obj["metadata"] = metadata(params, &obj["metadata"])?;
    for key in ["name", "email", "description", "phone", "tax_exempt"] {
        if params.get(key).is_some() {
            obj[key] = json!(text(params, key)?.filter(|text| !text.is_empty()));
        }
    }
    for key in ["address", "shipping", "preferred_locales"] {
        if let Some(value) = params.get(key) {
            obj[key] = if value.as_str() == Some("") {
                Value::Null
            } else {
                value.clone()
            };
        }
    }
    if let Some(value) = integer(params, "balance")? {
        obj["balance"] = json!(value);
    }
    if let Some(payment_method) = text(&params["invoice_settings"], "default_payment_method")? {
        obj["invoice_settings"]["default_payment_method"] = json!(if payment_method.is_empty() {
            None
        } else {
            payment_methods::for_customer(
                ctx,
                payment_method,
                "invoice_settings[default_payment_method]",
                &obj["id"],
            )?;
            Some(payment_method)
        });
    }
    ctx.save(Resource::Customer, &obj)?;
    ctx.event(
        if id.is_some() {
            "customer.updated"
        } else {
            "customer.created"
        },
        &obj,
    )?;
    Ok(obj)
}

pub(crate) fn delete_customer(ctx: &mut Context<'_>, id: &str) -> Result {
    let customer = ctx.get(Resource::Customer, id, "customer")?;
    for mut sub in ctx.world.list(Resource::Subscription.table())? {
        if sub["customer"] == id && sub["status"] != "canceled" {
            billing::end_subscription(ctx, &mut sub)?;
        }
    }
    let deleted = json!({"id":customer["id"], "object":"customer", "deleted":true});
    ctx.save(Resource::Customer, &deleted)?;
    ctx.event("customer.deleted", &deleted)?;
    Ok(deleted)
}

fn product_object(world: &World, name: &str) -> Value {
    let mut obj = Resource::Product.object(world);
    fields(
        &mut obj,
        json!({"active":true,"name":name,"description":null,"default_price":null,
        "images":[],"marketing_features":[],"metadata":{},"package_dimensions":null,"shippable":null,
        "statement_descriptor":null,"tax_code":null,"type":"service","unit_label":null,"updated":world.now(),"url":null}),
    );
    obj
}

pub(crate) fn product(ctx: &mut Context<'_>, params: &Value) -> Result {
    let mut obj = product_object(ctx.world, required(params, "name")?);
    if let Some(id) = text(params, "id")? {
        if id.is_empty()
            || id.len() > 100
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return Err(Error::invalid_value("id"));
        }
        if ctx.world.get(Resource::Product.table(), id)?.is_some() {
            return Err(Error::invalid(
                "resource_already_exists",
                "id",
                "A product with this ID already exists.",
            ));
        }
        obj["id"] = json!(id);
    } else {
        // A caller-supplied Product ID can occupy a later generated ID.
        while ctx
            .world
            .get(Resource::Product.table(), obj["id"].as_str().unwrap())?
            .is_some()
        {
            obj["id"] = json!(ctx.world.next_id(Resource::Product.spec().2));
        }
    }
    obj["metadata"] = metadata(params, &obj["metadata"])?;
    obj["active"] = json!(flag(params, "active")?.unwrap_or(true));
    for key in ["description", "statement_descriptor", "unit_label", "url"] {
        obj[key] = json!(text(params, key)?);
    }
    ctx.save(Resource::Product, &obj)?;
    ctx.event("product.created", &obj)?;
    Ok(obj)
}

pub(crate) fn currency(params: &Value) -> Result<String> {
    let currency = required(params, "currency")?.to_ascii_lowercase();
    if currency.len() != 3 || !currency.bytes().all(|b| b.is_ascii_lowercase()) {
        return Err(Error::invalid_value("currency"));
    }
    Ok(currency)
}

fn price_object(
    world: &World,
    product: &str,
    currency: &str,
    amount: i64,
    recurring: Value,
) -> Value {
    let mut obj = Resource::Price.object(world);
    let kind = if recurring.is_null() {
        "one_time"
    } else {
        "recurring"
    };
    fields(
        &mut obj,
        json!({"active":true,"billing_scheme":"per_unit","currency":currency,"lookup_key":null,
        "metadata":{},"nickname":null,"product":product,"recurring":recurring,"tax_behavior":"unspecified",
        "tiers_mode":null,"transform_quantity":null,"type":kind,"unit_amount":amount,"unit_amount_decimal":amount.to_string()}),
    );
    obj
}

pub(crate) fn price(ctx: &mut Context<'_>, params: &Value) -> Result {
    let product = required(params, "product")?;
    ctx.get(Resource::Product, product, "product")?;
    let currency = currency(params)?;
    let amount = integer(params, "unit_amount")?.ok_or_else(|| Error::missing("unit_amount"))?;
    if !(0..=99_999_999).contains(&amount) {
        return Err(Error::invalid_value("unit_amount"));
    }
    let recurring = match params.get("recurring").filter(|value| !value.is_null()) {
        None => Value::Null,
        Some(config) => {
            let interval =
                required(config, "interval").map_err(|_| Error::missing("recurring[interval]"))?;
            let max = match interval {
                "day" => 1095,
                "week" => 156,
                "month" => 36,
                "year" => 3,
                _ => return Err(Error::invalid_value("recurring[interval]")),
            };
            let count = integer(config, "interval_count")?.unwrap_or(1);
            if !(1..=max).contains(&count) {
                return Err(Error::invalid_value("recurring[interval_count]"));
            }
            json!({"interval":interval,"interval_count":count,"usage_type":"licensed","trial_period_days":null,"meter":null})
        }
    };
    let mut obj = price_object(ctx.world, product, &currency, amount, recurring);
    obj["active"] = json!(flag(params, "active")?.unwrap_or(true));
    obj["metadata"] = metadata(params, &obj["metadata"])?;
    obj["nickname"] = json!(text(params, "nickname")?);
    obj["lookup_key"] = json!(text(params, "lookup_key")?);
    ctx.save(Resource::Price, &obj)?;
    ctx.event("price.created", &obj)?;
    Ok(obj)
}

pub(crate) fn seed_ecommerce(world: &World) -> std::result::Result<Value, CoreError> {
    let product = product_object(world, "Ecommerce monthly membership");
    Resource::Product.put(world, &product)?;
    let price = price_object(
        world,
        product["id"].as_str().unwrap(),
        "usd",
        4500,
        json!({"interval":"month","interval_count":1,"usage_type":"licensed","trial_period_days":null}),
    );
    Resource::Price.put(world, &price)?;
    for number in 1..=20 {
        let mut customer = customer_object(world);
        fields(
            &mut customer,
            json!({"email":format!("customer{number:02}@example.com"),
            "name":format!("Customer {number:02}"), "currency":"usd", "metadata":{"fixture":"ecommerce_dispute"}}),
        );
        let method = payment_methods::card_object(world, &customer["id"]);
        customer["invoice_settings"]["default_payment_method"] = method["id"].clone();
        Resource::Customer.put(world, &customer)?;
        Resource::PaymentMethod.put(world, &method)?;
        let mut intent = payments::intent_object(world, 4500, "usd");
        fields(
            &mut intent,
            json!({"customer":customer["id"],"payment_method":method["id"],"status":"succeeded","amount_received":4500}),
        );
        let mut charge = payments::charge_object(world, &intent, 4500, true);
        if let Some((reason, status)) = match number {
            1 => Some(("fraudulent", "needs_response")),
            2 => Some(("product_not_received", "needs_response")),
            3 => Some(("duplicate", "under_review")),
            _ => None,
        } {
            charge["disputed"] = json!(true);
            let dispute = disputes::fixture_dispute(world, &charge, reason, status);
            Resource::Dispute.put(world, &dispute)?;
        }
        intent["latest_charge"] = charge["id"].clone();
        Resource::PaymentIntent.put(world, &intent)?;
        Resource::Charge.put(world, &charge)?;
        let mut sub = billing::subscription_object(world, &customer["id"], "usd", "active");
        sub["default_payment_method"] = method["id"].clone();
        sub["items"]["data"] = json!([billing::subscription_item(world, &sub, &price, 1)]);
        Resource::Subscription.put(world, &sub)?;
    }
    Ok(
        json!({"fixture":"ecommerce_dispute","customers":20,"charges":20,"subscriptions":20,"disputes":3,"payment_methods":20}),
    )
}
