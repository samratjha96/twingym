use crate::{
    branches,
    http_api::{ApiError, Context, Result, created, ok},
    model::{COMMITS, LOGIN, Repo, required, string, synthetic_sha, timestamp, user},
};
use axum::{http::StatusCode, response::Response};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use sha1::{Digest, Sha1};
use std::collections::BTreeMap;
use twingym_core::World;

type Files = BTreeMap<String, String>;

pub fn commit(world: &World, repo: &Repo, sha: &str) -> Result<Option<Value>> {
    Ok(world.get(COMMITS, &format!("{}/{sha}", repo.key))?)
}

fn files(commit: &Value) -> Result<Files> {
    serde_json::from_value(commit["files"].clone())
        .map_err(|_| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "Invalid commit data"))
}

pub fn initialize(world: &World, repo: &Repo, branch: &str) -> Result<()> {
    write_commit(world, repo, branch, None, "Initial commit", &Files::new())?;
    Ok(())
}

pub fn seed_files(
    world: &World,
    repo: &Repo,
    branch: &str,
    base: &str,
    entries: &[(&str, &str)],
) -> Result<()> {
    let parent = branches::head(world, repo, base)?.ok_or_else(ApiError::not_found)?;
    let mut tree = files(&commit(world, repo, &parent)?.ok_or_else(ApiError::not_found)?)?;
    for (path, content) in entries {
        tree.insert((*path).to_owned(), STANDARD.encode(content));
    }
    write_commit(
        world,
        repo,
        branch,
        Some(&parent),
        "Seed repository contents",
        &tree,
    )?;
    Ok(())
}

pub fn get_file(cx: &Context<'_>) -> Result<Response> {
    let repo = cx.repo()?;
    let path = cx.param("path")?;
    let reference = cx
        .query("ref")
        .unwrap_or_else(|| default_branch(&repo).to_owned());
    let sha = if reference.starts_with("refs/") {
        branches::ref_commit(cx.world, &repo, &reference)?
    } else {
        branches::head(cx.world, &repo, &reference)?.or(branches::ref_commit(
            cx.world,
            &repo,
            &format!("refs/tags/{reference}"),
        )?)
    }
    .unwrap_or_else(|| reference.clone());
    let tree = files(&commit(cx.world, &repo, &sha)?.ok_or_else(ApiError::not_found)?)?;
    let encoded = tree.get(path).ok_or_else(ApiError::not_found)?;
    let bytes = STANDARD
        .decode(encoded)
        .map_err(|_| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "Invalid blob data"))?;
    Ok(ok(file_value(&repo, &reference, path, &bytes)))
}

pub fn put_file(cx: &Context<'_>) -> Result<Response> {
    let repo = cx.repo()?;
    let path = cx.param("path")?;
    if path
        .split('/')
        .any(|part| matches!(part, "" | "." | ".." | ".git"))
    {
        return Err(ApiError::invalid("path", "invalid file path"));
    }
    let branch = string(&cx.body, "branch")?.unwrap_or_else(|| default_branch(&repo));
    let message = required(&cx.body, "message")?;
    let encoded = string(&cx.body, "content")?
        .ok_or_else(|| ApiError::invalid("content", "content is required"))?;
    let bytes = STANDARD
        .decode(encoded)
        .map_err(|_| ApiError::invalid("content", "must be base64 encoded"))?;
    let parent = branches::head(cx.world, &repo, branch)?.ok_or_else(ApiError::not_found)?;
    let mut tree = files(&commit(cx.world, &repo, &parent)?.ok_or_else(ApiError::not_found)?)?;
    let previous = tree.get(path);
    let exists = previous.is_some();
    let expected = string(&cx.body, "sha")?;
    match (previous, expected) {
        (Some(old), Some(sha)) => {
            let old = STANDARD.decode(old).map_err(|_| {
                ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "Invalid blob data")
            })?;
            if blob_sha(&old) != sha {
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    "File SHA does not match",
                ));
            }
        }
        (Some(_), None) => {
            return Err(ApiError::invalid(
                "sha",
                "required to update an existing file",
            ));
        }
        (None, Some(_)) => {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "File does not exist at the supplied SHA",
            ));
        }
        (None, None) => {
            if path
                .match_indices('/')
                .any(|(i, _)| tree.contains_key(&path[..i]))
                || tree.keys().any(|p| {
                    p.strip_prefix(path)
                        .is_some_and(|tail| tail.starts_with('/'))
                })
            {
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    "File path conflicts with an existing entry",
                ));
            }
        }
    }
    tree.insert(path.to_owned(), STANDARD.encode(&bytes));
    let commit = write_commit(cx.world, &repo, branch, Some(&parent), message, &tree)?;
    let mut content = file_value(&repo, branch, path, &bytes);
    // The write response contains file metadata, not the base64 body.
    let metadata = content.as_object_mut().unwrap();
    metadata.remove("content");
    metadata.remove("encoding");
    let result = json!({"content": content, "commit": commit});
    Ok(if exists { ok(result) } else { created(result) })
}

fn default_branch(repo: &Repo) -> &str {
    repo.data["default_branch"].as_str().unwrap()
}

fn write_commit(
    world: &World,
    repo: &Repo,
    branch: &str,
    parent: Option<&str>,
    message: &str,
    tree: &Files,
) -> Result<Value> {
    let seq = world.next_seq().to_string();
    let sha = synthetic_sha(&["commit", &repo.key, &seq]);
    let tree_sha = synthetic_sha(&["tree", &serde_json::to_string(tree).unwrap()]);
    let url = repo.url();
    let html = repo.html_url();
    let account = json!({"name": user(LOGIN)["login"], "email": "octocat@users.noreply.github.com", "date": timestamp(world)});
    let mut row = json!({"sha": sha, "url": format!("{url}/git/commits/{sha}"),
        "html_url": format!("{html}/commit/{sha}"), "node_id": format!("C_{sha}"),
        "author": account, "committer": account, "message": message,
        "tree": {"sha": tree_sha, "url": format!("{url}/git/trees/{tree_sha}")},
        "parents": parent.map(|sha| json!([{"sha": sha, "url": format!("{url}/git/commits/{sha}"), "html_url": format!("{html}/commit/{sha}")}])).unwrap_or_else(|| json!([])),
        "verification": {"verified": false, "reason": "unsigned", "signature": null, "payload": null, "verified_at": null},
        "files": tree});
    world.put(COMMITS, &format!("{}/{sha}", repo.key), &row)?;
    branches::set_head(world, repo, branch, &sha)?;
    row.as_object_mut().unwrap().remove("files");
    Ok(row)
}

fn blob_sha(bytes: &[u8]) -> String {
    let mut digest = Sha1::new();
    digest.update(format!("blob {}\0", bytes.len()));
    digest.update(bytes);
    format!("{:x}", digest.finalize())
}

fn file_value(repo: &Repo, reference: &str, path: &str, bytes: &[u8]) -> Value {
    let sha = blob_sha(bytes);
    let encoded_path = branches::encode_path(path);
    let query: String = reqwest::Url::parse("https://api.github.com")
        .unwrap()
        .query_pairs_mut()
        .append_pair("ref", reference)
        .finish()
        .query()
        .unwrap()
        .to_owned();
    let url = format!("{}/contents/{encoded_path}?{query}", repo.url());
    let git = format!("{}/git/blobs/{sha}", repo.url());
    let html = format!(
        "{}/blob/{}/{encoded_path}",
        repo.html_url(),
        branches::encode_path(reference)
    );
    json!({"type": "file", "name": path.rsplit('/').next().unwrap(), "path": path,
        "sha": sha, "size": bytes.len(), "encoding": "base64", "content": STANDARD.encode(bytes),
        "url": url, "git_url": git, "html_url": html,
        "download_url": format!("https://raw.githubusercontent.com/{}/{}/{encoded_path}", repo.key, branches::encode_path(reference)),
        "_links": {"self": url, "git": git, "html": html} })
}
