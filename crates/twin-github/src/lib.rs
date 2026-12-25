mod checks;
mod fixture;
mod http_api;
mod issues;
mod model;
mod pulls;

use axum::Router;
use serde_json::Value;
use std::sync::Arc;
use twingym_core::{CoreError, InvariantSpec, ResourceSpec, Twin, World};

pub struct GitHubTwin;

impl Twin for GitHubTwin {
    fn name(&self) -> &'static str {
        "github"
    }

    fn label(&self) -> &'static str {
        "GitHub"
    }

    fn mount(&self) -> &'static str {
        "/github"
    }

    fn hosts(&self) -> &'static [&'static str] {
        &["api.github.com"]
    }

    fn resources(&self) -> Vec<ResourceSpec> {
        use model::*;
        [
            (REPOS, "ghr", "Repositories"),
            (ISSUES, "ghi", "Issues"),
            (COMMENTS, "ghc", "Issue comments"),
            (LABELS, "ghl", "Labels"),
            (PULLS, "ghp", "Pull requests"),
            (REVIEWS, "ghv", "Pull request reviews"),
            (CHECKS, "ghk", "Check runs"),
        ]
        .into_iter()
        .map(|(table, prefix, label)| ResourceSpec {
            table: table.into(),
            prefix: prefix.into(),
            label: label.into(),
            extra_columns_sql: String::new(),
        })
        .collect()
    }

    fn invariants(&self) -> Vec<InvariantSpec> {
        vec![
            InvariantSpec {
                name: "comments_reference_existing_issue".into(),
                description: "Every comment belongs to an existing issue or pull request".into(),
                sql: "SELECT c.id, json_extract(c.data, '$.issue_key') AS issue_key
                      FROM github_comments c
                      WHERE NOT EXISTS (SELECT 1 FROM github_issues i
                                        WHERE i.id = json_extract(c.data, '$.issue_key'))
                        AND NOT EXISTS (SELECT 1 FROM github_pulls p
                                        WHERE p.id = json_extract(c.data, '$.issue_key'))"
                    .into(),
            },
            InvariantSpec {
                name: "merged_prs_have_merge_sha".into(),
                description: "Every merged pull request has a merge commit SHA".into(),
                sql: "SELECT id FROM github_pulls
                      WHERE json_extract(data, '$.merged') = 1
                        AND (coalesce(json_type(data, '$.merge_commit_sha'), '') != 'text'
                          OR trim(json_extract(data, '$.merge_commit_sha')) = '')"
                    .into(),
            },
        ]
    }

    fn fixtures(&self) -> Vec<&'static str> {
        vec!["triage_repo"]
    }

    fn seed_fixture(&self, world: &World, fixture: &str) -> Result<Value, CoreError> {
        match fixture {
            "triage_repo" => fixture::triage_repo(world),
            _ => Err(CoreError::InvalidArgument(format!(
                "unknown GitHub fixture '{fixture}'"
            ))),
        }
    }

    fn router(&self, world: Arc<World>) -> Router {
        http_api::router(world)
    }
}

// World performs individual SQL operations under its own lock. Serialize compound
// GitHub operations too, so competing router/fixture calls cannot allocate the same
// issue number or independently merge the same pull request.
static OPERATIONS: std::sync::Mutex<()> = std::sync::Mutex::new(());
