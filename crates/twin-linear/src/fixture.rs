use serde_json::{Value, json};
use twingym_core::{CoreError, World};

use crate::model::*;

pub(crate) fn engineering_sprint(world: &World) -> Result<Value, CoreError> {
    if list::<Team>(world, TEAMS)?
        .iter()
        .any(|team| team.key == "ENG")
    {
        return Err(CoreError::InvalidArgument(
            "The ENG team already exists".into(),
        ));
    }
    let now = world.now();
    let stamped = timestamp(now);
    let users = [
        default_viewer(stamped.clone()),
        User {
            id: id(world),
            name: "Maya Chen".into(),
            display_name: "maya".into(),
            email: "maya@example.com".into(),
            active: true,
            admin: false,
            created_at: stamped.clone(),
            updated_at: stamped.clone(),
        },
        User {
            id: id(world),
            name: "Jordan Patel".into(),
            display_name: "jordan".into(),
            email: "jordan@example.com".into(),
            active: true,
            admin: false,
            created_at: stamped.clone(),
            updated_at: stamped.clone(),
        },
    ];
    for user in &users {
        put(world, USERS, &user.id, user)?;
    }
    let team = Team {
        id: id(world),
        key: "ENG".into(),
        name: "Engineering".into(),
        created_at: stamped.clone(),
        updated_at: stamped.clone(),
        issue_count: 10,
    };
    put(world, TEAMS, &team.id, &team)?;
    let mut state_ids = Vec::new();
    for (pos, (name, kind, color)) in [
        ("Backlog", "backlog", "#bec2c8"),
        ("Todo", "unstarted", "#e2e2e2"),
        ("In Progress", "started", "#f2c94c"),
        ("Done", "completed", "#5e6ad2"),
        ("Canceled", "canceled", "#95a2b3"),
    ]
    .into_iter()
    .enumerate()
    {
        let state = WorkflowState {
            id: id(world),
            team_id: team.id.clone(),
            name: name.into(),
            r#type: kind.into(),
            color: color.into(),
            position: pos as f64,
            created_at: stamped.clone(),
            updated_at: stamped.clone(),
        };
        put(world, STATES, &state.id, &state)?;
        state_ids.push(state.id);
    }
    let cycle = Cycle {
        id: id(world),
        team_id: team.id.clone(),
        number: 1,
        name: Some("Sprint 1".into()),
        description: Some("Stabilize the onboarding and release paths".into()),
        starts_at: timestamp(now.saturating_sub(2 * 86_400)),
        ends_at: timestamp(now.saturating_add(12 * 86_400)),
        created_at: stamped.clone(),
        updated_at: stamped.clone(),
    };
    put(world, CYCLES, &cycle.id, &cycle)?;
    let project = Project {
        id: id(world),
        name: "Release Readiness".into(),
        description: "Close the gaps before the next public release.".into(),
        state: "started".into(),
        color: "#5e6ad2".into(),
        slug_id: "release-readiness".into(),
        url: "https://linear.app/twingym/project/release-readiness".into(),
        team_ids: vec![team.id.clone()],
        created_at: stamped.clone(),
        updated_at: stamped.clone(),
    };
    put(world, PROJECTS, &project.id, &project)?;
    let mut label_ids = Vec::new();
    for (name, color) in [
        ("Bug", "#eb5757"),
        ("Improvement", "#4ea7fc"),
        ("Infrastructure", "#bb87fc"),
    ] {
        let label = IssueLabel {
            id: id(world),
            team_id: Some(team.id.clone()),
            name: name.into(),
            color: color.into(),
            description: None,
            created_at: stamped.clone(),
            updated_at: stamped.clone(),
        };
        put(world, LABELS, &label.id, &label)?;
        label_ids.push(label.id);
    }
    let entries = [
        (
            "Stop duplicate invitations on retry",
            "Reproduce with a slow response from the email provider. A retry should reuse the original invite.",
            1,
            2,
            0,
            "Support has two reports from admins who clicked resend after a timeout.",
            Some((1, 3, 4)),
        ),
        (
            "Add a release checklist to the deploy runbook",
            "Capture the smoke tests and rollback owner for API and web releases.",
            1,
            3,
            1,
            "Include the status page update in the checklist.",
            Some((0, 2, 6)),
        ),
        (
            "Alert on queue consumer lag",
            "Page when the oldest job waits longer than five minutes for ten consecutive minutes.",
            2,
            2,
            2,
            "The staging dashboard now has a baseline for weekday traffic.",
            Some((2, 5, 3)),
        ),
        (
            "Restore focus after closing workspace settings",
            "Return keyboard focus to the settings trigger when its dialog closes.",
            3,
            3,
            0,
            "Verified the fix using the keyboard-only navigation test.",
            Some((1, 2, 0)),
        ),
        (
            "Collect timings from the initial sync",
            "Break down time spent fetching accounts, memberships, and configuration.",
            0,
            4,
            1,
            "The trace should omit customer identifiers.",
            None,
        ),
        (
            "Fix stale workspace switcher after rename",
            "Refresh the workspace list after a successful rename without requiring a page reload.",
            2,
            3,
            0,
            "I reproduced this with two workspaces and the settings tab still open.",
            Some((1, 3, 7)),
        ),
        (
            "Exercise the database restore runbook",
            "Restore a recent staging backup to an isolated database and record recovery time.",
            1,
            2,
            2,
            "Ops has an isolated staging instance ready for the rehearsal.",
            Some((2, 5, 9)),
        ),
        (
            "Retire the legacy onboarding banner",
            "Remove the old banner once onboarding no longer reads its feature flag.",
            4,
            0,
            1,
            "Closing because the banner is still needed for existing workspaces.",
            None,
        ),
        (
            "Document how to rotate webhook credentials",
            "Explain the overlap period for old and new credentials and where to verify delivery.",
            3,
            3,
            2,
            "The runbook was tested on a staging workspace.",
            Some((0, 2, 1)),
        ),
        (
            "Reduce noise in failed import summaries",
            "Group rows with the same validation failure and show an example for each group.",
            0,
            4,
            1,
            "Use the failed import fixture from the support handoff.",
            None,
        ),
    ];
    for (idx, (title, description, state, priority, label, body, plan)) in
        entries.into_iter().enumerate()
    {
        let (assignee_id, estimate, due_date) = match plan {
            Some((assignee, estimate, days)) => (
                Some(users[assignee].id.clone()),
                Some(estimate),
                chrono::DateTime::from_timestamp(now.saturating_add(days * 86_400), 0)
                    .map(|due| due.date_naive().to_string()),
            ),
            None => (None, None, None),
        };
        let number = idx as i32 + 1;
        let identifier = format!("ENG-{number}");
        let issue = Issue {
            id: id(world),
            url: format!("https://linear.app/twingym/issue/{identifier}"),
            identifier,
            number,
            title: title.into(),
            description: Some(description.into()),
            priority,
            created_at: timestamp(now.saturating_sub((10 - idx) as i64 * 3_600)),
            updated_at: stamped.clone(),
            team_id: team.id.clone(),
            state_id: state_ids[state].clone(),
            label_ids: vec![label_ids[label].clone()],
            project_id: (number != 10).then(|| project.id.clone()),
            cycle_id: (state != 0).then(|| cycle.id.clone()),
            assignee_id,
            estimate,
            due_date,
        };
        put(world, ISSUES, &issue.id, &issue)?;
        let comment = Comment {
            id: id(world),
            issue_id: issue.id,
            body: body.into(),
            created_at: stamped.clone(),
            updated_at: stamped.clone(),
        };
        put(world, COMMENTS, &comment.id, &comment)?;
    }
    Ok(
        json!({"fixture": "engineering_sprint", "teamId": team.id, "cycleId": cycle.id, "projectId": project.id, "issues": entries.len()}),
    )
}
