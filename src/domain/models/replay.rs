use crate::domain::models::events::OutputEvent;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
/// Exact public event body, stored in Redis only. Never write it to logs.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoredEvent {
    pub id: u64,
    pub name: String,
    pub body: serde_json::Value,
}
impl From<&OutputEvent> for StoredEvent {
    fn from(event: &OutputEvent) -> Self {
        Self {
            id: event.id,
            name: event.event.name().into(),
            body: serde_json::json!({"message":event.event.message(),"data":event.event.data()}),
        }
    }
}
impl StoredEvent {
    pub fn valid(&self) -> bool {
        self.id > 0
            && matches!(
                self.name.as_str(),
                "stage"
                    | "step"
                    | "commentary"
                    | "task_progress"
                    | "server_tool_proposed"
                    | "server_tool_observed"
                    | "sources"
                    | "memories"
                    | "thinking"
                    | "tool_call"
                    | "tool_result_accepted"
                    | "tool_context_accepted"
                    | "token"
                    | "notice"
                    | "error"
                    | "done"
            )
            && self.body.as_object().is_some_and(|body| {
                body.len() == 2
                    && body.get("message").is_some_and(|v| v.is_string())
                    && body.get("data").is_some_and(|v| {
                        if self.name != "tool_result_accepted"
                            && self.name != "tool_context_accepted"
                        {
                            return v.is_object();
                        }
                        v.as_object().is_some_and(|data| {
                            data.len()
                                == if self.name == "tool_result_accepted" {
                                    5
                                } else {
                                    7
                                }
                                && data.get("protocol_version").and_then(|v| v.as_u64()) == Some(1)
                                && data
                                    .get("session_id")
                                    .and_then(|v| v.as_str())
                                    .is_some_and(|v| Uuid::parse_str(v).is_ok())
                                && data
                                    .get("output_id")
                                    .and_then(|v| v.as_str())
                                    .is_some_and(|v| Uuid::parse_str(v).is_ok())
                                && data
                                    .get("call_id")
                                    .and_then(|v| v.as_str())
                                    .is_some_and(|v| Uuid::parse_str(v).is_ok())
                                && data.get("name").and_then(|v| v.as_str()).is_some_and(|v| {
                                    matches!(
                                        v,
                                        "view_file"
                                            | "grep_search"
                                            | "replace_file_content"
                                            | "run_command"
                                            | "process_status"
                                            | "process_stop"
                                            | "list_account_conversations"
                                            | "list_account_files"
                                            | "search_memory"
                                            | "web_search"
                                            | "invoke_subagent"
                                    )
                                })
                                && (self.name == "tool_result_accepted"
                                    || ["action_digest", "context_digest"].iter().all(|field| {
                                        data.get(*field).and_then(|v| v.as_str()).is_some_and(
                                            |digest| {
                                                digest.len() == 64
                                                    && digest.bytes().all(|b| {
                                                        b.is_ascii_hexdigit()
                                                            && !b.is_ascii_uppercase()
                                                    })
                                            },
                                        )
                                    }))
                        })
                    })
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepted_marker_requires_exact_versioned_identity_shape() {
        let event = StoredEvent {
            id: 4,
            name: "tool_result_accepted".into(),
            body: serde_json::json!({"message":"Tool result accepted","data":{
                "protocol_version":1,"session_id":Uuid::now_v7(),"output_id":Uuid::now_v7(),
                "call_id":Uuid::now_v7(),"name":"view_file"
            }}),
        };
        assert!(event.valid());
        let mut malformed = event.clone();
        malformed.body["data"]["protocol_version"] = serde_json::json!(2);
        assert!(!malformed.valid());
        let mut extra = event;
        extra.body["data"]["ignored"] = serde_json::json!(true);
        assert!(!extra.valid());
    }

    #[test]
    fn context_acceptance_marker_requires_exact_versioned_digests() {
        let event = StoredEvent {
            id: 5,
            name: "tool_context_accepted".into(),
            body: serde_json::json!({"message":"Workspace context accepted; tool deferred","data":{
                "protocol_version":1,"session_id":Uuid::now_v7(),"output_id":Uuid::now_v7(),
                "call_id":Uuid::now_v7(),"name":"run_command","action_digest":"a".repeat(64),
                "context_digest":"b".repeat(64)
            }}),
        };
        assert!(event.valid());
        let mut malformed = event.clone();
        malformed.body["data"]["context_digest"] = serde_json::json!("ABC");
        assert!(!malformed.valid());
        let mut extra = event;
        extra.body["data"]["unexpected"] = serde_json::json!(false);
        assert!(!extra.valid());
    }
}
