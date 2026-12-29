//! Stateless semantic embeddings gateway delegating exclusively to Hippocampus
//! (AS3.AI.SEMANTIC.TOPOLOGY.01: app_api -> cortex-api -> hippocampus-api -> embedder).

use crate::{
    core::process_numbers,
    dal::remote::hippocampus::{EmbeddingBatch, Hippocampus},
    presentation::{
        identity::CallerContext,
        response::{self, Envelope},
    },
};
use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
pub struct EmbedRequest {
    pub app_id: String,
    pub texts: Vec<String>,
    #[serde(default)]
    pub mode: Option<String>,
}

pub fn router(hippocampus: Hippocampus) -> Router {
    Router::new()
        .route("/embeddings", post(embed))
        .with_state(hippocampus)
}

async fn embed(
    State(hippocampus): State<Hippocampus>,
    context: CallerContext,
    Json(body): Json<EmbedRequest>,
) -> Result<Envelope<EmbeddingBatch>, Response> {
    let _caller = context
        .for_app(body.app_id.trim(), false)
        .map_err(IntoResponse::into_response)?;

    if body.texts.is_empty() || body.texts.len() > 128 {
        return Err(response::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            process_numbers::INVALID_DATA,
        ));
    }
    let mode = body
        .mode
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .unwrap_or("query");
    if mode != "query" && mode != "document" {
        return Err(response::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            process_numbers::INVALID_DATA,
        ));
    }
    let mut cleaned = Vec::with_capacity(body.texts.len());
    for text in &body.texts {
        let trimmed = text.trim();
        if trimmed.is_empty() || trimmed.chars().count() > 4096 {
            return Err(response::error(
                StatusCode::UNPROCESSABLE_ENTITY,
                process_numbers::INVALID_DATA,
            ));
        }
        cleaned.push(trimmed.to_owned());
    }

    let batch = hippocampus
        .embed(&cleaned, mode)
        .await
        .map_err(|_| response::error(StatusCode::SERVICE_UNAVAILABLE, process_numbers::EMBEDDINGS_UNAVAILABLE))?;

    Ok(Envelope::new("Embeddings computed", batch))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::config::Config;
    use axum::{body::Body, http::Request};
    use serde_json::{Value, json};
    use tower::ServiceExt;

    #[tokio::test]
    async fn delegates_embeddings_to_hippocampus_and_rejects_bad_requests() {
        let mock_hippo = Router::new().route(
            "/api/v1/embed",
            post(|Json(body): Json<Value>| async move {
                let count = body["texts"].as_array().map(|a| a.len()).unwrap_or(0);
                let vectors: Vec<Vec<f64>> = (0..count).map(|i| vec![i as f64 + 1.0, 0.5]).collect();
                Json(json!({
                    "data": {
                        "model": "embeddinggemma-2:270m-q8_0-text",
                        "model_version": "test-v2",
                        "dimensions": 2,
                        "embeddings": vectors
                    },
                    "pagination": null
                }))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, mock_hippo).await;
        });

        let mut cfg = Config::default();
        cfg.hippocampus_url = format!("http://{addr}");
        let hippo = Hippocampus::new(&cfg).unwrap();
        let app = router(hippo);

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/embeddings")
                    .header("content-type", "application/json")
                    .header("x-uuid", "11111111-2222-3333-4444-555555555555")
                    .body(Body::from(
                        json!({"app_id": "annotations", "texts": ["Pay rent", "Finance"], "mode": "query"}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), 8192).await.unwrap();
        let parsed: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(parsed["data"]["dimensions"], 2);
        assert_eq!(parsed["data"]["embeddings"].as_array().unwrap().len(), 2);

        let bad_mode = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/embeddings")
                    .header("content-type", "application/json")
                    .header("x-uuid", "11111111-2222-3333-4444-555555555555")
                    .body(Body::from(
                        json!({"app_id": "annotations", "texts": ["ok"], "mode": "invalid"}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bad_mode.status(), StatusCode::UNPROCESSABLE_ENTITY);

        server.abort();
    }
}
