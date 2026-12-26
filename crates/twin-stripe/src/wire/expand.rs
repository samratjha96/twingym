use super::{Error, Result};
use crate::{Resource, payments, webhook};
use serde_json::Value;
use twingym_core::World;

fn expandable(field: &str) -> Option<Resource> {
    match field {
        "latest_charge" | "charge" => Some(Resource::Charge),
        "customer" => Some(Resource::Customer),
        "default_payment_method" | "payment_method" => Some(Resource::PaymentMethod),
        "latest_invoice" => Some(Resource::Invoice),
        _ => None,
    }
}

pub(super) fn parse_expansions<'a>(query: &'a Value, body: &'a Value) -> Result<Vec<Vec<&'a str>>> {
    let mut result = Vec::new();
    for params in [query, body] {
        let Some(value) = params.get("expand") else {
            continue;
        };
        for field in value
            .as_array()
            .ok_or_else(|| Error::invalid_value("expand"))?
        {
            let path: Vec<_> = field
                .as_str()
                .ok_or_else(|| Error::invalid_value("expand"))?
                .split('.')
                .collect();
            if path.len() > 4
                || path.iter().any(|field| field.is_empty())
                || path.last().is_none_or(|field| {
                    !matches!(*field, "refunds" | "line_items") && expandable(field).is_none()
                })
            {
                return Err(Error::invalid_value("expand"));
            }
            result.push(path);
        }
    }
    Ok(result)
}

pub(super) fn expand(world: &World, object: &mut Value, path: &[&str]) -> Result<()> {
    let Some((field, tail)) = path.split_first() else {
        return Ok(());
    };
    if let Some(items) = object.as_array_mut() {
        for item in items {
            expand(world, item, path)?;
        }
    } else if matches!(object["object"].as_str(), Some("list" | "search_result"))
        && *field != "data"
    {
        expand(world, &mut object["data"], path)?;
    } else if *field == "refunds" && tail.is_empty() {
        if let Some(key) = match object["object"].as_str() {
            Some("charge") => Some("charge"),
            Some("payment_intent") => Some("payment_intent"),
            _ => None,
        } {
            object["refunds"] = payments::expanded_refunds(world, key, &object["id"])?;
        }
    } else if let Some(value) = object.get_mut(*field) {
        if let Some(resource) = expandable(field)
            && let Some(id) = value.as_str()
            && let Some(expanded) = world.get(resource.table(), id)?
        {
            *value = webhook::public_object(expanded, resource);
        }
        expand(world, value, tail)?;
    }
    Ok(())
}
