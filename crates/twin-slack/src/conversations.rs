use crate::{
    BOT_USER, CHANNELS, TEAM_ID, USERS,
    api::{ApiError, Params, Result, find_channel},
};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use twingym_core::World;

pub(crate) fn list(world: &World, params: &Params, caller: &str) -> Result<Value> {
    let mut channels = world.list(CHANNELS)?;
    let types = params.string("types").unwrap_or("public_channel");
    channels.retain(|channel| {
        let kind = if channel["is_im"] == true {
            if !is_member(channel, caller) {
                return false;
            }
            "im"
        } else if channel["is_private"] == true {
            "private_channel"
        } else {
            "public_channel"
        };
        types.split(',').any(|ty| ty.trim() == kind)
            && (!params.flag("exclude_archived") || channel["is_archived"] != true)
    });
    let cursor = params.page(&mut channels, "id")?;
    Ok(json!({"ok": true, "channels": channels, "response_metadata": {"next_cursor": cursor}}))
}

pub(crate) fn invite(world: &World, params: &Params) -> Result<Value> {
    let mut channel = find_channel(world, params.required("channel")?)?;
    if channel["is_im"] == true {
        return Err(ApiError::Slack("method_not_supported_for_channel_type"));
    }
    if channel["is_archived"] == true {
        return Err(ApiError::Slack("is_archived"));
    }
    let users = user_ids(world, params)?;
    let members = channel["members"]
        .as_array_mut()
        .ok_or(ApiError::Internal)?;
    let original_count = members.len();
    for user in users {
        if !members.iter().any(|member| member == user) {
            members.push(json!(user));
        }
    }
    if members.len() == original_count {
        return Err(ApiError::Slack("already_in_channel"));
    }
    channel["num_members"] = json!(members.len());
    save(world, channel)
}

pub(crate) fn set_description(
    world: &World,
    params: &Params,
    caller: &str,
    field: &'static str,
) -> Result<Value> {
    let mut channel = find_channel(world, params.required("channel")?)?;
    if channel["is_archived"] == true {
        return Err(ApiError::Slack("is_archived"));
    }
    let value = params
        .optional_string(field)?
        .ok_or(ApiError::Slack("invalid_arguments"))?;
    if value.chars().count() > 250 {
        return Err(ApiError::Slack("too_long"));
    }
    channel[field] = json!({"value": value, "creator": caller, "last_set": world.now()});
    let mut response = save(world, channel)?;
    response[field] = json!(value);
    Ok(response)
}

pub(crate) fn open(world: &World, params: &Params, caller: &str) -> Result<Value> {
    let mut users = user_ids(world, params)?;
    if users.contains(caller) {
        return Err(ApiError::Slack("cannot_dm_self"));
    }
    let peer = *users.first().unwrap();
    users.insert(caller);
    let members = json!(users);
    if let Some(channel) = world
        .list(CHANNELS)?
        .into_iter()
        .find(|channel| channel["is_im"] == true && channel["members"] == members)
    {
        return Ok(dm_response(channel, peer));
    }
    let id = world.next_id("D");
    let channel = json!({
        "id": id, "is_im": true, "is_mpim": false, "is_channel": false, "is_group": false,
        "is_private": true, "is_archived": false, "is_open": true, "created": world.now(),
        "members": members, "num_members": users.len(), "context_team_id": TEAM_ID
    });
    world.put(CHANNELS, &id, &channel)?;
    Ok(dm_response(channel, peer))
}

fn dm_response(mut channel: Value, peer: &str) -> Value {
    channel["user"] = json!(peer);
    json!({"ok": true, "channel": channel})
}

fn user_ids<'a>(world: &World, params: &'a Params) -> Result<BTreeSet<&'a str>> {
    let users: BTreeSet<_> = params
        .required("users")?
        .split(',')
        .map(str::trim)
        .collect();
    for user in &users {
        if *user != BOT_USER && world.get(USERS, user)?.is_none() {
            return Err(ApiError::Slack("user_not_found"));
        }
    }
    Ok(users)
}

fn is_member(channel: &Value, user: &str) -> bool {
    channel["members"]
        .as_array()
        .is_some_and(|members| members.iter().any(|member| member == user))
}

fn save(world: &World, channel: Value) -> Result<Value> {
    world.put(CHANNELS, channel["id"].as_str().unwrap(), &channel)?;
    Ok(json!({"ok": true, "channel": channel}))
}
