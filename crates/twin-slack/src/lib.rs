mod api;
mod conversations;
mod files;
mod fixture;
mod messages;

use axum::Router;
use serde_json::{Value, json};
use std::sync::Arc;
use twingym_core::{CoreError, InvariantSpec, ResourceSpec, Twin, World};

const SERVICE: &str = "slack";
const TEAM_ID: &str = "T_TWINGYM";
const BOT_USER: &str = "U_TWINGYM_BOT";
const BOT_ID: &str = "B_TWINGYM_BOT";
const USERS: &str = "slack_users";
const CHANNELS: &str = "slack_channels";
const MESSAGES: &str = "slack_messages";
const REACTIONS: &str = "slack_reactions";
const FILES: &str = "slack_files";
const VIEWS: &str = "slack_views";
const CHAOS_OPERATIONS: &[&str] = &[
    "POST /api/chat.postMessage",
    "POST /api/conversations.create",
    "POST /api/reactions.add",
];

pub struct SlackTwin;

impl Twin for SlackTwin {
    fn name(&self) -> &'static str {
        SERVICE
    }

    fn label(&self) -> &'static str {
        "Slack Web API"
    }

    fn mount(&self) -> &'static str {
        "/slack"
    }

    fn hosts(&self) -> &'static [&'static str] {
        &["slack.com", "api.slack.com"]
    }

    fn resources(&self) -> Vec<ResourceSpec> {
        [
            (USERS, "U", "Users"),
            (CHANNELS, "C", "Channels"),
            (MESSAGES, "M", "Messages"),
            (REACTIONS, "R", "Reactions"),
            (FILES, "F", "Files"),
            (VIEWS, "V", "Views"),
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
                name: "message_channel_exists".into(),
                description: "Every Slack message references an existing channel".into(),
                sql: "SELECT m.id, m.data->>'channel' AS channel FROM slack_messages m
                      WHERE NOT EXISTS (
                        SELECT 1 FROM slack_channels c WHERE c.id = m.data->>'channel'
                      )"
                .into(),
            },
            InvariantSpec {
                name: "thread_parent_exists".into(),
                description: "Every Slack reply references a parent in the same channel".into(),
                sql: "SELECT m.id, m.data->>'channel' AS channel, m.data->>'thread_ts' AS thread_ts
                      FROM slack_messages m
                      WHERE m.data->>'thread_ts' IS NOT NULL
                        AND (m.data->>'thread_ts') IS NOT (m.data->>'ts')
                        AND NOT EXISTS (
                          SELECT 1 FROM slack_messages p
                          WHERE (p.data->>'channel') = (m.data->>'channel')
                            AND (p.data->>'ts') = (m.data->>'thread_ts')
                        )"
                .into(),
            },
        ]
    }

    fn fixtures(&self) -> Vec<&'static str> {
        vec!["incident_room"]
    }

    fn seed_fixture(&self, world: &World, fixture: &str) -> Result<Value, CoreError> {
        match fixture {
            "incident_room" => fixture::incident_room(world),
            _ => Err(CoreError::InvalidArgument(format!(
                "unknown Slack fixture '{fixture}'"
            ))),
        }
    }

    fn chaos_operations(&self) -> Vec<&'static str> {
        CHAOS_OPERATIONS.to_vec()
    }

    fn router(&self, world: Arc<World>) -> Router {
        api::router(world)
    }
}

fn channel_data(id: &str, name: &str, private: bool, creator: &str, created: i64) -> Value {
    json!({
        "id": id, "name": name, "name_normalized": name,
        "is_channel": true, "is_group": false, "is_private": private,
        "is_im": false, "is_mpim": false, "is_archived": false, "is_general": false,
        "is_member": true, "creator": creator, "created": created,
        "members": [creator], "num_members": 1,
        "context_team_id": TEAM_ID,
        "topic": {"value": "", "creator": "", "last_set": 0},
        "purpose": {"value": "", "creator": "", "last_set": 0}
    })
}
