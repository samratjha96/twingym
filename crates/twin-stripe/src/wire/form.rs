use super::{Error, Result};
use axum::http::{HeaderMap, StatusCode, header};
use serde_json::{Map, Value, json};

pub(super) fn canonical(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            Value::Object(map.iter().map(|(k, v)| (k.clone(), canonical(v))).collect())
        }
        Value::Array(items) => Value::Array(items.iter().map(canonical).collect()),
        Value::Bool(_) | Value::Number(_) => json!(value.to_string()),
        _ => value.clone(),
    }
}

pub(super) fn parse_body(headers: &HeaderMap, bytes: &[u8]) -> Result {
    if bytes.is_empty() {
        return Ok(json!({}));
    }
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .unwrap_or_default();
    if content_type.eq_ignore_ascii_case("application/json") {
        let value: Value =
            serde_json::from_slice(bytes).map_err(|_| Error::invalid_value("body"))?;
        if !value.is_object() {
            return Err(Error::invalid_value("body"));
        }
        Ok(value)
    } else if content_type.is_empty()
        || content_type.eq_ignore_ascii_case("application/x-www-form-urlencoded")
    {
        parse_form(std::str::from_utf8(bytes).map_err(|_| Error::invalid_value("body"))?)
    } else {
        Err(Error::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "invalid_request_error",
            None,
            "Use application/x-www-form-urlencoded or application/json.",
            None,
        ))
    }
}

pub(super) fn parse_form(form: &str) -> Result {
    let mut url = reqwest::Url::parse("http://localhost/").unwrap();
    url.set_query(Some(form));
    let mut root = json!({});
    for (key, value) in url.query_pairs() {
        let (base, mut rest) = key.split_at(key.find('[').unwrap_or(key.len()));
        if base.is_empty() || base.contains(']') {
            return Err(Error::invalid_value(&key));
        }
        let mut path = Vec::new();
        while !rest.is_empty() {
            let Some((part, tail)) = rest.strip_prefix('[').and_then(|s| s.split_once(']')) else {
                return Err(Error::invalid_value(&key));
            };
            if path.len() >= 8 || part.contains('[') {
                return Err(Error::invalid_value(&key));
            }
            path.push(part);
            rest = tail;
        }
        let target = root
            .as_object_mut()
            .unwrap()
            .entry(base.to_owned())
            .or_insert(Value::Null);
        insert_form(target, &path, value.into_owned(), &key, base == "metadata")?;
    }
    Ok(root)
}

fn insert_form(
    target: &mut Value,
    path: &[&str],
    value: String,
    key: &str,
    map_key: bool,
) -> Result<()> {
    let Some((part, tail)) = path.split_first() else {
        if target.is_null() || target.is_string() {
            *target = json!(value);
            return Ok(());
        }
        return Err(Error::invalid_value(key));
    };
    if !map_key && (part.is_empty() || part.bytes().all(|b| b.is_ascii_digit())) {
        if target.is_null() {
            *target = json!([]);
        }
        let array = target
            .as_array_mut()
            .ok_or_else(|| Error::invalid_value(key))?;
        let index = if part.is_empty() {
            array.len()
        } else {
            part.parse().map_err(|_| Error::invalid_value(key))?
        };
        if index >= 100 {
            return Err(Error::invalid_value(key));
        }
        if index >= array.len() {
            array.resize(index + 1, Value::Null);
        }
        insert_form(&mut array[index], tail, value, key, false)
    } else {
        if target.is_null() {
            *target = json!({});
        }
        let map = target
            .as_object_mut()
            .ok_or_else(|| Error::invalid_value(key))?;
        insert_form(
            map.entry((*part).to_owned()).or_insert(Value::Null),
            tail,
            value,
            key,
            false,
        )
    }
}

pub(crate) fn fields(object: &mut Value, fields: Value) {
    object
        .as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
}

pub(crate) fn text<'a>(params: &'a Value, key: &str) -> Result<Option<&'a str>> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_str()
            .map(Some)
            .ok_or_else(|| Error::invalid_value(key)),
    }
}

pub(crate) fn required<'a>(params: &'a Value, key: &str) -> Result<&'a str> {
    text(params, key)?
        .filter(|v| !v.is_empty())
        .ok_or_else(|| Error::missing(key))
}

pub(crate) fn integer(params: &Value, key: &str) -> Result<Option<i64>> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_i64()
            .or_else(|| value.as_str()?.parse().ok())
            .map(Some)
            .ok_or_else(|| {
                Error::invalid(
                    "parameter_invalid_integer",
                    key,
                    format!("Invalid integer: {key}."),
                )
            }),
    }
}

pub(crate) fn flag(params: &Value, key: &str) -> Result<Option<bool>> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => match value.as_str() {
            Some("true") => Ok(Some(true)),
            Some("false") => Ok(Some(false)),
            _ => value
                .as_bool()
                .map(Some)
                .ok_or_else(|| Error::invalid_value(key)),
        },
    }
}

pub(crate) fn metadata(params: &Value, previous: &Value) -> Result {
    let Some(input) = params.get("metadata") else {
        return Ok(previous.clone());
    };
    if input.is_null() || input.as_str() == Some("") {
        return Ok(json!({}));
    }
    let mut data = previous.as_object().cloned().unwrap_or_else(Map::new);
    for (key, value) in input
        .as_object()
        .ok_or_else(|| Error::invalid_value("metadata"))?
    {
        if key.len() > 40 || key.contains(['[', ']']) {
            return Err(Error::invalid_value("metadata"));
        }
        match canonical(value) {
            Value::String(s) if s.is_empty() => {
                data.remove(key);
            }
            Value::String(s) if s.len() <= 500 => {
                data.insert(key.clone(), json!(s));
            }
            _ => return Err(Error::invalid_value("metadata")),
        }
    }
    if data.len() > 50 {
        return Err(Error::invalid_value("metadata"));
    }
    Ok(Value::Object(data))
}
