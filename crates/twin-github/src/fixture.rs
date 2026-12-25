use crate::{
    checks, contents,
    http_api::Result,
    issues,
    model::{Repo, create_repo},
    pulls,
};
use serde_json::{Value, json};
use twingym_core::{CoreError, World};

pub fn triage_repo(world: &World) -> std::result::Result<Value, CoreError> {
    let _guard = world.lock_op();
    seed(world).map_err(|err| CoreError::InvalidArgument(format!("triage_repo: {err:?}")))
}

fn seed(world: &World) -> Result<Value> {
    create_repo(
        world,
        &json!({"name": "twingym-demo", "description": "A repository for issue and pull request triage"}),
    )?;
    let repo = Repo::get(world, "octocat", "twingym-demo")?;
    contents::seed_files(
        world,
        &repo,
        "main",
        "main",
        &[
            (
                "README.md",
                "# Acme Billing CLI\n\nRun `python -m src.billing` to preview an invoice.\n",
            ),
            (
                "src/billing.py",
                "def invoice_total(unit_price_cents: int, quantity: int) -> int:\n    return unit_price_cents * quantity\n",
            ),
        ],
    )?;
    for (name, color, description) in [
        ("bug", "d73a4a", "Something is not working"),
        ("enhancement", "a2eeef", "New feature or request"),
        (
            "documentation",
            "0075ca",
            "Improvements or additions to documentation",
        ),
        ("help wanted", "008672", "Extra attention is needed"),
    ] {
        issues::add_label(
            world,
            &repo,
            &json!({"name": name, "color": color, "description": description}),
        )?;
    }
    let mut closed = 0;
    for (title, body, labels, is_closed) in [
        (
            "CLI exits when the config directory is missing",
            "Running the CLI on a fresh install exits before printing help.",
            vec!["bug", "help wanted"],
            false,
        ),
        (
            "Document local setup",
            "The quickstart does not explain how to create a local configuration.",
            vec!["documentation"],
            false,
        ),
        (
            "Add JSON output to the status command",
            "CI scripts need structured status output.",
            vec!["enhancement"],
            false,
        ),
        (
            "Broken link in the quickstart",
            "The link to the configuration guide returns 404.",
            vec!["documentation", "bug"],
            true,
        ),
        (
            "Improve error messages for invalid arguments",
            "Show which argument failed validation.",
            vec!["enhancement", "help wanted"],
            false,
        ),
        (
            "Retry interrupted imports",
            "Resume an import after a network interruption.",
            vec!["bug"],
            true,
        ),
    ] {
        let mut issue = issues::create_record(
            world,
            &repo,
            &json!({"title": title, "body": body, "labels": labels}),
        )?;
        if is_closed {
            issues::change_state(world, &mut issue, &json!({"state": "closed"}), false)?;
            world.put(
                crate::model::ISSUES,
                &repo.item_key(issue["number"].as_u64().unwrap()),
                &issue,
            )?;
            closed += 1;
        }
    }
    issues::add_comment(
        world,
        &repo,
        1,
        &json!({"body": "Reproduced on a fresh install. The configuration directory is not created automatically."}),
    )?;
    issues::add_comment(
        world,
        &repo,
        1,
        &json!({"body": "The fix should preserve the existing config when it is already present."}),
    )?;
    issues::add_comment(
        world,
        &repo,
        4,
        &json!({"body": "The quickstart now links to the right page."}),
    )?;

    for (title, head, event, note, conclusion) in [
        (
            "Create the config directory on first run",
            "fix/config-directory",
            "APPROVE",
            "Verified on a fresh install.",
            "success",
        ),
        (
            "Add machine-readable status",
            "feature/json-status",
            "REQUEST_CHANGES",
            "Please include the exit status in the output.",
            "failure",
        ),
    ] {
        let (path, text) = if head == "fix/config-directory" {
            (
                "src/config.py",
                "from pathlib import Path\n\ndef ensure_config(path: Path) -> None:\n    path.mkdir(parents=True, exist_ok=True)\n",
            )
        } else {
            (
                "src/status.py",
                "import json\n\ndef render_status(state: str) -> str:\n    return json.dumps({'state': state})\n",
            )
        };
        contents::seed_files(world, &repo, head, "main", &[(path, text)])?;
        let pull = pulls::create_record(
            world,
            &repo,
            &json!({"title": title, "head": head, "base": "main"}),
        )?;
        let number = pull["number"].as_u64().unwrap();
        pulls::add_review(world, &repo, number, &json!({"event": event, "body": note}))?;
        checks::add_check(
            world,
            &repo,
            &json!({"name": "CI", "head_sha": pull["head"]["sha"], "status": "completed", "conclusion": conclusion}),
        )?;
    }
    Ok(
        json!({"repository": repo.data["full_name"], "issues": 6, "closed_issues": closed, "pull_requests": 2}),
    )
}
