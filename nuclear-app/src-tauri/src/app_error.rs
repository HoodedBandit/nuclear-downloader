use serde::{Deserialize, Serialize};
use std::fmt::{Display, Formatter};
use std::sync::LazyLock;
use ts_rs::TS;

static URL_RE: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r#"(?i)https?://[^\s"]+"#).expect("valid URL regex"));
static WINDOWS_PATH_RE: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r#"(?i)(?:[a-z]:[\\/]|[\\/]{2})[^\r\n\t"]+"#).expect("valid path regex")
});
static HEADER_SECRET_RE: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(
        r"(?im)\b(authorization|proxy-authorization|cookie|set-cookie)\s*[:=]\s*[^\r\n]+",
    )
    .expect("valid header secret regex")
});
static TOKEN_RE: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r#"(?i)\b((?:(?:access|refresh|auth|session)[_-]?)?token|api[_-]?key)\s*[:=]\s*(?:"[^"\r\n]*"|'[^'\r\n]*'|[^\s,;]+)"#).expect("valid token regex")
});

const MAX_ERROR_SUMMARY_BYTES: usize = 4 * 1024;
const MAX_ERROR_DETAIL_BYTES: usize = 64 * 1024;

/// Apply the same redaction to errors and diagnostic records. Keep the input
/// allocation when no replacements are needed, and bound the final UTF-8.
pub(crate) fn safe_text(value: impl Into<String>, max_bytes: usize) -> String {
    let mut text = value.into();
    for (pattern, replacement) in [
        (&*URL_RE, "[url]"),
        (&*WINDOWS_PATH_RE, "[path]"),
        (&*HEADER_SECRET_RE, "$1=[redacted]"),
        (&*TOKEN_RE, "$1=[redacted]"),
    ] {
        if let std::borrow::Cow::Owned(clean) = pattern.replace_all(&text, replacement) {
            text = clean;
        }
    }

    if text.len() > max_bytes {
        const SUFFIX: &str = "...[truncated]";
        let suffix = &SUFFIX[..max_bytes.min(SUFFIX.len())];
        text.truncate(text.floor_char_boundary(max_bytes - suffix.len()));
        text.push_str(suffix);
    }
    if text.capacity() > max_bytes {
        text.shrink_to_fit();
    }
    text
}

/// Stable, renderer-safe failure contract for every fallible IPC command.
///
/// `detail` is optional and must already be redacted by the producer. Raw URLs,
/// cookie material, and full local paths must never be placed in this value.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../src/lib/bindings/")]
pub struct AppError {
    pub code: String,
    pub summary: String,
    pub detail: Option<String>,
    pub retryable: bool,
    pub correlation_id: String,
}

impl AppError {
    pub fn new(code: impl Into<String>, summary: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            summary: safe_text(summary, MAX_ERROR_SUMMARY_BYTES),
            detail: None,
            retryable: false,
            correlation_id: uuid::Uuid::new_v4().to_string(),
        }
    }

    pub fn retryable(mut self, retryable: bool) -> Self {
        self.retryable = retryable;
        self
    }

    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(safe_text(detail, MAX_ERROR_DETAIL_BYTES));
        self
    }

    pub fn invalid(summary: impl Into<String>) -> Self {
        Self::new("invalid_request", summary)
    }

    pub fn not_found(kind: &str) -> Self {
        Self::new("not_found", format!("The requested {kind} was not found."))
    }

    pub fn busy(summary: impl Into<String>) -> Self {
        Self::new("busy", summary).retryable(true)
    }

    pub fn internal(summary: impl Into<String>) -> Self {
        Self::new("internal_error", summary).retryable(true)
    }
}

impl Display for AppError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.summary)
    }
}

impl std::error::Error for AppError {}

impl From<String> for AppError {
    fn from(summary: String) -> Self {
        Self::internal(summary)
    }
}

impl From<&str> for AppError {
    fn from(summary: &str) -> Self {
        Self::internal(summary)
    }
}

impl From<std::io::Error> for AppError {
    fn from(error: std::io::Error) -> Self {
        Self::internal("A local I/O operation failed.").with_detail(error.kind().to_string())
    }
}

#[cfg(test)]
mod tests;
