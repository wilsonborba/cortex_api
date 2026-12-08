use crate::{
    core::{config::Config, process_numbers},
    dal::remote::hippocampus::Hippocampus,
    domain::{
        models::{
            context::{AssembledContext, ContextInput, ContextText},
            events::{Memory, NativeEvent, StepName, StepProgress},
            pipeline::{SourceNotice, StageName},
            recall::Recalled,
            storage::AppUser,
        },
        services::{
            chunks::{rank, split},
            context::assemble,
            events::EventSink,
            security::SecurityShield,
        },
    },
};
use std::{collections::HashSet, sync::Arc};

/// Determines how Hippocampus search is constrained for one turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecallMode {
    Off,
    Local(uuid::Uuid),
    Global,
}

/// Returns true for short, self-contained transforms (for example translations
/// or formatting requests) that should skip noisy cross-chat memory lookup
/// unless global scope was explicitly forced by the user.
pub fn is_self_contained_transform(question: &str, session_file_count: usize) -> bool {
    let trimmed = question.trim();
    if trimmed.is_empty() || session_file_count > 0 || trimmed.chars().count() > 280 {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    let transform_cue = lower.starts_with("translate ")
        || lower.starts_with("translate:")
        || lower.contains("translate to ")
        || lower.contains("translate into ")
        || lower.starts_with("rewrite ")
        || lower.starts_with("paraphrase ")
        || lower.starts_with("proofread ")
        || lower.starts_with("fix grammar")
        || lower.starts_with("format this");
    let memory_cue = lower.contains("remember")
        || lower.contains("last time")
        || lower.contains("earlier conversation")
        || lower.contains("other chat")
        || lower.contains("previous chat")
        || lower.contains("my file");
    transform_cue && !memory_cue
}

/// Returns true when a CLI tool-enabled question asks about local paths,
/// directories, or files (e.g. `/tmp`, `~/.cache`) without requesting web search.
pub fn is_local_filesystem_query(question: &str) -> bool {
    let lower = question.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    let explicit_web = ["search online", "search the web", "internet", "google", "http://", "https://"]
        .iter()
        .any(|cue| lower.contains(cue));
    if explicit_web {
        return false;
    }
    let path_markers = [
        "/tmp",
        "~/",
        "./",
        "../",
        "/users/",
        "/home/",
        "/var/",
        "/etc/",
        "/opt/",
        ".cache",
    ];
    path_markers.iter().any(|marker| lower.contains(marker))
}

#[derive(Clone)]
pub struct MemoryRecall {
    client: Hippocampus,
    shield: Arc<SecurityShield>,
    config: Config,
}
impl MemoryRecall {
    pub fn new(config: &Config, client: Hippocampus, shield: Arc<SecurityShield>) -> Self {
        Self {
            client,
            shield,
            config: config.clone(),
        }
    }
    pub async fn gather(
        &self,
        scope: &AppUser,
        question: &str,
        use_memory: bool,
        topic: Option<&str>,
        events: &EventSink,
    ) -> Recalled {
        let mode = if use_memory {
            RecallMode::Global
        } else {
            RecallMode::Off
        };
        self.gather_scoped(scope, question, mode, false, true, 0, topic, events)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn gather_scoped(
        &self,
        scope: &AppUser,
        question: &str,
        mode: RecallMode,
        explicit_global: bool,
        has_prior_history: bool,
        session_file_count: usize,
        topic: Option<&str>,
        events: &EventSink,
    ) -> Recalled {
        let mut result = Recalled::default();
        let session_filter = match mode {
            RecallMode::Off => return result,
            RecallMode::Local(_) if !has_prior_history => return result,
            RecallMode::Local(session_id) => Some(session_id.to_string()),
            RecallMode::Global => {
                if !explicit_global && is_self_contained_transform(question, session_file_count) {
                    return result;
                }
                None
            }
        };
        events.send(NativeEvent::Step(StepProgress::new(
            StageName::Gather,
            StepName::MemorySearch,
        )));
        let memories = match self
            .client
            .search_scoped(
                scope,
                question,
                topic,
                session_filter.as_deref(),
                self.config.memory_context_count,
            )
            .await
        {
            Ok(memories) => memories,
            Err(_) => {
                result.notices.push(SourceNotice {
                    process: process_numbers::MEMORY_LOAD_FAILED,
                    label: "memory".into(),
                    source: None,
                });
                return result;
            }
        };
        let mut seen = HashSet::new();
        for memory in memories {
            if !seen.insert(memory.id.clone()) {
                continue;
            }
            let text = memory.content.unwrap_or_default();
            if text.trim().is_empty() {
                continue;
            }
            let reference = Memory {
                id: memory.id.clone(),
                title: memory.title.clone(),
            };
            let chunks = if memory.memory_type == "file" {
                split(&self.config, &text)
                    .into_iter()
                    .map(|text| ContextText {
                        label: format!("file: {}", memory.title),
                        source: Some(memory.id.clone()),
                        text,
                    })
                    .collect()
            } else {
                vec![ContextText {
                    label: format!("memory: {}", memory.title),
                    source: Some(memory.id.clone()),
                    text,
                }]
            };
            let (safe, notices) = self.shield.filter_chunks(chunks).await;
            for process in notices {
                if process.number != process_numbers::SECURITY_BLOCK.number {
                    result.notices.push(SourceNotice {
                        process,
                        label: "memory".into(),
                        source: None,
                    });
                }
            }
            if !safe.is_empty() {
                result.references.push(reference);
            }
            if memory.memory_type == "file" {
                result.files.extend(safe);
            } else {
                result.memories.extend(safe);
            }
        }
        // Rank only file chunks. The order of normal memories stays unchanged.
        let question = question.to_owned();
        let files = std::mem::take(&mut result.files);
        result.files = tokio::task::spawn_blocking(move || rank(&question, files))
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|r| r.chunk)
            .collect();
        // Apply the same encoded 1500-token limit as the final context assembler.
        if let Ok(bounded) = assemble(
            &self.config,
            ContextInput {
                memories: std::mem::take(&mut result.memories),
                ..Default::default()
            },
        ) {
            // The assembler orders the final context at its edges. Restore Hippo
            // order here so the final assembler applies that ordering only once.
            let mut texts = bounded.texts;
            for reference in &result.references {
                if let Some(index) = texts
                    .iter()
                    .position(|t| t.source.as_deref() == Some(&reference.id))
                {
                    result.memories.push(texts.remove(index));
                }
            }
        }
        result.references.retain(|reference| {
            result
                .memories
                .iter()
                .chain(&result.files)
                .any(|text| text.source.as_deref() == Some(&reference.id))
        });
        let mut step = StepProgress::new(StageName::Gather, StepName::MemoriesFound);
        step.progress = Some([
            result.references.len() as u64,
            result.references.len() as u64,
        ]);
        events.send(NativeEvent::Step(step));
        result
    }
}
impl Recalled {
    /// Publish only records whose text survives the final shared context budget.
    pub fn used(&self, context: &AssembledContext, events: &EventSink) -> Vec<Memory> {
        let used: Vec<_> = self
            .references
            .iter()
            .filter(|m| {
                context
                    .texts
                    .iter()
                    .any(|t| t.source.as_deref() == Some(&m.id))
            })
            .cloned()
            .collect();
        events.send(NativeEvent::Memories(used.clone()));
        used
    }
}

#[cfg(test)]
mod tests {
    use super::is_local_filesystem_query;

    #[test]
    fn identifies_local_filesystem_queries_without_explicit_web_request() {
        assert!(is_local_filesystem_query(
            "pls read /tmp check if has big files, and in ~/.cache/ too"
        ));
        assert!(is_local_filesystem_query("check files in ~/Documents"));
        assert!(!is_local_filesystem_query(
            "what is the weather in Tokyo today?"
        ));
        assert!(!is_local_filesystem_query(
            "search online how /tmp cleanup works on macOS"
        ));
    }
}
