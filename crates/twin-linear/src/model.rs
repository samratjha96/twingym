use async_graphql::{
    ComplexObject, Context, Error, ErrorExtensions, Result, SimpleObject, connection::Connection,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::sync::Arc;
use twingym_core::{CoreError, World};

use crate::query::{page, page_cost};

pub(crate) const ISSUES: &str = "linear_issues";
pub(crate) const TEAMS: &str = "linear_teams";
pub(crate) const STATES: &str = "linear_workflow_states";
pub(crate) const PROJECTS: &str = "linear_projects";
pub(crate) const CYCLES: &str = "linear_cycles";
pub(crate) const LABELS: &str = "linear_issue_labels";
pub(crate) const COMMENTS: &str = "linear_comments";
pub(crate) const USERS: &str = "linear_users";
pub(crate) const VIEWER_ID: &str = "1e110000-0000-4000-8000-000000000001";

pub(crate) fn world<'a>(ctx: &'a Context<'_>) -> &'a World {
    ctx.data_unchecked::<Arc<World>>()
}

pub(crate) fn gql_error(code: &str, message: impl Into<String>) -> Error {
    Error::new(message).extend_with(|_, ext| ext.set("code", code))
}

pub(crate) fn storage_error(_: CoreError) -> Error {
    gql_error("INTERNAL_SERVER_ERROR", "Linear data could not be accessed")
}

pub(crate) fn get<T: DeserializeOwned>(
    world: &World,
    table: &str,
    id: &str,
) -> Result<Option<T>, CoreError> {
    world
        .get(table, id)?
        .map(serde_json::from_value)
        .transpose()
        .map_err(Into::into)
}

pub(crate) fn list<T: DeserializeOwned>(world: &World, table: &str) -> Result<Vec<T>, CoreError> {
    world
        .list(table)?
        .into_iter()
        .map(|value| serde_json::from_value(value).map_err(Into::into))
        .collect()
}

pub(crate) fn put(
    world: &World,
    table: &str,
    id: &str,
    value: &impl Serialize,
) -> Result<(), CoreError> {
    world.put(table, id, &serde_json::to_value(value)?)
}

pub(crate) fn required<T: DeserializeOwned>(
    world: &World,
    table: &str,
    id: &str,
    name: &str,
) -> Result<T> {
    get(world, table, id)
        .map_err(storage_error)?
        .ok_or_else(|| gql_error("NOT_FOUND", format!("{name} not found")))
}

pub(crate) fn find_team(world: &World, id: &str) -> Result<Team> {
    if let Some(team) = get(world, TEAMS, id).map_err(storage_error)? {
        return Ok(team);
    }
    list::<Team>(world, TEAMS)
        .map_err(storage_error)?
        .into_iter()
        .find(|team| team.key.eq_ignore_ascii_case(id))
        .ok_or_else(|| gql_error("NOT_FOUND", "Team not found"))
}

pub(crate) fn find_issue(world: &World, id: &str) -> Result<Issue> {
    if let Some(issue) = get(world, ISSUES, id).map_err(storage_error)? {
        return Ok(issue);
    }
    list::<Issue>(world, ISSUES)
        .map_err(storage_error)?
        .into_iter()
        .find(|issue| issue.identifier.eq_ignore_ascii_case(id))
        .ok_or_else(|| gql_error("NOT_FOUND", "Issue not found"))
}

pub(crate) fn timestamp(seconds: i64) -> String {
    chrono::DateTime::from_timestamp(seconds, 0)
        .unwrap_or_default()
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

pub(crate) fn id(world: &World) -> String {
    // A stable UUID-shaped namespace, with the World snapshot's sequence as the payload.
    let seq = world.next_seq();
    format!(
        "1e100000-0000-4{:03x}-8{:03x}-{:012x}",
        seq >> 60,
        (seq >> 48) & 0xfff,
        seq & 0xffffffffffff
    )
}

#[derive(Clone, SimpleObject, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct User {
    pub id: String,
    pub name: String,
    pub display_name: String,
    pub email: String,
    pub active: bool,
    pub admin: bool,
    pub created_at: String,
    pub updated_at: String,
}

pub(crate) fn default_viewer(stamped: String) -> User {
    User {
        id: VIEWER_ID.into(),
        name: "Alex Morgan".into(),
        display_name: "alex".into(),
        email: "alex@example.com".into(),
        active: true,
        admin: true,
        created_at: stamped.clone(),
        updated_at: stamped,
    }
}

pub(crate) fn viewer(world: &World) -> Result<User> {
    Ok(get(world, USERS, VIEWER_ID)
        .map_err(storage_error)?
        .unwrap_or_else(|| default_viewer(timestamp(world.now()))))
}

#[derive(Clone, SimpleObject, Serialize, Deserialize)]
#[graphql(complex)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Team {
    pub id: String,
    pub key: String,
    pub name: String,
    pub created_at: String,
    pub updated_at: String,
    #[graphql(skip)]
    pub issue_count: i32,
}

#[ComplexObject]
impl Team {
    #[graphql(complexity = "page_cost(first, last, child_complexity)")]
    async fn states(
        &self,
        ctx: &Context<'_>,
        first: Option<i32>,
        after: Option<String>,
        last: Option<i32>,
        before: Option<String>,
    ) -> Result<Connection<String, WorkflowState>> {
        let items = list::<WorkflowState>(world(ctx), STATES).map_err(storage_error)?;
        page(
            items.into_iter().filter(|node| node.team_id == self.id),
            |node| node.id.clone(),
            first,
            after,
            last,
            before,
        )
    }

    #[graphql(complexity = "page_cost(first, last, child_complexity)")]
    async fn cycles(
        &self,
        ctx: &Context<'_>,
        first: Option<i32>,
        after: Option<String>,
        last: Option<i32>,
        before: Option<String>,
    ) -> Result<Connection<String, Cycle>> {
        let items = list::<Cycle>(world(ctx), CYCLES).map_err(storage_error)?;
        page(
            items.into_iter().filter(|node| node.team_id == self.id),
            |node| node.id.clone(),
            first,
            after,
            last,
            before,
        )
    }

    async fn active_cycle(&self, ctx: &Context<'_>) -> Result<Option<Cycle>> {
        let world = world(ctx);
        Ok(list::<Cycle>(world, CYCLES)
            .map_err(storage_error)?
            .into_iter()
            .find(|cycle| cycle.team_id == self.id && cycle.active_at(world.now())))
    }
}

#[derive(Clone, SimpleObject, Serialize, Deserialize)]
#[graphql(complex)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WorkflowState {
    pub id: String,
    #[graphql(skip)]
    pub team_id: String,
    pub name: String,
    #[graphql(name = "type")]
    pub r#type: String,
    pub color: String,
    pub position: f64,
    pub created_at: String,
    pub updated_at: String,
}

#[ComplexObject]
impl WorkflowState {
    async fn team(&self, ctx: &Context<'_>) -> Result<Team> {
        required(world(ctx), TEAMS, &self.team_id, "Team")
    }
}

#[derive(Clone, SimpleObject, Serialize, Deserialize)]
#[graphql(complex)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Cycle {
    pub id: String,
    #[graphql(skip)]
    pub team_id: String,
    pub number: i32,
    pub name: Option<String>,
    pub description: Option<String>,
    pub starts_at: String,
    pub ends_at: String,
    pub created_at: String,
    pub updated_at: String,
}

impl Cycle {
    pub(crate) fn active_at(&self, time: i64) -> bool {
        let now = timestamp(time);
        self.starts_at <= now && now < self.ends_at
    }
}

#[ComplexObject]
impl Cycle {
    async fn is_active(&self, ctx: &Context<'_>) -> bool {
        self.active_at(world(ctx).now())
    }

    async fn team(&self, ctx: &Context<'_>) -> Result<Team> {
        required(world(ctx), TEAMS, &self.team_id, "Team")
    }
}

#[derive(Clone, SimpleObject, Serialize, Deserialize)]
#[graphql(complex)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Project {
    pub id: String,
    pub name: String,
    pub description: String,
    pub state: String,
    pub color: String,
    pub slug_id: String,
    pub url: String,
    pub created_at: String,
    pub updated_at: String,
    #[graphql(skip)]
    pub team_ids: Vec<String>,
}

#[ComplexObject]
impl Project {
    #[graphql(complexity = "page_cost(first, last, child_complexity)")]
    async fn teams(
        &self,
        ctx: &Context<'_>,
        first: Option<i32>,
        after: Option<String>,
        last: Option<i32>,
        before: Option<String>,
    ) -> Result<Connection<String, Team>> {
        let teams = self
            .team_ids
            .iter()
            .map(|id| required::<Team>(world(ctx), TEAMS, id, "Team"))
            .collect::<Result<Vec<_>>>()?;
        page(teams, |node| node.id.clone(), first, after, last, before)
    }
}

#[derive(Clone, SimpleObject, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct IssueLabel {
    pub id: String,
    pub name: String,
    pub color: String,
    pub description: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    #[graphql(skip)]
    pub team_id: Option<String>,
}

#[derive(Clone, SimpleObject, Serialize, Deserialize)]
#[graphql(complex)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Comment {
    pub id: String,
    pub body: String,
    pub created_at: String,
    pub updated_at: String,
    #[graphql(skip)]
    pub issue_id: String,
}

#[ComplexObject]
impl Comment {
    async fn issue(&self, ctx: &Context<'_>) -> Result<Issue> {
        required(world(ctx), ISSUES, &self.issue_id, "Issue")
    }

    async fn user(&self, ctx: &Context<'_>) -> Result<User> {
        viewer(world(ctx))
    }
}

#[derive(Clone, SimpleObject, Serialize, Deserialize)]
#[graphql(complex)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Issue {
    pub id: String,
    pub identifier: String,
    pub number: i32,
    pub title: String,
    pub description: Option<String>,
    pub priority: i32,
    pub estimate: Option<i32>,
    pub due_date: Option<String>,
    pub url: String,
    pub created_at: String,
    pub updated_at: String,
    #[graphql(skip)]
    pub team_id: String,
    #[graphql(skip)]
    pub state_id: String,
    #[graphql(skip)]
    pub label_ids: Vec<String>,
    #[graphql(skip)]
    pub project_id: Option<String>,
    #[graphql(skip)]
    pub cycle_id: Option<String>,
    #[graphql(skip)]
    pub assignee_id: Option<String>,
}

#[ComplexObject]
impl Issue {
    async fn team(&self, ctx: &Context<'_>) -> Result<Team> {
        required(world(ctx), TEAMS, &self.team_id, "Team")
    }

    async fn state(&self, ctx: &Context<'_>) -> Result<WorkflowState> {
        required(world(ctx), STATES, &self.state_id, "Workflow state")
    }

    async fn assignee(&self, ctx: &Context<'_>) -> Result<Option<User>> {
        self.assignee_id
            .as_ref()
            .map(|id| required(world(ctx), USERS, id, "Assignee"))
            .transpose()
    }

    async fn cycle(&self, ctx: &Context<'_>) -> Result<Option<Cycle>> {
        self.cycle_id
            .as_ref()
            .map(|id| required(world(ctx), CYCLES, id, "Cycle"))
            .transpose()
    }

    async fn project(&self, ctx: &Context<'_>) -> Result<Option<Project>> {
        self.project_id
            .as_ref()
            .map(|id| required(world(ctx), PROJECTS, id, "Project"))
            .transpose()
    }

    #[graphql(complexity = "page_cost(first, last, child_complexity)")]
    async fn labels(
        &self,
        ctx: &Context<'_>,
        first: Option<i32>,
        after: Option<String>,
        last: Option<i32>,
        before: Option<String>,
    ) -> Result<Connection<String, IssueLabel>> {
        let labels = self
            .label_ids
            .iter()
            .map(|id| required::<IssueLabel>(world(ctx), LABELS, id, "Issue label"))
            .collect::<Result<Vec<_>>>()?;
        page(labels, |node| node.id.clone(), first, after, last, before)
    }

    #[graphql(complexity = "page_cost(first, last, child_complexity)")]
    async fn comments(
        &self,
        ctx: &Context<'_>,
        first: Option<i32>,
        after: Option<String>,
        last: Option<i32>,
        before: Option<String>,
    ) -> Result<Connection<String, Comment>> {
        let items = list::<Comment>(world(ctx), COMMENTS).map_err(storage_error)?;
        page(
            items.into_iter().filter(|node| node.issue_id == self.id),
            |node| node.id.clone(),
            first,
            after,
            last,
            before,
        )
    }

    async fn creator(&self, ctx: &Context<'_>) -> Result<User> {
        viewer(world(ctx))
    }

    async fn priority_label(&self) -> &'static str {
        match self.priority {
            1 => "Urgent",
            2 => "High",
            3 => "Medium",
            4 => "Low",
            _ => "No priority",
        }
    }
}
