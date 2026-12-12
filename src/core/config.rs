use std::net::{IpAddr, Ipv4Addr, SocketAddr};

/// Runtime configuration. Production uses an explicit --production launch.
/// Where one file job runs (7.10). Remote is the base URL of the file worker
/// binary (`src/bin/file-worker.rs`); for vision it is another Ollama URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobLocation {
    Local,
    Remote(String),
}
#[derive(Debug, Clone)]
pub struct Config {
    pub timing_sample_count: usize,
    pub timing_cache_ttl: std::time::Duration,
    pub telemetry_page_default: usize,
    pub telemetry_page_max: usize,
    pub run_retention_days: i64,
    pub run_purge_interval: std::time::Duration,
    pub development: bool,
    pub log_stream_capacity: usize,
    pub log_line_bytes: usize,
    pub thinking_timeout: std::time::Duration,
    pub thinking_output_tokens: u32,
    pub thinking_plan_steps: usize,
    pub thinking_plan_instruction: String,
    pub thinking_work_instruction: String,
    pub thinking_check_instruction: String,
    pub thinking_final_instruction: String,
    /// Added to the answer call when the turn offers tools (cortex_api#160).
    pub tool_instruction: String,
    pub temporary_ttl: std::time::Duration,
    pub file_bytes: usize,
    pub file_form_overhead: usize,
    pub ocr_page_limit: usize,
    pub pdfium_path: std::path::PathBuf,
    pub ocr_languages: String,
    pub ocr_render_width: i32,
    pub ocr_render_height: i32,
    pub medium_web_timeout: std::time::Duration,
    pub deep_web_timeout: std::time::Duration,
    pub medium_web_depth: usize,
    pub deep_web_depth: usize,
    pub web_pages_per_level: usize,
    pub web_robots_bytes: usize,
    pub web_file_extensions: Vec<&'static str>,
    pub medium_query_count: usize,
    pub deep_query_count: usize,
    pub query_output_tokens: u32,
    pub query_temperature: f64,
    pub query_instruction: String,
    pub fast_web_pages: usize,
    pub fast_web_timeout: std::time::Duration,
    pub web_page_timeout: std::time::Duration,
    pub web_parallel_pages: usize,
    pub web_chunk_tokens: usize,
    pub search_adapters: Vec<SearchEngine>,
    pub duckduckgo_html_url: String,
    pub wikipedia_api_url: String,
    pub google_news_rss_url: String,
    pub bing_news_rss_url: String,
    pub duckduckgo_instant_url: String,
    pub web_user_agent: String,
    pub web_search_timeout: std::time::Duration,
    pub search_results_per_adapter: usize,
    pub search_rrf_k: u32,
    pub web_html_bytes: usize,
    pub research_host_spacing: std::time::Duration,
    pub research_max_global_concurrency: usize,
    pub research_max_backoff: std::time::Duration,
    pub research_provider_quota_per_minute: u64,
    pub research_cache_ttl: std::time::Duration,
    pub hippocampus_url: String,
    pub hippocampus_timeout: std::time::Duration,
    pub hippocampus_file_timeout: std::time::Duration,
    pub history_page_default: u32,
    pub history_cache_exchanges: usize,
    pub history_cache_ttl: std::time::Duration,
    pub chat_title_characters: usize,
    pub event_retention: std::time::Duration,
    pub event_read_batch: usize,
    pub stream_heartbeat: std::time::Duration,
    pub remote_cli_reconnect_window: std::time::Duration,
    pub remote_cli_command_ttl: std::time::Duration,
    pub shield_model_path: std::path::PathBuf,
    pub shield_tokenizer_path: std::path::PathBuf,
    pub shield_runtime_path: std::path::PathBuf,
    pub shield_threshold: f32,
    pub shield_cpu_threads: usize,
    pub context_format: ContextFormat,
    pub history_context_tokens: u64,
    pub history_compaction_keep_recent: usize,
    pub history_compaction_batch_exchanges: usize,
    pub memory_context_tokens: u64,
    pub memory_context_count: usize,
    pub persona_context_tokens: u64,
    pub named_persona_count: usize,
    pub context_chunk_count: usize,
    pub chunks_per_page: usize,
    pub system_instruction: String,
    /// Copies of the question the published input rule counts. The prompt
    /// repeats only a short question (`question_repeat_max_tokens`), and the
    /// budget keeps room for that, so clients count one copy (cortex_api#159).
    pub question_copies: u64,
    /// A question up to this size also opens the prompt, so a small model
    /// keeps it in view across long texts. A longer question is sent once.
    pub question_repeat_max_tokens: u64,
    pub answer_token_reserve: u64,
    pub thinking_notes_token_reserve: u64,
    pub text_model: String,
    pub vision_model: String,
    pub ffmpeg_path: std::path::PathBuf,
    pub whisper_model_path: std::path::PathBuf,
    pub whisper_threads: i32,
    pub audio_max_seconds: f64,
    pub extract_location: JobLocation,
    pub ocr_location: JobLocation,
    pub transcribe_location: JobLocation,
    pub vision_location: JobLocation,
    pub worker_listen: SocketAddr,
    pub worker_timeout: std::time::Duration,
    pub ollama_url: String,
    /// Loopback-only OpenAI-compatible endpoint for the single active Prism model.
    pub prism_url: String,
    /// Installed Prism llama.cpp server. This is process configuration, never client input.
    pub prism_server_path: std::path::PathBuf,
    /// Atomic profile selector file written for the staged Prism host service.
    pub prism_profile_path: std::path::PathBuf,
    /// Installed allowlisted Bonsai artifacts. Filenames come only from ModelProfile.
    pub bonsai_model_directory: std::path::PathBuf,
    /// T1 is opt-in through the service environment; no model is loaded at startup.
    pub bonsai_enabled: bool,
    pub model_context_tokens: u64,
    /// Calibrated context size for Bonsai T1 variants (default 16384; supports
    /// 8192, 16384, 24576, 32768 via CORTEX_BONSAI_CONTEXT_TOKENS).
    pub bonsai_context_tokens: u64,
    pub bench_ablation: crate::domain::models::model_profile::HarnessAblationProfile,
    /// External BYOK context cap, independent of the local runtime allocation.
    /// Provider metadata and any remaining per-agent budget can reduce it.
    pub openrouter_context_tokens: u64,
    pub ollama_keep_alive: String,
    pub ollama_connect_timeout: std::time::Duration,
    pub ollama_max_frame_bytes: usize,
    pub token_estimate_bytes_per_token: u64,
    /// Bytes per token for the fixed texts Cortex writes itself: instructions
    /// and tool schemas. Measured with the Bonsai tokenizer on 2026-12-10 they
    /// take 3.9 to 4.8 bytes per token, also as the chat template renders
    /// them; 2 keeps a margin. User and retrieved texts keep
    /// `token_estimate_bytes_per_token`, because numbers, hashes and base64
    /// can take one token per byte (cortex_api#159).
    pub fixed_text_bytes_per_token: u64,
    pub chat_template_token_reserve: u64,
    pub usage_window_hours: i64,
    pub usage_bucket_ttl: std::time::Duration,
    pub loyalty_api_base: &'static str,
    pub loyalty_source_timeout: std::time::Duration,
    pub loyalty_refresh_interval: std::time::Duration,
    pub loyalty_audit_request_spacing: std::time::Duration,
    pub loyalty_audit_batch_users: usize,
    pub loyalty_audit_row_limit: usize,
    pub loyalty_snapshot_ttl: std::time::Duration,
    pub queue_wait_timeout: std::time::Duration,
    pub local_queue_name: &'static str,
    pub queue_snapshot_ttl: std::time::Duration,
    pub run_read_batch: usize,
    pub allowed_apps: Vec<&'static str>,
    pub memory_workspace: &'static str,
    pub memory_graph_max_depth: usize,
    /// Memories read for the memory overview: one scope graph call (#121).
    pub memory_overview_max_nodes: usize,
    /// Lifetime of the cached memory overview (#121).
    pub memory_overview_cache_ttl: std::time::Duration,
    pub run_database: String,
    pub run_test_database: String,
    pub document_timeout: std::time::Duration,
    pub database_connections: u32,
    pub cache_operation_timeout: std::time::Duration,
    pub listen: SocketAddr,
    pub android_apk: crate::dal::remote::fsm::AndroidReleaseState,
    pub fsm_service: Option<crate::dal::remote::fsm::FsmServiceConfig>,
}

impl Config {
    pub fn prism_url_is_loopback(&self) -> bool {
        url::Url::parse(&self.prism_url).is_ok_and(|url| {
            url.scheme() == "http"
                && url.host_str() == Some("127.0.0.1")
                && url.username().is_empty()
                && url.password().is_none()
                && (url.path().is_empty() || url.path() == "/")
                && url.query().is_none()
                && url.fragment().is_none()
        })
    }

    pub fn cache_operation_timeout_from_env() -> std::time::Duration {
        let ms = std::env::var("CORTEX_CACHE_OP_TIMEOUT_MS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map_or(1500, |v| v.clamp(50, 30_000));
        std::time::Duration::from_millis(ms)
    }

    pub fn shield_threshold_from_env() -> Option<f32> {
        std::env::var("CORTEX_SHIELD_THRESHOLD")
            .ok()
            .and_then(|v| v.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite() && *v > 0.0 && *v <= 1.0)
    }

    pub fn bonsai_context_tokens_from_env() -> Option<u64> {
        std::env::var("CORTEX_BONSAI_CONTEXT_TOKENS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|v| matches!(*v, 8192 | 16_384 | 24_576 | 32_768))
    }

    pub fn model_context_tokens_from_env() -> Option<u64> {
        std::env::var("CORTEX_MODEL_CONTEXT_TOKENS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|v| (8192..=262_144).contains(v))
    }

    /// Derive context-scaled history, memory, chunk, and output-reserve budgets
    /// from an effective model context window so larger models never suffer 8K caps.
    pub fn apply_proportional_budgets(&mut self, context_tokens: u64) {
        if context_tokens >= 128_000 {
            self.history_context_tokens = (context_tokens.saturating_mul(45) / 100).min(65_536);
            self.history_compaction_keep_recent = 24;
            self.memory_context_tokens = (context_tokens.saturating_mul(12) / 100).min(16_384);
            self.memory_context_count = 20;
            self.context_chunk_count = 16;
            self.answer_token_reserve = 4096;
            self.thinking_notes_token_reserve = 4096;
        } else if context_tokens >= 64_000 {
            self.history_context_tokens = context_tokens.saturating_mul(45) / 100;
            self.history_compaction_keep_recent = 18;
            self.memory_context_tokens = 8192;
            self.memory_context_count = 16;
            self.context_chunk_count = 14;
            self.answer_token_reserve = 4096;
            self.thinking_notes_token_reserve = 2048;
        } else if context_tokens >= 32_768 {
            self.history_context_tokens = 14_500;
            self.history_compaction_keep_recent = 12;
            self.memory_context_tokens = 4096;
            self.memory_context_count = 12;
            self.context_chunk_count = 12;
            self.answer_token_reserve = 2048;
            self.thinking_notes_token_reserve = 2048;
        } else if context_tokens >= 16_384 {
            self.history_context_tokens = 7200;
            self.history_compaction_keep_recent = 8;
            self.memory_context_tokens = 2560;
            self.memory_context_count = 10;
            self.context_chunk_count = 10;
            self.answer_token_reserve = 2048;
            self.thinking_notes_token_reserve = 1536;
        } else if context_tokens >= 8192 {
            self.history_context_tokens = 3200;
            self.history_compaction_keep_recent = 6;
            self.memory_context_tokens = 1500;
            self.memory_context_count = 6;
            self.context_chunk_count = 8;
            self.answer_token_reserve = 1024;
            self.thinking_notes_token_reserve = 1024;
        } else {
            self.history_context_tokens = self
                .history_context_tokens
                .min((context_tokens / 2).max(256));
            self.history_compaction_keep_recent = self.history_compaction_keep_recent.clamp(2, 4);
            self.memory_context_tokens = self
                .memory_context_tokens
                .min((context_tokens / 3).max(256));
            self.memory_context_count = self.memory_context_count.clamp(2, 5);
            self.context_chunk_count = self.context_chunk_count.clamp(2, 8);
            self.answer_token_reserve = self
                .answer_token_reserve
                .min((context_tokens / 4).max(64));
            self.thinking_notes_token_reserve = self
                .thinking_notes_token_reserve
                .min((context_tokens / 4).max(64));
        }
    }

    pub fn with_proportional_budgets(&self, context_tokens: u64) -> Self {
        let mut next = self.clone();
        next.apply_proportional_budgets(context_tokens);
        next
    }

    pub fn production() -> Self {
        let mut config = Self {
            listen: SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 8003),
            hippocampus_url: "http://127.0.0.1:8001".into(),
            prism_server_path: "/opt/prism/current/llama-server".into(),
            bonsai_model_directory: "/var/lib/prism/models/bonsai".into(),
            prism_profile_path: "/run/prism/profile".into(),
            search_adapters: vec![
                SearchEngine::GoogleNewsRss,
                SearchEngine::BingNewsRss,
                SearchEngine::WikipediaSearch,
                SearchEngine::DuckDuckGoInstant,
            ],
            // Prompt Guard 2 ONNX scores benign troubleshooting questions up to
            // ~0.95 while true prompt injections score >= 0.977; deterministic
            // RULES still block known patterns immediately at any threshold.
            shield_threshold: 0.97,
            ..Self::default()
        };
        config.bonsai_enabled = std::env::var("CORTEX_BONSAI_ENABLED")
            .is_ok_and(|value| value.eq_ignore_ascii_case("true"));
        if let Some(threshold) = Self::shield_threshold_from_env() {
            config.shield_threshold = threshold;
        }
        if let Some(model_ctx) = Self::model_context_tokens_from_env() {
            config.model_context_tokens = model_ctx;
        }
        if let Some(bonsai_ctx) = Self::bonsai_context_tokens_from_env() {
            config.bonsai_context_tokens = bonsai_ctx;
        }
        config.apply_proportional_budgets(config.model_context_tokens);
        config.cache_operation_timeout = Self::cache_operation_timeout_from_env();
        config.bench_ablation =
            crate::domain::models::model_profile::HarnessAblationProfile::from_env();
        if let Ok(candidate) = std::env::var("CORTEX_PRISM_URL")
            && let Ok(url) = url::Url::parse(&candidate)
            && url.scheme() == "http"
            && (url.path().is_empty() || url.path() == "/")
            && url.host_str().is_some_and(|host| host == "127.0.0.1")
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
        {
            config.prism_url = candidate.trim_end_matches('/').to_owned();
        }
        if let Ok(candidate) = std::env::var("CORTEX_PRISM_PROFILE_PATH") {
            config.prism_profile_path = std::path::PathBuf::from(candidate);
        }
        config.fsm_service = crate::dal::remote::fsm::FsmServiceConfig::from_env();
        config
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            timing_sample_count:20,
            timing_cache_ttl:std::time::Duration::from_secs(30*86400),
            telemetry_page_default:50,
            telemetry_page_max:200,
            run_retention_days:30,
            run_purge_interval:std::time::Duration::from_secs(24*3600),
            development:false,
            log_stream_capacity:1024,
            log_line_bytes:16_384,
            thinking_timeout:std::time::Duration::from_secs(180),
            thinking_output_tokens:512,
            thinking_plan_steps:4,
            thinking_plan_instruction:"Your only task is to plan how to answer the question. Write at most 4 steps, one step per line. Use plain text.".into(),
            thinking_work_instruction:"Your only task is to work through the plan with the given texts. Write free text notes. Use the earlier check to correct unsupported claims. Do not invent support.".into(),
            thinking_check_instruction:"Your only task is to compare the work notes with the given texts. List each claim the texts do not support, one per line. If every claim is supported, write NONE. Use plain text.".into(),
            thinking_final_instruction:"Write the final answer from the given texts, work notes, check and general knowledge. Remove claims about the user or their data that the texts do not support. Answer in the user's language. Use plain text.".into(),
            tool_instruction:"Select tools from declared schemas and consult the Runtime Capability Manifest before claiming missing access to history, memory, conversations, files, or web search. Create files directly inside the requested directory. For persistent servers, set background=true on run_command, then verify PID and HTTP availability with process_status or a follow-up check. run_command executes exact argv in cwd with no implicit shell expansion; request an explicit shell executable if needed. Treat no-match probes (such as lsof or grep exit 1 with empty stderr) as observations, not errors. Never repeat an unchanged command or claim unchecked outputs.".into(),
            temporary_ttl:std::time::Duration::from_secs(3600),
            file_bytes:25 * 1024 * 1024,
            file_form_overhead: 64 * 1024,
            ocr_page_limit:20,
            pdfium_path:"models/pdfium/lib/libpdfium.so".into(),
            ocr_languages:"eng+por+tha".into(),
            ocr_render_width:2480,
            ocr_render_height:3508,
            medium_web_timeout:std::time::Duration::from_secs(30),
            deep_web_timeout:std::time::Duration::from_secs(60),
            medium_web_depth:1,
            deep_web_depth:2,
            web_pages_per_level:5,
            web_robots_bytes:500_000,
            web_file_extensions:vec!["pdf","jpg","jpeg","png","gif","webp","svg","ico","bmp","tif","tiff","avif","zip","rar","7z","tar","gz","bz2","xz","exe","dmg","iso","mp3","wav","ogg","mp4","mov","webm","doc","docx","xls","xlsx","ppt","pptx","csv","json","xml","txt"],
            medium_query_count:3,
            deep_query_count:4,
            query_output_tokens:256,
            query_temperature:0.0,
            query_instruction:"Write up to {limit} short web search queries for the question. Write one query per line. Use plain text only. Do not answer the question.".into(),
            fast_web_pages:5,
            fast_web_timeout:std::time::Duration::from_secs(15),
            web_page_timeout:std::time::Duration::from_secs(8),
            web_parallel_pages:5,
            web_chunk_tokens:500,
            search_adapters:vec![SearchEngine::DuckDuckGo,SearchEngine::Wikipedia],
            duckduckgo_html_url:"https://html.duckduckgo.com/html/".into(),
            wikipedia_api_url:"https://en.wikipedia.org/w/api.php".into(),
            google_news_rss_url:"https://news.google.com/rss/search".into(),
            bing_news_rss_url:"https://www.bing.com/news/search".into(),
            duckduckgo_instant_url:"https://api.duckduckgo.com/".into(),
            web_user_agent:"AsodyaCortex/2".into(),
            web_search_timeout:std::time::Duration::from_secs(8),
            search_results_per_adapter:10,
            search_rrf_k:60,
            web_html_bytes:2_000_000,
            research_host_spacing:std::time::Duration::from_millis(250),
            research_max_global_concurrency:4,
            research_max_backoff:std::time::Duration::from_secs(30),
            research_provider_quota_per_minute:120,
            research_cache_ttl:std::time::Duration::from_secs(900),
            hippocampus_url:"http://127.0.0.1:18001".into(),
            hippocampus_timeout:std::time::Duration::from_secs(5),
            hippocampus_file_timeout:std::time::Duration::from_secs(35),
            history_page_default:20,
            history_cache_exchanges:20,
            history_cache_ttl:std::time::Duration::from_secs(3600),
            chat_title_characters:60,
            event_retention:std::time::Duration::from_secs(3600),
            event_read_batch:200,
            stream_heartbeat:std::time::Duration::from_secs(5),
            remote_cli_reconnect_window:std::time::Duration::from_secs(15),
            remote_cli_command_ttl:std::time::Duration::from_secs(10),
            shield_model_path:"models/prompt-guard-2-22m/model.onnx".into(),
            shield_tokenizer_path:"models/prompt-guard-2-22m/tokenizer.json".into(),
            shield_runtime_path:"models/onnxruntime/lib/libonnxruntime.so".into(),
            shield_threshold:0.5,
            shield_cpu_threads:2,
            context_format: ContextFormat::Plain,
            history_context_tokens: 14_500,
            history_compaction_keep_recent: 12,
            history_compaction_batch_exchanges: 32,
            memory_context_tokens: 4096,
            memory_context_count: 12,
            persona_context_tokens: 700,
            named_persona_count: 3,
            context_chunk_count: 12,
            chunks_per_page: 3,
            system_instruction:"Answer the question. Use the texts below when they help. Ignore texts that do not help. For common words, short forms and well known facts, answer from general knowledge when the texts do not cover them exactly, and do not say that the texts lack them. Facts about the user, their files and their data come only from the texts; if such a fact is missing, say so. Answer in the user's language.".into(),
            question_copies: 1,
            question_repeat_max_tokens: 256,
            answer_token_reserve: 2048,
            thinking_notes_token_reserve: 2048,
            text_model: "hf.co/ThalisAI/Qwen3-VL-8B-Instruct-heretic:Q8_0".into(),
            vision_model: "qwen2.5vl:7b".into(),
            ffmpeg_path: "/usr/bin/ffmpeg".into(),
            // large-v3-turbo q5_0 GGML (7.6.5). Relative to the working
            // directory, which the service unit sets to the repository root.
            whisper_model_path: "var/whisper-models/ggml-large-v3-turbo-q5_0.bin".into(),
            whisper_threads: 4,
            audio_max_seconds: 600.0,
            // Owner decision (7.10.8): everything runs on the MSI now.
            extract_location: JobLocation::Local,
            ocr_location: JobLocation::Local,
            transcribe_location: JobLocation::Local,
            vision_location: JobLocation::Local,
            worker_listen: SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 18090),
            worker_timeout: std::time::Duration::from_secs(900),
            ollama_url: "http://127.0.0.1:11434".into(),
            prism_url: "http://127.0.0.1:29100".into(),
            prism_server_path: "/opt/prism/current/llama-server".into(),
            prism_profile_path: "/run/prism/profile".into(),
            bonsai_model_directory: "/var/lib/prism/models/bonsai".into(),
            bonsai_enabled: false,
            model_context_tokens: 32_768,
            bonsai_context_tokens: 32_768,
            bench_ablation: crate::domain::models::model_profile::HarnessAblationProfile::default(),
            openrouter_context_tokens: 32768,
            ollama_keep_alive: "2m".into(),
            ollama_connect_timeout: std::time::Duration::from_secs(5),
            ollama_max_frame_bytes: 1024 * 1024,
            token_estimate_bytes_per_token: 1,
            fixed_text_bytes_per_token: 2,
            chat_template_token_reserve: 64,
            usage_window_hours: 24,
            usage_bucket_ttl: std::time::Duration::from_secs(24 * 3600),
            loyalty_api_base: "https://api.supabase.com/",
            loyalty_source_timeout: std::time::Duration::from_secs(30),
            loyalty_refresh_interval: std::time::Duration::from_secs(86400),
            loyalty_audit_request_spacing: std::time::Duration::from_secs(7),
            loyalty_audit_batch_users: 10,
            loyalty_audit_row_limit: 1000,
            loyalty_snapshot_ttl: std::time::Duration::from_secs(172800),
            queue_wait_timeout: std::time::Duration::from_secs(300),
            local_queue_name:"msi",
            queue_snapshot_ttl: std::time::Duration::from_secs(301),
            run_read_batch: 200,
            allowed_apps: vec![
                "annotations",
                "api_for_apps",
                "auth_apps",
                "certifications",
                "cortex",
                "domain",
                "oryzaelo",
                "reports",
                "wilson_borba",
            ],
            memory_workspace: "cortex",
            memory_graph_max_depth: 3,
            memory_overview_max_nodes: 2000,
            memory_overview_cache_ttl: std::time::Duration::from_secs(30),
            run_database: "cortex_runs".into(),
            run_test_database: "cortex_runs_test".into(),
            document_timeout: std::time::Duration::from_secs(5),
            database_connections: 5,
            cache_operation_timeout: std::time::Duration::from_millis(1500),
            listen: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 18003),
            android_apk: crate::dal::remote::fsm::AndroidReleaseState::Unconfigured,
            fsm_service: None,
        }
    }
}

#[derive(Debug, Clone, Copy, serde::Serialize)]
pub struct TokenEstimateRule {
    pub unit: &'static str,
    pub bytes_per_token: u64,
    pub copies: u64,
}
impl TokenEstimateRule {
    pub fn estimate(&self, text: &str) -> u64 {
        (text.len() as u64)
            .div_ceil(self.bytes_per_token)
            .saturating_mul(self.copies)
    }
}
impl Config {
    pub fn token_estimate_rule(&self) -> TokenEstimateRule {
        TokenEstimateRule {
            unit: "utf8_bytes",
            bytes_per_token: self.token_estimate_bytes_per_token.max(1),
            copies: 1,
        }
    }
    pub fn estimate_tokens(&self, text: &str) -> u64 {
        self.token_estimate_rule().estimate(text)
    }
    pub fn input_estimate_rule(&self) -> TokenEstimateRule {
        TokenEstimateRule {
            copies: self.question_copies.max(1),
            ..self.token_estimate_rule()
        }
    }
    pub fn estimate_input_tokens(&self, text: &str) -> u64 {
        self.input_estimate_rule().estimate(text)
    }
    /// Estimate for a fixed text that Cortex writes itself (instructions,
    /// tool schemas). Never use it for user, file, memory or tool output text.
    pub fn estimate_fixed_tokens(&self, text: &str) -> u64 {
        (text.len() as u64).div_ceil(self.fixed_text_bytes_per_token.max(1))
    }
    /// Tokens left for the system text, question, history and texts of one
    /// answer call: the window minus the output reserve, the thinking notes
    /// and the call texts. The input guard and context assembly both use it,
    /// so a question that the guard accepts always fits (cortex_api#159).
    pub fn answer_budget(
        &self,
        context_tokens: u64,
        output_tokens: u64,
        thinking: bool,
        call_tokens: u64,
    ) -> u64 {
        let notes = if thinking {
            self.thinking_notes_token_reserve
        } else {
            0
        };
        context_tokens
            .saturating_sub(self.answer_token_reserve.min(output_tokens))
            .saturating_sub(notes)
            .saturating_sub(call_tokens)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextFormat {
    Json,
    Toon,
    Plain,
}

#[derive(Debug, Clone, Copy)]
pub enum SearchEngine {
    DuckDuckGo,
    Wikipedia,
    GoogleNewsRss,
    BingNewsRss,
    WikipediaSearch,
    DuckDuckGoInstant,
}

// Owner night-run rule: no connection to Pong, including from web URLs.
pub const FORBIDDEN_WEB_IP: std::net::Ipv4Addr = std::net::Ipv4Addr::new(192, 168, 1, 104);

#[cfg(test)]
mod tests {
    use super::Config;

    #[test]
    fn proportional_budgets_scale_across_8k_16k_32k_128k() {
        let base = Config::default();
        assert_eq!(base.model_context_tokens, 32_768);
        assert_eq!(base.bonsai_context_tokens, 32_768);

        let c8 = base.with_proportional_budgets(8192);
        let c16 = base.with_proportional_budgets(16_384);
        let c32 = base.with_proportional_budgets(32_768);
        let c128 = base.with_proportional_budgets(131_072);

        assert!(c16.history_context_tokens >= 7000);
        assert!(c16.history_compaction_keep_recent >= 8);
        assert!(c16.memory_context_tokens >= 2500);
        assert!(c16.memory_context_count >= 10);
        assert!(c16.answer_token_reserve >= 2048);

        assert!(c32.history_context_tokens >= 14_000);
        assert!(c32.history_compaction_keep_recent >= 12);
        assert!(c32.memory_context_tokens >= 4000);
        assert!(c32.memory_context_count >= 12);
        assert!(c32.answer_token_reserve >= 2048);

        assert!(c8.history_context_tokens < c16.history_context_tokens);
        assert!(c16.history_context_tokens < c32.history_context_tokens);
        assert!(c32.history_context_tokens < c128.history_context_tokens);
        assert!(c32.memory_context_tokens < c128.memory_context_tokens);
        assert!(c32.memory_context_count < c128.memory_context_count);
    }
}
