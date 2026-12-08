use axum::http::{HeaderMap, HeaderValue, header};
use std::fmt;

use crate::AppError;

/// Short enough to keep zip entry paths and download locations within OS path
/// limits (#1570).
pub const MAX_FILE_NAME_LEN: usize = 100;

/// The kinds of file we generate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FileType {
    Csv,
    Docx,
    EmlXml,
    Markdown,
    Pdf,
    Text,
    Zip,
}

impl FileType {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Docx => "docx",
            Self::EmlXml => "eml.xml",
            Self::Markdown => "md",
            Self::Pdf => "pdf",
            Self::Text => "txt",
            Self::Zip => "zip",
        }
    }

    pub fn content_type(self) -> &'static str {
        match self {
            Self::Csv => "text/csv",
            Self::Docx => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            Self::EmlXml => "application/xml",
            Self::Markdown => "text/markdown; charset=utf-8",
            Self::Pdf => "application/pdf",
            Self::Text => "text/plain; charset=utf-8",
            Self::Zip => "application/zip",
        }
    }
}

/// The name of a file we generate, for a download or a zip entry: a stem
/// shortened so that `{stem}.{extension}` fits in [`MAX_FILE_NAME_LEN`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DownloadFileName {
    stem: String,
    file_type: FileType,
}

impl DownloadFileName {
    pub fn new(stem: &str, file_type: FileType) -> Self {
        Self {
            stem: truncate(stem, 1 + file_type.extension().len()),
            file_type,
        }
    }

    pub fn file_type(&self) -> FileType {
        self.file_type
    }

    /// The same stem as another kind of file, e.g. the `.docx` of a `.pdf`.
    pub fn with_file_type(&self, file_type: FileType) -> Self {
        Self::new(&self.stem, file_type)
    }

    /// This name with `suffix` appended to its stem, e.g. `report-2.pdf`. The
    /// stem is shortened rather than the suffix.
    pub fn with_suffix(&self, suffix: &str) -> Self {
        let reserved = suffix.chars().count() + 1 + self.file_type.extension().len();
        let stem = truncate(&self.stem, reserved);
        Self::new(&format!("{stem}{suffix}"), self.file_type)
    }

    /// Headers to download a file under this name, with the content type of
    /// its file type.
    pub fn attachment_headers(&self) -> Result<HeaderMap, AppError> {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static(self.file_type.content_type()),
        );
        headers.insert(
            header::CONTENT_DISPOSITION,
            HeaderValue::from_str(&format!(r#"attachment; filename="{self}""#)).map_err(|_| {
                tracing::error!("invalid filename for content disposition: {self}");

                AppError::InternalServerError
            })?,
        );
        headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-store, no-cache, must-revalidate, max-age=0"),
        );
        headers.insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
        headers.insert(header::EXPIRES, HeaderValue::from_static("0"));
        Ok(headers)
    }
}

impl fmt::Display for DownloadFileName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.stem, self.file_type.extension())
    }
}

/// `value` shortened to leave room for `reserved` characters.
fn truncate(value: &str, reserved: usize) -> String {
    value
        .chars()
        .take(MAX_FILE_NAME_LEN.saturating_sub(reserved))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn download_names_keep_their_extension() {
        assert_eq!(
            DownloadFileName::new("report", FileType::Pdf).to_string(),
            "report.pdf"
        );

        let long = DownloadFileName::new(&"a".repeat(500), FileType::Pdf);
        let long_names = [
            long.clone(),
            long.with_file_type(FileType::Docx),
            long.with_suffix("-2"),
        ]
        .map(|name| name.to_string());

        for name in &long_names {
            assert_eq!(name.chars().count(), MAX_FILE_NAME_LEN);
        }
        assert!(long_names[0].ends_with("a.pdf"));
        assert!(long_names[1].ends_with("a.docx"));
        assert!(long_names[2].ends_with("a-2.pdf"));
    }
}
