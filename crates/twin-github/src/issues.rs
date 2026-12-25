use crate::{
    http_api::{ApiError, Context, Result, created, ok},
    model::*,
};
use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use twingym_core::World;

pub fn get_repo(cx: &Context<'_>) -> Result<Response> {
    let repo = cx.repo()?;
    let count = records(cx.world, &repo)?
        .iter()
        .filter(|v| v["state"] == "open")
        .count();
    let mut data = repo.data;
    data["open_issues_count"] = json!(count);
    data["open_issues"] = json!(count);
    Ok(ok(data))
}

pub fn list(cx: &Context<'_>) -> Result<Response> {
    let repo = cx.repo()?;
    let state = cx.state()?;
    let labels = cx.query("labels").unwrap_or_default();
    let labels: Vec<_> = labels
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let assignee = cx.query("assignee");
    let since = cx
        .query("since")
        .map(|value| {
            chrono::DateTime::parse_from_rfc3339(&value)
                .map_err(|_| ApiError::invalid("since", "must be an ISO 8601 timestamp"))
        })
        .transpose()?;
    let comments = repo.items(cx.world, COMMENTS)?;
    let values = records(cx.world, &repo)?
        .into_iter()
        .filter(|i| state == "all" || i["state"] == state)
        .filter(|i| labels.iter().all(|name| has_label(i, name)))
        .filter(|issue| {
            since.is_none_or(|since| {
                issue["updated_at"]
                    .as_str()
                    .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
                    .is_some_and(|stamp| stamp > since)
            })
        })
        .filter(|i| {
            assignee
                .as_deref()
                .is_none_or(|login| matches_assignee(i, login))
        })
        .map(|i| issue_response(&repo, i, &comments))
        .collect();
    cx.page(values, None)
}

fn has_label(issue: &Value, name: &str) -> bool {
    issue["labels"].as_array().is_some_and(|items| {
        items.iter().any(|label| {
            label["name"]
                .as_str()
                .is_some_and(|value| value.to_lowercase() == name.to_lowercase())
        })
    })
}

fn matches_assignee(issue: &Value, login: &str) -> bool {
    let items = issue["assignees"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    match login {
        "none" => items.is_empty(),
        "*" => !items.is_empty(),
        _ => items.iter().any(|user| {
            user["login"]
                .as_str()
                .is_some_and(|name| name.eq_ignore_ascii_case(login))
        }),
    }
}

pub fn search(cx: &Context<'_>) -> Result<Response> {
    let query = cx
        .query("q")
        .filter(|q| !q.trim().is_empty())
        .ok_or_else(|| ApiError::invalid("q", "must not be blank"))?
        .to_lowercase();
    let mut quoted = false;
    let (repos, terms): (Vec<_>, Vec<_>) = query
        .split(|ch: char| {
            if ch == '"' {
                quoted = !quoted;
            }
            ch.is_whitespace() && !quoted
        })
        .filter(|term| !term.is_empty())
        .partition(|term| term.starts_with("repo:"));
    if quoted {
        return Err(ApiError::invalid("q", "unterminated quoted term"));
    }
    let in_title = terms.contains(&"in:title");
    let mut matches = Vec::new();
    for data in cx.world.list(REPOS)? {
        let key = data["full_name"].as_str().unwrap().to_ascii_lowercase();
        if !repos.is_empty() && !repos.iter().any(|term| term[5..].trim_matches('"') == key) {
            continue;
        }
        let repo = Repo { key, data };
        let comments = repo.items(cx.world, COMMENTS)?;
        matches.extend(
            records(cx.world, &repo)?
                .into_iter()
                .filter(|issue| {
                    terms
                        .iter()
                        .all(|term| matches_search(issue, term, in_title))
                })
                .map(|issue| issue_response(&repo, issue, &comments)),
        );
    }
    matches.sort_by_key(|i| std::cmp::Reverse(i["id"].as_u64()));
    cx.search_page(matches)
}

fn matches_search(issue: &Value, term: &str, in_title: bool) -> bool {
    let is_pull = issue.get("pull_request").is_some();
    match term {
        "is:issue" => !is_pull,
        "is:pr" => is_pull,
        "is:open" => issue["state"] == "open",
        "is:closed" => issue["state"] == "closed",
        "in:title" => true,
        _ if term.starts_with("label:") => has_label(issue, term[6..].trim_matches('"')),
        _ if term.starts_with("assignee:") => matches_assignee(issue, term[9..].trim_matches('"')),
        _ => ["title", "body"]
            .iter()
            .take(if in_title { 1 } else { 2 })
            .any(|field| {
                issue[field]
                    .as_str()
                    .is_some_and(|value| value.to_lowercase().contains(term.trim_matches('"')))
            }),
    }
}

pub fn get_issue(cx: &Context<'_>) -> Result<Response> {
    let repo = cx.repo()?;
    let (_, v) = find(cx.world, &repo, cx.number("number")?)?;
    Ok(ok(issue_response(
        &repo,
        v,
        &repo.items(cx.world, COMMENTS)?,
    )))
}

pub fn create(cx: &Context<'_>) -> Result<Response> {
    let repo = cx.repo()?;
    let issue = public(create_record(cx.world, &repo, &cx.body)?);
    cx.emit(&repo, "issues", json!({"action": "opened", "issue": issue}))?;
    Ok(created(issue))
}

pub fn create_record(world: &World, repo: &Repo, fields: &Value) -> Result<Value> {
    let mut v = new_issue(world, repo, fields, false)?;
    apply_fields(world, repo, &mut v, fields)?;
    world.put(ISSUES, &repo.item_key(v["number"].as_u64().unwrap()), &v)?;
    Ok(v)
}

pub fn new_issue(world: &World, repo: &Repo, fields: &Value, pull: bool) -> Result<Value> {
    let title = required(fields, "title")?;
    let body = string(fields, "body")?;
    let number = repo.next_issue_number(world)?;
    let id = world.next_seq();
    let stamp = timestamp(world);
    let repo_url = repo.url();
    let url = format!("{repo_url}/issues/{number}");
    let web = repo.html_url();
    let html_url = if pull {
        format!("{web}/pull/{number}")
    } else {
        format!("{web}/issues/{number}")
    };
    let mut v = json!({
        "repo_key": repo.key, "number": number, "id": id, "node_id": format!("I_{id}"),
        "title": title, "body": body, "state": "open", "state_reason": null,
        "user": user(LOGIN), "author_association": "OWNER", "assignee": null, "assignees": [],
        "labels": [], "locked": false, "milestone": null, "comments": 0,
        "url": url, "html_url": html_url, "repository_url": repo_url,
        "comments_url": format!("{url}/comments"), "events_url": format!("{url}/events"),
        "labels_url": format!("{url}/labels{{/name}}"), "reactions": reaction_summary(&url, &[]),
        "created_at": stamp, "updated_at": stamp, "closed_at": null, "closed_by": null
    });
    if pull {
        v["pull_request"] = json!({
            "url": format!("{repo_url}/pulls/{number}"), "html_url": html_url,
            "diff_url": format!("{html_url}.diff"), "patch_url": format!("{html_url}.patch"), "merged_at": null
        });
    }
    Ok(v)
}

fn apply_fields(world: &World, repo: &Repo, v: &mut Value, fields: &Value) -> Result<()> {
    if fields.get("title").is_some() {
        v["title"] = json!(required(fields, "title")?);
    }
    if fields.get("body").is_some() {
        v["body"] = json!(string(fields, "body")?);
    }
    if let Some(names) = strings(fields, "labels")? {
        let mut labels = Vec::new();
        for name in names {
            if let Some(label) = world.get(LABELS, &label_key(repo, name))? {
                let label = public(label);
                if !labels.contains(&label) {
                    labels.push(label);
                }
            }
        }
        v["labels"] = json!(labels);
    }
    if let Some(names) = strings(fields, "assignees")? {
        let mut seen = std::collections::HashSet::new();
        let assignees: Vec<_> = names
            .into_iter()
            .filter(|name| seen.insert(name.to_ascii_lowercase()))
            .map(user)
            .collect();
        v["assignee"] = assignees.first().cloned().unwrap_or(Value::Null);
        v["assignees"] = json!(assignees);
    } else if fields.get("assignee").is_some() {
        let assignee = string(fields, "assignee")?
            .filter(|s| !s.trim().is_empty())
            .map(user);
        v["assignees"] = json!(assignee.iter().collect::<Vec<_>>());
        v["assignee"] = json!(assignee);
    }
    Ok(())
}

pub fn change_state(world: &World, issue: &mut Value, fields: &Value, merged: bool) -> Result<()> {
    if fields.get("state").is_some() {
        let state = required(fields, "state")?;
        match state {
            "open" if merged => {
                return Err(ApiError::invalid(
                    "state",
                    "merged pull requests cannot be reopened",
                ));
            }
            "open" | "closed" => (),
            _ => return Err(ApiError::invalid("state", "must be open or closed")),
        }
        if issue["state"] != state {
            issue["state"] = json!(state);
            if state == "closed" {
                issue["closed_at"] = json!(timestamp(world));
                issue["closed_by"] = user(LOGIN);
                issue["state_reason"] = json!("completed");
            } else {
                issue["closed_at"] = Value::Null;
                issue["closed_by"] = Value::Null;
                issue["state_reason"] = json!("reopened");
            }
        }
    }
    if let Some(reason) = string(fields, "state_reason")? {
        if !matches!(
            reason,
            "completed" | "not_planned" | "reopened" | "duplicate"
        ) {
            return Err(ApiError::invalid(
                "state_reason",
                "unsupported state reason",
            ));
        }
        issue["state_reason"] = json!(reason);
    }
    issue["updated_at"] = json!(timestamp(world));
    Ok(())
}

pub fn update(cx: &Context<'_>) -> Result<Response> {
    let repo = cx.repo()?;
    let number = cx.number("number")?;
    let key = repo.item_key(number);
    let (pull, mut issue) = find(cx.world, &repo, number)?;
    let previous = issue.clone();
    apply_fields(cx.world, &repo, &mut issue, &cx.body)?;
    let merged = pull.as_ref().is_some_and(|p| p["merged"] == true);
    change_state(cx.world, &mut issue, &cx.body, merged)?;
    let action = if previous["state"] == issue["state"] {
        "edited"
    } else if issue["state"] == "closed" {
        "closed"
    } else {
        "reopened"
    };
    let response = issue_response(&repo, issue.clone(), &repo.items(cx.world, COMMENTS)?);
    save_issue(cx.world, &key, pull, issue)?;
    let mut payload = json!({"action": action, "issue": response});
    if action == "edited" {
        let changes: serde_json::Map<_, _> = ["title", "body"]
            .into_iter()
            .filter(|field| previous[field] != response[field])
            .map(|field| (field.to_owned(), json!({"from": previous[field]})))
            .collect();
        if !changes.is_empty() {
            payload["changes"] = Value::Object(changes);
        }
    }
    cx.emit(&repo, "issues", payload)?;
    Ok(ok(response))
}

// A pull request and its issue view are kept in one row. Updates through either API
// see the same issue state, and a merge has a single commit point in SQLite.
fn find(world: &World, repo: &Repo, number: u64) -> Result<(Option<Value>, Value)> {
    let key = repo.item_key(number);
    if let Some(issue) = world.get(ISSUES, &key)? {
        return Ok((None, issue));
    }
    let pull = get(world, PULLS, &key)?;
    let issue = pull["issue"].clone();
    Ok((Some(pull), issue))
}

fn records(world: &World, repo: &Repo) -> Result<Vec<Value>> {
    let mut values = repo.items(world, ISSUES)?;
    values.extend(
        repo.items(world, PULLS)?
            .into_iter()
            .map(|mut p| p["issue"].take()),
    );
    values.sort_by_key(|v| std::cmp::Reverse(v["number"].as_u64()));
    Ok(values)
}

fn issue_response(repo: &Repo, mut issue: Value, comments: &[Value]) -> Value {
    let key = repo.item_key(issue["number"].as_u64().unwrap());
    issue["comments"] = json!(comments.iter().filter(|c| c["issue_key"] == key).count());
    public(issue)
}

pub fn list_comments(cx: &Context<'_>) -> Result<Response> {
    let repo = cx.repo()?;
    let n = cx.number("number")?;
    find(cx.world, &repo, n)?;
    let key = repo.item_key(n);
    cx.page(
        repo.items(cx.world, COMMENTS)?
            .into_iter()
            .filter(|v| v["issue_key"] == key)
            .map(public)
            .collect(),
        None,
    )
}

pub fn create_comment(cx: &Context<'_>) -> Result<Response> {
    let repo = cx.repo()?;
    let number = cx.number("number")?;
    let comment = public(add_comment(cx.world, &repo, number, &cx.body)?);
    let (_, issue) = find(cx.world, &repo, number)?;
    let issue = issue_response(&repo, issue, &repo.items(cx.world, COMMENTS)?);
    cx.emit(
        &repo,
        "issue_comment",
        json!({"action": "created", "issue": issue, "comment": comment}),
    )?;
    Ok(created(comment))
}

pub fn add_comment(world: &World, repo: &Repo, n: u64, fields: &Value) -> Result<Value> {
    let (_, issue) = find(world, repo, n)?;
    let body = required(fields, "body")?;
    let id = world.next_seq();
    let stamp = timestamp(world);
    let html_url = issue["html_url"].as_str().unwrap();
    let comment = json!({
        "repo_key": repo.key, "issue_key": repo.item_key(n), "id": id, "node_id": format!("IC_{id}"),
        "url": format!("{}/issues/comments/{id}", repo.url()), "html_url": format!("{html_url}#issuecomment-{id}"),
        "issue_url": issue["url"], "user": user(LOGIN), "author_association": "OWNER",
        "body": body, "created_at": stamp, "updated_at": stamp
    });
    world.put(COMMENTS, &id.to_string(), &comment)?;
    Ok(comment)
}

pub fn update_comment(cx: &Context<'_>) -> Result<Response> {
    let repo = cx.repo()?;
    let key = cx.number("id")?.to_string();
    let mut v = scoped(cx.world, &repo, COMMENTS, &key)?;
    v["body"] = json!(required(&cx.body, "body")?);
    v["updated_at"] = json!(timestamp(cx.world));
    cx.world.put(COMMENTS, &key, &v)?;
    Ok(ok(public(v)))
}

pub fn delete_comment(cx: &Context<'_>) -> Result<Response> {
    let repo = cx.repo()?;
    let key = cx.number("id")?.to_string();
    scoped(cx.world, &repo, COMMENTS, &key)?;
    if !cx.world.delete(COMMENTS, &key)? {
        return Err(ApiError::not_found());
    }
    Ok(StatusCode::NO_CONTENT.into_response())
}

pub fn list_labels(cx: &Context<'_>) -> Result<Response> {
    let mut entries = cx.repo()?.items(cx.world, LABELS)?;
    entries.sort_by_key(|v| v["name"].as_str().unwrap_or_default().to_ascii_lowercase());
    cx.page(entries.into_iter().map(public).collect(), None)
}

pub fn create_label(cx: &Context<'_>) -> Result<Response> {
    Ok(created(public(add_label(cx.world, &cx.repo()?, &cx.body)?)))
}

pub fn add_label(world: &World, repo: &Repo, fields: &Value) -> Result<Value> {
    let name = required(fields, "name")?.trim();
    if name.len() > 50 {
        return Err(ApiError::invalid("name", "must be at most 50 bytes"));
    }
    let color = required(fields, "color")?;
    if color.len() != 6 || !color.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(ApiError::invalid(
            "color",
            "must be a six-character hex color without #",
        ));
    }
    let description = string(fields, "description")?;
    let key = label_key(repo, name);
    if world.get(LABELS, &key)?.is_some() {
        return Err(ApiError::invalid("name", "label already exists"));
    }
    let id = world.next_seq();
    let label = json!({ "repo_key": repo.key, "id": id, "node_id": format!("LA_{id}"), "name": name,
        "url": format!("{}/labels/{}", repo.url(), segment(name)),
        "color": color.to_ascii_lowercase(), "description": description, "default": false });
    world.put(LABELS, &key, &label)?;
    Ok(label)
}

fn save_issue(world: &World, key: &str, pull: Option<Value>, issue: Value) -> Result<()> {
    if let Some(mut pull) = pull {
        pull["issue"] = issue;
        world.put(PULLS, key, &pull)?;
    } else {
        world.put(ISSUES, key, &issue)?;
    }
    Ok(())
}

pub fn issue_labels(cx: &Context<'_>) -> Result<Response> {
    let (_, issue) = find(cx.world, &cx.repo()?, cx.number("number")?)?;
    cx.page(issue["labels"].as_array().unwrap().clone(), None)
}

pub fn add_issue_labels(cx: &Context<'_>) -> Result<Response> {
    let repo = cx.repo()?;
    let number = cx.number("number")?;
    let (pull, mut issue) = find(cx.world, &repo, number)?;
    let additions =
        strings(&cx.body, "labels")?.ok_or_else(|| ApiError::invalid("labels", "is required"))?;
    let labels = issue["labels"].as_array_mut().unwrap();
    for name in additions {
        if let Some(value) = cx.world.get(LABELS, &label_key(&repo, name))? {
            let value = public(value);
            if !labels.contains(&value) {
                labels.push(value);
            }
        }
    }
    let response = ok(issue["labels"].clone());
    issue["updated_at"] = json!(timestamp(cx.world));
    save_issue(cx.world, &repo.item_key(number), pull, issue)?;
    Ok(response)
}

pub fn clear_issue_labels(cx: &Context<'_>) -> Result<Response> {
    let repo = cx.repo()?;
    let number = cx.number("number")?;
    let (pull, mut issue) = find(cx.world, &repo, number)?;
    issue["labels"] = json!([]);
    issue["updated_at"] = json!(timestamp(cx.world));
    save_issue(cx.world, &repo.item_key(number), pull, issue)?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

pub fn remove_issue_label(cx: &Context<'_>) -> Result<Response> {
    let repo = cx.repo()?;
    let number = cx.number("number")?;
    let (pull, mut issue) = find(cx.world, &repo, number)?;
    let name = cx.param("name")?.to_lowercase();
    if !has_label(&issue, &name) {
        return Err(ApiError::not_found());
    }
    issue["labels"]
        .as_array_mut()
        .unwrap()
        .retain(|label| label["name"].as_str().unwrap().to_lowercase() != name);
    let response = ok(issue["labels"].clone());
    issue["updated_at"] = json!(timestamp(cx.world));
    save_issue(cx.world, &repo.item_key(number), pull, issue)?;
    Ok(response)
}

pub fn add_assignees(cx: &Context<'_>) -> Result<Response> {
    change_assignees(cx, true)
}

pub fn remove_assignees(cx: &Context<'_>) -> Result<Response> {
    change_assignees(cx, false)
}

fn change_assignees(cx: &Context<'_>, add: bool) -> Result<Response> {
    let repo = cx.repo()?;
    let number = cx.number("number")?;
    let (pull, mut issue) = find(cx.world, &repo, number)?;
    let names = strings(&cx.body, "assignees")?
        .ok_or_else(|| ApiError::invalid("assignees", "is required"))?;
    let users = issue["assignees"].as_array_mut().unwrap();
    for name in names {
        let same = |v: &Value| v["login"].as_str().unwrap().eq_ignore_ascii_case(name);
        if add {
            if !users.iter().any(same) {
                users.push(user(name));
            }
        } else {
            users.retain(|v| !same(v));
        }
    }
    issue["assignee"] = users.first().cloned().unwrap_or(Value::Null);
    issue["updated_at"] = json!(timestamp(cx.world));
    let response = issue_response(&repo, issue.clone(), &repo.items(cx.world, COMMENTS)?);
    save_issue(cx.world, &repo.item_key(number), pull, issue)?;
    Ok(if add { created(response) } else { ok(response) })
}

const REACTION_TYPES: [&str; 8] = [
    "+1", "-1", "laugh", "confused", "heart", "hooray", "rocket", "eyes",
];

pub fn list_reactions(cx: &Context<'_>) -> Result<Response> {
    let (_, issue) = find(cx.world, &cx.repo()?, cx.number("number")?)?;
    let content = cx.query("content");
    if content
        .as_deref()
        .is_some_and(|c| !REACTION_TYPES.contains(&c))
    {
        return Err(ApiError::invalid("content", "unsupported reaction"));
    }
    let items = issue["reaction_entries"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    cx.page(
        items
            .iter()
            .filter(|v| content.as_ref().is_none_or(|c| v["content"] == *c))
            .cloned()
            .collect(),
        None,
    )
}

pub fn add_reaction(cx: &Context<'_>) -> Result<Response> {
    let repo = cx.repo()?;
    let number = cx.number("number")?;
    let (pull, mut issue) = find(cx.world, &repo, number)?;
    let content = required(&cx.body, "content")?;
    if !REACTION_TYPES.contains(&content) {
        return Err(ApiError::invalid("content", "unsupported reaction"));
    }
    let mut reactions = issue["reaction_entries"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if let Some(existing) = reactions
        .iter()
        .find(|r| r["content"] == content && r["user"]["login"] == LOGIN)
    {
        return Ok(ok(existing.clone()));
    }
    let id = cx.world.next_seq();
    let reaction = json!({"id": id, "node_id": format!("RE_{id}"), "user": user(LOGIN),
        "content": content, "created_at": timestamp(cx.world)});
    reactions.push(reaction.clone());
    issue["reactions"] = reaction_summary(issue["url"].as_str().unwrap(), &reactions);
    issue["reaction_entries"] = json!(reactions);
    save_issue(cx.world, &repo.item_key(number), pull, issue)?;
    Ok(created(reaction))
}

fn reaction_summary(issue_url: &str, entries: &[Value]) -> Value {
    let mut counts = json!({"url": format!("{issue_url}/reactions"), "total_count": entries.len()});
    for content in REACTION_TYPES {
        counts[content] = json!(entries.iter().filter(|v| v["content"] == content).count());
    }
    counts
}

fn label_key(repo: &Repo, name: &str) -> String {
    format!("{}/{}", repo.key, name.to_lowercase())
}

pub fn scoped(world: &World, repo: &Repo, table: &str, key: &str) -> Result<Value> {
    let row = get(world, table, key)?;
    if row["repo_key"] != repo.key {
        return Err(ApiError::not_found());
    }
    Ok(row)
}
