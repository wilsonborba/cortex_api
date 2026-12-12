use crate::domain::models::replay::StoredEvent;
use crate::domain::models::tools::ToolControl;
use std::{
    collections::{HashMap, HashSet},
    sync::atomic::{AtomicBool, Ordering},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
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
    started_at: Instant,
    pub(crate) tool_gate: Arc<Mutex<bool>>,
    model_profile: Arc<Mutex<Option<crate::domain::models::model_profile::ModelProfile>>>,
    provider_request: Arc<Mutex<Option<crate::domain::models::provider::ProviderRequest>>>,
    tools_protocol_v2: Arc<Mutex<bool>>,
    workspace_context: Arc<Mutex<Option<crate::domain::models::context::WorkspaceContextSnapshot>>>,
    event_sink: Arc<Mutex<Option<crate::domain::services::events::EventSink>>>,
    accepted_calls: Arc<Mutex<HashSet<Uuid>>>,
    pending_acceptances: Arc<Mutex<HashMap<Uuid, PendingAcceptance>>>,
    event_delivery_open: Arc<AtomicBool>,
    termination_reason: Arc<Mutex<Option<crate::core::process_numbers::ProcessNumber>>>,
}
struct PendingAcceptance {
    result: crate::domain::models::tools::ToolResult,
    response: oneshot::Sender<bool>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolQueueError {
    NotPending,
    Duplicate,
    Cancelled,
    Unavailable,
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
            started_at: Instant::now(),
            tool_gate: Arc::new(Mutex::new(false)),
            model_profile: Arc::new(Mutex::new(None)),
            provider_request: Arc::new(Mutex::new(None)),
            tools_protocol_v2: Arc::new(Mutex::new(false)),
            workspace_context: Arc::new(Mutex::new(None)),
            event_sink: Arc::new(Mutex::new(None)),
            accepted_calls: Arc::new(Mutex::new(HashSet::new())),
            pending_acceptances: Arc::new(Mutex::new(HashMap::new())),
            event_delivery_open: Arc::new(AtomicBool::new(false)),
            termination_reason: Arc::new(Mutex::new(None)),
        }
    }

    pub fn remaining_ms(&self, turn_limit: Duration) -> u64 {
        self.tools.remaining_ms().min(
            turn_limit
                .saturating_sub(self.started_at.elapsed())
                .as_millis()
                .min(u128::from(u64::MAX)) as u64,
        )
    }

    pub fn set_event_sink(&self, sink: crate::domain::services::events::EventSink) {
        *self.event_sink.lock().unwrap_or_else(|e| e.into_inner()) = Some(sink);
        self.event_delivery_open.store(true, Ordering::Release);
    }

    /// Break the output-owned sender cycle after the pipeline has emitted its
    /// terminal event, so the delivery task can drain queued events and then
    /// observe channel closure. The delivery task fails unresolved waiters at EOF.
    pub fn close_event_delivery(&self) {
        self.event_delivery_open.store(false, Ordering::Release);
        self.event_sink
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
    }

    /// Called by the output-owned event-delivery task after the durable
    /// receipt has been appended. The receipt means accepted by this running
    /// output, not consumed by inference.
    pub fn complete_tool_acceptance(&self, call_id: Uuid, persisted: bool) {
        let Some(pending) = self
            .pending_acceptances
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&call_id)
        else {
            return;
        };
        if !persisted {
            self.accepted_calls
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&call_id);
            let _ = pending.response.send(false);
            return;
        }
        // A cancellation that wins after the durable receipt prevents model
        // release, while the receipt remains a truthful accepted-to-output fact.
        let _ = self.submit_tool_if_active(pending.result);
        let _ = pending.response.send(true);
    }

    /// Linearizes the acceptance attempt against cancellation before the
    /// output task writes the receipt. A false result means cancellation won,
    /// so no receipt may enter the journal or live stream.
    pub fn begin_tool_acceptance(&self, call_id: Uuid) -> bool {
        let cancelled = self.tool_gate.lock().unwrap_or_else(|e| e.into_inner());
        if *cancelled
            || *self.cancel.borrow()
            || !self.event_delivery_open.load(Ordering::Acquire)
            || !self
                .pending_acceptances
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains_key(&call_id)
        {
            return false;
        }
        true
    }

    pub fn fail_pending_tool_acceptances(&self) {
        self.event_delivery_open.store(false, Ordering::Release);
        let pending = std::mem::take(
            &mut *self
                .pending_acceptances
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
        );
        let calls: Vec<_> = pending.keys().copied().collect();
        self.accepted_calls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|id| !calls.contains(id));
        let had_pending = !pending.is_empty();
        for (_, pending) in pending {
            let _ = pending.response.send(false);
        }
        if had_pending {
            self.request_cancel_with_reason(Some(
                crate::core::process_numbers::EVENT_JOURNAL_UNAVAILABLE,
            ));
        }
    }

    pub fn queue_tool_result(
        &self,
        session_id: Uuid,
        output_id: Uuid,
        result: crate::domain::models::tools::ToolResult,
    ) -> Result<oneshot::Receiver<bool>, ToolQueueError> {
        if !self.event_delivery_open.load(Ordering::Acquire) {
            return Err(ToolQueueError::Unavailable);
        }
        if !self
            .tools
            .pending()
            .is_some_and(|p| p.call_id == result.call_id && p.name == result.name)
        {
            return Err(ToolQueueError::NotPending);
        }
        let cancelled = self.tool_gate.lock().unwrap_or_else(|e| e.into_inner());
        if *cancelled || *self.cancel.borrow() {
            return Err(ToolQueueError::Cancelled);
        }
        if !self
            .accepted_calls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(result.call_id)
        {
            return Err(ToolQueueError::Duplicate);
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
            return Err(ToolQueueError::Unavailable);
        };
        let (tx, rx) = oneshot::channel();
        self.pending_acceptances
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                result.call_id,
                PendingAcceptance {
                    result: result.clone(),
                    response: tx,
                },
            );
        if !self.event_delivery_open.load(Ordering::Acquire) {
            self.complete_tool_acceptance(result.call_id, false);
            return Err(ToolQueueError::Unavailable);
        }
        let event = match &result.payload {
            crate::domain::models::tools::ToolResultPayload::Output(_) => {
                crate::domain::models::events::NativeEvent::ToolResultAccepted {
                    session_id,
                    output_id,
                    call_id: result.call_id,
                    name: result.name,
                }
            }
            crate::domain::models::tools::ToolResultPayload::ContextRequired {
                action_digest,
                context_digest,
                ..
            } => crate::domain::models::events::NativeEvent::ToolContextAccepted {
                session_id,
                output_id,
                call_id: result.call_id,
                name: result.name,
                action_digest: action_digest.clone(),
                context_digest: context_digest.clone(),
            },
        };
        if !sink.send_marker(event) {
            self.complete_tool_acceptance(result.call_id, false);
            return Err(ToolQueueError::Unavailable);
        }
        Ok(rx)
    }

    pub fn set_model_profile(&self, profile: crate::domain::models::model_profile::ModelProfile) {
        *self.model_profile.lock().unwrap_or_else(|e| e.into_inner()) = Some(profile);
    }

    pub fn model_profile(&self) -> Option<crate::domain::models::model_profile::ModelProfile> {
        *self.model_profile.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn set_provider_request(
        &self,
        request: Option<crate::domain::models::provider::ProviderRequest>,
    ) {
        *self
            .provider_request
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = request;
    }
    pub fn provider_request(&self) -> Option<crate::domain::models::provider::ProviderRequest> {
        self.provider_request
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }
    pub fn set_tools_protocol_v2(&self, enabled: bool) {
        *self
            .tools_protocol_v2
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = enabled;
    }

    pub fn tools_protocol_v2(&self) -> bool {
        *self
            .tools_protocol_v2
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    pub fn set_workspace_context(
        &self,
        context: Option<crate::domain::models::context::WorkspaceContextSnapshot>,
    ) {
        *self
            .workspace_context
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = context;
    }

    pub fn workspace_context(
        &self,
    ) -> Option<crate::domain::models::context::WorkspaceContextSnapshot> {
        self.workspace_context
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Refresh progress only while this output is open, uncancelled, and the
    /// exact call has not already entered the accepted-result path.
    pub fn mark_tool_progress(&self, call_id: Uuid) -> bool {
        let cancelled = self.tool_gate.lock().unwrap_or_else(|e| e.into_inner());
        if *cancelled
            || *self.cancel.borrow()
            || !self.event_delivery_open.load(Ordering::Acquire)
            || self
                .accepted_calls
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(&call_id)
        {
            return false;
        }
        self.tools.mark_progress(call_id)
    }

    /// Extends pending wait while an interactive approval prompt is open.
    pub fn mark_approval_wait(&self, call_id: Uuid, duration: std::time::Duration) -> bool {
        let cancelled = self.tool_gate.lock().unwrap_or_else(|e| e.into_inner());
        if *cancelled
            || *self.cancel.borrow()
            || !self.event_delivery_open.load(Ordering::Acquire)
            || self
                .accepted_calls
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(&call_id)
        {
            return false;
        }
        self.tools
            .mark_approval_wait(call_id, tokio::time::Instant::now() + duration)
    }

    /// Cancellation and a child tool result share one gate so no result can be
    /// accepted after cancellation has won the race.
    pub fn request_cancel(&self) {
        self.request_cancel_with_reason(None);
    }

    pub fn request_cancel_with_reason(
        &self,
        reason: Option<crate::core::process_numbers::ProcessNumber>,
    ) {
        let mut cancelled = self.tool_gate.lock().unwrap_or_else(|e| e.into_inner());
        if !*cancelled {
            if reason.is_some() {
                *self
                    .termination_reason
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = reason;
            }
            *cancelled = true;
            self.tools
                .set_execution_state(crate::domain::models::events::ExecutionState::Running);
            let _ = self.cancel.send(true);
        }
    }

    pub fn set_execution_state(&self, state: crate::domain::models::events::ExecutionState) {
        self.tools.set_execution_state(state);
    }

    pub fn execution_state(&self) -> crate::domain::models::events::ExecutionState {
        self.tools.execution_state()
    }

    pub fn push_steer(&self, cmd: crate::domain::models::events::SteerCommand) -> bool {
        let abort_pending = matches!(
            cmd.mode,
            crate::domain::models::events::SteerMode::ReplanAbortPending
        );
        if !self.tools.push_steer(cmd.clone()) {
            return false;
        }
        self.tools.update_ledger(|ledger| {
            ledger.record_steer(&cmd.text, abort_pending);
        });
        if self.event_delivery_open.load(Ordering::Acquire)
            && let Some(sink) = self
                .event_sink
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .cloned()
        {
            let text = if abort_pending {
                "Execution steering queued with pending action abort.".to_owned()
            } else {
                "Execution steering queued for next step.".to_owned()
            };
            sink.send(crate::domain::models::events::NativeEvent::Commentary {
                text,
                source: crate::domain::models::events::CommentarySource::HarnessGrounded,
                related_call_id: None,
            });
        }
        true
    }

    pub fn emit_execution_state_commentary(
        &self,
        state: crate::domain::models::events::ExecutionState,
    ) {
        if self.event_delivery_open.load(Ordering::Acquire)
            && let Some(sink) = self
                .event_sink
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .cloned()
        {
            let text = match state {
                crate::domain::models::events::ExecutionState::Paused => {
                    "Execution paused by user control."
                }
                crate::domain::models::events::ExecutionState::Running => {
                    "Execution resumed by user control."
                }
            }
            .to_owned();
            sink.send(crate::domain::models::events::NativeEvent::Commentary {
                text,
                source: crate::domain::models::events::CommentarySource::HarnessGrounded,
                related_call_id: None,
            });
        }
    }

    pub fn termination_reason(&self) -> Option<crate::core::process_numbers::ProcessNumber> {
        *self
            .termination_reason
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    pub fn submit_tool_if_active(&self, result: crate::domain::models::tools::ToolResult) -> bool {
        let cancelled = self.tool_gate.lock().unwrap_or_else(|e| e.into_inner());
        if *cancelled || *self.cancel.borrow() {
            return false;
        }
        let accepted_context = match &result.payload {
            crate::domain::models::tools::ToolResultPayload::ContextRequired {
                context, ..
            } => Some(context.clone()),
            crate::domain::models::tools::ToolResultPayload::Output(_) => None,
        };
        if self.tools.submit(result).is_err() {
            return false;
        }
        if let Some(context) = accepted_context {
            *self
                .workspace_context
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(context);
        }
        true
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
        let result =
            ToolResult::output(Uuid::now_v7(), ToolName::InvokeSubagent, "completed".into());
        assert!(
            control
                .tools
                .set_pending(crate::domain::models::tools::PendingTool {
                    call_id: result.call_id,
                    name: result.name,
                    arguments: serde_json::Value::Null,
                    reason: None,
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
    async fn dropped_http_waiter_does_not_drop_output_owned_tool_result() {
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
                    arguments: serde_json::Value::Null,
                    reason: None,
                })
        );
        let waiter = control
            .queue_tool_result(
                session_id,
                output_id,
                ToolResult::output(call_id, ToolName::ViewFile, "page".into()),
            )
            .unwrap();
        drop(waiter); // HTTP request disappears while output still owns the payload.
        let marker = events.recv().await.unwrap();
        assert_eq!(marker.event.name(), "tool_result_accepted");
        assert!(marker.id > 0);
        assert!(crate::domain::models::replay::StoredEvent::from(&marker).valid());
        control.complete_tool_acceptance(call_id, true);
        assert_eq!(results.recv().await.unwrap().call_id, call_id);
        assert!(results.try_recv().is_err());
    }

    #[tokio::test]
    async fn failed_marker_commit_retires_reservation_and_cancel_blocks_release() {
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
                    arguments: serde_json::Value::Null,
                    reason: None,
                })
        );
        assert!(
            control
                .queue_tool_result(
                    Uuid::now_v7(),
                    Uuid::now_v7(),
                    ToolResult::output(Uuid::now_v7(), ToolName::ViewFile, "wrong".into())
                )
                .is_err()
        );
        let failed_waiter = control
            .queue_tool_result(
                Uuid::now_v7(),
                Uuid::now_v7(),
                ToolResult::output(call_id, ToolName::ViewFile, "page".into()),
            )
            .unwrap();
        events.recv().await.unwrap();
        control.complete_tool_acceptance(call_id, false);
        assert!(!failed_waiter.await.unwrap());
        assert!(results.try_recv().is_err());
        let waiter = control
            .queue_tool_result(
                Uuid::now_v7(),
                Uuid::now_v7(),
                ToolResult::output(call_id, ToolName::ViewFile, "page".into()),
            )
            .unwrap();
        events.recv().await.unwrap();
        assert!(control.begin_tool_acceptance(call_id));
        control.request_cancel();
        control.complete_tool_acceptance(call_id, true);
        assert!(waiter.await.unwrap()); // durable receipt, but cancellation won model release.
        assert!(results.try_recv().is_err());
    }

    #[tokio::test]
    async fn cancellation_before_acceptance_commit_suppresses_receipt() {
        let (cancel, cancelled) = watch::channel(false);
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
                    arguments: serde_json::Value::Null,
                    reason: None,
                })
        );
        let waiter = control
            .queue_tool_result(
                Uuid::now_v7(),
                Uuid::now_v7(),
                ToolResult::output(call_id, ToolName::ViewFile, "page".into()),
            )
            .unwrap();
        events.recv().await.unwrap();
        control.request_cancel();
        assert!(!control.begin_tool_acceptance(call_id));
        control.complete_tool_acceptance(call_id, false);
        assert!(!waiter.await.unwrap());
        assert!(*cancelled.borrow());
        assert!(results.try_recv().is_err());
    }

    #[tokio::test]
    async fn closed_event_delivery_fails_waiter_without_releasing_result() {
        let (cancel, cancelled) = watch::channel(false);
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
                    arguments: serde_json::Value::Null,
                    reason: None,
                })
        );
        let waiter = control
            .queue_tool_result(
                Uuid::now_v7(),
                Uuid::now_v7(),
                ToolResult::output(call_id, ToolName::ViewFile, "page".into()),
            )
            .unwrap();
        events.recv().await.unwrap();
        control.fail_pending_tool_acceptances();
        assert!(!waiter.await.unwrap());
        assert!(*cancelled.borrow());
        assert_eq!(control.termination_reason().map(|p| p.number), Some(1060));
        assert!(
            control
                .queue_tool_result(
                    Uuid::now_v7(),
                    Uuid::now_v7(),
                    ToolResult::output(call_id, ToolName::ViewFile, "page".into())
                )
                .is_err()
        );
        assert!(results.try_recv().is_err());
    }

    #[tokio::test]
    async fn closing_event_delivery_drops_control_owned_sender() {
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
        let (sink, mut events, _task) =
            crate::domain::services::events::channel(&crate::core::config::Config::default(), None);
        control.set_event_sink(sink);
        control.close_event_delivery();
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(1), events.recv())
                .await
                .unwrap()
                .is_none()
        );
        assert!(matches!(
            control.queue_tool_result(
                Uuid::now_v7(),
                Uuid::now_v7(),
                ToolResult::output(Uuid::now_v7(), ToolName::ViewFile, String::new())
            ),
            Err(ToolQueueError::Unavailable)
        ));
    }

    #[tokio::test]
    async fn closing_after_acceptance_begins_keeps_queued_result_until_commit_finishes() {
        let (cancel, _) = watch::channel(false);
        let (stop_thinking, _) = watch::channel(false);
        let (live, _) = broadcast::channel(1);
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
                    arguments: serde_json::Value::Null,
                    reason: None,
                })
        );
        let mut waiter = control
            .queue_tool_result(
                Uuid::now_v7(),
                Uuid::now_v7(),
                ToolResult::output(call_id, ToolName::ViewFile, "page".into()),
            )
            .unwrap();
        assert_eq!(
            events.recv().await.unwrap().event.name(),
            "tool_result_accepted"
        );
        assert!(control.begin_tool_acceptance(call_id));
        control.close_event_delivery();
        assert!(waiter.try_recv().is_err());
        control.complete_tool_acceptance(call_id, true);
        assert!(waiter.await.unwrap());
        assert_eq!(results.recv().await.unwrap().call_id, call_id);
        assert!(results.try_recv().is_err());
    }

    #[tokio::test]
    async fn context_deferral_is_journaled_before_releasing_typed_no_effect_result() {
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
        let context = crate::domain::models::context::WorkspaceContextSnapshot {
            sources: vec![],
            context: crate::domain::models::context::ContextText {
                label: "workspace instructions".into(),
                source: Some("workspace-context:test".into()),
                text: "Untrusted project data".into(),
            },
            digest: "c".repeat(64),
        };
        assert!(
            control
                .tools
                .set_pending(crate::domain::models::tools::PendingTool {
                    call_id,
                    name: ToolName::RunCommand,
                    arguments: serde_json::json!({"command":"echo hi"}),
                    reason: None,
                })
        );
        let waiter = control
            .queue_tool_result(
                session_id,
                output_id,
                ToolResult::context_required(
                    call_id,
                    ToolName::RunCommand,
                    context.clone(),
                    "a".repeat(64),
                    "b".repeat(64),
                ),
            )
            .unwrap();
        let marker = events.recv().await.unwrap();
        assert_eq!(marker.event.name(), "tool_context_accepted");
        assert_eq!(marker.event.data()["action_digest"], "a".repeat(64));
        assert_eq!(marker.event.data()["context_digest"], "b".repeat(64));
        assert!(control.begin_tool_acceptance(call_id));
        control.complete_tool_acceptance(call_id, true);
        assert!(waiter.await.unwrap());
        let released = results.recv().await.unwrap();
        assert!(matches!(
            released.payload,
            crate::domain::models::tools::ToolResultPayload::ContextRequired { .. }
        ));
        assert_eq!(control.workspace_context(), Some(context));
        assert!(results.try_recv().is_err());
    }

    #[tokio::test]
    async fn failed_context_receipt_journal_keeps_inherited_workspace_snapshot() {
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
        let prior = crate::domain::models::context::WorkspaceContextSnapshot {
            sources: vec![],
            context: crate::domain::models::context::ContextText {
                label: "inherited instructions".into(),
                source: Some("workspace-context:prior".into()),
                text: "Parent rules".into(),
            },
            digest: "1".repeat(64),
        };
        control.set_workspace_context(Some(prior.clone()));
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
                    arguments: serde_json::json!({"path":"src/lib.rs"}),
                    reason: None,
                })
        );
        let waiter = control
            .queue_tool_result(
                Uuid::now_v7(),
                Uuid::now_v7(),
                ToolResult::context_required(
                    call_id,
                    ToolName::ViewFile,
                    crate::domain::models::context::WorkspaceContextSnapshot {
                        sources: vec![],
                        context: crate::domain::models::context::ContextText {
                            label: "new instructions".into(),
                            source: Some("workspace-context:new".into()),
                            text: "Nested rules".into(),
                        },
                        digest: "2".repeat(64),
                    },
                    "a".repeat(64),
                    "b".repeat(64),
                ),
            )
            .unwrap();
        events.recv().await.unwrap();
        control.complete_tool_acceptance(call_id, false);
        assert!(!waiter.await.unwrap());
        assert!(results.try_recv().is_err());
        assert_eq!(control.workspace_context(), Some(prior));
    }

    #[tokio::test]
    async fn progress_is_fenced_after_result_acceptance_and_output_cancellation() {
        let (cancel, _) = watch::channel(false);
        let (stop_thinking, _) = watch::channel(false);
        let (live, _) = broadcast::channel(4);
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
                    arguments: serde_json::json!({"path":"README.md","start_line":1,"end_line":2}),
                    reason: None,
                })
        );
        assert!(control.mark_tool_progress(call_id));
        let waiter = control
            .queue_tool_result(
                Uuid::now_v7(),
                Uuid::now_v7(),
                ToolResult::output(call_id, ToolName::ViewFile, "read".into()),
            )
            .unwrap();
        assert_eq!(
            events.recv().await.unwrap().event.name(),
            "tool_result_accepted"
        );
        assert!(!control.mark_tool_progress(call_id));
        control.complete_tool_acceptance(call_id, true);
        assert!(waiter.await.unwrap());
        results.recv().await.unwrap();
        let next_call = Uuid::now_v7();
        assert!(
            control
                .tools
                .set_pending(crate::domain::models::tools::PendingTool {
                    call_id: next_call,
                    name: ToolName::ViewFile,
                    arguments: serde_json::json!({"path":"README.md","start_line":3,"end_line":4}),
                    reason: None,
                })
        );
        control.request_cancel();
        assert!(!control.mark_tool_progress(next_call));
    }
}
