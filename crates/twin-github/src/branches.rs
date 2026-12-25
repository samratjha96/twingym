use crate::{
    contents,
    http_api::{ApiError, Context, Result, created, ok},
    model::{REFS, Repo, required, segment},
};
use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use twingym_core::World;

const HEADS: &str = "refs/heads/";

pub fn list(cx: &Context<'_>) -> Result<Response> {
    let repo = cx.repo()?;
    let mut branches: Vec<_> = repo
        .items(cx.world, REFS)?
        .into_iter()
        .filter_map(|value| {
            let name = value["ref"].as_str()?.strip_prefix(HEADS)?;
            Some((
                name.to_owned(),
                summary(&repo, name, value["object"]["sha"].as_str().unwrap()),
            ))
        })
        .collect();
    branches.sort_by(|a, b| a.0.cmp(&b.0));
    cx.page(branches.into_iter().map(|(_, value)| value).collect(), None)
}

pub fn get_branch(cx: &Context<'_>) -> Result<Response> {
    let repo = cx.repo()?;
    let name = cx.param("branch")?;
    let sha = head(cx.world, &repo, name)?.ok_or_else(ApiError::not_found)?;
    let mut value = summary(&repo, name, &sha);
    value["_links"] = json!({
        "self": format!("{}/branches/{}", repo.url(), segment(name)),
        "html": format!("{}/tree/{name}", repo.html_url())
    });
    Ok(ok(value))
}

pub fn create_ref(cx: &Context<'_>) -> Result<Response> {
    let repo = cx.repo()?;
    let reference = required(&cx.body, "ref")?;
    let sha = required(&cx.body, "sha")?;
    if !reference.strip_prefix("refs/").is_some_and(valid_ref_path) {
        return Err(ApiError::invalid(
            "ref",
            "must be a fully qualified ref such as refs/heads/topic",
        ));
    }
    if lookup(cx.world, &repo, reference)?.is_some() {
        return Err(ApiError::invalid("ref", "Reference already exists"));
    }
    if contents::commit(cx.world, &repo, sha)?.is_none() {
        return Err(ApiError::invalid("sha", "No commit found for SHA"));
    }
    Ok(created(save(cx.world, &repo, reference, sha)?))
}

pub fn get_ref(cx: &Context<'_>) -> Result<Response> {
    let repo = cx.repo()?;
    let reference = qualified(cx.param("ref")?);
    let value = lookup(cx.world, &repo, &reference)?.ok_or_else(ApiError::not_found)?;
    Ok(ok(crate::model::public(value)))
}

pub fn delete_ref(cx: &Context<'_>) -> Result<Response> {
    let repo = cx.repo()?;
    let reference = qualified(cx.param("ref")?);
    let value = lookup(cx.world, &repo, &reference)?.ok_or_else(ApiError::not_found)?;
    if reference
        .strip_prefix(HEADS)
        .is_some_and(|branch| repo.data["default_branch"] == branch)
    {
        return Err(ApiError::invalid("ref", "Cannot delete the default branch"));
    }
    cx.world
        .delete(REFS, &key(&repo, value["ref"].as_str().unwrap()))?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

pub fn head(world: &World, repo: &Repo, branch: &str) -> Result<Option<String>> {
    ref_commit(world, repo, &format!("{HEADS}{branch}"))
}

pub fn ref_commit(world: &World, repo: &Repo, reference: &str) -> Result<Option<String>> {
    Ok(
        lookup(world, repo, reference)?
            .and_then(|v| v["object"]["sha"].as_str().map(str::to_owned)),
    )
}

pub fn set_head(world: &World, repo: &Repo, branch: &str, sha: &str) -> Result<()> {
    save(world, repo, &format!("{HEADS}{branch}"), sha)?;
    Ok(())
}

fn lookup(world: &World, repo: &Repo, reference: &str) -> Result<Option<Value>> {
    Ok(world.get(REFS, &key(repo, reference))?)
}

fn save(world: &World, repo: &Repo, reference: &str, sha: &str) -> Result<Value> {
    let url_path = reference.strip_prefix("refs/").unwrap();
    let row = json!({"repo_key": repo.key, "ref": reference,
        "node_id": format!("REF_{}:{reference}", repo.data["id"]),
        "url": format!("{}/git/refs/{}", repo.url(), encode_path(url_path)),
        "object": {"type": "commit", "sha": sha, "url": format!("{}/git/commits/{sha}", repo.url())}});
    world.put(REFS, &key(repo, reference), &row)?;
    Ok(crate::model::public(row))
}

fn key(repo: &Repo, reference: &str) -> String {
    format!("{}/{reference}", repo.key)
}

fn qualified(reference: &str) -> String {
    if reference.starts_with("refs/") {
        reference.to_owned()
    } else {
        format!("refs/{reference}")
    }
}

pub fn valid_ref_path(path: &str) -> bool {
    path.split_once('/')
        .is_some_and(|(_, name)| !name.is_empty())
        && !path.contains("..")
        && !path.contains("@{")
        && !path.ends_with('.')
        && !path
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || "~^:?*[\\".contains(c))
        && path
            .split('/')
            .all(|part| !part.is_empty() && !part.starts_with('.') && !part.ends_with(".lock"))
}

pub fn encode_path(path: &str) -> String {
    path.split('/').map(segment).collect::<Vec<_>>().join("/")
}

fn summary(repo: &Repo, name: &str, sha: &str) -> Value {
    json!({
        "name": name,
        "commit": {"sha": sha, "url": format!("{}/commits/{sha}", repo.url())},
        "protected": false,
        "protection_url": format!("{}/branches/{}/protection", repo.url(), segment(name))
    })
}
