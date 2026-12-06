use crate::core::process_numbers::{self, ProcessNumber};
use crate::domain::models::extraction::TextPage;
use std::{
    io::{Read, Seek, Write},
    process::{Command, Stdio},
};

const READERS: &[(&str, &str)] = &[
    ("doc", "application/msword"),
    ("rtf", "application/rtf"),
    ("odt", "application/vnd.oasis.opendocument.text"),
    ("epub", "application/epub+zip"),
    ("xls", "application/vnd.ms-excel"),
    (
        "xlsx",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
    ),
    ("ppt", "application/vnd.ms-powerpoint"),
    (
        "pptx",
        "application/vnd.openxmlformats-officedocument.presentationml.presentation",
    ),
];

pub fn mime(ext: &str) -> Option<&'static str> {
    READERS
        .iter()
        .find(|(key, _)| *key == ext)
        .map(|(_, mime)| *mime)
}

pub fn format(name: &str, mime: &str) -> Option<&'static str> {
    let extension = std::path::Path::new(name)
        .extension()
        .and_then(|s| s.to_str());
    READERS
        .iter()
        .find(|(ext, kind)| extension.is_some_and(|e| e.eq_ignore_ascii_case(ext)) || mime == *kind)
        .map(|(ext, _)| *ext)
}

pub fn extract(format: &str, bytes: &[u8]) -> Result<Vec<TextPage>, ProcessNumber> {
    fn run(format: &str, bytes: &[u8]) -> std::io::Result<String> {
        // Seekable anonymous descriptors support legacy Office readers. The
        // converter sees only system binaries and libraries, with no network.
        let mut input = tempfile::tempfile()?;
        input.write_all(bytes)?;
        input.rewind()?;
        let mut output = tempfile::tempfile()?;
        let status = Command::new("/usr/bin/timeout")
            .args([
                "-k",
                "1",
                "20",
                "/usr/bin/prlimit",
                "--as=805306368",
                "--cpu=15",
                "--fsize=8388608",
                "--core=0",
                "--",
                "/usr/bin/bwrap",
                "--unshare-all",
                "--die-with-parent",
                "--clearenv",
                "--ro-bind",
                "/usr",
                "/usr",
                "--symlink",
                "usr/lib",
                "/lib",
                "--symlink",
                "usr/lib64",
                "/lib64",
                "--dev",
                "/dev",
                "--proc",
                "/proc",
                "--setenv",
                "LANG",
                "C.UTF-8",
                "--setenv",
                "HOME",
                "/nonexistent",
                "--",
                "/usr/bin/python3",
                "-I",
                "-c",
                include_str!("office_reader.py"),
                format,
            ])
            .stdin(input)
            .stdout(output.try_clone()?)
            .stderr(Stdio::null())
            .status()?;
        if !status.success() {
            return Err(std::io::Error::other("document conversion failed"));
        }
        output.rewind()?;
        let mut text = String::new();
        output.read_to_string(&mut text)?;
        Ok(text)
    }
    let text = run(format, bytes).map_err(|_| process_numbers::FILE_EXTRACTION)?;
    if text.trim().is_empty() {
        return Err(process_numbers::FILE_EXTRACTION);
    }
    Ok(vec![TextPage {
        number: 1,
        text,
        ocr: false,
    }])
}
