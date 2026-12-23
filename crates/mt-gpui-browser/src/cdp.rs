//! Pure parsers for WebView2 Chrome DevTools Protocol console, exception, and network events.

use serde_json::Value;

use crate::model::ConsoleLevel;

/// Parsed HTTP >= 400 response or network loading failure from CDP `Network.*` events.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedHttpError {
    pub url: String,
    pub status: u16,
    pub status_text: String,
    pub resource_type: Option<String>,
    pub error_text: Option<String>,
}

/// Parse a CDP `Runtime.consoleAPICalled` event payload into a console entry tuple.
pub fn parse_cdp_console_event(
    json: &str,
) -> Option<(ConsoleLevel, String, Option<String>, Option<u32>)> {
    let v: Value = serde_json::from_str(json).ok()?;
    let level = match v.get("type").and_then(Value::as_str).unwrap_or("log") {
        "error" | "assert" => ConsoleLevel::Error,
        "warning" => ConsoleLevel::Warn,
        "info" => ConsoleLevel::Info,
        _ => ConsoleLevel::Log,
    };
    let text = v
        .get("args")
        .and_then(Value::as_array)
        .map(|args| {
            args.iter()
                .map(format_remote_object)
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default();
    if text.is_empty() {
        return None;
    }
    let frame = v
        .get("stackTrace")
        .and_then(|s| s.get("callFrames"))
        .and_then(Value::as_array)
        .and_then(|frames| frames.first());
    let source = frame
        .and_then(|f| f.get("url"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let line = frame
        .and_then(|f| f.get("lineNumber"))
        .and_then(Value::as_u64)
        .map(|n| n.saturating_add(1) as u32);
    Some((level, text, source, line))
}

/// Parse a CDP `Runtime.exceptionThrown` event payload into an error console entry tuple.
pub fn parse_cdp_exception_event(
    json: &str,
) -> Option<(ConsoleLevel, String, Option<String>, Option<u32>)> {
    let v: Value = serde_json::from_str(json).ok()?;
    let details = v.get("exceptionDetails")?;
    let desc = details
        .get("exception")
        .and_then(|e| e.get("description"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let fallback_text = details
        .get("text")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let text = desc.or(fallback_text)?.to_string();
    let source = details
        .get("url")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let line = details
        .get("lineNumber")
        .and_then(Value::as_u64)
        .map(|n| n.saturating_add(1) as u32);
    Some((ConsoleLevel::Error, text, source, line))
}

/// Parse a CDP `Network.responseReceived` event when HTTP status is >= 400.
pub fn parse_cdp_network_response_error(json: &str) -> Option<ParsedHttpError> {
    let v: Value = serde_json::from_str(json).ok()?;
    let resp = v.get("response")?;
    let status = resp.get("status").and_then(Value::as_u64)?;
    if status < 400 || status > 599 {
        return None;
    }
    let url = resp
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let status_text = resp
        .get("statusText")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let resource_type = v
        .get("type")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    Some(ParsedHttpError {
        url,
        status: status as u16,
        status_text,
        resource_type,
        error_text: None,
    })
}

/// Parse a CDP `Network.loadingFailed` event (excluding intentional cancellations).
pub fn parse_cdp_network_loading_failed(json: &str) -> Option<ParsedHttpError> {
    let v: Value = serde_json::from_str(json).ok()?;
    if v.get("canceled").and_then(Value::as_bool).unwrap_or(false) {
        return None;
    }
    let error_text = v
        .get("errorText")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    let resource_type = v
        .get("type")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let url = v
        .get("blockedReason")
        .and_then(Value::as_str)
        .map(|r| format!("blocked:{r}"))
        .unwrap_or_default();
    Some(ParsedHttpError {
        url,
        status: 0,
        status_text: String::new(),
        resource_type,
        error_text: Some(error_text),
    })
}

fn format_remote_object(arg: &Value) -> String {
    if let Some(val) = arg.get("value") {
        return match val {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
    }
    if let Some(desc) = arg.get("description").and_then(Value::as_str) {
        return desc.to_string();
    }
    if let Some(unserializable) = arg.get("unserializableValue").and_then(Value::as_str) {
        return unserializable.to_string();
    }
    arg.get("type")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cdp_console_and_exception_events() {
        let console_payload = r#"{
            "type": "error",
            "args": [
                {"type": "string", "value": "Request failed:"},
                {"type": "number", "value": 500}
            ],
            "stackTrace": {
                "callFrames": [{"url": "http://localhost:3000/main.js", "lineNumber": 11}]
            }
        }"#;
        assert_eq!(
            parse_cdp_console_event(console_payload),
            Some((
                ConsoleLevel::Error,
                "Request failed: 500".to_string(),
                Some("http://localhost:3000/main.js".to_string()),
                Some(12),
            ))
        );

        let exc_payload = r#"{
            "exceptionDetails": {
                "text": "Uncaught",
                "lineNumber": 41,
                "url": "http://localhost:3000/app.js",
                "exception": {"description": "ReferenceError: boom is not defined"}
            }
        }"#;
        assert_eq!(
            parse_cdp_exception_event(exc_payload),
            Some((
                ConsoleLevel::Error,
                "ReferenceError: boom is not defined".to_string(),
                Some("http://localhost:3000/app.js".to_string()),
                Some(42),
            ))
        );
    }

    #[test]
    fn parses_cdp_network_http_errors_and_ignores_ok_or_canceled() {
        let ok_resp = r#"{"type":"XHR","response":{"url":"http://localhost:3000/ok","status":200,"statusText":"OK"}}"#;
        assert_eq!(parse_cdp_network_response_error(ok_resp), None);

        let err_resp = r#"{"type":"Fetch","response":{"url":"http://localhost:3000/api/save","status":500,"statusText":"Internal Server Error"}}"#;
        assert_eq!(
            parse_cdp_network_response_error(err_resp),
            Some(ParsedHttpError {
                url: "http://localhost:3000/api/save".to_string(),
                status: 500,
                status_text: "Internal Server Error".to_string(),
                resource_type: Some("Fetch".to_string()),
                error_text: None,
            })
        );

        let canceled = r#"{"type":"XHR","errorText":"net::ERR_ABORTED","canceled":true}"#;
        assert_eq!(parse_cdp_network_loading_failed(canceled), None);

        let failed = r#"{"type":"Fetch","errorText":"net::ERR_CONNECTION_REFUSED","canceled":false}"#;
        assert_eq!(
            parse_cdp_network_loading_failed(failed),
            Some(ParsedHttpError {
                url: String::new(),
                status: 0,
                status_text: String::new(),
                resource_type: Some("Fetch".to_string()),
                error_text: Some("net::ERR_CONNECTION_REFUSED".to_string()),
            })
        );
    }
}
