use crate::{
    FILES,
    api::{ApiError, Params, Result, find_channel},
};
use axum::{
    body::Bytes,
    extract::{Path, Request, State},
    http::{StatusCode, header, uri::Authority},
};
use serde_json::{Value, json};
use std::{collections::BTreeSet, sync::Arc};
use twingym_core::World;

pub(crate) fn upload_origin(req: &Request) -> Result<String> {
    let authority = req
        .headers()
        .get(header::HOST)
        .and_then(|host| host.to_str().ok())
        .and_then(|host| host.parse::<Authority>().ok())
        .or_else(|| req.uri().authority().cloned());
    let path = req
        .extensions()
        .get::<axum::extract::OriginalUri>()
        .map(|uri| &uri.0)
        .unwrap_or_else(|| req.uri())
        .path();
    // Use an intercepted Slack host for host-routed requests, and the same
    // local mount for clients configured with a direct TwinGym base URL.
    let base = if let Some(authority) = authority {
        let scheme = if ["slack.com", "api.slack.com"]
            .iter()
            .any(|host| authority.host().eq_ignore_ascii_case(host))
        {
            "https"
        } else {
            req.uri().scheme_str().unwrap_or("http")
        };
        format!("{scheme}://{authority}")
    } else if path.starts_with("/slack/") {
        return Err(ApiError::Slack("invalid_arguments"));
    } else {
        "https://slack.com".to_owned()
    };
    let mount = if path.starts_with("/slack/") {
        "/slack"
    } else {
        ""
    };
    Ok(format!("{base}{mount}"))
}

pub(crate) fn get_upload_url(
    world: &World,
    params: &Params,
    caller: &str,
    origin: &str,
) -> Result<Value> {
    let filename = params.required("filename")?;
    let length = params
        .get("length")
        .and_then(|value| value.as_u64().or_else(|| value.as_str()?.parse().ok()))
        .filter(|length| *length > 0)
        .ok_or(ApiError::Slack("invalid_arguments"))?;
    let id = world.next_id("F");
    world.put(
        FILES,
        &id,
        &json!({
            "id": id, "file": {
                "id": id, "name": filename, "title": filename, "size": length, "user": caller,
                "created": world.now(), "timestamp": world.now(), "mode": "hosted",
                "is_external": false, "is_public": false, "channels": [], "groups": [], "ims": []
            },
            "uploaded": false, "completed": false
        }),
    )?;
    Ok(json!({"ok": true, "upload_url": format!("{origin}/upload/{id}"), "file_id": id}))
}

pub(crate) async fn receive(
    State(world): State<Arc<World>>,
    Path(id): Path<String>,
    body: Bytes,
) -> std::result::Result<String, StatusCode> {
    let _op = world.lock_op();
    let mut record = world
        .get(FILES, &id)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::NOT_FOUND)?;
    if record["completed"] == true {
        return Err(StatusCode::CONFLICT);
    }
    if record["file"]["size"].as_u64() != Some(body.len() as u64) {
        return Err(StatusCode::BAD_REQUEST);
    }
    record["uploaded"] = json!(true);
    world
        .put(FILES, &id, &record)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(format!("OK - {}", body.len()))
}

pub(crate) fn complete(world: &World, params: &Params, caller: &str) -> Result<Value> {
    let files = params.json("files", "invalid_arguments")?;
    let files = files
        .as_array()
        .filter(|files| !files.is_empty())
        .ok_or(ApiError::Slack("invalid_arguments"))?;
    let channel = params
        .optional_string("channel_id")?
        .filter(|channel| !channel.is_empty())
        .map(|channel| find_channel(world, channel))
        .transpose()?;
    let mut records = Vec::new();
    let mut ids = BTreeSet::new();
    for file in files {
        let id = file["id"]
            .as_str()
            .ok_or(ApiError::Slack("invalid_arguments"))?;
        if !ids.insert(id) {
            return Err(ApiError::Slack("invalid_arguments"));
        }
        let mut record = world
            .get(FILES, id)?
            .filter(|record| record["file"]["user"] == caller)
            .ok_or(ApiError::Slack("file_not_found"))?;
        if record["completed"] == true {
            return Err(ApiError::Slack("already_complete"));
        }
        if record["uploaded"] != true {
            return Err(ApiError::Slack("file_not_found"));
        }
        if let Some(title) = file.get("title") {
            let title = title.as_str().ok_or(ApiError::Slack("invalid_arguments"))?;
            record["file"]["title"] = json!(title);
        }
        if let Some(channel) = &channel {
            let field = if channel["is_im"] == true {
                "ims"
            } else if channel["is_private"] == true {
                "groups"
            } else {
                "channels"
            };
            record["file"][field] = json!([channel["id"]]);
            record["file"]["is_public"] = json!(field == "channels");
        }
        record["completed"] = json!(true);
        records.push((id, record));
    }
    for (id, record) in &records {
        world.put(FILES, id, record)?;
    }
    let files: Vec<_> = records
        .into_iter()
        .map(|(_, mut record)| record["file"].take())
        .collect();
    Ok(json!({"ok": true, "files": files}))
}

pub(crate) fn info(world: &World, params: &Params) -> Result<Value> {
    let record = world
        .get(FILES, params.required("file")?)?
        .filter(|record| record["completed"] == true)
        .ok_or(ApiError::Slack("file_not_found"))?;
    Ok(json!({"ok": true, "file": record["file"]}))
}
