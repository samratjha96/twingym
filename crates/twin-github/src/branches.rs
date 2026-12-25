use crate::{
    http_api::{ApiError, Context, Result, ok},
    model::{LOGIN, PULLS, Repo, segment},
    pulls::ref_sha,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use twingym_core::World;

pub fn list(cx: &Context<'_>) -> Result<axum::response::Response> {
    let repo = cx.repo()?;
    cx.page(
        branches(cx.world, &repo)?
            .into_iter()
            .map(|(name, sha)| summary(&repo, &name, &sha))
            .collect(),
        None,
    )
}

pub fn get_branch(cx: &Context<'_>) -> Result<axum::response::Response> {
    let repo = cx.repo()?;
    let name = cx.param("branch")?;
    let branches = branches(cx.world, &repo)?;
    let sha = branches.get(name).ok_or_else(ApiError::not_found)?;
    let mut value = summary(&repo, name, sha);
    value["_links"] = json!({
        "self": format!("{}/branches/{}", repo.url(), segment(name)),
        "html": format!("{}/tree/{name}", repo.html_url())
    });
    Ok(ok(value))
}

fn branches(world: &World, repo: &Repo) -> Result<BTreeMap<String, String>> {
    // PR refs are persisted with the PR so a new branch appears at the same
    // commit point as the PR and is included in the same snapshots.
    let default = repo.data["default_branch"].as_str().unwrap();
    let mut refs = BTreeMap::new();
    for reference in ["main", default] {
        refs.insert(reference.to_owned(), ref_sha(repo, reference));
    }
    for pull in repo.items(world, PULLS)? {
        let head = &pull["head"];
        if head["user"]["login"]
            .as_str()
            .is_some_and(|login| login.eq_ignore_ascii_case(LOGIN))
            && let (Some(name), Some(sha)) = (head["ref"].as_str(), head["sha"].as_str())
        {
            refs.insert(name.to_owned(), sha.to_owned());
        }
    }
    Ok(refs)
}

fn summary(repo: &Repo, name: &str, sha: &str) -> Value {
    json!({
        "name": name,
        "commit": {"sha": sha, "url": format!("{}/commits/{sha}", repo.url())},
        "protected": false,
        "protection_url": format!("{}/branches/{}/protection", repo.url(), segment(name))
    })
}
