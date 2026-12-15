use crate::{
    dal::local::apple_releases::{AppleRelease, IosChannel},
    domain::services::apple_releases::AppleReleaseReader,
};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::{Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use serde_json::{Value, json};

pub fn router(reader: AppleReleaseReader) -> Router {
    Router::new()
        .route("/downloads/{platform}", get(availability))
        .route("/downloads/{platform}/zip", get(download))
        .with_state(reader)
}
fn allowed(platform: &str) -> bool {
    matches!(platform, "macos-arm64" | "macos-x64" | "ios")
}
fn unavailable() -> Response {
    (StatusCode::SERVICE_UNAVAILABLE,Json(json!({"error":"apple_release_unavailable","message":"Apple release availability cannot be verified"}))).into_response()
}
fn view(platform: &str, release: &AppleRelease) -> Value {
    match release {
        AppleRelease::MacosArm64(r) | AppleRelease::MacosX64(r) => {
            json!({"available":true,"platform":platform,"version":r.version,"build_number":r.build_number,"filename":r.filename,"size_bytes":r.size_bytes,"sha256":r.sha256,"architectures":r.architectures,"minimum_os_version":r.minimum_os_version,"distribution":"developer_id_notarized","download_path":format!("/apps/cortex/v1/downloads/{platform}/zip")})
        }
        AppleRelease::Ios(r) => {
            json!({"available":true,"platform":"ios","version":r.version,"build_number":r.build_number,"distribution":match r.channel{IosChannel::AppStore=>"app_store",IosChannel::Testflight=>"testflight"},"install_url":r.install_url})
        }
    }
}
async fn availability(
    State(reader): State<AppleReleaseReader>,
    Path(platform): Path<String>,
) -> Response {
    if !allowed(&platform) {
        return StatusCode::NOT_FOUND.into_response();
    }
    match reader.release(&platform) {
        Ok(Some(release)) if reader.ready(release).await => {
            Json(json!({"message":"","data":view(&platform,release)})).into_response()
        }
        Ok(None) => Json(json!({"message":"","data":{"available":false,"platform":platform}}))
            .into_response(),
        _ => unavailable(),
    }
}
async fn download(
    State(reader): State<AppleReleaseReader>,
    Path(platform): Path<String>,
    method: Method,
) -> Response {
    if !matches!(platform.as_str(), "macos-arm64" | "macos-x64") {
        return StatusCode::NOT_FOUND.into_response();
    }
    let release = match reader.release(&platform) {
        Ok(Some(release)) => release,
        Ok(None) => return StatusCode::NOT_FOUND.into_response(),
        Err(_) => return unavailable(),
    };
    let mac = match release {
        AppleRelease::MacosArm64(r) | AppleRelease::MacosX64(r) => r,
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    let body = if method == Method::HEAD {
        if !reader.ready(release).await {
            return unavailable();
        }
        axum::body::Body::empty()
    } else {
        match reader.bytes(release).await {
            Ok(body) => body,
            Err(_) => return unavailable(),
        }
    };
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/zip")
        .header(header::CONTENT_LENGTH, mac.size_bytes)
        .header(header::ETAG, format!("\"{}\"", mac.sha256))
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{}\"", mac.filename),
        )
        .header(header::CACHE_CONTROL, "public, max-age=60")
        .header("x-content-type-options", "nosniff")
        .body(body)
        .unwrap_or_else(|_| unavailable())
}
