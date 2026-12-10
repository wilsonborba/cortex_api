use crate::{
    core::{config::Config, process_numbers},
    domain::models::model_catalog::{InputTooLarge, ModelsData},
    presentation::response::{self, Envelope},
};
use axum::{
    Router,
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
};
#[derive(serde::Deserialize, Default)]
struct ModelsQuery {
    provider: Option<String>,
}
pub fn router(config: Config) -> Router {
    Router::new().route("/models", get(|State(config): State<Config>, Query(query): Query<ModelsQuery>| async move {
        match query.provider.as_deref() {
            None => Envelope::new("Active model", ModelsData::from(&config)).into_response(),
            Some("openrouter") => match crate::dal::remote::openrouter::catalog(&config).await {
                Ok(models) => Envelope::new("OpenRouter catalog", serde_json::json!({"provider":"openrouter","models":models,"estimate_rule":config.input_estimate_rule()})).into_response(),
                Err(error) => response::error(StatusCode::SERVICE_UNAVAILABLE, crate::presentation::model_error::number(error).unwrap_or(process_numbers::PROVIDER_UNAVAILABLE)),
            },
            Some(_) => response::error(StatusCode::BAD_REQUEST, process_numbers::PROVIDER_MODEL),
        }
    })).with_state(config)
}
impl IntoResponse for InputTooLarge {
    fn into_response(self) -> Response {
        response::error(StatusCode::BAD_REQUEST, process_numbers::INPUT_TOKEN_LIMIT)
    }
}
