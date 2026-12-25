use async_graphql::{Context, InputObject, MaybeUndefined, Object, Result, SimpleObject};
use std::collections::HashSet;
use twingym_core::World;

use crate::model::*;

pub(crate) const POST_COMMIT_ERROR: &str = "BAD_GATEWAY";
pub(crate) const BAD_GATEWAY_MESSAGE: &str = "Bad Gateway";

fn committed<T>(world: &World, operation: &str, payload: T) -> Result<T> {
    if world.should_fail_after_commit("linear", operation) {
        Err(gql_error(POST_COMMIT_ERROR, BAD_GATEWAY_MESSAGE))
    } else {
        Ok(payload)
    }
}

fn bad_input(message: &str) -> async_graphql::Error {
    gql_error("BAD_USER_INPUT", message)
}

fn nonempty(value: &str, field: &str) -> Result<()> {
    if value.trim().is_empty() {
        return Err(bad_input(&format!("{field} cannot be empty")));
    }
    Ok(())
}

fn validate_issue(world: &World, issue: &Issue) -> Result<()> {
    nonempty(&issue.title, "Title")?;
    if !(0..=4).contains(&issue.priority) {
        return Err(bad_input("Priority must be between 0 and 4"));
    }
    let state: WorkflowState = required(world, STATES, &issue.state_id, "Workflow state")?;
    if state.team_id != issue.team_id {
        return Err(bad_input("Workflow state belongs to another team"));
    }
    if let Some(id) = &issue.cycle_id {
        let cycle: Cycle = required(world, CYCLES, id, "Cycle")?;
        if cycle.team_id != issue.team_id {
            return Err(bad_input("Cycle belongs to another team"));
        }
    }
    if let Some(id) = &issue.project_id {
        let project: Project = required(world, PROJECTS, id, "Project")?;
        if !project.team_ids.contains(&issue.team_id) {
            return Err(bad_input("Project does not include the issue's team"));
        }
    }
    for id in &issue.label_ids {
        let label: IssueLabel = required(world, LABELS, id, "Issue label")?;
        if label
            .team_id
            .as_ref()
            .is_some_and(|team| team != &issue.team_id)
        {
            return Err(bad_input("Issue label belongs to another team"));
        }
    }
    Ok(())
}

fn unique(values: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    values
        .into_iter()
        .filter(|id| seen.insert(id.clone()))
        .collect()
}

#[derive(InputObject)]
struct IssueCreateInput {
    team_id: String,
    title: String,
    description: Option<String>,
    state_id: Option<String>,
    priority: Option<i32>,
    label_ids: Option<Vec<String>>,
    project_id: Option<String>,
    cycle_id: Option<String>,
}

#[derive(InputObject)]
struct IssueUpdateInput {
    title: Option<String>,
    description: MaybeUndefined<String>,
    state_id: Option<String>,
    priority: Option<i32>,
    label_ids: Option<Vec<String>>,
    project_id: MaybeUndefined<String>,
    cycle_id: MaybeUndefined<String>,
}

#[derive(InputObject)]
struct CommentCreateInput {
    issue_id: String,
    body: String,
}

#[derive(InputObject)]
struct ProjectCreateInput {
    team_ids: Vec<String>,
    name: String,
    description: Option<String>,
    state: Option<String>,
    color: Option<String>,
}

#[derive(SimpleObject)]
struct IssuePayload {
    success: bool,
    issue: Issue,
}

#[derive(SimpleObject)]
struct DeletePayload {
    success: bool,
    entity_id: String,
}

#[derive(SimpleObject)]
struct CommentPayload {
    success: bool,
    comment: Comment,
}

#[derive(SimpleObject)]
struct ProjectPayload {
    success: bool,
    project: Project,
}

pub(crate) struct Mutation;

#[Object]
impl Mutation {
    async fn issue_create(
        &self,
        ctx: &Context<'_>,
        input: IssueCreateInput,
    ) -> Result<IssuePayload> {
        let world = world(ctx);
        let mut team = find_team(world, &input.team_id)?;
        let state_id = match input.state_id {
            Some(id) => id,
            None => list::<WorkflowState>(world, STATES)
                .map_err(storage_error)?
                .into_iter()
                .filter(|state| state.team_id == team.id)
                .min_by(|a, b| {
                    (a.r#type != "backlog")
                        .cmp(&(b.r#type != "backlog"))
                        .then_with(|| a.position.total_cmp(&b.position))
                })
                .map(|state| state.id)
                .ok_or_else(|| bad_input("The team has no workflow states"))?,
        };
        let number = team
            .issue_count
            .checked_add(1)
            .ok_or_else(|| bad_input("Team issue number limit reached"))?;
        let identifier = format!("{}-{number}", team.key);
        let now = timestamp(world.now());
        let mut issue = Issue {
            id: String::new(),
            url: format!("https://linear.app/twingym/issue/{identifier}"),
            identifier,
            number,
            title: input.title,
            description: input.description,
            priority: input.priority.unwrap_or(0),
            created_at: now.clone(),
            updated_at: now,
            team_id: team.id.clone(),
            state_id,
            label_ids: unique(input.label_ids.unwrap_or_default()),
            project_id: input.project_id,
            cycle_id: input.cycle_id,
        };
        validate_issue(world, &issue)?;
        issue.id = id(world);
        team.issue_count = number;
        put(world, TEAMS, &team.id, &team).map_err(storage_error)?;
        save_issue(world, "issueCreate", issue)
    }

    async fn issue_update(
        &self,
        ctx: &Context<'_>,
        id: String,
        input: IssueUpdateInput,
    ) -> Result<IssuePayload> {
        let world = world(ctx);
        let mut issue = find_issue(world, &id)?;
        if let Some(title) = input.title {
            issue.title = title;
        }
        if let Some(description) = Option::from(input.description) {
            issue.description = description;
        }
        if let Some(state_id) = input.state_id {
            issue.state_id = state_id;
        }
        if let Some(priority) = input.priority {
            issue.priority = priority;
        }
        if let Some(labels) = input.label_ids {
            issue.label_ids = unique(labels);
        }
        if let Some(project_id) = Option::from(input.project_id) {
            issue.project_id = project_id;
        }
        if let Some(cycle_id) = Option::from(input.cycle_id) {
            issue.cycle_id = cycle_id;
        }
        validate_issue(world, &issue)?;
        issue.updated_at = timestamp(world.now());
        save_issue(world, "issueUpdate", issue)
    }

    async fn issue_delete(&self, ctx: &Context<'_>, id: String) -> Result<DeletePayload> {
        let world = world(ctx);
        let issue = find_issue(world, &id)?;
        for comment in list::<Comment>(world, COMMENTS).map_err(storage_error)? {
            if comment.issue_id == issue.id {
                world.delete(COMMENTS, &comment.id).map_err(storage_error)?;
            }
        }
        world.delete(ISSUES, &issue.id).map_err(storage_error)?;
        committed(
            world,
            "issueDelete",
            DeletePayload {
                success: true,
                entity_id: issue.id,
            },
        )
    }

    async fn comment_create(
        &self,
        ctx: &Context<'_>,
        input: CommentCreateInput,
    ) -> Result<CommentPayload> {
        let world = world(ctx);
        let issue = find_issue(world, &input.issue_id)?;
        nonempty(&input.body, "Comment body")?;
        let now = timestamp(world.now());
        let comment = Comment {
            id: id(world),
            body: input.body,
            issue_id: issue.id,
            created_at: now.clone(),
            updated_at: now,
        };
        put(world, COMMENTS, &comment.id, &comment).map_err(storage_error)?;
        committed(
            world,
            "commentCreate",
            CommentPayload {
                success: true,
                comment,
            },
        )
    }

    async fn issue_add_label(
        &self,
        ctx: &Context<'_>,
        id: String,
        label_id: String,
    ) -> Result<IssuePayload> {
        let world = world(ctx);
        let mut issue = find_issue(world, &id)?;
        if !issue.label_ids.contains(&label_id) {
            issue.label_ids.push(label_id);
        }
        validate_issue(world, &issue)?;
        issue.updated_at = timestamp(world.now());
        save_issue(world, "issueAddLabel", issue)
    }

    async fn issue_remove_label(
        &self,
        ctx: &Context<'_>,
        id: String,
        label_id: String,
    ) -> Result<IssuePayload> {
        let world = world(ctx);
        let mut issue = find_issue(world, &id)?;
        let _: IssueLabel = required(world, LABELS, &label_id, "Issue label")?;
        issue.label_ids.retain(|id| id != &label_id);
        issue.updated_at = timestamp(world.now());
        save_issue(world, "issueRemoveLabel", issue)
    }

    async fn project_create(
        &self,
        ctx: &Context<'_>,
        input: ProjectCreateInput,
    ) -> Result<ProjectPayload> {
        let world = world(ctx);
        nonempty(&input.name, "Project name")?;
        if input.team_ids.is_empty() {
            return Err(bad_input("A project must belong to at least one team"));
        }
        let team_ids = input
            .team_ids
            .iter()
            .map(|id| find_team(world, id).map(|team| team.id))
            .collect::<Result<Vec<_>>>()?;
        let id = id(world);
        let slug_id = id.replace('-', "")[22..].to_owned();
        let now = timestamp(world.now());
        let project = Project {
            url: format!("https://linear.app/twingym/project/{slug_id}"),
            id,
            slug_id,
            name: input.name,
            description: input.description.unwrap_or_default(),
            state: input.state.unwrap_or_else(|| "planned".into()),
            color: input.color.unwrap_or_else(|| "#bec2c8".into()),
            created_at: now.clone(),
            updated_at: now,
            team_ids: unique(team_ids),
        };
        put(world, PROJECTS, &project.id, &project).map_err(storage_error)?;
        committed(
            world,
            "projectCreate",
            ProjectPayload {
                success: true,
                project,
            },
        )
    }
}

fn save_issue(world: &World, operation: &str, issue: Issue) -> Result<IssuePayload> {
    put(world, ISSUES, &issue.id, &issue).map_err(storage_error)?;
    committed(
        world,
        operation,
        IssuePayload {
            success: true,
            issue,
        },
    )
}
