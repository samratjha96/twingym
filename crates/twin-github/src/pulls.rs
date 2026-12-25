use crate::{
    branches,
    http_api::{ApiError, Context, Result, created, ok},
    issues,
    model::*,
};
use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use std::collections::HashSet;
use twingym_core::World;

pub fn list(cx: &Context<'_>) -> Result<Response> {
    let repo = cx.repo()?;
    let state = cx.state()?;
    let head = cx.query("head");
    let base = cx.query("base");
    let comments = repo.items(cx.world, COMMENTS)?;
    let values = repo
        .items(cx.world, PULLS)?
        .into_iter()
        .rev()
        .filter(|v| state == "all" || v["issue"]["state"] == state)
        .filter(|v| head.as_ref().is_none_or(|s| v["head"]["label"] == *s))
        .filter(|v| base.as_ref().is_none_or(|s| v["base"]["ref"] == *s))
        .map(|mut v| {
            refresh_refs(cx.world, &repo, &mut v)?;
            Ok(projection(&repo, v, &comments))
        })
        .collect::<Result<_>>()?;
    cx.page(values, None)
}

pub fn get_pull(cx: &Context<'_>) -> Result<Response> {
    let repo = cx.repo()?;
    let pull = current_pull(cx.world, &repo, &repo.item_key(cx.number("number")?))?;
    Ok(ok(projection(
        &repo,
        pull,
        &repo.items(cx.world, COMMENTS)?,
    )))
}

pub fn files(cx: &Context<'_>) -> Result<Response> {
    let repo = cx.repo()?;
    let number = cx.number("number")?;
    let pull = current_pull(cx.world, &repo, &repo.item_key(number))?;
    // This endpoint exposes a synthetic diff. Derive it from the
    // stored head, independent of edits to the PR's title and description.
    let head = pull["head"]["sha"].as_str().unwrap();
    let filename = format!("changes/pr-{number}.md");
    let line = format!("Update from commit {head}.");
    cx.page(
        vec![json!({
            "sha": synthetic_sha(&["file", &line]), "filename": filename,
            "status": "added", "additions": 1, "deletions": 0, "changes": 1,
            "patch": format!("@@ -0,0 +1 @@\n+{line}")
        })],
        None,
    )
}

pub fn merge_status(cx: &Context<'_>) -> Result<Response> {
    let repo = cx.repo()?;
    let pull = get(cx.world, PULLS, &repo.item_key(cx.number("number")?))?;
    if pull["merged"] == true {
        Ok(StatusCode::NO_CONTENT.into_response())
    } else {
        Err(ApiError::not_found())
    }
}

pub fn create(cx: &Context<'_>) -> Result<Response> {
    let repo = cx.repo()?;
    let pull = projection(&repo, create_record(cx.world, &repo, &cx.body)?, &[]);
    cx.emit(
        &repo,
        "pull_request",
        json!({"action": "opened", "number": pull["number"], "pull_request": pull}),
    )?;
    Ok(created(pull))
}

pub fn create_record(world: &World, repo: &Repo, fields: &Value) -> Result<Value> {
    let base = required(fields, "base")?;
    let head = required(fields, "head")?;
    let draft = boolean(fields, "draft")?.unwrap_or(false);
    let maintainer_can_modify = boolean(fields, "maintainer_can_modify")?.unwrap_or(true);
    let (owner, head_ref) = head.split_once(':').unwrap_or((LOGIN, head));
    if !owner.eq_ignore_ascii_case(LOGIN) || head_ref.trim().is_empty() {
        return Err(ApiError::invalid(
            "head",
            "must name a branch in this repository",
        ));
    }
    let head = branch(world, repo, head_ref, "head")?;
    let base = branch(world, repo, base, "base")?;
    if head["sha"] == base["sha"] {
        return Err(ApiError::invalid(
            "head",
            "no commits between base and head",
        ));
    }
    if repo.items(world, PULLS)?.iter().any(|pull| {
        pull["issue"]["state"] == "open"
            && pull["head"]["user"]["login"]
                .as_str()
                .is_some_and(|login| login.eq_ignore_ascii_case(owner))
            && pull["head"]["ref"] == head_ref
            && pull["base"]["ref"] == base["ref"]
    }) {
        return Err(ApiError::invalid(
            "head",
            format!("A pull request already exists for {owner}:{head_ref}."),
        ));
    }
    let issue = issues::new_issue(world, repo, fields, true)?;
    let id = world.next_seq();
    let number = issue["number"].as_u64().unwrap();
    let api_url = format!("{}/pulls/{number}", repo.url());
    let web_url = issue["html_url"].as_str().unwrap();
    let v = json!({
        "repo_key": repo.key, "issue": issue, "id": id, "node_id": format!("PR_{id}"), "number": number,
        "url": api_url, "issue_url": issue["url"], "diff_url": format!("{web_url}.diff"), "patch_url": format!("{web_url}.patch"),
        "review_comments_url": format!("{api_url}/comments"), "review_comment_url": format!("{api_url}/comments{{/number}}"),
        "commits_url": format!("{api_url}/commits"), "statuses_url": format!("{}/statuses/{}", repo.url(), head["sha"].as_str().unwrap()),
        "head": head, "base": base, "draft": draft, "maintainer_can_modify": maintainer_can_modify,
        "merged": false, "merged_at": null, "merged_by": null, "merge_commit_sha": null, "mergeable": true,
        "requested_reviewers": [], "requested_teams": [], "review_comments": 0
    });
    world.put(PULLS, &repo.item_key(number), &v)?;
    Ok(v)
}

fn branch(world: &World, repo: &Repo, reference: &str, field: &str) -> Result<Value> {
    let sha = branches::head(world, repo, reference)?
        .ok_or_else(|| ApiError::invalid(field, "branch does not exist"))?;
    Ok(
        json!({ "label": format!("{LOGIN}:{reference}"), "ref": reference, "sha": sha,
        "user": user(LOGIN), "repo": repo.data }),
    )
}

fn current_pull(world: &World, repo: &Repo, key: &str) -> Result<Value> {
    let mut pull = get(world, PULLS, key)?;
    refresh_refs(world, repo, &mut pull)?;
    Ok(pull)
}

fn refresh_refs(world: &World, repo: &Repo, pull: &mut Value) -> Result<()> {
    if pull["issue"]["state"] == "open" {
        let mut all_exist = true;
        for side in ["head", "base"] {
            let reference = pull[side]["ref"].as_str().unwrap();
            if let Some(sha) = branches::head(world, repo, reference)? {
                pull[side]["sha"] = json!(sha);
            } else {
                all_exist = false;
            }
        }
        pull["statuses_url"] = json!(format!(
            "{}/statuses/{}",
            repo.url(),
            pull["head"]["sha"].as_str().unwrap()
        ));
        pull["mergeable"] = json!(all_exist && pull["base"]["sha"] != pull["head"]["sha"]);
    }
    Ok(())
}

fn projection(repo: &Repo, mut v: Value, comments: &[Value]) -> Value {
    let issue = v["issue"].take();
    v.as_object_mut().unwrap().remove("issue");
    for key in [
        "state",
        "title",
        "body",
        "user",
        "labels",
        "assignee",
        "assignees",
        "locked",
        "milestone",
        "author_association",
        "html_url",
        "comments_url",
        "created_at",
        "updated_at",
        "closed_at",
    ] {
        v[key] = issue[key].clone();
    }
    let key = repo.item_key(v["number"].as_u64().unwrap());
    v["comments"] = json!(comments.iter().filter(|c| c["issue_key"] == key).count());
    if v["state"] == "closed" {
        v["mergeable"] = Value::Null;
    }
    v["mergeable_state"] = json!(if v["state"] == "closed" {
        "unknown"
    } else if v["draft"] == true {
        "draft"
    } else if v["mergeable"] == true {
        "clean"
    } else {
        "dirty"
    });
    public(v)
}

pub fn update(cx: &Context<'_>) -> Result<Response> {
    let repo = cx.repo()?;
    let key = repo.item_key(cx.number("number")?);
    let mut pull = current_pull(cx.world, &repo, &key)?;
    if cx.body.get("title").is_some() {
        pull["issue"]["title"] = json!(required(&cx.body, "title")?);
    }
    if cx.body.get("body").is_some() {
        pull["issue"]["body"] = json!(string(&cx.body, "body")?);
    }
    if cx.body.get("base").is_some() {
        if pull["merged"] == true {
            return Err(ApiError::invalid(
                "base",
                "cannot change the base of a merged pull request",
            ));
        }
        let base = required(&cx.body, "base")?;
        pull["base"] = branch(cx.world, &repo, base, "base")?;
        pull["mergeable"] = json!(pull["base"]["sha"] != pull["head"]["sha"]);
    }
    for field in ["draft", "maintainer_can_modify"] {
        if let Some(value) = boolean(&cx.body, field)? {
            pull[field] = json!(value);
        }
    }
    let merged = pull["merged"] == true;
    issues::change_state(cx.world, &mut pull["issue"], &cx.body, merged)?;
    refresh_refs(cx.world, &repo, &mut pull)?;
    let response = projection(&repo, pull.clone(), &repo.items(cx.world, COMMENTS)?);
    cx.world.put(PULLS, &key, &pull)?;
    Ok(ok(response))
}

pub fn merge(cx: &Context<'_>) -> Result<Response> {
    let repo = cx.repo()?;
    let key = repo.item_key(cx.number("number")?);
    let mut pull = current_pull(cx.world, &repo, &key)?;
    if pull["merged"] == true {
        return Err(ApiError::new(
            StatusCode::METHOD_NOT_ALLOWED,
            "Pull Request is already merged",
        ));
    }
    if pull["issue"]["state"] != "open" {
        return Err(ApiError::new(
            StatusCode::METHOD_NOT_ALLOWED,
            "Pull Request is not open",
        ));
    }
    if pull["draft"] == true {
        return Err(ApiError::new(
            StatusCode::METHOD_NOT_ALLOWED,
            "Draft pull requests cannot be merged",
        ));
    }
    if pull["mergeable"] != true {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "Pull Request is not mergeable",
        ));
    }
    if string(&cx.body, "sha")?.is_some_and(|sha| pull["head"]["sha"] != sha) {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "Head branch was modified. Review and try the merge again.",
        ));
    }
    if repo
        .items(cx.world, CHECKS)?
        .iter()
        .any(|check| check["head_sha"] == pull["head"]["sha"] && check["conclusion"] == "failure")
    {
        return Err(ApiError::new(
            StatusCode::METHOD_NOT_ALLOWED,
            "A check run on the head commit failed",
        ));
    }
    let mut reviews = repo.items(cx.world, REVIEWS)?;
    reviews.sort_by_key(|v| std::cmp::Reverse(v["id"].as_u64()));
    let mut reviewers = HashSet::new();
    if reviews
        .iter()
        .filter(|review| review["issue_key"] == key && review["state"] != "PENDING")
        .filter(|review| reviewers.insert(review["user"]["id"].as_u64()))
        .any(|review| review["state"] == "CHANGES_REQUESTED")
    {
        return Err(ApiError::new(
            StatusCode::METHOD_NOT_ALLOWED,
            "A review requested changes",
        ));
    }
    let method = string(&cx.body, "merge_method")?.unwrap_or("merge");
    if !matches!(method, "merge" | "squash" | "rebase") {
        return Err(ApiError::invalid(
            "merge_method",
            "must be merge, squash, or rebase",
        ));
    }
    let sha = synthetic_sha(&[
        "merge",
        &key,
        pull["head"]["sha"].as_str().unwrap(),
        pull["base"]["sha"].as_str().unwrap(),
        method,
    ]);
    issues::change_state(
        cx.world,
        &mut pull["issue"],
        &json!({"state": "closed"}),
        false,
    )?;
    let stamp = timestamp(cx.world);
    pull["issue"]["pull_request"]["merged_at"] = json!(stamp);
    pull["merged_at"] = json!(stamp);
    pull["merged_by"] = user(LOGIN);
    pull["merge_commit_sha"] = json!(sha);
    pull["merged"] = json!(true);
    cx.world.put(PULLS, &key, &pull)?;
    let pull = projection(&repo, pull, &repo.items(cx.world, COMMENTS)?);
    cx.emit(
        &repo,
        "pull_request",
        json!({"action": "closed", "number": pull["number"], "pull_request": pull}),
    )?;
    Ok(ok(
        json!({ "sha": sha, "merged": true, "message": "Pull Request successfully merged" }),
    ))
}

pub fn list_reviews(cx: &Context<'_>) -> Result<Response> {
    let repo = cx.repo()?;
    let key = repo.item_key(cx.number("number")?);
    get(cx.world, PULLS, &key)?;
    cx.page(
        repo.items(cx.world, REVIEWS)?
            .into_iter()
            .filter(|v| v["issue_key"] == key)
            .map(review_response)
            .collect(),
        None,
    )
}

pub fn create_review(cx: &Context<'_>) -> Result<Response> {
    let repo = cx.repo()?;
    let number = cx.number("number")?;
    let review = review_response(add_review(cx.world, &repo, number, &cx.body)?);
    let pull = projection(
        &repo,
        current_pull(cx.world, &repo, &repo.item_key(number))?,
        &repo.items(cx.world, COMMENTS)?,
    );
    let action = if review["state"] == "PENDING" {
        "created"
    } else {
        "submitted"
    };
    cx.emit(
        &repo,
        "pull_request_review",
        json!({"action": action, "review": review, "pull_request": pull}),
    )?;
    Ok(ok(review))
}

pub fn add_review(world: &World, repo: &Repo, n: u64, fields: &Value) -> Result<Value> {
    let key = repo.item_key(n);
    let mut pull = current_pull(world, repo, &key)?;
    let body = string(fields, "body")?;
    let comments = fields
        .get("comments")
        .map(|items| {
            items
                .as_array()
                .ok_or_else(|| ApiError::invalid("comments", "must be an array"))
        })
        .transpose()?
        .map(Vec::as_slice)
        .unwrap_or_default();
    for comment in comments {
        required(comment, "path")?;
        required(comment, "body")?;
    }
    let state = match string(fields, "event")? {
        Some("APPROVE") => "APPROVED",
        Some("COMMENT") => "COMMENTED",
        Some("REQUEST_CHANGES") => "CHANGES_REQUESTED",
        None => "PENDING",
        _ => {
            return Err(ApiError::invalid(
                "event",
                "must be APPROVE, COMMENT, or REQUEST_CHANGES",
            ));
        }
    };
    if comments.is_empty() && matches!(state, "COMMENTED" | "CHANGES_REQUESTED") {
        required(fields, "body")?;
    }
    let commit =
        string(fields, "commit_id")?.unwrap_or_else(|| pull["head"]["sha"].as_str().unwrap());
    let id = world.next_seq();
    let html = pull["issue"]["html_url"].as_str().unwrap();
    let mut review = json!({
        "repo_key": repo.key, "issue_key": key, "id": id, "node_id": format!("PRR_{id}"), "user": user(LOGIN),
        "body": body.unwrap_or_default(), "commit_id": commit, "state": state, "author_association": "OWNER",
        "html_url": format!("{html}#pullrequestreview-{id}"), "pull_request_url": pull["url"]
    });
    if state != "PENDING" {
        review["submitted_at"] = json!(timestamp(world));
    }
    review["comments"] = json!(comments.iter().map(|comment| {
        let comment_id = world.next_seq();
        json!({"id": comment_id, "node_id": format!("PRRC_{comment_id}"),
            "pull_request_review_id": id, "path": comment["path"], "body": comment["body"],
            "position": comment["position"], "line": comment["line"], "side": comment["side"],
            "start_line": comment["start_line"], "start_side": comment["start_side"],
            "url": format!("{}/pulls/comments/{comment_id}", repo.url()),
            "html_url": format!("{html}#discussion_r{comment_id}"), "pull_request_url": pull["url"],
            "commit_id": commit, "original_commit_id": commit, "user": user(LOGIN),
            "author_association": "OWNER", "created_at": timestamp(world), "updated_at": timestamp(world)})
    }).collect::<Vec<_>>());
    world.put(REVIEWS, &id.to_string(), &review)?;
    if !comments.is_empty() {
        pull["review_comments"] =
            json!(pull["review_comments"].as_u64().unwrap_or_default() + comments.len() as u64);
        world.put(PULLS, &key, &pull)?;
    }
    Ok(review)
}

fn review_response(mut review: Value) -> Value {
    review.as_object_mut().unwrap().remove("comments");
    public(review)
}

pub fn review_comments(cx: &Context<'_>) -> Result<Response> {
    let repo = cx.repo()?;
    let key = repo.item_key(cx.number("number")?);
    let mut review = issues::scoped(cx.world, &repo, REVIEWS, &cx.number("id")?.to_string())?;
    if review["issue_key"] != key {
        return Err(ApiError::not_found());
    }
    cx.page(
        review["comments"]
            .take()
            .as_array()
            .cloned()
            .unwrap_or_default(),
        None,
    )
}
