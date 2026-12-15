use axum::{Json, Router, routing::get};
use serde_json::{Value, json};
pub fn router() -> Router {
    Router::new().route("/version", get(version))
}
/// Running package metadata only. Unknown deployment time remains explicit.
async fn version() -> Json<Value> {
    let deployed_at = std::env::var("DEPLOYED_AT")
        .ok()
        .and_then(|value| chrono::DateTime::parse_from_rfc3339(&value).ok())
        .map(|time| {
            time.with_timezone(&chrono::FixedOffset::east_opt(7 * 3600).expect("valid ICT offset"))
                .to_rfc3339()
        });
    Json(
        json!({"message":{"code":"version_retrieved","text":"Cortex backend version retrieved."},"data":{"app_id":"cortex","version":env!("CARGO_PKG_VERSION"),"deployed_at":deployed_at}}),
    )
}
