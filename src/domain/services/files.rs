use crate::{
    core::{
        config::Config,
        process_numbers::{self, ProcessNumber},
    },
    dal::remote::hippocampus::Hippocampus,
    domain::{
        models::{
            context::ContextText,
            extraction::{AudioRange, DocumentFile, FileSelection, TextRange},
            files::{FileContent, FileMemory, Upload},
            identity::Caller,
            memory_graph::GraphError,
            temporary::TemporaryFile,
        },
        services::{events::channel, extraction::DocumentExtractor, temporary::TemporaryChats},
    },
};
use base64::Engine;
#[derive(Clone)]
pub struct FileProxy {
    pub hippocampus: Hippocampus,
    pub extractor: DocumentExtractor,
    pub transcriber: std::sync::Arc<dyn crate::domain::services::transcription::AudioTranscriber>,
    pub temporary: TemporaryChats,
    pub config: Config,
}
const AUDIO_EXTENSIONS: [&str; 7] = ["opus", "ogg", "oga", "mp3", "wav", "m4a", "flac"];
/// Video containers whose audio track ffmpeg can decode for Whisper.
const VIDEO_EXTENSIONS: [&str; 7] = ["mp4", "m4v", "mov", "webm", "mkv", "avi", "3gp"];
const MAX_SELECTION_SPEC_BYTES: usize = 2000;
const MAX_SELECTION_RANGES: usize = 100;
const MAX_SELECTED_PDF_PAGES: u64 = 100;
pub(crate) fn is_audio(file: &DocumentFile) -> bool {
    file.content_type.to_ascii_lowercase().starts_with("audio/")
        || file
            .name
            .rsplit_once('.')
            .is_some_and(|(_, ext)| AUDIO_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
}
/// Audio files and video containers: the spoken content is transcribed.
pub(crate) fn is_media(file: &DocumentFile) -> bool {
    is_audio(file)
        || file.content_type.to_ascii_lowercase().starts_with("video/")
        || file
            .name
            .rsplit_once('.')
            .is_some_and(|(_, ext)| VIDEO_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
}
fn lookup_error(error: GraphError) -> ProcessNumber {
    match error {
        GraphError::Unavailable => process_numbers::MEMORY_LOAD_FAILED,
        GraphError::Invalid | GraphError::NotFound => process_numbers::FILE_NOT_FOUND,
    }
}
fn invalid_selection() -> ProcessNumber {
    process_numbers::INVALID_DATA
}
fn parse_pair(spec: &str) -> Result<(usize, usize), ProcessNumber> {
    let (start, end) = spec.split_once('-').ok_or_else(invalid_selection)?;
    if end.contains('-') {
        return Err(invalid_selection());
    }
    let start = start.parse::<usize>().map_err(|_| invalid_selection())?;
    let end = end.parse::<usize>().map_err(|_| invalid_selection())?;
    if start >= end {
        return Err(invalid_selection());
    }
    Ok((start, end))
}
fn parse_selection(
    file: &DocumentFile,
    kind: Option<&str>,
    spec: Option<&str>,
) -> Result<Option<FileSelection>, ProcessNumber> {
    let (Some(kind), Some(spec)) = (kind, spec) else {
        if kind.is_some() || spec.is_some() {
            return Err(invalid_selection());
        }
        return Ok(None);
    };
    if spec.len() > MAX_SELECTION_SPEC_BYTES {
        return Err(invalid_selection());
    }
    let content_type = file
        .content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    match kind {
        "all" if spec.is_empty() => {
            if content_type.starts_with("text/")
                || crate::dal::local::office::format(&file.name, &content_type).is_some()
                || content_type == "application/pdf"
                || content_type
                    == "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
                || content_type.starts_with("image/")
                || is_media(file)
            {
                Ok(Some(FileSelection::All))
            } else {
                Err(process_numbers::FILE_TYPE)
            }
        }
        "pages" if content_type == "application/pdf" => {
            let items: Vec<_> = spec.split(',').collect();
            if items.is_empty() || items.len() > MAX_SELECTION_RANGES {
                return Err(invalid_selection());
            }
            let mut ranges = Vec::with_capacity(items.len());
            let mut selected_page_count = 0u64;
            let mut previous_page_end = None;
            for item in items {
                let (start, end) = if item.contains('-') {
                    let (start, end) = item.split_once('-').ok_or_else(invalid_selection)?;
                    if end.contains('-') {
                        return Err(invalid_selection());
                    }
                    (
                        start.parse::<u32>().map_err(|_| invalid_selection())?,
                        end.parse::<u32>().map_err(|_| invalid_selection())?,
                    )
                } else {
                    let page = item.parse::<u32>().map_err(|_| invalid_selection())?;
                    (page, page)
                };
                if start == 0 || end < start {
                    return Err(invalid_selection());
                }
                if previous_page_end.is_some_and(|previous| start <= previous) {
                    return Err(invalid_selection());
                }
                previous_page_end = Some(end);
                selected_page_count = selected_page_count
                    .checked_add(u64::from(end) - u64::from(start) + 1)
                    .ok_or_else(invalid_selection)?;
                if selected_page_count > MAX_SELECTED_PDF_PAGES {
                    return Err(invalid_selection());
                }
                ranges.push(start..=end);
            }
            Ok(Some(FileSelection::PdfPages(ranges)))
        }
        "passages" if content_type.starts_with("text/") => {
            let items: Vec<_> = spec.split(',').collect();
            if items.is_empty() || items.len() > MAX_SELECTION_RANGES {
                return Err(invalid_selection());
            }
            let mut ranges = Vec::with_capacity(items.len());
            let mut previous_end = None;
            for item in items {
                let (page, offsets) = item.split_once(':').ok_or_else(invalid_selection)?;
                if page != "p1" {
                    return Err(invalid_selection());
                }
                let (start, end) = parse_pair(offsets)?;
                if previous_end.is_some_and(|previous| start < previous) {
                    return Err(invalid_selection());
                }
                previous_end = Some(end);
                ranges.push(TextRange {
                    start_utf16: start,
                    end_utf16: end,
                });
            }
            Ok(Some(FileSelection::TextPassages(ranges)))
        }
        "intervals" if is_media(file) => {
            let items: Vec<_> = spec
                .strip_prefix("ms:")
                .ok_or_else(invalid_selection)?
                .split(',')
                .collect();
            if items.is_empty() || items.len() > MAX_SELECTION_RANGES {
                return Err(invalid_selection());
            }
            let mut ranges = Vec::with_capacity(items.len());
            let mut previous_end = None;
            for item in items {
                let (start_ms, end_ms) = parse_pair(item)?;
                let start_ms = u64::try_from(start_ms).map_err(|_| invalid_selection())?;
                let end_ms = u64::try_from(end_ms).map_err(|_| invalid_selection())?;
                if previous_end.is_some_and(|previous| start_ms < previous) {
                    return Err(invalid_selection());
                }
                previous_end = Some(end_ms);
                ranges.push(AudioRange { start_ms, end_ms });
            }
            Ok(Some(FileSelection::AudioIntervals(ranges)))
        }
        _ => Err(invalid_selection()),
    }
}
fn utf16_offset_to_byte(text: &str, target: usize) -> Option<usize> {
    let mut units = 0usize;
    for (byte, ch) in text.char_indices() {
        if units == target {
            return Some(byte);
        }
        let next = units.checked_add(ch.len_utf16())?;
        if target > units && target < next {
            return None;
        }
        units = next;
    }
    (units == target).then_some(text.len())
}
fn select_text_passages(bytes: &[u8], ranges: &[TextRange]) -> Result<Vec<String>, ProcessNumber> {
    let decoded = std::str::from_utf8(bytes).map_err(|_| invalid_selection())?;
    let decoded = decoded.strip_prefix('\u{feff}').unwrap_or(decoded);
    let text = decoded.replace("\r\n", "\n").replace('\r', "\n");
    let mut previous_end = None;
    ranges
        .iter()
        .map(|range| {
            if range.end_utf16 <= range.start_utf16 {
                return Err(invalid_selection());
            }
            if previous_end.is_some_and(|previous| range.start_utf16 < previous) {
                return Err(invalid_selection());
            }
            previous_end = Some(range.end_utf16);
            let start =
                utf16_offset_to_byte(&text, range.start_utf16).ok_or_else(invalid_selection)?;
            let end = utf16_offset_to_byte(&text, range.end_utf16).ok_or_else(invalid_selection)?;
            if end <= start {
                return Err(invalid_selection());
            }
            Ok(text[start..end].to_owned())
        })
        .collect()
}

fn temporary_image_content(
    file: TemporaryFile,
    max_bytes: usize,
) -> Result<FileContent, ProcessNumber> {
    let content_type = file.content_type.trim();
    if !content_type.to_ascii_lowercase().starts_with("image/") {
        return Err(process_numbers::FILE_NOT_FOUND);
    }
    let encoded = file.image.ok_or(process_numbers::FILE_NOT_FOUND)?;
    let max_encoded = max_bytes.div_ceil(3).saturating_mul(4);
    if encoded.len() > max_encoded {
        return Err(process_numbers::TEMPORARY_UNAVAILABLE);
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|_| process_numbers::TEMPORARY_UNAVAILABLE)?;
    if bytes.len() > max_bytes {
        return Err(process_numbers::TEMPORARY_UNAVAILABLE);
    }
    Ok(FileContent {
        content_type: content_type.to_owned(),
        disposition: None,
        bytes,
    })
}

impl FileProxy {
    /// Extract the text once, then save the file and text in one Hippocampus
    /// call. A temporary chat file stays in Redis only (17.4).
    pub async fn upload(
        &self,
        caller: &Caller,
        file: DocumentFile,
        temporary: bool,
        selection_kind: Option<&str>,
        selection_spec: Option<&str>,
    ) -> Result<Upload, ProcessNumber> {
        if file.bytes.len() > self.config.file_bytes {
            return Err(process_numbers::FILE_SIZE);
        }
        let mut file = file;
        // Browsers and Android document providers sometimes report only the container MIME.
        let ext = std::path::Path::new(&file.name)
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if matches!(
            file.content_type.as_str(),
            "" | "application/octet-stream" | "application/zip" | "application/x-ole-storage"
        ) {
            let mime = match ext.as_str() {
                "pdf" => Some("application/pdf"),
                "docx" => {
                    Some("application/vnd.openxmlformats-officedocument.wordprocessingml.document")
                }
                "jpg" | "jpeg" => Some("image/jpeg"),
                "png" => Some("image/png"),
                "webp" => Some("image/webp"),
                "gif" => Some("image/gif"),
                "bmp" => Some("image/bmp"),
                "heic" => Some("image/heic"),
                "heif" => Some("image/heif"),
                _ => crate::dal::local::office::mime(&ext),
            };
            if let Some(mime) = mime {
                file.content_type = mime.to_owned();
            }
        }
        let selection = parse_selection(&file, selection_kind, selection_spec)?;
        if selection.is_some() && !temporary {
            return Err(invalid_selection());
        }
        // Upload has no output stream, so the progress events are dropped.
        let (events, _, _) = channel(&self.config, None);
        let is_image = file.content_type.to_ascii_lowercase().starts_with("image/");
        let mut pages = Vec::new();
        let mut text = String::new();
        match selection {
            None => {
                // A stored file must be readable by the model; fail loudly otherwise.
                if !is_image {
                    if is_media(&file) {
                        text = self
                            .transcriber
                            .transcribe(caller, &file.name, file.bytes.clone(), &events)
                            .await?;
                        if text.trim().is_empty() {
                            return Err(process_numbers::AUDIO_NO_SPEECH);
                        }
                    } else {
                        let extracted = self.extractor.extract(file.clone(), &events).await;
                        if let Some(error) = extracted.error {
                            return Err(error);
                        }
                        text = extracted.text();
                    }
                }
                if !is_image && text.trim().is_empty() {
                    return Err(process_numbers::FILE_EXTRACTION);
                }
                if !text.is_empty() {
                    pages.push(ContextText {
                        label: file.name.clone(),
                        source: None,
                        text: text.clone(),
                    });
                }
            }
            Some(FileSelection::All) => {
                if !is_image {
                    if is_media(&file) {
                        text = self
                            .transcriber
                            .transcribe(caller, &file.name, file.bytes.clone(), &events)
                            .await?;
                    } else {
                        let extracted = self.extractor.extract(file.clone(), &events).await;
                        if let Some(error) = extracted.error {
                            return Err(error);
                        }
                        text = extracted.text();
                    }
                }
                if !text.is_empty() {
                    pages.push(ContextText {
                        label: file.name.clone(),
                        source: None,
                        text: text.clone(),
                    });
                }
            }
            Some(FileSelection::PdfPages(ranges)) => {
                let extracted = self
                    .extractor
                    .extract_pdf_pages(file.clone(), &events, Some(ranges.clone()))
                    .await;
                if let Some(error) = extracted.error {
                    return Err(error);
                }
                pages.extend(extracted.pages.into_iter().map(|page| ContextText {
                    label: format!("{}#page={}", file.name, page.number),
                    source: None,
                    text: page.text,
                }));
                text = pages
                    .iter()
                    .map(|page| page.text.as_str())
                    .collect::<Vec<_>>()
                    .join("\n\n");
            }
            Some(FileSelection::TextPassages(ranges)) => {
                let selected = select_text_passages(&file.bytes, &ranges)?;
                for (range, content) in ranges.iter().zip(selected) {
                    pages.push(ContextText {
                        label: format!(
                            "{}#p1:{}-{}",
                            file.name, range.start_utf16, range.end_utf16
                        ),
                        source: None,
                        text: content,
                    });
                }
                text = pages
                    .iter()
                    .map(|page| page.text.as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
            }
            Some(FileSelection::AudioIntervals(ranges)) => {
                text = self
                    .transcriber
                    .transcribe_selected(caller, &file.name, file.bytes.clone(), ranges, &events)
                    .await?;
                pages.push(ContextText {
                    label: file.name.clone(),
                    source: None,
                    text: text.clone(),
                });
            }
        }
        if temporary {
            let image = is_image
                .then(|| base64::engine::general_purpose::STANDARD.encode(file.bytes.as_slice()));
            let id = self
                .temporary
                .save_file(
                    caller,
                    TemporaryFile {
                        file_id: uuid::Uuid::nil(),
                        name: file.name,
                        content_type: file.content_type,
                        pages,
                        image,
                    },
                )
                .await?;
            return Ok(Upload::Saved(id.to_string()));
        }
        Ok(
            match self
                .hippocampus
                .save_file(&caller.storage_scope(), &file, &text)
                .await
            {
                Ok(id) => Upload::Saved(id),
                Err(_) => Upload::NotSaved,
            },
        )
    }
    /// Promotes a temporary upload into permanent Hippocampus/FSM storage when attached to a permanent chat (#147).
    pub async fn promote_temporary(
        &self,
        caller: &Caller,
        temp: &TemporaryFile,
    ) -> Result<
        (
            crate::domain::models::chat_session::SessionFile,
            String,
            String,
        ),
        ProcessNumber,
    > {
        let joined_text = temp
            .pages
            .iter()
            .map(|p| p.text.as_str())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        let (bytes, content_type) = if let Some(encoded) = &temp.image {
            let decoded = base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .map_err(|_| process_numbers::TEMPORARY_UNAVAILABLE)?;
            let mime = if temp.content_type.starts_with("image/") {
                temp.content_type.clone()
            } else {
                "image/png".into()
            };
            (decoded, mime)
        } else {
            let mime = if temp.content_type.is_empty()
                || temp.content_type == "application/octet-stream"
            {
                "text/plain".to_owned()
            } else {
                temp.content_type.clone()
            };
            (joined_text.as_bytes().to_vec(), mime)
        };
        let doc = DocumentFile {
            name: temp.name.clone(),
            content_type: content_type.clone(),
            bytes: std::sync::Arc::new(bytes),
        };
        let file_id = self
            .hippocampus
            .save_file(&caller.storage_scope(), &doc, &joined_text)
            .await
            .map_err(|_| process_numbers::FILE_NOT_SAVED)?;
        let memory = self.file(caller, &file_id).await?;
        let session_file = crate::domain::models::chat_session::SessionFile {
            file_id,
            memory_id: memory.memory_id,
            name: temp.name.clone(),
        };
        Ok((session_file, joined_text, content_type))
    }
    /// The Hippocampus file memory of a file inside the caller's scope.
    pub async fn file(&self, caller: &Caller, file_id: &str) -> Result<FileMemory, ProcessNumber> {
        self.hippocampus
            .file_memory(&caller.storage_scope(), file_id)
            .await
            .map_err(lookup_error)
    }
    /// Check the scope first (8.6), then read the bytes through Hippocampus.
    pub async fn download(
        &self,
        caller: &Caller,
        file_id: &str,
    ) -> Result<FileContent, ProcessNumber> {
        match self.file(caller, file_id).await {
            Ok(_) => {
                // Keep the existing permanent-file byte path unchanged. A failure
                // reading permanent bytes must never fall through to Redis.
                self.hippocampus
                    .file_content(&caller.storage_scope(), file_id)
                    .await
                    .map_err(lookup_error)
            }
            Err(process) if process.number == process_numbers::FILE_NOT_FOUND.number => {
                let id =
                    uuid::Uuid::parse_str(file_id).map_err(|_| process_numbers::FILE_NOT_FOUND)?;
                let file = self.temporary.file(caller, id).await.map_err(|process| {
                    if process.number == process_numbers::CHAT_NOT_FOUND.number {
                        process_numbers::FILE_NOT_FOUND
                    } else {
                        process
                    }
                })?;
                temporary_image_content(file, self.config.file_bytes)
            }
            Err(process) => Err(process),
        }
    }
}

#[cfg(test)]
mod selection_tests {
    use super::*;
    use std::sync::Arc;

    fn file(name: &str, content_type: &str, bytes: &[u8]) -> DocumentFile {
        DocumentFile {
            name: name.into(),
            content_type: content_type.into(),
            bytes: Arc::new(bytes.to_vec()),
        }
    }

    #[test]
    fn selection_units_pairs_and_bounds_are_strict() {
        let text = file("a.txt", "text/plain", b"abc");
        assert_eq!(parse_selection(&text, None, None).unwrap(), None);
        assert_eq!(
            parse_selection(&text, Some("all"), Some("")).unwrap(),
            Some(FileSelection::All)
        );
        assert!(parse_selection(&text, Some("passages"), None).is_err());
        assert!(parse_selection(&text, Some("pages"), Some("1")).is_err());
        assert!(parse_selection(&text, Some("passages"), Some("p1:0-3,")).is_err());
        assert!(parse_selection(&text, Some("passages"), Some("p1:0-3")).is_ok());
        assert!(parse_selection(&text, Some("passages"), Some("p1:4-5,p1:0-1")).is_err());
        assert!(parse_selection(&text, Some("passages"), Some("p1:0-3,p1:2-4")).is_err());
        assert!(parse_selection(&text, Some("all"), Some("anything")).is_err());
        assert!(
            parse_selection(
                &text,
                Some("passages"),
                Some(&"x".repeat(MAX_SELECTION_SPEC_BYTES + 1))
            )
            .is_err()
        );
        let over_count = std::iter::repeat_n("p1:0-1", MAX_SELECTION_RANGES + 1)
            .collect::<Vec<_>>()
            .join(",");
        assert!(parse_selection(&text, Some("passages"), Some(&over_count)).is_err());

        let audio = file("a.wav", "audio/wav", b"audio");
        assert!(parse_selection(&audio, Some("intervals"), Some("ms:0-100,200-300")).is_ok());
        assert!(parse_selection(&audio, Some("intervals"), Some("ms:0-100,ms:200-300")).is_err());
        assert!(parse_selection(&audio, Some("intervals"), Some("ms:0-100,50-150")).is_err());
        assert!(parse_selection(&audio, Some("intervals"), Some("ms:100-100")).is_err());
        assert!(parse_selection(&audio, Some("intervals"), Some("ms:200-300,0-100")).is_err());
        let max_audio_ranges = (0..MAX_SELECTION_RANGES)
            .map(|index| {
                if index == 0 {
                    format!("ms:{}-{}", index * 2, index * 2 + 1)
                } else {
                    format!("{}-{}", index * 2, index * 2 + 1)
                }
            })
            .collect::<Vec<_>>()
            .join(",");
        assert!(parse_selection(&audio, Some("intervals"), Some(&max_audio_ranges)).is_ok());
        let over_audio_ranges = (0..=MAX_SELECTION_RANGES)
            .map(|index| {
                if index == 0 {
                    format!("ms:{}-{}", index * 2, index * 2 + 1)
                } else {
                    format!("{}-{}", index * 2, index * 2 + 1)
                }
            })
            .collect::<Vec<_>>()
            .join(",");
        assert!(parse_selection(&audio, Some("intervals"), Some(&over_audio_ranges)).is_err());
        assert!(parse_selection(&audio, Some("passages"), Some("p1:0-1")).is_err());

        let pdf = file("a.pdf", "application/pdf", b"pdf");
        assert!(parse_selection(&pdf, Some("pages"), Some("1-3,5")).is_ok());
        assert!(parse_selection(&pdf, Some("pages"), Some("1-100")).is_ok());
        assert!(parse_selection(&pdf, Some("pages"), Some("0,2")).is_err());
        assert!(parse_selection(&pdf, Some("pages"), Some("1-101")).is_err());
        assert!(parse_selection(&pdf, Some("pages"), Some("3,1-2")).is_err());
        assert!(parse_selection(&pdf, Some("pages"), Some("1-3,3-4")).is_err());
        assert!(parse_selection(&pdf, Some("pages"), Some("2,2")).is_err());
        assert!(parse_selection(&pdf, Some("intervals"), Some("ms:0-10")).is_err());

        let docx = file(
            "a.docx",
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            b"docx",
        );
        let image = file("a.png", "image/png", b"png");
        assert_eq!(
            parse_selection(&docx, Some("all"), Some("")).unwrap(),
            Some(FileSelection::All)
        );
        assert_eq!(
            parse_selection(&image, Some("all"), Some("")).unwrap(),
            Some(FileSelection::All)
        );
        assert!(parse_selection(&image, Some("pages"), Some("1")).is_err());
        assert!(parse_selection(&image, Some("passages"), Some("p1:0-1")).is_err());
        assert!(parse_selection(&image, Some("intervals"), Some("ms:0-1")).is_err());
        let unknown = file("a.bin", "application/octet-stream", b"bin");
        assert!(parse_selection(&unknown, Some("all"), Some("")).is_err());
    }

    #[test]
    fn text_selection_normalizes_before_utf16_offsets_and_rejects_invalid_boundaries() {
        let bytes = "\u{feff}A😀\r\nB".as_bytes();
        let selected = select_text_passages(
            bytes,
            &[TextRange {
                start_utf16: 1,
                end_utf16: 3,
            }],
        )
        .unwrap();
        assert_eq!(selected, ["😀"]);
        assert!(
            select_text_passages(
                bytes,
                &[TextRange {
                    start_utf16: 2,
                    end_utf16: 3
                }]
            )
            .is_err()
        );
        assert!(
            select_text_passages(
                bytes,
                &[TextRange {
                    start_utf16: 0,
                    end_utf16: 6
                }]
            )
            .is_err()
        );
        assert!(
            select_text_passages(
                &[0xff, 0xfe],
                &[TextRange {
                    start_utf16: 0,
                    end_utf16: 1
                }]
            )
            .is_err()
        );
        assert!(
            select_text_passages(
                b"abcdef",
                &[
                    TextRange {
                        start_utf16: 0,
                        end_utf16: 4,
                    },
                    TextRange {
                        start_utf16: 3,
                        end_utf16: 5,
                    },
                ],
            )
            .is_err()
        );
        assert!(
            select_text_passages(
                b"abcdef",
                &[
                    TextRange {
                        start_utf16: 4,
                        end_utf16: 5,
                    },
                    TextRange {
                        start_utf16: 0,
                        end_utf16: 2,
                    },
                ],
            )
            .is_err()
        );
    }
}

#[cfg(test)]
mod media_tests {
    use super::*;

    fn file(name: &str, content_type: &str) -> DocumentFile {
        DocumentFile {
            name: name.into(),
            content_type: content_type.into(),
            bytes: std::sync::Arc::new(vec![]),
        }
    }

    #[test]
    fn video_containers_are_media_but_not_voice_audio() {
        for (name, kind) in [
            ("clip.MP4", "application/octet-stream"),
            ("clip.bin", "video/quicktime"),
            ("talk.webm", ""),
            ("note.opus", "audio/opus"),
        ] {
            assert!(is_media(&file(name, kind)), "{name} {kind}");
        }
        assert!(!is_audio(&file("clip.mp4", "video/mp4")));
        assert!(!is_media(&file("report.pdf", "application/pdf")));
        assert!(!is_media(&file("table.csv", "text/csv")));
    }
}

#[cfg(test)]
mod temporary_image_content_tests {
    use super::*;
    use crate::domain::models::{context::ContextText, temporary::TemporaryFile};

    fn file(content_type: &str, image: Option<String>) -> TemporaryFile {
        TemporaryFile {
            file_id: uuid::Uuid::nil(),
            name: "selected-image.png".into(),
            content_type: content_type.into(),
            pages: vec![ContextText {
                label: "selected-image.png".into(),
                source: None,
                text: String::new(),
            }],
            image,
        }
    }

    #[test]
    fn temporary_image_content_preserves_uploaded_mime_and_exact_bytes() {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4//8/AAX+Av4N70a4AAAAAElFTkSuQmCC")
            .unwrap();
        let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
        let content =
            temporary_image_content(file("image/png", Some(encoded)), bytes.len()).unwrap();
        assert_eq!(content.content_type, "image/png");
        assert_eq!(content.bytes, bytes);
        assert!(content.disposition.is_none());
        let one_byte = temporary_image_content(file("image/gif", Some("AQ==".into())), 1).unwrap();
        assert_eq!(one_byte.bytes, [1]);
    }

    #[test]
    fn legacy_temporary_file_without_mime_remains_readable_as_unknown() {
        let legacy: TemporaryFile = serde_json::from_value(serde_json::json!({
            "file_id": uuid::Uuid::nil(),
            "name": "old-image.png",
            "pages": [],
            "image": "AQ=="
        }))
        .unwrap();
        assert_eq!(legacy.content_type, "application/octet-stream");
    }

    #[test]
    fn temporary_image_content_rejects_non_image_corrupt_and_oversized_values() {
        assert_eq!(
            temporary_image_content(file("text/plain", Some("YWJj".into())), 16)
                .err()
                .unwrap()
                .number,
            process_numbers::FILE_NOT_FOUND.number
        );
        assert_eq!(
            temporary_image_content(file("image/png", Some("not-base64".into())), 64)
                .err()
                .unwrap()
                .number,
            process_numbers::TEMPORARY_UNAVAILABLE.number
        );
        assert_eq!(
            temporary_image_content(file("image/png", Some("YWJj".into())), 2)
                .err()
                .unwrap()
                .number,
            process_numbers::TEMPORARY_UNAVAILABLE.number
        );
    }
}
