use axum::http::StatusCode;
use serde::Serialize;

/// Stable process numbers. Add numbers here. Never reuse a number.
#[derive(Clone, Copy, Debug, Serialize)]
pub struct ProcessNumber {
    pub number: u16,
    pub message: &'static str,
}

pub const NOT_FOUND: ProcessNumber = ProcessNumber {
    number: 1001,
    message: "The route was not found",
};
pub const WRONG_METHOD: ProcessNumber = ProcessNumber {
    number: 1002,
    message: "The method is not allowed",
};
pub const INVALID_DATA: ProcessNumber = ProcessNumber {
    number: 1003,
    message: "The request data is not valid",
};
pub const BAD_JSON: ProcessNumber = ProcessNumber {
    number: 1004,
    message: "The JSON body is not valid",
};
pub const MISSING_USER: ProcessNumber = ProcessNumber {
    number: 1005,
    message: "The x-uuid header is required",
};
pub const WRONG_CONTENT_TYPE: ProcessNumber = ProcessNumber {
    number: 1006,
    message: "The content type is not supported",
};
pub const BODY_TOO_LARGE: ProcessNumber = ProcessNumber {
    number: 1007,
    message: "The request body is too large",
};
pub const SERVER_ERROR: ProcessNumber = ProcessNumber {
    number: 1008,
    message: "The server could not complete the request",
};
pub const UNKNOWN_APP: ProcessNumber = ProcessNumber {
    number: 1009,
    message: "The app_id is not allowed",
};
pub const HEAVY_LOAD: ProcessNumber = ProcessNumber {
    number: 1010,
    message: "The server is under heavy load. Try later",
};
pub const QUEUE_FAULT: ProcessNumber = ProcessNumber {
    number: 1011,
    message: "The local call queue failed",
};
pub const OLLAMA_FAILED: ProcessNumber = ProcessNumber {
    number: 1012,
    message: "The local model call failed",
};
pub const INPUT_TOKEN_LIMIT: ProcessNumber = ProcessNumber {
    number: 1201,
    message: "The input is over the token limit",
};
pub const USAGE_UNAVAILABLE: ProcessNumber = ProcessNumber {
    number: 1013,
    message: "The usage data is not available",
};
pub const SECURITY_BLOCK: ProcessNumber = ProcessNumber {
    number: 1014,
    message: "Are you kidding me, clown?",
};
pub const SECURITY_UNAVAILABLE: ProcessNumber = ProcessNumber {
    number: 1015,
    message: "The input security check is not available",
};
pub const CHAT_NOT_FOUND: ProcessNumber = ProcessNumber {
    number: 1016,
    message: "The chat was not found",
};
pub const HISTORY_FAILED: ProcessNumber = ProcessNumber {
    number: 1017,
    message: "The chat history could not be loaded or changed",
};
pub const OUTPUT_NOT_FOUND: ProcessNumber = ProcessNumber {
    number: 1018,
    message: "The output was not found",
};
pub const MEMORY_SAVE_FAILED: ProcessNumber = ProcessNumber {
    number: 1019,
    message: "The exchange memory could not be saved",
};
pub const WEB_SEARCH_FAILED: ProcessNumber = ProcessNumber {
    number: 1020,
    message: "Web search is not available",
};
pub const WEB_PAGE_TIMEOUT: ProcessNumber = ProcessNumber {
    number: 1021,
    message: "The web page timed out",
};
pub const WEB_PAGE_TOO_LARGE: ProcessNumber = ProcessNumber {
    number: 1022,
    message: "The web page is over the size limit",
};
pub const WEB_PAGE_TYPE: ProcessNumber = ProcessNumber {
    number: 1023,
    message: "The web page is not HTML",
};
pub const WEB_PAGE_FAILED: ProcessNumber = ProcessNumber {
    number: 1024,
    message: "The web page could not be read",
};
pub const WEB_PAGE_TEXT: ProcessNumber = ProcessNumber {
    number: 1025,
    message: "The web page has no readable main text",
};
pub const WEB_TIME_LIMIT: ProcessNumber = ProcessNumber {
    number: 1026,
    message: "The web time limit was reached",
};
pub const WEB_PAGE_LIMIT: ProcessNumber = ProcessNumber {
    number: 1027,
    message: "The web page limit was reached",
};
pub const WEB_ROBOTS_FAILED: ProcessNumber = ProcessNumber {
    number: 1028,
    message: "The web crawl rules could not be loaded",
};
pub const MEMORY_LOAD_FAILED: ProcessNumber = ProcessNumber {
    number: 1029,
    message: "Memory could not be loaded",
};
pub const FILE_TYPE: ProcessNumber = ProcessNumber {
    number: 1030,
    message: "The file type is not supported",
};
pub const FILE_SIZE: ProcessNumber = ProcessNumber {
    number: 1031,
    message: "The file is over the size limit",
};
pub const FILE_EXTRACTION: ProcessNumber = ProcessNumber {
    number: 1032,
    message: "The file text could not be read",
};
pub const FILE_OCR_LIMIT: ProcessNumber = ProcessNumber {
    number: 1033,
    message: "The file is over the OCR page limit",
};
pub const FILE_OCR: ProcessNumber = ProcessNumber {
    number: 1034,
    message: "The file image text could not be read",
};
pub const TEMPORARY_UNAVAILABLE: ProcessNumber = ProcessNumber {
    number: 1035,
    message: "Temporary chat storage is not available",
};
pub const THINKING_TIME_LIMIT: ProcessNumber = ProcessNumber {
    number: 1036,
    message: "The thinking time limit was reached",
};
pub const LOG_LAN_ONLY: ProcessNumber = ProcessNumber {
    number: 1037,
    message: "The live log stream is for the LAN",
};
pub const TELEMETRY_UNAVAILABLE: ProcessNumber = ProcessNumber {
    number: 1038,
    message: "Telemetry data could not be loaded",
};
pub const MEMORY_NODE_NOT_FOUND: ProcessNumber = ProcessNumber {
    number: 1039,
    message: "The memory graph node was not found",
};
pub const FILE_NOT_SAVED: ProcessNumber = ProcessNumber {
    number: 1040,
    message: "The file was not saved",
};
pub const FILE_NOT_FOUND: ProcessNumber = ProcessNumber {
    number: 1041,
    message: "The file was not found",
};
pub const EVENTS_UNAVAILABLE: ProcessNumber = ProcessNumber {
    number: 1042,
    message: "The output events are not available",
};
pub const OUTPUT_NOT_RUNNING: ProcessNumber = ProcessNumber {
    number: 1043,
    message: "The output is not running",
};
pub const CHAT_DELETE_FAILED: ProcessNumber = ProcessNumber {
    number: 1044,
    message: "The chat memories could not be deleted",
};
pub const PERSONA_NOT_FOUND: ProcessNumber = ProcessNumber {
    number: 1045,
    message: "The persona was not found",
};
pub const PERSONA_INVALID: ProcessNumber = ProcessNumber {
    number: 1046,
    message: "The persona data is not valid",
};
pub const PERSONA_UNAVAILABLE: ProcessNumber = ProcessNumber {
    number: 1047,
    message: "Personas could not be loaded or changed",
};
pub const AUDIO_LIMIT: ProcessNumber = ProcessNumber {
    number: 1048,
    message: "The audio is over the 10 minute limit",
};
pub const AUDIO_FAILED: ProcessNumber = ProcessNumber {
    number: 1049,
    message: "The audio could not be transcribed",
};
pub const FILE_WORKER_FAILED: ProcessNumber = ProcessNumber {
    number: 1050,
    message: "The file worker did not answer",
};
pub const REMOTE_SESSION_NOT_FOUND: ProcessNumber = ProcessNumber {
    number: 1051,
    message: "The remote session was not found",
};
pub const REMOTE_SESSION_FORBIDDEN: ProcessNumber = ProcessNumber {
    number: 1052,
    message: "The remote session belongs to another user",
};
pub const REMOTE_APPROVAL_ANSWERED: ProcessNumber = ProcessNumber {
    number: 1053,
    message: "The approval request was already answered",
};
pub const REMOTE_CLI_UNAVAILABLE: ProcessNumber = ProcessNumber {
    number: 1054,
    message: "The remote session store is not available",
};
pub const WEB_SOURCE_BLOCKED: ProcessNumber = ProcessNumber {
    number: 1055,
    message: "The web source blocked access",
};
pub const WEB_RATE_LIMITED: ProcessNumber = ProcessNumber {
    number: 1056,
    message: "The web source rate limit was reached",
};
pub const AGENT_RUN_NOT_FOUND: ProcessNumber = ProcessNumber {
    number: 1057,
    message: "The child run or action was not found",
};
pub const AGENT_RUN_CONFLICT: ProcessNumber = ProcessNumber {
    number: 1058,
    message: "The child run or action is no longer pending",
};
pub const MODEL_UNAVAILABLE: ProcessNumber = ProcessNumber {
    number: 1059,
    message: "The selected model profile is unavailable",
};
pub const EVENT_JOURNAL_UNAVAILABLE: ProcessNumber = ProcessNumber {
    number: 1060,
    message: "The output event journal is unavailable",
};
pub const TOOL_TURN_TIMEOUT: ProcessNumber = ProcessNumber {
    number: 1061,
    message: "The tool turn reached its execution deadline",
};
pub const TOOL_IDLE_TIMEOUT: ProcessNumber = ProcessNumber {
    number: 1062,
    message: "The active tool call stopped reporting progress",
};
pub const AUDIO_NO_SPEECH: ProcessNumber = ProcessNumber {
    number: 1063,
    message: "No speech could be detected in the audio",
};
pub const REMOTE_CHAT_BINDING_CONFLICT: ProcessNumber = ProcessNumber {
    number: 1064,
    message: "The Remote conversation binding changed; refresh and retry",
};
pub const REMOTE_COMMAND_EXPIRED: ProcessNumber = ProcessNumber {
    number: 1065,
    message: "The remote command expired before acknowledgement",
};
pub const ADMIN_REQUIRED: ProcessNumber = ProcessNumber {
    number: 1066,
    message: "Administrator access is required",
};
pub const ANDROID_RELEASE_NOT_FOUND: ProcessNumber = ProcessNumber {
    number: 1067,
    message: "The Android release was not found",
};
pub const ANDROID_RELEASE_CONFLICT: ProcessNumber = ProcessNumber {
    number: 1068,
    message: "The Android release version or active state conflicts with an existing release",
};
pub const TOOL_NO_PROGRESS: ProcessNumber = ProcessNumber {
    number: 1069,
    message: "The model repeated tool actions without new progress",
};
pub const PROVIDER_UNAUTHORIZED: ProcessNumber = ProcessNumber {
    number: 1070,
    message: "OpenRouter refused provider credentials or model access",
};
pub const PROVIDER_CREDITS: ProcessNumber = ProcessNumber {
    number: 1071,
    message: "The OpenRouter account has insufficient credits",
};
pub const PROVIDER_RATE_LIMIT: ProcessNumber = ProcessNumber {
    number: 1072,
    message: "OpenRouter rate limited this request; retry later",
};
pub const PROVIDER_UNAVAILABLE: ProcessNumber = ProcessNumber {
    number: 1073,
    message: "OpenRouter is temporarily unavailable",
};
pub const PROVIDER_PROTOCOL: ProcessNumber = ProcessNumber {
    number: 1074,
    message: "The provider returned an incomplete or invalid response",
};
pub const PROVIDER_MODEL: ProcessNumber = ProcessNumber {
    number: 1075,
    message: "The selected OpenRouter model is unavailable or does not support this request",
};
pub const PROVIDER_OUTPUT_LIMIT: ProcessNumber = ProcessNumber {
    number: 1076,
    message: "The provider reached its output limit; the partial answer is incomplete and no tool request from that response was executed",
};
pub const HISTORY_COMPACTION_INCOMPLETE: ProcessNumber = ProcessNumber {
    number: 1077,
    message: "Earlier history could not be fully summarized; original messages are retained and context coverage may be incomplete",
};
pub const EMBEDDINGS_UNAVAILABLE: ProcessNumber = ProcessNumber {
    number: 1078,
    message: "Semantic embeddings are temporarily unavailable",
};
pub const REGISTRY: &[ProcessNumber] = &[
    EMBEDDINGS_UNAVAILABLE,
    HISTORY_COMPACTION_INCOMPLETE,
    PROVIDER_OUTPUT_LIMIT,
    PROVIDER_UNAUTHORIZED,
    PROVIDER_CREDITS,
    PROVIDER_RATE_LIMIT,
    PROVIDER_UNAVAILABLE,
    PROVIDER_PROTOCOL,
    PROVIDER_MODEL,
    NOT_FOUND,
    WRONG_METHOD,
    INVALID_DATA,
    BAD_JSON,
    MISSING_USER,
    WRONG_CONTENT_TYPE,
    BODY_TOO_LARGE,
    SERVER_ERROR,
    UNKNOWN_APP,
    HEAVY_LOAD,
    QUEUE_FAULT,
    OLLAMA_FAILED,
    INPUT_TOKEN_LIMIT,
    USAGE_UNAVAILABLE,
    SECURITY_BLOCK,
    SECURITY_UNAVAILABLE,
    CHAT_NOT_FOUND,
    HISTORY_FAILED,
    OUTPUT_NOT_FOUND,
    MEMORY_SAVE_FAILED,
    WEB_SEARCH_FAILED,
    WEB_PAGE_TIMEOUT,
    WEB_PAGE_TOO_LARGE,
    WEB_PAGE_TYPE,
    WEB_PAGE_FAILED,
    WEB_PAGE_TEXT,
    WEB_TIME_LIMIT,
    WEB_PAGE_LIMIT,
    WEB_ROBOTS_FAILED,
    MEMORY_LOAD_FAILED,
    FILE_TYPE,
    FILE_SIZE,
    FILE_EXTRACTION,
    FILE_OCR_LIMIT,
    FILE_OCR,
    TEMPORARY_UNAVAILABLE,
    THINKING_TIME_LIMIT,
    LOG_LAN_ONLY,
    TELEMETRY_UNAVAILABLE,
    MEMORY_NODE_NOT_FOUND,
    FILE_NOT_SAVED,
    FILE_NOT_FOUND,
    EVENTS_UNAVAILABLE,
    OUTPUT_NOT_RUNNING,
    CHAT_DELETE_FAILED,
    PERSONA_NOT_FOUND,
    PERSONA_INVALID,
    PERSONA_UNAVAILABLE,
    AUDIO_LIMIT,
    AUDIO_FAILED,
    FILE_WORKER_FAILED,
    REMOTE_SESSION_NOT_FOUND,
    REMOTE_SESSION_FORBIDDEN,
    REMOTE_APPROVAL_ANSWERED,
    REMOTE_CLI_UNAVAILABLE,
    WEB_SOURCE_BLOCKED,
    WEB_RATE_LIMITED,
    AGENT_RUN_NOT_FOUND,
    AGENT_RUN_CONFLICT,
    MODEL_UNAVAILABLE,
    EVENT_JOURNAL_UNAVAILABLE,
    TOOL_TURN_TIMEOUT,
    TOOL_IDLE_TIMEOUT,
    TOOL_NO_PROGRESS,
    AUDIO_NO_SPEECH,
    REMOTE_CHAT_BINDING_CONFLICT,
    REMOTE_COMMAND_EXPIRED,
    ADMIN_REQUIRED,
    ANDROID_RELEASE_NOT_FOUND,
    ANDROID_RELEASE_CONFLICT,
];

pub fn for_status(status: StatusCode) -> ProcessNumber {
    match status {
        StatusCode::NOT_FOUND => NOT_FOUND,
        StatusCode::METHOD_NOT_ALLOWED => WRONG_METHOD,
        StatusCode::UNPROCESSABLE_ENTITY => INVALID_DATA,
        StatusCode::BAD_REQUEST => BAD_JSON,
        StatusCode::UNSUPPORTED_MEDIA_TYPE => WRONG_CONTENT_TYPE,
        StatusCode::PAYLOAD_TOO_LARGE => BODY_TOO_LARGE,
        _ => SERVER_ERROR,
    }
}
