use crate::{
    branches, contents,
    http_api::{ApiError, Result},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use twingym_core::World;

pub const REPOS: &str = "github_repos";
pub const ISSUES: &str = "github_issues";
pub const COMMENTS: &str = "github_comments";
pub const LABELS: &str = "github_labels";
pub const PULLS: &str = "github_pulls";
pub const REVIEWS: &str = "github_reviews";
pub const CHECKS: &str = "github_check_runs";
pub const REFS: &str = "github_refs";
pub const COMMITS: &str = "github_commits";
pub const API: &str = "https://api.github.com";
const WEB: &str = "https://github.com";
pub const LOGIN: &str = "octocat";

pub struct Repo {
    pub key: String,
    pub data: Value,
}

impl Repo {
    pub fn get(world: &World, owner: &str, name: &str) -> Result<Self> {
        let key = format!(
            "{}/{}",
            owner.to_ascii_lowercase(),
            name.to_ascii_lowercase()
        );
        let data = get(world, REPOS, &key)?;
        Ok(Self { key, data })
    }

    pub fn url(&self) -> &str {
        self.data["url"].as_str().unwrap()
    }

    pub fn html_url(&self) -> &str {
        self.data["html_url"].as_str().unwrap()
    }

    pub fn item_key(&self, number: u64) -> String {
        format!("{}/{number}", self.key)
    }

    pub fn items(&self, world: &World, table: &str) -> Result<Vec<Value>> {
        Ok(world
            .list(table)?
            .into_iter()
            .filter(|v| v["repo_key"] == self.key)
            .collect())
    }

    pub fn next_issue_number(&self, world: &World) -> Result<u64> {
        Ok(self
            .items(world, ISSUES)?
            .iter()
            .filter_map(|v| v["number"].as_u64())
            .chain(
                self.items(world, PULLS)?
                    .iter()
                    .filter_map(|v| v["issue"]["number"].as_u64()),
            )
            .max()
            .unwrap_or(0)
            + 1)
    }
}

pub fn create_repo(world: &World, fields: &Value) -> Result<Value> {
    let name = required(fields, "name")?;
    if name == "."
        || name == ".."
        || name.len() > 100
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        return Err(ApiError::invalid("name", "invalid repository name"));
    }
    let key = format!("{LOGIN}/{}", name.to_ascii_lowercase());
    if world.get(REPOS, &key)?.is_some() {
        return Err(ApiError::invalid(
            "name",
            "name already exists on this account",
        ));
    }
    let private = boolean(fields, "private")?.unwrap_or(false);
    let description = string(fields, "description")?;
    let default_branch = string(fields, "default_branch")?.unwrap_or("main");
    if !branches::valid_ref_path(&format!("heads/{default_branch}")) {
        return Err(ApiError::invalid("default_branch", "invalid branch name"));
    }
    let id = world.next_seq();
    let stamp = timestamp(world);
    let full_name = format!("{LOGIN}/{name}");
    let url = format!("{API}/repos/{full_name}");
    let web = format!("{WEB}/{full_name}");
    let data = json!({
        "id": id, "node_id": format!("R_{id}"), "name": name, "full_name": full_name,
        "owner": user(LOGIN), "private": private, "visibility": if private { "private" } else { "public" },
        "description": description, "html_url": web, "url": url, "default_branch": default_branch,
        "clone_url": format!("{web}.git"), "fork": false, "archived": false, "disabled": false,
        "issues_url": format!("{url}/issues{{/number}}"), "pulls_url": format!("{url}/pulls{{/number}}"),
        "labels_url": format!("{url}/labels{{/name}}"), "comments_url": format!("{url}/comments{{/number}}"),
        "open_issues_count": 0, "open_issues": 0,
        "created_at": stamp, "updated_at": stamp, "pushed_at": stamp
    });
    let repo = Repo { key, data };
    contents::initialize(world, &repo, default_branch)?;
    world.put(REPOS, &repo.key, &repo.data)?;
    Ok(repo.data)
}

pub fn synthetic_sha(parts: &[&str]) -> String {
    // Length prefixes distinguish adjacent fields; truncate to Git object ID width.
    let mut digest = Sha256::new();
    for part in parts {
        digest.update((part.len() as u64).to_be_bytes());
        digest.update(part.as_bytes());
    }
    format!("{:x}", digest.finalize())[..40].to_owned()
}

pub fn user(login: &str) -> Value {
    // Stable synthetic account IDs, with Octocat's public ID for the fixture actor.
    let id = if login.eq_ignore_ascii_case(LOGIN) {
        583231
    } else {
        u64::from(login.bytes().fold(2166136261_u32, |h, b| {
            (h ^ u32::from(b.to_ascii_lowercase())).wrapping_mul(16777619)
        }))
    };
    json!({ "login": login, "id": id, "node_id": format!("U_{id}"),
        "url": format!("{API}/users/{}", segment(login)), "html_url": format!("{WEB}/{}", segment(login)),
        "avatar_url": format!("https://avatars.githubusercontent.com/u/{id}?v=4"), "type": "User", "site_admin": false })
}

pub fn user_profile() -> Value {
    let mut profile = user(LOGIN);
    profile["name"] = json!("The Octocat");
    for field in [
        "company",
        "blog",
        "location",
        "email",
        "bio",
        "twitter_username",
    ] {
        profile[field] = Value::Null;
    }
    profile
}

pub fn get(world: &World, table: &str, key: &str) -> Result<Value> {
    world.get(table, key)?.ok_or_else(ApiError::not_found)
}

pub fn public(mut v: Value) -> Value {
    if let Some(obj) = v.as_object_mut() {
        obj.remove("repo_key");
        obj.remove("issue_key");
        obj.remove("reaction_entries");
    }
    v
}

pub fn segment(s: &str) -> String {
    let mut url = reqwest::Url::parse("https://api.github.com").unwrap();
    url.path_segments_mut().unwrap().push(s);
    url.path()[1..].to_owned()
}

pub fn timestamp(world: &World) -> String {
    // Convert epoch days to proleptic Gregorian calendar dates (March-based cycles).
    let seconds = world.now();
    let day = seconds.div_euclid(86400) + 719468;
    let era = day.div_euclid(146097);
    let doe = day.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let date = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let time = seconds.rem_euclid(86400);
    let (h, m, s) = (time / 3600, time / 60 % 60, time % 60);
    format!("{year:04}-{month:02}-{date:02}T{h:02}:{m:02}:{s:02}Z")
}

pub fn required<'a>(v: &'a Value, field: &str) -> Result<&'a str> {
    string(v, field)?
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| ApiError::invalid(field, "must not be blank"))
}

pub fn string<'a>(v: &'a Value, field: &str) -> Result<Option<&'a str>> {
    match v.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_str()
            .map(Some)
            .ok_or_else(|| ApiError::invalid(field, "must be a string")),
    }
}

pub fn boolean(v: &Value, field: &str) -> Result<Option<bool>> {
    match v.get(field) {
        None => Ok(None),
        Some(value) => value
            .as_bool()
            .map(Some)
            .ok_or_else(|| ApiError::invalid(field, "must be a boolean")),
    }
}

pub fn strings<'a>(v: &'a Value, field: &str) -> Result<Option<Vec<&'a str>>> {
    let Some(value) = v.get(field) else {
        return Ok(None);
    };
    let invalid = || ApiError::invalid(field, "must be an array of nonempty strings");
    value
        .as_array()
        .ok_or_else(invalid)?
        .iter()
        .map(|v| {
            v.as_str()
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(invalid)
        })
        .collect::<Result<_>>()
        .map(Some)
}
