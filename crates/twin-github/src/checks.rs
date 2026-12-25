use crate::{
    branches,
    http_api::{ApiError, Context, Result, created, ok},
    issues::scoped,
    model::*,
};
use axum::response::Response;
use serde_json::{Value, json};
use std::collections::HashSet;
use twingym_core::World;

pub fn create(cx: &Context<'_>) -> Result<Response> {
    Ok(created(public(add_check(cx.world, &cx.repo()?, &cx.body)?)))
}

pub fn add_check(world: &World, repo: &Repo, fields: &Value) -> Result<Value> {
    let name = required(fields, "name")?;
    let head_sha = required(fields, "head_sha")?;
    let id = world.next_seq();
    let repo_url = repo.url();
    let mut check = json!({
        "repo_key": repo.key, "id": id, "node_id": format!("CR_{id}"), "name": name, "head_sha": head_sha,
        "url": format!("{repo_url}/check-runs/{id}"), "html_url": format!("{}/runs/{id}", repo.html_url()),
        "details_url": null, "external_id": "", "status": "queued", "conclusion": null, "started_at": null, "completed_at": null,
        "check_suite": { "id": id }, "app": null, "pull_requests": [],
        "output": {"title": null, "summary": null, "text": null, "annotations_count": 0,
            "annotations_url": format!("{repo_url}/check-runs/{id}/annotations")}
    });
    change(world, &mut check, fields)?;
    world.put(CHECKS, &id.to_string(), &check)?;
    Ok(check)
}

pub fn update(cx: &Context<'_>) -> Result<Response> {
    let repo = cx.repo()?;
    let key = cx.number("id")?.to_string();
    let mut check = scoped(cx.world, &repo, CHECKS, &key)?;
    change(cx.world, &mut check, &cx.body)?;
    cx.world.put(CHECKS, &key, &check)?;
    Ok(ok(public(check)))
}

pub fn list(cx: &Context<'_>) -> Result<Response> {
    let repo = cx.repo()?;
    let reference = cx.param("reference")?;
    let sha = if reference.starts_with("refs/") {
        branches::ref_commit(cx.world, &repo, reference)?
    } else {
        branches::head(cx.world, &repo, reference)?
    };
    let name = cx.query("check_name");
    let status = cx.query("status");
    let filter = cx.query("filter").unwrap_or_else(|| "latest".into());
    if !matches!(filter.as_str(), "latest" | "all") {
        return Err(ApiError::invalid("filter", "must be latest or all"));
    }
    let mut names = HashSet::new();
    let values = repo
        .items(cx.world, CHECKS)?
        .into_iter()
        .rev()
        .filter(|v| {
            v["head_sha"] == reference || sha.as_ref().is_some_and(|sha| v["head_sha"] == *sha)
        })
        .filter(|v| name.as_ref().is_none_or(|name| v["name"] == *name))
        .filter(|v| filter == "all" || names.insert(v["name"].as_str().unwrap().to_owned()))
        .filter(|v| status.as_ref().is_none_or(|status| v["status"] == *status))
        .map(public)
        .collect();
    cx.page(values, Some("check_runs"))
}

fn change(world: &World, check: &mut Value, fields: &Value) -> Result<()> {
    if fields.get("name").is_some() {
        check["name"] = json!(required(fields, "name")?);
    }
    for field in ["details_url", "external_id", "started_at", "completed_at"] {
        if fields.get(field).is_some() {
            check[field] = json!(string(fields, field)?);
        }
    }
    let status = string(fields, "status")?;
    if status.is_some_and(|s| !matches!(s, "queued" | "in_progress" | "completed")) {
        return Err(ApiError::invalid(
            "status",
            "must be queued, in_progress, or completed",
        ));
    }
    if let Some(conclusion) = string(fields, "conclusion")? {
        if !matches!(
            conclusion,
            "action_required"
                | "cancelled"
                | "failure"
                | "neutral"
                | "success"
                | "skipped"
                | "stale"
                | "timed_out"
        ) {
            return Err(ApiError::invalid("conclusion", "unsupported conclusion"));
        }
        if status.is_some_and(|s| s != "completed") {
            return Err(ApiError::invalid(
                "status",
                "must be completed when conclusion is provided",
            ));
        }
        check["conclusion"] = json!(conclusion);
        check["status"] = json!("completed");
    } else if let Some(status) = status {
        if check["status"] == "completed" && status != "completed" {
            return Err(ApiError::invalid(
                "status",
                "completed runs cannot be restarted",
            ));
        }
        check["status"] = json!(status);
    }
    if check["status"] == "completed" {
        if check["conclusion"].is_null() {
            return Err(ApiError::invalid(
                "conclusion",
                "required when status is completed",
            ));
        }
        if check["completed_at"].is_null() {
            check["completed_at"] = json!(timestamp(world));
        }
    }
    if check["status"] != "queued" && check["started_at"].is_null() {
        check["started_at"] = json!(timestamp(world));
    }
    if let Some(output) = fields.get("output") {
        check["output"]["title"] = json!(required(output, "title")?);
        check["output"]["summary"] = json!(required(output, "summary")?);
        if output.get("text").is_some() {
            check["output"]["text"] = json!(string(output, "text")?);
        }
        if let Some(annotations) = output.get("annotations") {
            let annotations = annotations
                .as_array()
                .ok_or_else(|| ApiError::invalid("annotations", "must be an array"))?;
            if annotations.len() > 50 {
                return Err(ApiError::invalid(
                    "annotations",
                    "at most 50 annotations per request",
                ));
            }
            let count = check["output"]["annotations_count"]
                .as_u64()
                .unwrap_or_default();
            check["output"]["annotations_count"] = json!(count + annotations.len() as u64);
        }
    }
    Ok(())
}
