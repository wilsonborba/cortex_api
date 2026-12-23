use crate::{
    core::process_numbers,
    domain::{
        models::{extraction::DocumentFile, files::Upload},
        services::{
            events::channel,
            files::{FileProxy, is_audio},
        },
    },
    presentation::{
        identity::CallerContext,
        response::{self, Envelope},
    },
};
use axum::{
    Router,
    extract::{DefaultBodyLimit, Multipart, Path, Query, State, multipart::MultipartRejection},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;
pub fn router(state: FileProxy) -> Router {
    let limit = state.config.file_bytes + state.config.file_form_overhead;
    let batch_limit = crate::domain::services::chat_session::MAX_ATTACHMENTS * limit;
    Router::new()
        .route("/files", post(upload).layer(DefaultBodyLimit::max(limit)))
        .route(
            "/files/batch",
            post(upload_batch).layer(DefaultBodyLimit::max(batch_limit)),
        )
        .route(
            "/voice/transcriptions",
            post(transcribe).layer(DefaultBodyLimit::max(limit)),
        )
        .route("/files/{file_id}/content", get(download))
        .with_state(state)
}
fn status(process: process_numbers::ProcessNumber) -> StatusCode {
    match process.number {
        n if n == process_numbers::FILE_SIZE.number => StatusCode::PAYLOAD_TOO_LARGE,
        n if n == process_numbers::FILE_NOT_FOUND.number => StatusCode::NOT_FOUND,
        n if n == process_numbers::MEMORY_LOAD_FAILED.number
            || n == process_numbers::TEMPORARY_UNAVAILABLE.number =>
        {
            StatusCode::SERVICE_UNAVAILABLE
        }
        _ => StatusCode::BAD_REQUEST,
    }
}
fn transcription_status(process: process_numbers::ProcessNumber) -> StatusCode {
    match process.number {
        n if n == process_numbers::AUDIO_LIMIT.number || n == process_numbers::FILE_SIZE.number => {
            StatusCode::PAYLOAD_TOO_LARGE
        }
        n if n == process_numbers::WRONG_CONTENT_TYPE.number
            || n == process_numbers::FILE_TYPE.number =>
        {
            StatusCode::UNSUPPORTED_MEDIA_TYPE
        }
        n if n == process_numbers::AUDIO_NO_SPEECH.number => StatusCode::UNPROCESSABLE_ENTITY,
        n if n == process_numbers::AUDIO_FAILED.number
            || n == process_numbers::HEAVY_LOAD.number
            || n == process_numbers::QUEUE_FAULT.number
            || n == process_numbers::OLLAMA_FAILED.number
            || n == process_numbers::FILE_WORKER_FAILED.number =>
        {
            StatusCode::SERVICE_UNAVAILABLE
        }
        _ => StatusCode::BAD_REQUEST,
    }
}
fn invalid() -> Response {
    response::error(StatusCode::BAD_REQUEST, process_numbers::INVALID_DATA)
}
/// Multipart fields: `file`, `app_id`, optional `temporary=true`, and an
/// optional paired `selection_kind` / `selection_spec` for temporary uploads.
async fn upload(
    State(state): State<FileProxy>,
    context: CallerContext,
    form: Result<Multipart, MultipartRejection>,
) -> Result<Response, Response> {
    let mut form = form.map_err(|_| invalid())?;
    let (mut file, mut app_id, mut selection_kind, mut selection_spec, mut temporary) =
        (None, None, None, None, false);
    while let Some(field) = form.next_field().await.map_err(|e| {
        if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
            response::error(StatusCode::PAYLOAD_TOO_LARGE, process_numbers::FILE_SIZE)
        } else {
            invalid()
        }
    })? {
        match field.name().unwrap_or_default() {
            "file" if file.is_none() => {
                let name = field.file_name().unwrap_or("upload.bin").to_owned();
                let content_type = field
                    .content_type()
                    .unwrap_or("application/octet-stream")
                    .to_owned();
                let bytes = field.bytes().await.map_err(|e| {
                    if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
                        response::error(StatusCode::PAYLOAD_TOO_LARGE, process_numbers::FILE_SIZE)
                    } else {
                        invalid()
                    }
                })?;
                file = Some(DocumentFile {
                    name,
                    content_type,
                    bytes: Arc::new(bytes.to_vec()),
                });
            }
            "app_id" if app_id.is_none() => {
                app_id = Some(field.text().await.map_err(|_| invalid())?)
            }
            "selection_kind" if selection_kind.is_none() => {
                selection_kind = Some(field.text().await.map_err(|_| invalid())?)
            }
            "selection_spec" if selection_spec.is_none() => {
                selection_spec = Some(field.text().await.map_err(|_| invalid())?)
            }
            // Kept for older clients: every stored upload must now be readable.
            "require_readable" => {
                field
                    .text()
                    .await
                    .map_err(|_| invalid())?
                    .parse::<bool>()
                    .map_err(|_| invalid())?;
            }
            "temporary" => {
                temporary = match field.text().await.map_err(|_| invalid())?.as_str() {
                    "true" => true,
                    "false" => false,
                    _ => return Err(invalid()),
                }
            }
            _ => return Err(invalid()),
        }
    }
    let (Some(file), Some(app_id)) = (file, app_id) else {
        return Err(invalid());
    };
    let caller = context
        .for_app(&app_id, true)
        .map_err(IntoResponse::into_response)?;
    match state
        .upload(
            &caller,
            file,
            temporary,
            selection_kind.as_deref(),
            selection_spec.as_deref(),
        )
        .await
    {
        Ok(Upload::Saved(file_id)) => Ok((
            StatusCode::CREATED,
            Envelope::new("File saved", json!({"file_id": file_id})),
        )
            .into_response()),
        Ok(Upload::NotSaved) => Err(response::error(
            StatusCode::SERVICE_UNAVAILABLE,
            process_numbers::FILE_NOT_SAVED,
        )),
        Err(process) => Err(response::error(status(process), process)),
    }
}

/// Batch upload up to MAX_ATTACHMENTS (10) files in one request (#147).
async fn upload_batch(
    State(state): State<FileProxy>,
    context: CallerContext,
    form: Result<Multipart, MultipartRejection>,
) -> Result<Response, Response> {
    let mut form = form.map_err(|_| invalid())?;
    let mut files = Vec::new();
    let mut app_id = None;
    let mut temporary = false;
    while let Some(field) = form.next_field().await.map_err(|e| {
        if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
            response::error(StatusCode::PAYLOAD_TOO_LARGE, process_numbers::FILE_SIZE)
        } else {
            invalid()
        }
    })? {
        match field.name().unwrap_or_default() {
            "file" | "files" => {
                if files.len() >= crate::domain::services::chat_session::MAX_ATTACHMENTS {
                    return Err(invalid());
                }
                let name = field.file_name().unwrap_or("upload.bin").to_owned();
                let content_type = field
                    .content_type()
                    .unwrap_or("application/octet-stream")
                    .to_owned();
                let bytes = field.bytes().await.map_err(|e| {
                    if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
                        response::error(StatusCode::PAYLOAD_TOO_LARGE, process_numbers::FILE_SIZE)
                    } else {
                        invalid()
                    }
                })?;
                files.push(DocumentFile {
                    name,
                    content_type,
                    bytes: Arc::new(bytes.to_vec()),
                });
            }
            "app_id" if app_id.is_none() => {
                app_id = Some(field.text().await.map_err(|_| invalid())?)
            }
            "temporary" => {
                temporary = match field.text().await.map_err(|_| invalid())?.as_str() {
                    "true" => true,
                    "false" => false,
                    _ => return Err(invalid()),
                }
            }
            "require_readable" => {
                field
                    .text()
                    .await
                    .map_err(|_| invalid())?
                    .parse::<bool>()
                    .map_err(|_| invalid())?;
            }
            _ => return Err(invalid()),
        }
    }
    let Some(app_id) = app_id else {
        return Err(invalid());
    };
    if files.is_empty() {
        return Err(invalid());
    }
    let caller = context
        .for_app(&app_id, true)
        .map_err(IntoResponse::into_response)?;
    let mut file_ids = Vec::with_capacity(files.len());
    for file in files {
        match state.upload(&caller, file, temporary, None, None).await {
            Ok(Upload::Saved(file_id)) => file_ids.push(file_id),
            Ok(Upload::NotSaved) => {
                return Err(response::error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    process_numbers::FILE_NOT_SAVED,
                ));
            }
            Err(process) => return Err(response::error(status(process), process)),
        }
    }
    Ok((
        StatusCode::CREATED,
        Envelope::new("Files saved", json!({"file_ids": file_ids})),
    )
        .into_response())
}
/// Transcribe an audio upload without creating a file or memory record.
/// The owned task deliberately outlives this request future: dropping the HTTP
/// receiver must not cancel native Whisper work while it owns the shared queue.
async fn transcribe(
    State(state): State<FileProxy>,
    context: CallerContext,
    form: Result<Multipart, MultipartRejection>,
) -> Result<Response, Response> {
    let mut form = form.map_err(|error| {
        if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
            response::error(StatusCode::PAYLOAD_TOO_LARGE, process_numbers::FILE_SIZE)
        } else {
            invalid()
        }
    })?;
    let (mut file, mut app_id) = (None, None);
    while let Some(field) = form.next_field().await.map_err(|error| {
        if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
            response::error(StatusCode::PAYLOAD_TOO_LARGE, process_numbers::FILE_SIZE)
        } else {
            invalid()
        }
    })? {
        match field.name().unwrap_or_default() {
            "file" if file.is_none() => {
                let name = field.file_name().unwrap_or("dictation.wav").to_owned();
                let content_type = field
                    .content_type()
                    .unwrap_or("application/octet-stream")
                    .to_owned();
                if name.trim().is_empty() || name.len() > 255 {
                    return Err(invalid());
                }
                let bytes = field.bytes().await.map_err(|error| {
                    if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
                        response::error(StatusCode::PAYLOAD_TOO_LARGE, process_numbers::FILE_SIZE)
                    } else {
                        invalid()
                    }
                })?;
                file = Some(DocumentFile {
                    name,
                    content_type,
                    bytes: Arc::new(bytes.to_vec()),
                });
            }
            "app_id" if app_id.is_none() => {
                app_id = Some(field.text().await.map_err(|_| invalid())?)
            }
            _ => return Err(invalid()),
        }
    }
    let (Some(file), Some(app_id)) = (file, app_id) else {
        return Err(invalid());
    };
    if file.bytes.is_empty() {
        return Err(invalid());
    }
    if file.bytes.len() > state.config.file_bytes {
        return Err(response::error(
            StatusCode::PAYLOAD_TOO_LARGE,
            process_numbers::FILE_SIZE,
        ));
    }
    if !is_audio(&file) {
        return Err(response::error(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            process_numbers::WRONG_CONTENT_TYPE,
        ));
    }
    let caller = context
        .for_app(&app_id, true)
        .map_err(IntoResponse::into_response)?;
    // Dropping a Tokio JoinHandle detaches the task; it does not abort it.
    // The transcriber task therefore owns its caller, input bytes, progress
    // workers, and (inside the existing transcriber) queue lease through EOF.
    let result = tokio::spawn(async move {
        let (events, mut output, event_task) = channel(&state.config, None);
        let output_task = tokio::spawn(async move { while output.recv().await.is_some() {} });
        let result = state
            .transcriber
            .transcribe_voice(&caller, &file.name, file.bytes, &events)
            .await;
        drop(events);
        let _ = event_task.await;
        let _ = output_task.await;
        result
    })
    .await
    .unwrap_or(Err(process_numbers::AUDIO_FAILED));
    match result {
        Ok(result) if result.text.trim().is_empty() => Err(response::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            process_numbers::AUDIO_NO_SPEECH,
        )),
        Ok(result) => Ok((
            StatusCode::OK,
            Envelope::new(
                "Audio transcribed",
                json!({"text": result.text, "segments": result.segments}),
            ),
        )
            .into_response()),
        Err(process) => Err(response::error(transcription_status(process), process)),
    }
}
#[derive(Deserialize)]
struct AppQuery {
    app_id: String,
}
async fn download(
    State(state): State<FileProxy>,
    context: CallerContext,
    Path(file_id): Path<String>,
    Query(query): Query<AppQuery>,
) -> Result<Response, Response> {
    let caller = context
        .for_app(&query.app_id, true)
        .map_err(IntoResponse::into_response)?;
    let file = state
        .download(&caller, &file_id)
        .await
        .map_err(|process| response::error(status(process), process))?;
    let mut response = file.bytes.into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(&file.content_type)
            .unwrap_or(HeaderValue::from_static("application/octet-stream")),
    );
    if let Some(value) = file
        .disposition
        .and_then(|v| HeaderValue::from_str(&v).ok())
    {
        headers.insert(header::CONTENT_DISPOSITION, value);
    }
    Ok(response)
}
