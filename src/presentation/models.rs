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
    routing::{get, post},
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
    })).route("/providers/openrouter/validate",post(validate_provider_key)).with_state(config)
}
impl IntoResponse for InputTooLarge {
    fn into_response(self) -> Response {
        response::error(StatusCode::BAD_REQUEST, process_numbers::INPUT_TOKEN_LIMIT)
    }
}

async fn validate_provider_key(
    crate::presentation::UserId(_user): crate::presentation::UserId,
    headers: axum::http::HeaderMap,
) -> Response {
    let key = if headers.get_all("x-cortex-provider-key").iter().count() == 1 {
        headers
            .get("x-cortex-provider-key")
            .and_then(|h| h.to_str().ok())
    } else {
        None
    };
    let Some(key) = key else {
        return response::error(StatusCode::BAD_REQUEST, process_numbers::INVALID_DATA);
    };
    match crate::dal::remote::openrouter::validate_key(key).await {
        Ok(()) => {
            let mut response = Envelope::new(
                "OpenRouter key verified without starting a model",
                serde_json::json!({"provider":"openrouter","verified":true,"model_started":false}),
            )
            .into_response();
            response.headers_mut().insert(
                axum::http::header::CACHE_CONTROL,
                axum::http::HeaderValue::from_static("no-store"),
            );
            response
        }
        Err(error) => response::error(
            StatusCode::BAD_REQUEST,
            crate::presentation::model_error::number(error)
                .unwrap_or(process_numbers::PROVIDER_UNAVAILABLE),
        ),
    }
}
