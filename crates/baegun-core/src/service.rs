use reqwest::{Error as ReqwestError, StatusCode};
use std::time::Duration;

pub(crate) const MAX_RETRY_DELAY: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RequestKind {
    Upload,
    Ocr,
    Metadata,
}

impl RequestKind {
    const fn label(self) -> &'static str {
        match self {
            Self::Upload => "PDF upload",
            Self::Ocr => "OCR",
            Self::Metadata => "metadata",
        }
    }
}

/// Parses `Retry-After` as seconds or an HTTP date and caps the wait so a bad header
/// cannot stall a conversion indefinitely.
pub(crate) fn parse_retry_after(value: &str) -> Option<Duration> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(seconds) = trimmed.parse::<u64>() {
        return Some(Duration::from_secs(seconds).min(MAX_RETRY_DELAY));
    }

    let parsed = chrono::DateTime::parse_from_rfc2822(trimmed)
        .or_else(|_| chrono::DateTime::parse_from_str(trimmed, "%a, %d %b %Y %H:%M:%S GMT"));
    let target = parsed.ok()?.with_timezone(&chrono::Utc);
    let remaining = target - chrono::Utc::now();
    let duration = remaining.to_std().ok()?;
    Some(duration.min(MAX_RETRY_DELAY))
}

pub(crate) fn looks_like_html(content_type: Option<&str>, body: &str) -> bool {
    if content_type.is_some_and(|value| {
        let lower = value.to_ascii_lowercase();
        lower.contains("text/html") || lower.contains("application/xhtml")
    }) {
        return true;
    }
    let trimmed = body.trim_start();
    let prefix_bytes = &trimmed.as_bytes()[..trimmed.len().min(512)];
    let lower = String::from_utf8_lossy(prefix_bytes).to_ascii_lowercase();
    trimmed.starts_with('<')
        && ["<!doctype", "<html", "<head", "<body", "<title", "<h1"]
            .iter()
            .any(|marker| lower.contains(marker))
}

pub(crate) fn decode_error_message(body: &str) -> String {
    if body.trim().is_empty() {
        return "No error details were returned.".to_string();
    }
    if looks_like_html(None, body) {
        return "The service returned an HTML page instead of an error message; a proxy, Wi-Fi sign-in page, or temporary outage may be in front of the service.".to_string();
    }

    if let Ok(value) = serde_json::from_str::<serde_json::Value>(body) {
        let candidates = [
            value.get("message").and_then(serde_json::Value::as_str),
            value
                .get("error")
                .and_then(|error| error.get("message"))
                .and_then(serde_json::Value::as_str),
            value.get("error").and_then(serde_json::Value::as_str),
            value.get("detail").and_then(serde_json::Value::as_str),
        ];
        if let Some(message) = candidates
            .into_iter()
            .flatten()
            .map(str::trim)
            .find(|message| !message.is_empty())
        {
            return truncate_message(message);
        }
    }

    truncate_message(&body.split_whitespace().collect::<Vec<_>>().join(" "))
}

fn truncate_message(message: &str) -> String {
    const MAX_CHARS: usize = 300;
    if message.chars().count() <= MAX_CHARS {
        return message.to_string();
    }
    let mut truncated = message.chars().take(MAX_CHARS).collect::<String>();
    truncated.push_str("...");
    truncated
}

pub(crate) fn explain_status_failure(kind: RequestKind, status: StatusCode, body: &str) -> String {
    let detail = decode_error_message(body);
    let detail_suffix = if detail == "No error details were returned."
        || detail.starts_with("The service returned an HTML page")
    {
        String::new()
    } else {
        format!(" Service message: {}", detail.trim_end_matches('.'))
    };

    match status {
        StatusCode::UNAUTHORIZED => {
            "The Mistral API key was rejected (401). Check the key in Settings, pass --api-key, or set MISTRAL_API_KEY, then try again.".to_string()
        }
        StatusCode::PAYMENT_REQUIRED => {
            "The Mistral account has no credit left (402). Add credit in the Mistral console, then try again.".to_string()
        }
        StatusCode::PAYLOAD_TOO_LARGE => {
            "The PDF is too large for the online service (413). Reduce its size or split it, then try again.".to_string()
        }
        StatusCode::TOO_MANY_REQUESTS => format!(
            "The online service is busy or rate-limiting {} requests (429). Wait a moment and try again.{}",
            kind.label(),
            detail_suffix
        ),
        _ if status.is_server_error() => {
            let html_note = if detail.starts_with("The service returned an HTML page") {
                " The service returned an HTML page instead of a JSON error, which usually means a proxy or temporary outage."
            } else {
                ""
            };
            format!(
                "The online service is temporarily unavailable ({}).{} Try again in a few minutes.{}",
                status.as_u16(),
                html_note,
                detail_suffix
            )
        }
        _ => format!(
            "The online service rejected the {} request ({}): {}{}",
            kind.label(),
            status.as_u16(),
            detail,
            if detail.ends_with('.') { "" } else { "." }
        ),
    }
}

pub(crate) fn html_response_message(status: StatusCode) -> String {
    format!(
        "The online service returned an HTML page instead of an OCR answer (HTTP {}). A proxy, Wi-Fi sign-in page, or temporary outage may have answered instead of the service; check your network and try again.",
        status.as_u16()
    )
}

pub(crate) fn network_error_message(action: &str, error: &ReqwestError) -> String {
    if error.is_timeout() {
        return format!(
            "The {action} request timed out. Check your internet connection and try again."
        );
    }
    if error.is_connect() {
        return format!(
            "Could not reach the online service for the {action} request. Check your internet connection, proxy, or firewall and try again."
        );
    }
    let detail = error
        .to_string()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    format!(
        "The {action} request failed before a complete answer arrived: {}. Check your connection and try again.",
        truncate_message(&detail)
    )
}

#[cfg(test)]
mod tests {
    use super::{
        decode_error_message, explain_status_failure, looks_like_html, parse_retry_after,
        RequestKind, MAX_RETRY_DELAY,
    };
    use reqwest::StatusCode;
    use std::time::Duration;

    #[test]
    fn parses_retry_after_seconds_and_dates() {
        assert_eq!(parse_retry_after("2"), Some(Duration::from_secs(2)));
        assert_eq!(parse_retry_after(" 0 "), Some(Duration::from_secs(0)));
        assert_eq!(
            parse_retry_after("3600"),
            Some(MAX_RETRY_DELAY),
            "excessive waits are capped"
        );
        assert_eq!(parse_retry_after("not-a-date"), None);
        assert_eq!(parse_retry_after(""), None);

        let future = chrono::Utc::now() + chrono::Duration::seconds(4);
        let header = future.format("%a, %d %b %Y %H:%M:%S GMT").to_string();
        let parsed = parse_retry_after(&header).expect("HTTP date should parse");
        assert!(parsed <= Duration::from_secs(5));
        assert!(parsed >= Duration::from_secs(1));
    }

    #[test]
    fn detects_html_by_content_type_or_body() {
        assert!(looks_like_html(Some("text/html; charset=utf-8"), ""));
        assert!(looks_like_html(None, "  <!DOCTYPE html><html>"));
        assert!(looks_like_html(None, "<html><body>Sign in</body></html>"));
        assert!(!looks_like_html(Some("application/json"), "{\"pages\":[]}"));
        assert!(!looks_like_html(
            None,
            "{\"message\":\"<html> not a page\"}"
        ));
    }

    #[test]
    fn detects_html_with_multibyte_text_at_the_prefix_boundary() {
        for filler in ["ن", "日", "ü", "a"] {
            for padding in 490..=530 {
                let html = format!("<html>{}{}", "a".repeat(padding), filler.repeat(200));
                assert!(looks_like_html(None, &html));
                let plain = format!("{}{}", " ".repeat(padding), filler.repeat(200));
                assert!(!looks_like_html(None, &plain));
            }
        }
    }

    #[test]
    fn decodes_json_and_html_errors_without_dumping_markup() {
        assert_eq!(
            decode_error_message(r#"{"object":"error","message":"No credits left."}"#),
            "No credits left."
        );
        assert_eq!(
            decode_error_message(r#"{"detail":"Unauthorized"}"#),
            "Unauthorized"
        );
        let html = decode_error_message(
            "<html><head><title>503</title></head><body><h1>Unavailable</h1></body></html>",
        );
        assert!(html.contains("HTML page"));
        assert!(!html.contains("<h1>"));
    }

    #[test]
    fn explains_common_statuses_in_plain_words() {
        let unauthorized = explain_status_failure(
            RequestKind::Upload,
            StatusCode::UNAUTHORIZED,
            r#"{"detail":"Unauthorized"}"#,
        );
        assert!(unauthorized.contains("API key was rejected"));
        assert!(unauthorized.contains("401"));

        let no_credit = explain_status_failure(
            RequestKind::Ocr,
            StatusCode::PAYMENT_REQUIRED,
            r#"{"message":"You have no credits left."}"#,
        );
        assert!(no_credit.contains("no credit left"));
        assert!(no_credit.contains("402"));

        let busy = explain_status_failure(
            RequestKind::Ocr,
            StatusCode::TOO_MANY_REQUESTS,
            r#"{"message":"Requests rate limit exceeded"}"#,
        );
        assert!(busy.contains("busy or rate-limiting"));
        assert!(busy.contains("429"));

        let unavailable = explain_status_failure(
            RequestKind::Ocr,
            StatusCode::SERVICE_UNAVAILABLE,
            "<html><body><h1>Service Temporarily Unavailable</h1></body></html>",
        );
        assert!(unavailable.contains("temporarily unavailable"));
        assert!(unavailable.contains("503"));
        assert!(unavailable.contains("HTML page"));
        assert!(!unavailable.contains("<html>"));
    }
}
