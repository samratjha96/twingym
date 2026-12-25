use async_graphql::{
    Context, Enum, InputObject, Object, OutputType, Result,
    connection::{Connection, Edge},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use std::collections::HashMap;

use crate::model::*;

const DEFAULT_PAGE_SIZE: i32 = 50;
const MAX_PAGE_SIZE: i32 = 250;

pub(crate) fn page_cost(first: Option<i32>, last: Option<i32>, child_complexity: usize) -> usize {
    let size = match (first, last) {
        (Some(first), Some(last)) => first.min(last),
        (Some(size), None) | (None, Some(size)) => size,
        (None, None) => DEFAULT_PAGE_SIZE,
    };
    // An empty page still visits the resolver and reads the connection metadata.
    1 + size.clamp(1, MAX_PAGE_SIZE) as usize * child_complexity
}

pub(crate) fn page<T: OutputType>(
    items: impl IntoIterator<Item = T>,
    key: impl Fn(&T) -> String,
    first: Option<i32>,
    after: Option<String>,
    last: Option<i32>,
    before: Option<String>,
) -> Result<Connection<String, T>> {
    if first.is_some_and(|n| !(0..=MAX_PAGE_SIZE).contains(&n))
        || last.is_some_and(|n| !(0..=MAX_PAGE_SIZE).contains(&n))
    {
        return Err(gql_error(
            "BAD_USER_INPUT",
            "first and last must be between 0 and 250",
        ));
    }
    let decode = |cursor: String| {
        cursor
            .strip_prefix("lin:")
            .and_then(|token| URL_SAFE_NO_PAD.decode(token).ok())
            .and_then(|value| String::from_utf8(value).ok())
            .filter(|value| !value.is_empty())
            .ok_or_else(|| gql_error("BAD_USER_INPUT", "Invalid pagination cursor"))
    };
    let after = after.map(decode).transpose()?;
    let before = before.map(decode).transpose()?;
    let mut items: Vec<_> = items.into_iter().map(|item| (key(&item), item)).collect();
    items.sort_unstable_by(|a, b| b.0.cmp(&a.0));
    let start = after.map_or(0, |cursor| items.partition_point(|(key, _)| key >= &cursor));
    let end = before
        .map_or(items.len(), |cursor| {
            items.partition_point(|(key, _)| key > &cursor)
        })
        .max(start);
    let limit = first.or_else(|| last.is_none().then_some(DEFAULT_PAGE_SIZE));
    let stop = limit.map_or(end, |size| end.min(start + size as usize));
    let begin = last.map_or(start, |size| start.max(stop.saturating_sub(size as usize)));
    let mut connection = Connection::new(begin > 0, stop < items.len());
    connection.edges.extend(
        items
            .into_iter()
            .skip(begin)
            .take(stop - begin)
            .map(|(key, node)| Edge::new(format!("lin:{}", URL_SAFE_NO_PAD.encode(key)), node)),
    );
    Ok(connection)
}

#[derive(Clone, Copy, Default, Enum, Eq, PartialEq)]
pub(crate) enum PaginationOrderBy {
    #[default]
    #[graphql(name = "createdAt")]
    CreatedAt,
    #[graphql(name = "updatedAt")]
    UpdatedAt,
}

impl PaginationOrderBy {
    pub(crate) fn key(self, id: &str, created_at: &str, updated_at: &str) -> String {
        let date = match self {
            Self::CreatedAt => created_at,
            Self::UpdatedAt => updated_at,
        };
        format!("{date}/{id}")
    }
}

#[derive(InputObject)]
struct StringComparator {
    eq: Option<String>,
    neq: Option<String>,
    r#in: Option<Vec<String>>,
    nin: Option<Vec<String>>,
    eq_ignore_case: Option<String>,
    contains: Option<String>,
    contains_ignore_case: Option<String>,
}

impl StringComparator {
    fn matches(&self, value: &str) -> bool {
        self.eq.as_deref().is_none_or(|s| s == value)
            && self.neq.as_deref().is_none_or(|s| s != value)
            && self
                .r#in
                .as_ref()
                .is_none_or(|terms| terms.iter().any(|s| s == value))
            && self
                .nin
                .as_ref()
                .is_none_or(|terms| terms.iter().all(|s| s != value))
            && self
                .eq_ignore_case
                .as_deref()
                .is_none_or(|s| s.eq_ignore_ascii_case(value))
            && self.contains.as_deref().is_none_or(|s| value.contains(s))
            && self
                .contains_ignore_case
                .as_deref()
                .is_none_or(|s| value.to_lowercase().contains(&s.to_lowercase()))
    }
}

#[derive(InputObject)]
struct NumberComparator {
    eq: Option<f64>,
    neq: Option<f64>,
    r#in: Option<Vec<f64>>,
    nin: Option<Vec<f64>>,
    gt: Option<f64>,
    gte: Option<f64>,
    lt: Option<f64>,
    lte: Option<f64>,
}

impl NumberComparator {
    fn matches(&self, value: f64) -> bool {
        self.eq.is_none_or(|n| n == value)
            && self.neq.is_none_or(|n| n != value)
            && self.r#in.as_ref().is_none_or(|ns| ns.contains(&value))
            && self.nin.as_ref().is_none_or(|ns| !ns.contains(&value))
            && self.gt.is_none_or(|n| value > n)
            && self.gte.is_none_or(|n| value >= n)
            && self.lt.is_none_or(|n| value < n)
            && self.lte.is_none_or(|n| value <= n)
    }
}

fn matches(filter: &Option<StringComparator>, value: &str) -> bool {
    filter.as_ref().is_none_or(|filter| filter.matches(value))
}

#[derive(InputObject)]
struct TeamFilter {
    id: Option<StringComparator>,
    key: Option<StringComparator>,
    name: Option<StringComparator>,
}

impl TeamFilter {
    fn matches(&self, team: &Team) -> bool {
        matches(&self.id, &team.id)
            && matches(&self.key, &team.key)
            && matches(&self.name, &team.name)
    }
}

#[derive(InputObject)]
struct WorkflowStateFilter {
    id: Option<StringComparator>,
    name: Option<StringComparator>,
    r#type: Option<StringComparator>,
    team: Option<TeamFilter>,
}

impl WorkflowStateFilter {
    fn matches(&self, state: &WorkflowState, teams: &HashMap<String, Team>) -> bool {
        matches(&self.id, &state.id)
            && matches(&self.name, &state.name)
            && matches(&self.r#type, &state.r#type)
            && self.team.as_ref().is_none_or(|filter| {
                teams
                    .get(&state.team_id)
                    .is_some_and(|team| filter.matches(team))
            })
    }
}

#[derive(InputObject)]
struct IssueLabelFilter {
    id: Option<StringComparator>,
    name: Option<StringComparator>,
}

impl IssueLabelFilter {
    fn matches(&self, label: &IssueLabel) -> bool {
        matches(&self.id, &label.id) && matches(&self.name, &label.name)
    }
}

#[derive(InputObject)]
struct IssueLabelCollectionFilter {
    id: Option<StringComparator>,
    name: Option<StringComparator>,
    some: Option<IssueLabelFilter>,
    every: Option<IssueLabelFilter>,
}

fn matches_optional(filter: &Option<StringComparator>, value: Option<&str>) -> bool {
    filter
        .as_ref()
        .is_none_or(|filter| value.is_some_and(|value| filter.matches(value)))
}

#[derive(InputObject)]
struct NullableCycleFilter {
    id: Option<StringComparator>,
    name: Option<StringComparator>,
    number: Option<NumberComparator>,
    null: Option<bool>,
}

impl NullableCycleFilter {
    fn matches(&self, cycle: Option<&Cycle>) -> bool {
        self.null.is_none_or(|null| null == cycle.is_none())
            && matches_optional(&self.id, cycle.map(|cycle| cycle.id.as_str()))
            && matches_optional(&self.name, cycle.and_then(|cycle| cycle.name.as_deref()))
            && self
                .number
                .as_ref()
                .is_none_or(|filter| cycle.is_some_and(|cycle| filter.matches(cycle.number.into())))
    }
}

#[derive(InputObject)]
struct NullableProjectFilter {
    id: Option<StringComparator>,
    name: Option<StringComparator>,
    null: Option<bool>,
}

impl NullableProjectFilter {
    fn matches(&self, project: Option<&Project>) -> bool {
        self.null.is_none_or(|null| null == project.is_none())
            && matches_optional(&self.id, project.map(|project| project.id.as_str()))
            && matches_optional(&self.name, project.map(|project| project.name.as_str()))
    }
}

#[derive(InputObject)]
struct NullableUserFilter {
    id: Option<StringComparator>,
    name: Option<StringComparator>,
    email: Option<StringComparator>,
    null: Option<bool>,
}

impl NullableUserFilter {
    fn matches(&self, user: Option<&User>) -> bool {
        self.null.is_none_or(|null| null == user.is_none())
            && matches_optional(&self.id, user.map(|user| user.id.as_str()))
            && matches_optional(&self.name, user.map(|user| user.name.as_str()))
            && matches_optional(&self.email, user.map(|user| user.email.as_str()))
    }
}

#[derive(InputObject)]
pub(crate) struct IssueFilter {
    id: Option<StringComparator>,
    identifier: Option<StringComparator>,
    title: Option<StringComparator>,
    team: Option<TeamFilter>,
    state: Option<WorkflowStateFilter>,
    priority: Option<NumberComparator>,
    labels: Option<IssueLabelCollectionFilter>,
    cycle: Option<NullableCycleFilter>,
    project: Option<NullableProjectFilter>,
    assignee: Option<NullableUserFilter>,
    and: Option<Vec<IssueFilter>>,
    or: Option<Vec<IssueFilter>>,
}

#[derive(Default)]
struct FilterData {
    teams: HashMap<String, Team>,
    states: HashMap<String, WorkflowState>,
    labels: HashMap<String, IssueLabel>,
    cycles: HashMap<String, Cycle>,
    projects: HashMap<String, Project>,
    users: HashMap<String, User>,
}

impl IssueFilter {
    fn matches(&self, issue: &Issue, data: &FilterData) -> bool {
        matches(&self.id, &issue.id)
            && matches(&self.identifier, &issue.identifier)
            && matches(&self.title, &issue.title)
            && self.team.as_ref().is_none_or(|filter| {
                data.teams
                    .get(&issue.team_id)
                    .is_some_and(|team| filter.matches(team))
            })
            && self.state.as_ref().is_none_or(|filter| {
                data.states
                    .get(&issue.state_id)
                    .is_some_and(|state| filter.matches(state, &data.teams))
            })
            && self
                .priority
                .as_ref()
                .is_none_or(|filter| filter.matches(issue.priority.into()))
            && self.labels.as_ref().is_none_or(|filter| {
                let mut labels = issue.label_ids.iter().filter_map(|id| data.labels.get(id));
                (filter.id.is_none() && filter.name.is_none()
                    || labels.clone().any(|label| {
                        matches(&filter.id, &label.id) && matches(&filter.name, &label.name)
                    }))
                    && filter
                        .some
                        .as_ref()
                        .is_none_or(|sub| labels.clone().any(|label| sub.matches(label)))
                    && filter
                        .every
                        .as_ref()
                        .is_none_or(|sub| labels.all(|label| sub.matches(label)))
            })
            && self.cycle.as_ref().is_none_or(|filter| {
                filter.matches(issue.cycle_id.as_ref().and_then(|id| data.cycles.get(id)))
            })
            && self.project.as_ref().is_none_or(|filter| {
                filter.matches(
                    issue
                        .project_id
                        .as_ref()
                        .and_then(|id| data.projects.get(id)),
                )
            })
            && self.assignee.as_ref().is_none_or(|filter| {
                filter.matches(issue.assignee_id.as_ref().and_then(|id| data.users.get(id)))
            })
            && self
                .and
                .as_ref()
                .is_none_or(|filters| filters.iter().all(|filter| filter.matches(issue, data)))
            && self
                .or
                .as_ref()
                .is_none_or(|filters| filters.iter().any(|filter| filter.matches(issue, data)))
    }
}

fn by_id<T: serde::de::DeserializeOwned>(
    world: &twingym_core::World,
    table: &str,
    key: impl Fn(&T) -> &String,
) -> Result<HashMap<String, T>> {
    Ok(list::<T>(world, table)
        .map_err(storage_error)?
        .into_iter()
        .map(|node| (key(&node).clone(), node))
        .collect())
}

pub(crate) struct Query;

#[allow(clippy::too_many_arguments)]
#[Object]
impl Query {
    async fn viewer(&self, ctx: &Context<'_>) -> Result<User> {
        viewer(world(ctx))
    }

    #[graphql(complexity = "page_cost(first, last, child_complexity)")]
    async fn users(
        &self,
        ctx: &Context<'_>,
        first: Option<i32>,
        after: Option<String>,
        last: Option<i32>,
        before: Option<String>,
        order_by: Option<PaginationOrderBy>,
    ) -> Result<Connection<String, User>> {
        let order = order_by.unwrap_or_default();
        page(
            list::<User>(world(ctx), USERS).map_err(storage_error)?,
            |node| order.key(&node.id, &node.created_at, &node.updated_at),
            first,
            after,
            last,
            before,
        )
    }

    async fn team(&self, ctx: &Context<'_>, id: String) -> Result<Team> {
        find_team(world(ctx), &id)
    }

    #[graphql(complexity = "page_cost(first, last, child_complexity)")]
    async fn teams(
        &self,
        ctx: &Context<'_>,
        first: Option<i32>,
        after: Option<String>,
        last: Option<i32>,
        before: Option<String>,
        order_by: Option<PaginationOrderBy>,
        filter: Option<TeamFilter>,
    ) -> Result<Connection<String, Team>> {
        let items = list::<Team>(world(ctx), TEAMS).map_err(storage_error)?;
        let order = order_by.unwrap_or_default();
        page(
            items
                .into_iter()
                .filter(|node| filter.as_ref().is_none_or(|filter| filter.matches(node))),
            |node| order.key(&node.id, &node.created_at, &node.updated_at),
            first,
            after,
            last,
            before,
        )
    }

    #[graphql(complexity = "page_cost(first, last, child_complexity)")]
    async fn workflow_states(
        &self,
        ctx: &Context<'_>,
        first: Option<i32>,
        after: Option<String>,
        last: Option<i32>,
        before: Option<String>,
        order_by: Option<PaginationOrderBy>,
        filter: Option<WorkflowStateFilter>,
    ) -> Result<Connection<String, WorkflowState>> {
        let world = world(ctx);
        let teams = if filter.as_ref().is_some_and(|filter| filter.team.is_some()) {
            by_id(world, TEAMS, |node: &Team| &node.id)?
        } else {
            HashMap::new()
        };
        let items = list::<WorkflowState>(world, STATES).map_err(storage_error)?;
        let order = order_by.unwrap_or_default();
        page(
            items.into_iter().filter(|node| {
                filter
                    .as_ref()
                    .is_none_or(|filter| filter.matches(node, &teams))
            }),
            |node| order.key(&node.id, &node.created_at, &node.updated_at),
            first,
            after,
            last,
            before,
        )
    }

    #[graphql(complexity = "page_cost(first, last, child_complexity)")]
    async fn projects(
        &self,
        ctx: &Context<'_>,
        first: Option<i32>,
        after: Option<String>,
        last: Option<i32>,
        before: Option<String>,
        order_by: Option<PaginationOrderBy>,
    ) -> Result<Connection<String, Project>> {
        let order = order_by.unwrap_or_default();
        page(
            list::<Project>(world(ctx), PROJECTS).map_err(storage_error)?,
            |node| order.key(&node.id, &node.created_at, &node.updated_at),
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
        order_by: Option<PaginationOrderBy>,
    ) -> Result<Connection<String, Cycle>> {
        let order = order_by.unwrap_or_default();
        page(
            list::<Cycle>(world(ctx), CYCLES).map_err(storage_error)?,
            |node| order.key(&node.id, &node.created_at, &node.updated_at),
            first,
            after,
            last,
            before,
        )
    }

    #[graphql(complexity = "page_cost(first, last, child_complexity)")]
    async fn issue_labels(
        &self,
        ctx: &Context<'_>,
        first: Option<i32>,
        after: Option<String>,
        last: Option<i32>,
        before: Option<String>,
        order_by: Option<PaginationOrderBy>,
        filter: Option<IssueLabelFilter>,
    ) -> Result<Connection<String, IssueLabel>> {
        let items = list::<IssueLabel>(world(ctx), LABELS).map_err(storage_error)?;
        let order = order_by.unwrap_or_default();
        page(
            items
                .into_iter()
                .filter(|node| filter.as_ref().is_none_or(|filter| filter.matches(node))),
            |node| order.key(&node.id, &node.created_at, &node.updated_at),
            first,
            after,
            last,
            before,
        )
    }

    async fn issue(&self, ctx: &Context<'_>, id: String) -> Result<Issue> {
        find_issue(world(ctx), &id)
    }

    #[graphql(complexity = "page_cost(first, last, child_complexity)")]
    async fn issues(
        &self,
        ctx: &Context<'_>,
        first: Option<i32>,
        after: Option<String>,
        last: Option<i32>,
        before: Option<String>,
        order_by: Option<PaginationOrderBy>,
        filter: Option<IssueFilter>,
    ) -> Result<Connection<String, Issue>> {
        let world = world(ctx);
        let data = if filter.is_some() {
            FilterData {
                teams: by_id(world, TEAMS, |node: &Team| &node.id)?,
                states: by_id(world, STATES, |node: &WorkflowState| &node.id)?,
                labels: by_id(world, LABELS, |node: &IssueLabel| &node.id)?,
                cycles: by_id(world, CYCLES, |node: &Cycle| &node.id)?,
                projects: by_id(world, PROJECTS, |node: &Project| &node.id)?,
                users: by_id(world, USERS, |node: &User| &node.id)?,
            }
        } else {
            FilterData::default()
        };
        let order = order_by.unwrap_or_default();
        let items = list::<Issue>(world, ISSUES).map_err(storage_error)?;
        page(
            items.into_iter().filter(|node| {
                filter
                    .as_ref()
                    .is_none_or(|filter| filter.matches(node, &data))
            }),
            |node| order.key(&node.id, &node.created_at, &node.updated_at),
            first,
            after,
            last,
            before,
        )
    }
}
