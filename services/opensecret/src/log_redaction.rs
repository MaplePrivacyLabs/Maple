//! Log-safe summaries of errors whose `Display`/`Debug` output can quote the
//! input they failed on. Logs leave the enclave, so parse failures on
//! decrypted or credential-bearing data must never echo that data.

use std::fmt;

const MAX_REQUESTED_MODEL_LOG_BYTES: usize = 128;

/// Return a catalog label or a fixed placeholder. Never copy unknown input.
pub(crate) fn model(value: &str) -> &'static str {
    crate::model_config::resolve_public_model_id(value).unwrap_or("unknown")
}

/// Escape control characters and cap length for untrusted requested model IDs.
pub(crate) fn requested_model(value: &str) -> String {
    let mut out = String::with_capacity(value.len().min(MAX_REQUESTED_MODEL_LOG_BYTES));
    for ch in value.chars() {
        let mut buf = [0u8; 4];
        let escaped;
        let part = if ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}') {
            escaped = ch.escape_default().to_string();
            escaped.as_str()
        } else {
            ch.encode_utf8(&mut buf)
        };
        if out.len() + part.len() > MAX_REQUESTED_MODEL_LOG_BYTES {
            out.push_str("...[truncated]");
            break;
        }
        out.push_str(part);
    }
    out
}

pub(crate) fn tool(value: &str) -> &'static str {
    match value {
        "open_urls" => "open_urls",
        "web_search" => "web_search",
        _ => "unknown",
    }
}

pub(crate) fn finish_reason(value: &str) -> &'static str {
    match value {
        "stop" => "stop",
        "length" => "length",
        "tool_calls" => "tool_calls",
        "content_filter" => "content_filter",
        _ => "unknown",
    }
}

/// Location and category of a `serde_json` failure, without the message.
///
/// A `serde_json::Error` message quotes the offending value for type and
/// value mismatches (for example `invalid type: string "..."`), so it must not
/// be logged when the input was decrypted user data or a token response.
pub(crate) struct JsonErrorSummary<'a>(pub(crate) &'a serde_json::Error);

impl fmt::Display for JsonErrorSummary<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:?} error at line {} column {}",
            self.0.classify(),
            self.0.line(),
            self.0.column()
        )
    }
}

/// Capture an operation's logs only while its future is being polled.
#[cfg(test)]
pub(crate) async fn capture_info_logs<F: std::future::Future>(future: F) -> (F::Output, String) {
    use std::sync::{Arc, Mutex};
    use tracing::instrument::WithSubscriber;

    #[derive(Clone, Default)]
    struct Buffer(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Buffer {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let logs = Buffer::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .without_time()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let result = future.with_subscriber(subscriber).await;
    let bytes = logs.0.lock().unwrap().clone();
    (result, String::from_utf8(bytes).unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unrecognized_metadata_never_becomes_a_log_label() {
        for label in [
            "private-marker",
            "open_urls\nprivate-marker",
            "stop private-marker",
            "",
        ] {
            assert_eq!(model(label), "unknown");
            assert_eq!(tool(label), "unknown");
            assert_eq!(finish_reason(label), "unknown");
        }
        assert_eq!(tool("web_search"), "web_search");
        assert_eq!(finish_reason("stop"), "stop");
    }

    #[test]
    fn json_error_summary_omits_the_offending_value() {
        #[derive(Debug, serde::Deserialize)]
        #[allow(dead_code)]
        struct Typed {
            count: u32,
        }

        let error = serde_json::from_str::<Typed>(r#"{"count":"user secret text"}"#)
            .expect_err("type mismatch");
        assert!(error.to_string().contains("user secret text"));

        let summary = JsonErrorSummary(&error).to_string();
        assert_eq!(summary, "Data error at line 1 column 27");
        assert!(!summary.contains("user secret text"));
    }
}
