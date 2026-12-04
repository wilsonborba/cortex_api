use crate::domain::models::replay::StoredEvent;
use crate::domain::models::tools::ToolControl;
use std::{
    collections::{HashMap, HashSet},
    sync::atomic::{AtomicBool, Ordering},
    sync::{Arc, Mutex},
};
use tokio::sync::oneshot;
use tokio::sync::{broadcast, watch};
use uuid::Uuid;
/// Live controls of the outputs that run in this process. A finished output
/// is removed; its events stay in the Redis journal (10.4).
#[derive(Clone)]
pub struct Control {
    pub cancel: Arc<watch::Sender<bool>>,
    pub stop_thinking: Arc<watch::Sender<bool>>,
    pub live: broadcast::Sender<StoredEvent>,
    pub tools: ToolControl,
    pub(crate) tool_gate: Arc<Mutex<bool>>,
    model_profile: Arc<Mutex<Option<crate::domain::models::model_profile::ModelProfile>>>,
    event_sink: Arc<Mutex<Option<crate::domain::services::events::EventSink>>>,
    accepted_calls: Arc<Mutex<HashSet<Uuid>>>,
    acceptance_acks: Arc<Mutex<HashMap<Uuid, oneshot::Sender<bool>>>>,
    event_delivery_open: Arc<AtomicBool>,
}
impl Control {
    pub fn new(
        cancel: Arc<watch::Sender<bool>>,
        stop_thinking: Arc<watch::Sender<bool>>,
        live: broadcast::Sender<StoredEvent>,
        tools: ToolControl,
    ) -> Self {
        Self {
            cancel,
            stop_thinking,
            live,
            tools,
            tool_gate: Arc::new(Mutex::new(false)),
            model_profile: Arc::new(Mutex::new(None)),
            event_sink: Arc::new(Mutex::new(None)),
            accepted_calls: Arc::new(Mutex::new(HashSet::new())),
            acceptance_acks: Arc::new(Mutex::new(HashMap::new())),
            event_delivery_open: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn set_event_sink(&self, sink: crate::domain::services::events::EventSink) {
        *self.event_sink.lock().unwrap_or_else(|e| e.into_inner()) = Some(sink);
        self.event_delivery_open.store(true, Ordering::Release);
    }

    pub fn acknowledge_tool_result(&self, call_id: Uuid, persisted: bool) {
        if !persisted {
            self.accepted_calls
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&call_id);
        }
        if let Some(tx) = self
            .acceptance_acks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&call_id)
        {
            let _ = tx.send(persisted);
        }
    }

    pub fn fail_pending_tool_acceptances(&self) {
        self.event_delivery_open.store(false, Ordering::Release);
        let pending = std::mem::take(
            &mut *self
                .acceptance_acks
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
        );
        let calls: Vec<_> = pending.keys().copied().collect();
        self.accepted_calls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|id| !calls.contains(id));
        for (_, tx) in pending {
            let _ = tx.send(false);
        }
    }

    pub async fn accept_tool_result(
        &self,
        session_id: Uuid,
        output_id: Uuid,
        result: crate::domain::models::tools::ToolResult,
    ) -> bool {
        if !self.event_delivery_open.load(Ordering::Acquire) {
            return false;
        }
        if !self
            .tools
            .pending()
            .is_some_and(|p| p.call_id == result.call_id && p.name == result.name)
        {
            return false;
        }
        if !self
            .accepted_calls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(result.call_id)
        {
            return false;
        }
        let sink = self
            .event_sink
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let Some(sink) = sink else {
            self.accepted_calls
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&result.call_id);
            return false;
        };
        let (tx, rx) = oneshot::channel();
        self.acceptance_acks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(result.call_id, tx);
        if !self.event_delivery_open.load(Ordering::Acquire) {
            self.acknowledge_tool_result(result.call_id, false);
            return false;
        }
        let event = crate::domain::models::events::NativeEvent::ToolResultAccepted {
            session_id,
            output_id,
            call_id: result.call_id,
            name: result.name,
        };
        if !sink.send_marker(event) {
            self.acknowledge_tool_result(result.call_id, false);
        }
        if !rx.await.unwrap_or(false) {
            return false;
        }
        self.submit_tool_if_active(result)
    }

    pub fn set_model_profile(&self, profile: crate::domain::models::model_profile::ModelProfile) {
        *self.model_profile.lock().unwrap_or_else(|e| e.into_inner()) = Some(profile);
    }

    pub fn model_profile(&self) -> Option<crate::domain::models::model_profile::ModelProfile> {
        *self.model_profile.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Cancellation and a child tool result share one gate so no result can be
    /// accepted after cancellation has won the race.
    pub fn request_cancel(&self) {
        let mut cancelled = self.tool_gate.lock().unwrap_or_else(|e| e.into_inner());
        if !*cancelled {
            *cancelled = true;
            let _ = self.cancel.send(true);
        }
    }

    pub fn submit_tool_if_active(&self, result: crate::domain::models::tools::ToolResult) -> bool {
        let cancelled = self.tool_gate.lock().unwrap_or_else(|e| e.into_inner());
        if *cancelled || *self.cancel.borrow() {
            return false;
        }
        self.tools.submit(result).is_ok()
    }
}
#[derive(Clone, Default)]
pub struct OutputControls(Arc<Mutex<HashMap<Uuid, Control>>>);
impl OutputControls {
    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<Uuid, Control>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub fn open(&self, output: Uuid, control: Control) {
        self.map().insert(output, control);
    }
    pub fn close(&self, output: Uuid) {
        self.map().remove(&output);
    }
    pub fn get(&self, output: Uuid) -> Option<Control> {
        self.map().get(&output).cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::models::tools::{ToolName, ToolResult};

    #[test]
    fn active_output_keeps_selected_profile_for_bound_children() {
        let (cancel, _) = watch::channel(false);
        let (stop_thinking, _) = watch::channel(false);
        let (live, _) = broadcast::channel(1);
        let (result_tx, _) = tokio::sync::mpsc::unbounded_channel();
        let control = Control::new(
            Arc::new(cancel),
            Arc::new(stop_thinking),
            live,
            ToolControl::new(result_tx),
        );
        for profile in [
            crate::domain::models::model_profile::ModelProfile::CortexT0,
            crate::domain::models::model_profile::ModelProfile::Bonsai25Official,
            crate::domain::models::model_profile::ModelProfile::Bonsai25Uncensored,
        ] {
            control.set_model_profile(profile);
            assert_eq!(control.model_profile(), Some(profile));
        }
    }

    #[tokio::test]
    async fn cancellation_gate_rejects_late_child_result_and_orders_prior_result() {
        let (cancel, cancelled) = watch::channel(false);
        let (stop_thinking, _) = watch::channel(false);
        let (live, _) = broadcast::channel(1);
        let (result_tx, mut results) = tokio::sync::mpsc::unbounded_channel();
        let control = Control::new(
            Arc::new(cancel),
            Arc::new(stop_thinking),
            live,
            ToolControl::new(result_tx),
        );
        let result = ToolResult {
            call_id: Uuid::now_v7(),
            name: ToolName::InvokeSubagent,
            output: "completed".into(),
        };
        assert!(
            control
                .tools
                .set_pending(crate::domain::models::tools::PendingTool {
                    call_id: result.call_id,
                    name: result.name,
                    arguments: serde_json::Value::Null,
                })
        );
        assert!(control.submit_tool_if_active(result.clone()));
        assert_eq!(results.recv().await.unwrap().call_id, result.call_id);
        control.request_cancel();
        assert!(*cancelled.borrow());
        assert!(!control.submit_tool_if_active(result));
        assert!(results.try_recv().is_err());
    }

    #[tokio::test]
    async fn tool_result_is_not_released_until_versioned_acceptance_marker_is_acknowledged() {
        let (cancel, _) = watch::channel(false);
        let (stop_thinking, _) = watch::channel(false);
        let (live, _) = broadcast::channel(8);
        let (result_tx, mut results) = tokio::sync::mpsc::unbounded_channel();
        let control = Control::new(
            Arc::new(cancel),
            Arc::new(stop_thinking),
            live,
            ToolControl::new(result_tx),
        );
        let (sink, mut events, _task) =
            crate::domain::services::events::channel(&crate::core::config::Config::default(), None);
        control.set_event_sink(sink);
        let call_id = Uuid::now_v7();
        let session_id = Uuid::now_v7();
        let output_id = Uuid::now_v7();
        assert!(
            control
                .tools
                .set_pending(crate::domain::models::tools::PendingTool {
                    call_id,
                    name: ToolName::ViewFile,
                    arguments: serde_json::Value::Null
                })
        );
        let task_control = control.clone();
        let accepted = tokio::spawn(async move {
            task_control
                .accept_tool_result(
                    session_id,
                    output_id,
                    ToolResult {
                        call_id,
                        name: ToolName::ViewFile,
                        output: "page".into(),
                    },
                )
                .await
        });
        let marker = tokio::time::timeout(std::time::Duration::from_secs(1), events.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(marker.event.name(), "tool_result_accepted");
        assert!(marker.id > 0);
        assert!(crate::domain::models::replay::StoredEvent::from(&marker).valid());
        let data = marker.event.data();
        assert_eq!(data["protocol_version"], 1);
        assert_eq!(data["session_id"], session_id.to_string());
        assert_eq!(data["output_id"], output_id.to_string());
        assert_eq!(data["call_id"], call_id.to_string());
        assert_eq!(data["name"], "view_file");
        assert!(results.try_recv().is_err());
        control.acknowledge_tool_result(call_id, true);
        assert!(accepted.await.unwrap());
        assert_eq!(results.recv().await.unwrap().call_id, call_id);
    }

    #[tokio::test]
    async fn failed_marker_ack_and_mismatched_call_never_release_result() {
        let (cancel, _) = watch::channel(false);
        let (stop_thinking, _) = watch::channel(false);
        let (live, _) = broadcast::channel(8);
        let (result_tx, mut results) = tokio::sync::mpsc::unbounded_channel();
        let control = Control::new(
            Arc::new(cancel),
            Arc::new(stop_thinking),
            live,
            ToolControl::new(result_tx),
        );
        let (sink, mut events, _task) =
            crate::domain::services::events::channel(&crate::core::config::Config::default(), None);
        control.set_event_sink(sink);
        let call_id = Uuid::now_v7();
        assert!(
            control
                .tools
                .set_pending(crate::domain::models::tools::PendingTool {
                    call_id,
                    name: ToolName::ViewFile,
                    arguments: serde_json::Value::Null
                })
        );
        assert!(
            !control
                .accept_tool_result(
                    Uuid::now_v7(),
                    Uuid::now_v7(),
                    ToolResult {
                        call_id: Uuid::now_v7(),
                        name: ToolName::ViewFile,
                        output: "wrong".into()
                    }
                )
                .await
        );
        let task_control = control.clone();
        let accepted = tokio::spawn(async move {
            task_control
                .accept_tool_result(
                    Uuid::now_v7(),
                    Uuid::now_v7(),
                    ToolResult {
                        call_id,
                        name: ToolName::ViewFile,
                        output: "page".into(),
                    },
                )
                .await
        });
        let marker = events.recv().await.unwrap();
        control.acknowledge_tool_result(call_id, false);
        assert!(!accepted.await.unwrap());
        assert_eq!(marker.event.name(), "tool_result_accepted");
        assert!(results.try_recv().is_err());
        let retry_control = control.clone();
        let retry = tokio::spawn(async move {
            retry_control
                .accept_tool_result(
                    Uuid::now_v7(),
                    Uuid::now_v7(),
                    ToolResult {
                        call_id,
                        name: ToolName::ViewFile,
                        output: "page".into(),
                    },
                )
                .await
        });
        let retry_marker = events.recv().await.unwrap();
        control.acknowledge_tool_result(call_id, true);
        assert!(retry.await.unwrap());
        assert_eq!(retry_marker.event.name(), "tool_result_accepted");
        assert_eq!(results.recv().await.unwrap().call_id, call_id);
    }

    #[tokio::test]
    async fn closed_event_delivery_fails_waiter_without_releasing_result() {
        let (cancel, _) = watch::channel(false);
        let (stop_thinking, _) = watch::channel(false);
        let (live, _) = broadcast::channel(8);
        let (result_tx, mut results) = tokio::sync::mpsc::unbounded_channel();
        let control = Control::new(
            Arc::new(cancel),
            Arc::new(stop_thinking),
            live,
            ToolControl::new(result_tx),
        );
        let (sink, mut events, _task) =
            crate::domain::services::events::channel(&crate::core::config::Config::default(), None);
        control.set_event_sink(sink);
        let call_id = Uuid::now_v7();
        assert!(
            control
                .tools
                .set_pending(crate::domain::models::tools::PendingTool {
                    call_id,
                    name: ToolName::ViewFile,
                    arguments: serde_json::Value::Null
                })
        );
        let task_control = control.clone();
        let accepted = tokio::spawn(async move {
            task_control
                .accept_tool_result(
                    Uuid::now_v7(),
                    Uuid::now_v7(),
                    ToolResult {
                        call_id,
                        name: ToolName::ViewFile,
                        output: "page".into(),
                    },
                )
                .await
        });
        assert_eq!(
            events.recv().await.unwrap().event.name(),
            "tool_result_accepted"
        );
        control.fail_pending_tool_acceptances();
        assert!(!accepted.await.unwrap());
        assert!(
            !control
                .accept_tool_result(
                    Uuid::now_v7(),
                    Uuid::now_v7(),
                    ToolResult {
                        call_id,
                        name: ToolName::ViewFile,
                        output: "page".into()
                    }
                )
                .await
        );
        assert!(results.try_recv().is_err());
    }
}
