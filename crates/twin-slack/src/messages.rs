use crate::{
    BOT_ID, BOT_USER, MESSAGES, REACTIONS, SERVICE, TEAM_ID, USERS,
    api::{ApiError, Params, Result, find_channel},
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use twingym_core::World;

pub(crate) fn post(world: &World, params: &Params, caller: &str) -> Result<Value> {
    let channel = find_channel(world, params.required("channel")?)?;
    let channel_id = channel["id"].as_str().unwrap();
    if channel["is_archived"] == true {
        return Err(ApiError::Slack("is_archived"));
    }
    let (text, blocks) = content(params)?;
    let messages = world.list(MESSAGES)?;
    let thread_ts = params
        .optional_string("thread_ts")?
        .filter(|ts| !ts.is_empty());
    if let Some(parent_ts) = thread_ts
        && !has_thread(&messages, channel_id, parent_ts)
    {
        return Err(ApiError::Slack("thread_not_found"));
    }
    let latest = messages.iter().map(message_time).max();
    let ts = next_timestamp(world.now(), latest);
    let id = world.next_id("M");
    let mut record = new_message(
        &id,
        channel_id,
        caller,
        text.unwrap_or_default(),
        &ts,
        thread_ts,
    );
    if let Some(blocks) = blocks {
        record["blocks"] = json!(blocks);
    }
    world.put(MESSAGES, &id, &record)?;
    emit(world, "message", &record)?;
    if text.is_some_and(|text| text.contains(&format!("<@{BOT_USER}>"))) {
        emit(world, "app_mention", &record)?;
    }
    Ok(message_response(&record, wire_message(&record)))
}

pub(crate) fn update(world: &World, params: &Params, caller: &str) -> Result<Value> {
    let channel = find_channel(world, params.required("channel")?)?;
    let channel_id = channel["id"].as_str().unwrap();
    let mut messages = channel_messages(world, channel_id)?;
    let index = locate(&messages, params.required("ts")?)?;
    let record = &mut messages[index];
    if record["user"] != caller {
        return Err(ApiError::Slack("cant_update_message"));
    }
    let text = params.optional_string("text")?;
    let blocks = blocks(params)?;
    if text.is_none() && blocks.is_none() {
        return Err(ApiError::Slack("no_text"));
    }
    if let Some(text) = text {
        record["text"] = json!(text);
        record.as_object_mut().unwrap().remove("blocks");
    }
    if let Some(blocks) = blocks {
        record["blocks"] = json!(blocks);
    }
    let previous = record["edited"]["ts"]
        .as_str()
        .and_then(micros)
        .unwrap_or_else(|| message_time(record));
    record["edited"] = json!({"user": caller, "ts": next_timestamp(world.now(), Some(previous))});
    world.put(MESSAGES, record["id"].as_str().unwrap(), record)?;
    let record = &messages[index];
    let reactions = channel_reactions(world, channel_id)?;
    let rendered = render(record, &messages, &reactions);
    Ok(json!({
        "ok": true,
        "channel": record["channel"],
        "ts": record["ts"],
        "text": record["text"],
        "message": rendered,
    }))
}

pub(crate) fn history(world: &World, params: &Params, thread: bool) -> Result<Value> {
    let channel = find_channel(world, params.required("channel")?)?;
    let channel_id = channel["id"].as_str().unwrap();
    let all = channel_messages(world, channel_id)?;
    let parent = if thread {
        let ts = params.required("ts")?;
        if !has_thread(&all, channel_id, ts) {
            return Err(ApiError::Slack("thread_not_found"));
        }
        Some(ts)
    } else {
        None
    };
    let oldest = bound(params, "oldest")?;
    let latest = bound(params, "latest")?;
    let inclusive = params.flag("inclusive");
    let mut messages: Vec<_> = all
        .iter()
        .filter(|message| {
            let in_thread = match parent {
                Some(ts) => message["ts"] == ts || message["thread_ts"] == ts,
                None => !is_reply(message),
            };
            let ts = message_time(message);
            in_thread
                && message["deleted"] != true
                && oldest.is_none_or(|start| ts > start || inclusive && ts == start)
                && latest.is_none_or(|end| ts < end || inclusive && ts == end)
        })
        .cloned()
        .collect();
    messages.sort_by_key(message_time);
    if !thread {
        messages.reverse();
    }
    let cursor = params.page(&mut messages, "ts")?;
    let reactions = channel_reactions(world, channel_id)?;
    let messages: Vec<_> = messages
        .iter()
        .map(|message| render(message, &all, &reactions))
        .collect();
    Ok(json!({
        "ok": true, "messages": messages, "has_more": !cursor.is_empty(),
        "response_metadata": {"next_cursor": cursor}
    }))
}

pub(crate) fn delete(world: &World, params: &Params, caller: &str) -> Result<Value> {
    let channel = find_channel(world, params.required("channel")?)?;
    let channel_id = channel["id"].as_str().unwrap();
    let ts = params.required("ts")?;
    let messages = channel_messages(world, channel_id)?;
    let record = &messages[locate(&messages, ts)?];
    if record["user"] != caller && caller != BOT_USER {
        return Err(ApiError::Slack("cant_delete_message"));
    }
    let id = record["id"].as_str().unwrap();
    // Keep the timestamp reserved and any surviving replies addressable.
    world.put(MESSAGES, id, &json!({
        "id": id, "channel": channel_id, "ts": ts, "thread_ts": record["thread_ts"], "deleted": true
    }))?;
    for reaction in channel_reactions(world, channel_id)? {
        if reaction["timestamp"] == ts {
            world.delete(REACTIONS, reaction["id"].as_str().unwrap())?;
        }
    }
    Ok(json!({"ok": true, "channel": channel_id, "ts": ts}))
}

pub(crate) fn permalink(world: &World, params: &Params) -> Result<Value> {
    let channel = find_channel(world, params.required("channel")?)?;
    let channel_id = channel["id"].as_str().unwrap();
    let ts = params.required("message_ts")?;
    locate(&channel_messages(world, channel_id)?, ts)?;
    let permalink = format!(
        "https://acme.slack.com/archives/{channel_id}/p{}",
        ts.replace('.', "")
    );
    Ok(json!({"ok": true, "channel": channel_id, "permalink": permalink}))
}

pub(crate) fn post_ephemeral(world: &World, params: &Params) -> Result<Value> {
    let channel = find_channel(world, params.required("channel")?)?;
    if channel["is_archived"] == true {
        return Err(ApiError::Slack("is_archived"));
    }
    let user = params.required("user")?;
    if user != BOT_USER && world.get(USERS, user)?.is_none() {
        return Err(ApiError::Slack("user_not_found"));
    }
    content(params)?;
    // Persisted message timestamps use multiples of 100 microseconds.
    let micros = i128::from(world.next_seq()) * 100 + 1;
    let seconds = i128::from(world.now()) + micros / 1_000_000;
    let ts = format!("{seconds}.{:06}", micros % 1_000_000);
    Ok(json!({"ok": true, "message_ts": ts}))
}

pub(crate) fn add_reaction(world: &World, params: &Params, caller: &str) -> Result<Value> {
    let channel = find_channel(world, params.required("channel")?)?;
    let channel_id = channel["id"].as_str().unwrap();
    let ts = params.required("timestamp")?;
    let name = reaction_name(params)?;
    locate(&channel_messages(world, channel_id)?, ts)?;
    if channel_reactions(world, channel_id)?
        .iter()
        .any(|reaction| {
            reaction["timestamp"] == ts && reaction["name"] == name && reaction["user"] == caller
        })
    {
        return Err(ApiError::Slack("already_reacted"));
    }
    let id = world.next_id("R");
    world.put(
        REACTIONS,
        &id,
        &json!({
            "id": id, "channel": channel_id, "timestamp": ts, "name": name, "user": caller
        }),
    )?;
    Ok(json!({"ok": true}))
}

pub(crate) fn remove_reaction(world: &World, params: &Params, caller: &str) -> Result<Value> {
    let channel = find_channel(world, params.required("channel")?)?;
    let channel_id = channel["id"].as_str().unwrap();
    let ts = params.required("timestamp")?;
    let name = reaction_name(params)?;
    locate(&channel_messages(world, channel_id)?, ts)?;
    let reaction = channel_reactions(world, channel_id)?
        .into_iter()
        .find(|reaction| {
            reaction["timestamp"] == ts && reaction["name"] == name && reaction["user"] == caller
        })
        .ok_or(ApiError::Slack("no_reaction"))?;
    world.delete(REACTIONS, reaction["id"].as_str().unwrap())?;
    Ok(json!({"ok": true}))
}

fn reaction_name(params: &Params) -> Result<&str> {
    params
        .string("name")
        .filter(|name| !name.is_empty())
        .ok_or(ApiError::Slack("invalid_name"))
}

pub(crate) fn get_reactions(world: &World, params: &Params) -> Result<Value> {
    let channel = find_channel(world, params.required("channel")?)?;
    let channel_id = channel["id"].as_str().unwrap();
    let messages = channel_messages(world, channel_id)?;
    let index = locate(&messages, params.required("timestamp")?)?;
    let reactions = channel_reactions(world, channel_id)?;
    Ok(json!({"ok": true, "type": "message", "channel": channel_id,
        "message": render(&messages[index], &messages, &reactions)}))
}

pub(crate) fn new_message(
    id: &str,
    channel: &str,
    user: &str,
    text: &str,
    ts: &str,
    thread_ts: Option<&str>,
) -> Value {
    let mut message = json!({"id": id, "channel": channel, "type": "message", "user": user, "text": text, "ts": ts});
    if let Some(thread_ts) = thread_ts {
        message["thread_ts"] = json!(thread_ts);
    }
    if user == BOT_USER {
        message["bot_id"] = json!(BOT_ID);
    }
    message
}

fn emit(world: &World, event_type: &str, record: &Value) -> Result<()> {
    let mut event = wire_message(record);
    event["type"] = json!(event_type);
    event["channel"] = record["channel"].clone();
    event["event_ts"] = record["ts"].clone();
    world.emit_webhook(
        SERVICE,
        event_type,
        &json!({
            "type": "event_callback", "team_id": TEAM_ID, "api_app_id": "A01APP00001",
            "event_id": world.next_id("Ev"), "event_time": world.now(), "event": event
        }),
    )?;
    Ok(())
}

fn wire_message(record: &Value) -> Value {
    let mut message = record.as_object().unwrap().clone();
    message.remove("id");
    message.remove("channel");
    Value::Object(message)
}

fn message_response(record: &Value, message: Value) -> Value {
    json!({"ok": true, "channel": record["channel"], "ts": record["ts"], "message": message})
}

fn is_reply(message: &Value) -> bool {
    !message["thread_ts"].is_null() && message["thread_ts"] != message["ts"]
}

fn has_thread(messages: &[Value], channel: &str, ts: &str) -> bool {
    messages.iter().any(|message| {
        message["channel"] == channel
            && message["deleted"] != true
            && if is_reply(message) {
                message["thread_ts"] == ts
            } else {
                message["ts"] == ts
            }
    })
}

fn locate(messages: &[Value], ts: &str) -> Result<usize> {
    messages
        .iter()
        .position(|message| message["ts"] == ts && message["deleted"] != true)
        .ok_or(ApiError::Slack("message_not_found"))
}

fn channel_messages(world: &World, channel: &str) -> Result<Vec<Value>> {
    Ok(world
        .list(MESSAGES)?
        .into_iter()
        .filter(|message| message["channel"] == channel)
        .collect())
}

fn channel_reactions(world: &World, channel: &str) -> Result<Vec<Value>> {
    Ok(world
        .list(REACTIONS)?
        .into_iter()
        .filter(|reaction| reaction["channel"] == channel)
        .collect())
}

fn render(record: &Value, messages: &[Value], reactions: &[Value]) -> Value {
    let mut message = wire_message(record);
    if !is_reply(record) {
        let mut count = 0;
        let mut users = Vec::new();
        let mut latest = None;
        for reply in messages.iter().filter(|other| {
            other["deleted"] != true && is_reply(other) && other["thread_ts"] == record["ts"]
        }) {
            count += 1;
            if !users.contains(&&reply["user"]) {
                users.push(&reply["user"]);
            }
            if latest.is_none_or(|old| message_time(reply) > message_time(old)) {
                latest = Some(reply);
            }
        }
        if let Some(latest) = latest {
            message["thread_ts"] = record["ts"].clone();
            message["reply_count"] = json!(count);
            message["reply_users_count"] = json!(users.len());
            message["reply_users"] = json!(users);
            message["latest_reply"] = latest["ts"].clone();
        }
    }
    let mut grouped = BTreeMap::<&str, Vec<&Value>>::new();
    for reaction in reactions
        .iter()
        .filter(|reaction| reaction["timestamp"] == record["ts"])
    {
        grouped
            .entry(reaction["name"].as_str().unwrap())
            .or_default()
            .push(&reaction["user"]);
    }
    if !grouped.is_empty() {
        message["reactions"] = json!(
            grouped
                .into_iter()
                .map(|(name, users)| {
                    json!({"name": name, "count": users.len(), "users": users})
                })
                .collect::<Vec<_>>()
        );
    }
    message
}

fn content(params: &Params) -> Result<(Option<&str>, Option<Vec<Value>>)> {
    let text = params.optional_string("text")?;
    let blocks = blocks(params)?;
    if text.unwrap_or_default().trim().is_empty() && blocks.as_ref().is_none_or(Vec::is_empty) {
        return Err(ApiError::Slack("no_text"));
    }
    Ok((text, blocks))
}

fn blocks(params: &Params) -> Result<Option<Vec<Value>>> {
    if params.get("blocks").is_none() {
        return Ok(None);
    }
    match params.json("blocks", "invalid_blocks")? {
        Value::Array(items) if items.iter().all(|block| block["type"].as_str().is_some()) => {
            Ok(Some(items))
        }
        _ => Err(ApiError::Slack("invalid_blocks")),
    }
}

fn bound(params: &Params, name: &str) -> Result<Option<i128>> {
    params
        .get(name)
        .map(|value| {
            let number = value.to_string();
            micros(value.as_str().unwrap_or(&number)).ok_or(ApiError::Slack("invalid_ts"))
        })
        .transpose()
}

fn message_time(message: &Value) -> i128 {
    message["ts"].as_str().and_then(micros).unwrap_or_default()
}

fn next_timestamp(clock: i64, previous: Option<i128>) -> String {
    let floor = (i128::from(clock) + 1) * 1_000_000;
    let next = previous.unwrap_or(floor).max(floor) + 100;
    format!(
        "{}.{:06}",
        next.div_euclid(1_000_000),
        next.rem_euclid(1_000_000)
    )
}

fn micros(ts: &str) -> Option<i128> {
    let (seconds, fraction) = ts.split_once('.').unwrap_or((ts, ""));
    let seconds: i128 = seconds.parse::<i64>().ok()?.into();
    if fraction.len() > 6 || !fraction.bytes().all(|digit| digit.is_ascii_digit()) {
        return None;
    }
    let fraction: i128 = format!("{fraction:0<6}").parse::<u32>().ok()?.into();
    Some(seconds * 1_000_000 + fraction)
}
