//! Public execution observations only. Provider thinking and token events never
//! enter this model; payloads are redacted before CouchDB or SSE publication.
use crate::core::logs::Redactor;
use crate::domain::models::execution_ledger::summarize_tool_target;
use crate::domain::models::tools::{
    CommandOutcomeKind, ToolName, ToolRequest, classify_command_output, parse_command_streams,
};
use serde::{Deserialize, Serialize};

pub const SCHEMA: &str = "public_work";
pub const VERSION: i32 = 1;
pub const MAX_DETAIL_BYTES: usize = 32 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PublicWorkPayload {
    pub summary: String,
    pub details: String,
    pub truncated: bool,
    pub original_bytes: u64,
}

fn credential_key(key: &str) -> bool {
    let key = key.to_ascii_lowercase().replace('-', "_");
    [
        "password",
        "passwd",
        "passphrase",
        "secret",
        "token",
        "authorization",
        "cookie",
        "api_key",
        "bearer",
    ]
    .iter()
    .any(|word| key.contains(word))
}

fn safe_arguments(value: &serde_json::Value) -> serde_json::Value {
    use serde_json::Value;
    match value {
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .filter_map(|(key, value)| {
                    // Reasons are not part of the public ToolRequest wire contract.
                    if matches!(
                        key.as_str(),
                        "reason" | "thinking" | "analysis" | "chain_of_thought"
                    ) {
                        return None;
                    }
                    Some((
                        key.clone(),
                        if credential_key(key) {
                            Value::String("[redacted]".into())
                        } else {
                            safe_arguments(value)
                        },
                    ))
                })
                .collect(),
        ),
        Value::Array(values) => {
            let mut redact_next = false;
            Value::Array(
                values
                    .iter()
                    .map(|value| {
                        if redact_next {
                            redact_next = false;
                            return Value::String("[redacted]".into());
                        }
                        if let Some(flag) = value.as_str().filter(|value| value.starts_with('-')) {
                            if flag.len() > 2
                                && (flag.starts_with("-p") || flag.starts_with("-u"))
                                && !flag.starts_with("--")
                            {
                                return Value::String(format!("{}[redacted]", &flag[..2]));
                            }
                            let (name, inline) = flag
                                .split_once('=')
                                .map_or((flag, false), |(name, _)| (name, true));
                            if credential_key(name)
                                || matches!(name, "-u" | "-p" | "--user" | "--proxy-user")
                            {
                                if inline {
                                    return Value::String(format!("{name}=[redacted]"));
                                }
                                redact_next = true;
                            }
                        }
                        safe_arguments(value)
                    })
                    .collect(),
            )
        }
        other => other.clone(),
    }
}

fn public_text(raw: &str, provider_key: Option<&str>) -> String {
    // Strip terminal control strings as a whole before any payload is stored.
    // This includes OSC clipboard/hyperlink escapes and unterminated tails.
    static ESCAPES: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?s)\x1b(?:\[[0-?]*[ -/]*[@-~]|[\]P_^].*?(?:\x07|\x1b\\|$)|.)")
            .expect("static terminal escape pattern")
    });
    let raw = ESCAPES.replace_all(raw, "");
    let raw: String = raw.chars().filter(|c| (!c.is_control() || matches!(c, '\n' | '\t'))
        && !matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')).collect();
    let raw = provider_key
        .filter(|key| !key.is_empty())
        .map_or_else(|| raw.clone(), |key| raw.replace(key, "[redacted]"));
    static PRIVATE_KEYS: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----.*?(?:-----END [A-Z0-9 ]*PRIVATE KEY-----|$)").expect("static PEM pattern")
    });
    let raw = PRIVATE_KEYS.replace_all(&raw, "[private key block withheld]");
    // Header values must be removed before generic keyed-text patterns. A
    // partial replacement of "Bearer"/"Basic" would leave opaque credentials
    // without the prefix that downstream masking uses to recognize them.
    static AUTH_HEADERS: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"(?im)(\b(?:proxy-)?authorization(?:[\\]*["'])?\s*:\s*)[^\r\n]*"#)
            .expect("static authorization header pattern")
    });
    let raw = AUTH_HEADERS.replace_all(&raw, "${1}[redacted]");
    static QUOTED_SECRETS: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"(?i)(["']?(?:password|passwd|passphrase|secret|token|authorization|cookie|api[_-]?key|access[_-]?token|refresh[_-]?token|client[_-]?secret)["']?\s*[:=]\s*)(?:"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|[^\s,;]+)"#).expect("static quoted credential pattern")
    });
    let raw = QUOTED_SECRETS.replace_all(&raw, "${1}[redacted]");
    static COOKIE_HEADERS: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?im)(\b(?:set-cookie|cookie)\s*:\s*)[^\r\n]*")
            .expect("static cookie pattern")
    });
    let raw = COOKIE_HEADERS.replace_all(&raw, "${1}[redacted]");
    static FLAGS: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"(?i)((?:--(?:api[_-]?key|access[_-]?token|refresh[_-]?token|token|password|passwd|passphrase|secret|client[_-]?secret|cookie|authorization|oauth2-bearer|user|proxy-user)|-u|-p)(?:=|\s+)\s*)(?:"[^"\r\n]*"|'[^'\r\n]*'|[^\s,;]+)"#).expect("static argv credential pattern")
    });
    static JSON_FLAGS: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"(?i)(["']--?(?:api[_-]?key|access[_-]?token|refresh[_-]?token|token|password|passwd|passphrase|secret|client[_-]?secret|cookie|authorization|oauth2-bearer|user|proxy-user|u)["']\s*,\s*)(?:"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*')"#)
            .expect("static JSON argv credential pattern")
    });
    let raw = JSON_FLAGS.replace_all(&raw, "${1}\"[redacted]\"");
    static SHORT_FLAGS: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"(?m)(^|[\s"'])(-[up])([^\s"',;\]]+)"#)
            .expect("static short credential pattern")
    });
    let raw = SHORT_FLAGS.replace_all(&raw, "${1}${2}[redacted]");
    let raw = FLAGS.replace_all(&raw, "${1}[redacted]");
    let redactor = Redactor::from_environment();
    let text = raw
        .lines()
        .map(|line| redactor.clean(line))
        .collect::<Vec<_>>()
        .join("\n");
    static KEYS: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?:sk-[A-Za-z0-9_-]{12,}|gh[pousr]_[A-Za-z0-9]{16,})")
            .expect("static key pattern")
    });
    KEYS.replace_all(&text, "[redacted]").into_owned()
}

fn bounded(text: String) -> (String, bool, u64) {
    let original = text.len();
    if original <= MAX_DETAIL_BYTES {
        return (text, false, original as u64);
    }
    let mut head = MAX_DETAIL_BYTES / 2 - 80;
    let mut tail = original - (MAX_DETAIL_BYTES / 2 - 80);
    while !text.is_char_boundary(head) {
        head -= 1;
    }
    while !text.is_char_boundary(tail) {
        tail += 1;
    }
    let omitted = tail - head;
    (
        format!(
            "{}\n… Work preview omitted {omitted} UTF-8 bytes …\n{}",
            &text[..head],
            &text[tail..]
        ),
        true,
        original as u64,
    )
}

impl PublicWorkPayload {
    pub fn new(summary: &str, details: &str, provider_key: Option<&str>) -> Self {
        let summary = public_text(summary, provider_key)
            .chars()
            .take(300)
            .collect();
        let (details, truncated, original_bytes) = bounded(public_text(details, provider_key));
        Self {
            summary,
            details,
            truncated,
            original_bytes,
        }
    }

    pub fn proposal(request: &ToolRequest, provider_key: Option<&str>) -> Self {
        if sensitive_request(request) {
            return Self::new(
                &format!("Protected operation · {}", request.name.as_str()),
                "Sensitive file operation; content details withheld from public work history.",
                provider_key,
            );
        }
        let safe_args = safe_arguments(&request.arguments);
        let safe_req = ToolRequest {
            call_id: request.call_id,
            name: request.name,
            arguments: safe_args.clone(),
            reason: None,
        };
        let target = summarize_tool_target(&safe_req);
        let summary = match request.name {
            ToolName::RunCommand => {
                if safe_args.get("background").and_then(|v| v.as_bool()) == Some(true) {
                    format!("Start background process: {target}")
                } else {
                    format!("Run {target}")
                }
            }
            ToolName::ViewFile => format!("Read {target}"),
            ToolName::GrepSearch => format!("Search workspace for \"{target}\""),
            ToolName::ReplaceFileContent => format!("Update {target}"),
            ToolName::ProcessStatus => format!("Check process {target}"),
            ToolName::ProcessStop => format!("Stop process {target}"),
            ToolName::ListAccountConversations => {
                format!("List account conversations ({target})")
            }
            ToolName::ListAccountFiles => "List account files".to_owned(),
            ToolName::SearchMemory => format!("Search memory for \"{target}\""),
            ToolName::WebSearch => format!("Search web for \"{target}\""),
            ToolName::InvokeSubagent => "Run bounded subtask".to_owned(),
            ToolName::RequestDecision => "Request user decision".to_owned(),
        };
        Self::new(
            &summary,
            &serde_json::to_string_pretty(&safe_args).unwrap_or_default(),
            provider_key,
        )
    }

    pub fn observed(request: &ToolRequest, output: &str, provider_key: Option<&str>) -> Self {
        if sensitive_request(request) {
            return Self::new(
                &format!("Protected operation result · {}", request.name.as_str()),
                "Sensitive file operation; result content withheld from public work history.",
                provider_key,
            );
        }
        let safe_args = safe_arguments(&request.arguments);
        let safe_req = ToolRequest {
            call_id: request.call_id,
            name: request.name,
            arguments: safe_args,
            reason: None,
        };
        let target = summarize_tool_target(&safe_req);
        let parsed = classify_command_output(request, output);
        let streams = parse_command_streams(output);
        let failed = parsed.outcome_kind.counts_as_failure();
        let summary = match request.name {
            ToolName::RunCommand => match parsed.outcome_kind {
                CommandOutcomeKind::Success => format!("Ran {target}"),
                CommandOutcomeKind::NoMatches => format!("Checked {target} (no matches)"),
                CommandOutcomeKind::ProcessRunning => {
                    let pid = streams
                        .pid
                        .map_or_else(String::new, |p| format!(" (PID {p})"));
                    format!("Started background {target}{pid}")
                }
                _ => {
                    if let Some(code) = parsed.exit_code {
                        format!("Command failed (exit {code}): {target}")
                    } else {
                        format!("Command failed: {target}")
                    }
                }
            },
            ToolName::ViewFile => {
                if failed {
                    format!("Read failed: {target}")
                } else {
                    format!("Read {target}")
                }
            }
            ToolName::GrepSearch => {
                if failed {
                    format!("Search failed: \"{target}\"")
                } else {
                    format!("Searched workspace for \"{target}\"")
                }
            }
            ToolName::ReplaceFileContent => {
                if failed {
                    format!("Update failed: {target}")
                } else {
                    format!("Updated {target}")
                }
            }
            ToolName::ProcessStatus => format!("Checked process {target}"),
            ToolName::ProcessStop => format!("Stopped process {target}"),
            ToolName::ListAccountConversations => {
                if failed {
                    "List account conversations failed".to_owned()
                } else {
                    "Listed account conversations".to_owned()
                }
            }
            ToolName::ListAccountFiles => {
                if failed {
                    "List account files failed".to_owned()
                } else {
                    "Listed account files".to_owned()
                }
            }
            ToolName::SearchMemory => {
                if failed {
                    format!("Memory search failed: \"{target}\"")
                } else {
                    format!("Searched memory for \"{target}\"")
                }
            }
            ToolName::WebSearch => {
                if failed {
                    format!("Web search failed: \"{target}\"")
                } else {
                    format!("Searched web for \"{target}\"")
                }
            }
            ToolName::InvokeSubagent => {
                if failed {
                    "Subtask failed".to_owned()
                } else {
                    "Completed subtask".to_owned()
                }
            }
            ToolName::RequestDecision => "Recorded user decision".to_owned(),
        };
        Self::new(&summary, output, provider_key)
    }

    pub fn commentary(
        text: &str,
        source: crate::domain::models::events::CommentarySource,
        related_call_id: Option<uuid::Uuid>,
        provider_key: Option<&str>,
    ) -> Self {
        let first_line = text
            .lines()
            .find(|line| !line.trim().is_empty())
            .unwrap_or("Execution commentary")
            .trim();
        let summary: String = first_line.chars().take(160).collect();
        let details = serde_json::json!({
            "source": source,
            "related_call_id": related_call_id,
            "text": text,
        })
        .to_string();
        Self::new(&summary, &details, provider_key)
    }

    pub fn valid(&self) -> bool {
        !self.summary.is_empty()
            && self.summary.chars().count() <= 300
            && self.details.len() <= MAX_DETAIL_BYTES
            && if self.truncated {
                self.original_bytes > MAX_DETAIL_BYTES as u64
                    && self.details.contains("Work preview omitted")
            } else {
                self.original_bytes == self.details.len() as u64
            }
    }
}

fn sensitive_path(path: &str) -> bool {
    let path = path.to_ascii_lowercase().replace('\\', "/");
    let name = path.rsplit('/').next().unwrap_or(&path);
    name == ".env"
        || name.starts_with(".env.")
        || matches!(
            name,
            "id_rsa"
                | "id_ecdsa"
                | "id_ed25519"
                | "credentials"
                | "credentials.json"
                | "providers_api_keys.txt"
                | "pwd.txt"
                | "passwords.txt"
        )
        || name.ends_with(".pem")
        || name.ends_with(".key")
        || name.ends_with(".p12")
        || name.ends_with(".pfx")
        || name.starts_with("service-account")
        || name.contains("secret")
        || path.starts_with(".ssh/")
        || path.contains("/.ssh/")
        || path.contains("/.aws/credentials")
        || path.contains("/.config/gcloud/")
}

fn sensitive_request(request: &ToolRequest) -> bool {
    request
        .arguments
        .get("path")
        .and_then(|v| v.as_str())
        .is_some_and(sensitive_path)
        || request
            .arguments
            .get("paths")
            .and_then(|v| v.as_array())
            .is_some_and(|paths| paths.iter().filter_map(|v| v.as_str()).any(sensitive_path))
        || request
            .arguments
            .get("argv")
            .and_then(|v| v.as_array())
            .is_some_and(|args| {
                args.iter().filter_map(|v| v.as_str()).any(|argument| {
                    sensitive_path(argument)
                        || argument
                            .split(|c: char| c.is_whitespace() || "\"'`();{}[]<>=|,&".contains(c))
                            .filter(|part| !part.is_empty())
                            .any(sensitive_path)
                })
            })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn opaque_authorization_headers_are_removed_before_keyed_redaction() {
        for (raw, sentinel) in [
            ("Authorization: Bearer OPAQUE-BEARER-42", "OPAQUE-BEARER-42"),
            ("Authorization: Basic OPAQUE-BASIC-42", "OPAQUE-BASIC-42"),
            (
                "Authorization: Digest username=demo,response=OPAQUE-DIGEST-42",
                "OPAQUE-DIGEST-42",
            ),
            (
                "Proxy-Authorization: Bearer OPAQUE-PROXY-42",
                "OPAQUE-PROXY-42",
            ),
            (
                r#"{"Authorization":"Bearer OPAQUE-JSON-42"}"#,
                "OPAQUE-JSON-42",
            ),
            (
                r#"{"proxy-authorization":"Basic OPAQUE-PROXY-JSON-42"}"#,
                "OPAQUE-PROXY-JSON-42",
            ),
            (
                r#"["curl","-H","Authorization: Bearer OPAQUE-CURL-42"]"#,
                "OPAQUE-CURL-42",
            ),
            (
                r#"curl --proxy-header 'Proxy-Authorization: Digest response=OPAQUE-CURL-PROXY-42'"#,
                "OPAQUE-CURL-PROXY-42",
            ),
            (
                r#"{\"Authorization\":\"Bearer OPAQUE-ESCAPED-42\"}"#,
                "OPAQUE-ESCAPED-42",
            ),
        ] {
            let payload = PublicWorkPayload::new("Observed executor result", raw, None);
            assert!(
                !serde_json::to_string(&payload).unwrap().contains(sentinel),
                "leaked {sentinel}"
            );
        }
    }

    #[test]
    fn common_credential_files_and_relative_ssh_reads_withhold_unknown_contents() {
        for path in [
            "pwd.txt",
            "passwords.txt",
            ".ssh/config",
            ".ssh/id_ed25519",
            "./.ssh/known_hosts",
            "/tmp/pwd.txt",
        ] {
            let request = ToolRequest {
                call_id: uuid::Uuid::new_v4(),
                name: crate::domain::models::tools::ToolName::ViewFile,
                arguments: serde_json::json!({"path":path}),
                reason: None,
            };
            let payload =
                PublicWorkPayload::observed(&request, "OPAQUE-UNLABELLED-FILE-CONTENT", None);
            assert!(
                !serde_json::to_string(&payload)
                    .unwrap()
                    .contains("OPAQUE-UNLABELLED-FILE-CONTENT"),
                "leaked {path}"
            );
        }
    }

    #[test]
    fn shell_sensitive_reads_and_returned_json_argv_withhold_credentials() {
        let request = ToolRequest {
            call_id: uuid::Uuid::new_v4(),
            name: crate::domain::models::tools::ToolName::RunCommand,
            arguments: serde_json::json!({"cwd":".","argv":["sh","-c","cat '/tmp/.env'"]}),
            reason: None,
        };
        assert!(
            PublicWorkPayload::observed(&request, "UNLABELLED-PRIVATE-ENV-VALUE", None)
                .details
                .contains("withheld")
        );
        let shown = PublicWorkPayload::new(
            "Observed",
            r#"["--token","PRIVATE-ARRAY-TOKEN"] -pPRIVATE-PASSWORD -uPRIVATE-USER --token PRIVATE-PLAIN-TOKEN"#,
            None,
        );
        for private in [
            "PRIVATE-ARRAY-TOKEN",
            "PRIVATE-PASSWORD",
            "PRIVATE-USER",
            "PRIVATE-PLAIN-TOKEN",
        ] {
            assert!(!shown.details.contains(private));
        }
    }

    #[test]
    fn preserves_real_diff_lines_and_redacts_before_bounding() {
        let payload = PublicWorkPayload::new(
            "Observed executor result",
            "Updated README.md\n@@ -2,1 +2,1 @@\n- staging\n+ production\napi_key=very-private\nBearer hidden-bearer\nexact-device-key\n",
            Some("exact-device-key"),
        );
        assert!(
            payload
                .details
                .contains("@@ -2,1 +2,1 @@\n- staging\n+ production")
        );
        assert!(!payload.details.contains("very-private"));
        assert!(!payload.details.contains("hidden-bearer"));
        assert!(!payload.details.contains("exact-device-key"));
        assert!(payload.valid());
    }
    #[test]
    fn long_unicode_result_has_exact_visible_omission_and_tail() {
        let raw = format!("{}\nactual stderr tail", "ไทย\n".repeat(8000));
        let payload = PublicWorkPayload::new("Observed", &raw, None);
        assert!(payload.truncated && payload.valid());
        assert!(payload.details.contains("Work preview omitted"));
        assert!(payload.details.ends_with("actual stderr tail"));
        assert_eq!(payload.original_bytes, raw.len() as u64);
    }

    #[test]
    fn quoted_json_pem_cookie_and_argv_never_reach_payload_or_sse_json() {
        let raw = concat!(
            "{\"api_key\":\"json-key-value\",\"refresh_token\":\"json-refresh-value\"}\n",
            "Cookie: sid=cookie-one; csrf=cookie-two\nCookie: legacy=cookie-three; other=cookie-four\n",
            "-----BEGIN RSA PRIVATE KEY-----\nprivate-body-one\nprivate-body-two\n-----END RSA PRIVATE KEY-----\n",
            "--password paired-password --api-key=inline-key --oauth2-bearer bearer-value\n",
            "-----BEGIN OPENSSH PRIVATE KEY-----\nincomplete-private-body"
        );
        let payload = PublicWorkPayload::new("Observed", raw, None);
        let wire = serde_json::to_string(&payload).unwrap();
        for secret in [
            "json-key-value",
            "json-refresh-value",
            "cookie-one",
            "cookie-two",
            "cookie-three",
            "cookie-four",
            "private-body-one",
            "private-body-two",
            "paired-password",
            "inline-key",
            "bearer-value",
            "incomplete-private-body",
        ] {
            assert!(
                !wire.contains(secret),
                "Public storage/SSE payload retained a synthetic credential"
            );
        }
        assert!(wire.contains("withheld") && payload.valid());
    }

    #[test]
    fn argv_pairs_are_masked_and_sensitive_reads_withhold_unrecognizable_content() {
        use crate::domain::models::tools::ToolName;
        let request = ToolRequest {
            call_id: uuid::Uuid::new_v4(),
            name: ToolName::RunCommand,
            arguments: serde_json::json!({"cwd":"/workspace","argv":["client","--api-key","plain-unpatterned-key","--cookie=sid=inline-cookie;csrf=inline-csrf","--user","user:private-pass"]}),
            reason: None,
        };
        let serialized =
            serde_json::to_string(&PublicWorkPayload::proposal(&request, None)).unwrap();
        for secret in [
            "plain-unpatterned-key",
            "inline-cookie",
            "inline-csrf",
            "private-pass",
        ] {
            assert!(!serialized.contains(secret));
        }
        let request = ToolRequest {
            call_id: uuid::Uuid::new_v4(),
            name: ToolName::ViewFile,
            arguments: serde_json::json!({"path":"/workspace/.env","start_line":5}),
            reason: Some("never persist this private reason".into()),
        };
        let payload =
            PublicWorkPayload::observed(&request, "arbitrary-unpatterned-private-material", None);
        assert!(
            !payload
                .details
                .contains("arbitrary-unpatterned-private-material")
        );
        assert!(payload.details.contains("withheld"));
        assert!(
            !serde_json::to_string(&PublicWorkPayload::proposal(&request, None))
                .unwrap()
                .contains("private reason")
        );
    }

    #[test]
    fn proposal_observed_and_commentary_use_human_readable_summaries() {
        use crate::domain::models::events::CommentarySource;
        let search_req = ToolRequest {
            call_id: uuid::Uuid::new_v4(),
            name: ToolName::WebSearch,
            arguments: serde_json::json!({"query": "gta 6"}),
            reason: None,
        };
        let p = PublicWorkPayload::proposal(&search_req, None);
        assert_eq!(p.summary, "Search web for \"gta 6\"");
        assert!(p.valid());

        let o = PublicWorkPayload::observed(&search_req, "{\"hits\":[]}", None);
        assert_eq!(o.summary, "Searched web for \"gta 6\"");
        assert!(o.valid());

        let run_req = ToolRequest {
            call_id: uuid::Uuid::new_v4(),
            name: ToolName::RunCommand,
            arguments: serde_json::json!({"cwd": "/tmp", "argv": ["python3", "-m", "http.server", "8000"]}),
            reason: None,
        };
        let ro = PublicWorkPayload::observed(&run_req, "exit code: 0\n\nstdout:\nok\n", None);
        assert_eq!(ro.summary, "Ran python3 -m http.server 8000");

        let c = PublicWorkPayload::commentary(
            "Searching public web sources for \"gta 6\".",
            CommentarySource::HarnessGrounded,
            Some(search_req.call_id),
            None,
        );
        assert!(c.summary.contains("Searching public web sources"));
        assert!(c.details.contains("harness_grounded"));
        assert!(c.valid());
    }
}
