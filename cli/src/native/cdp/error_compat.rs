//! Fork: reads CDP errors that do not follow the protocol's shape.
//!
//! Bright Data's Browser API answers some refusals with a string `code`, such
//! as `{"code": "navigate_domains_limit", "message": ...}`. The protocol's code
//! is a number, so the strict decode failed the whole response ("Malformed CDP
//! response: invalid type: string") and the refusal's reason was lost. A string
//! code now stays in the message, with what to do about the refusals the
//! provider documents (`brightdata::refusal_hint`). A non-string `data` is kept
//! as JSON text.

use serde::Deserialize;
use serde_json::Value;

use super::types::CdpError;

#[derive(Deserialize)]
pub struct RawCdpError {
    #[serde(default)]
    code: Option<Value>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    data: Option<Value>,
}

impl From<RawCdpError> for CdpError {
    fn from(raw: RawCdpError) -> Self {
        let mut message = raw.message.unwrap_or_default();
        let code = match raw.code {
            Some(Value::Number(number)) => number.as_i64(),
            Some(Value::String(name)) => {
                if message.is_empty() {
                    message = name.clone();
                } else if !message.contains(&name) {
                    message = format!("{message} ({name})");
                }
                if let Some(hint) = crate::native::brightdata::refusal_hint(&name) {
                    message = format!("{message}. {hint}");
                }
                None
            }
            _ => None,
        };
        let data = match raw.data {
            None | Some(Value::Null) => None,
            Some(Value::String(text)) => Some(text),
            Some(other) => Some(other.to_string()),
        };
        CdpError {
            code,
            message,
            data,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(json: &str) -> CdpError {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn protocol_errors_are_unchanged() {
        let error = decode(r#"{"code": -32601, "message": "'Foo.bar' wasn't found", "data": "x"}"#);
        assert_eq!(error.code, Some(-32601));
        assert_eq!(error.message, "'Foo.bar' wasn't found");
        assert_eq!(error.data.as_deref(), Some("x"));
    }

    #[test]
    fn a_string_code_stays_in_the_message_with_its_hint() {
        let error =
            decode(r#"{"code": "navigate_domains_limit", "message": "Navigation refused"}"#);
        assert_eq!(error.code, None);
        assert!(
            error
                .message
                .starts_with("Navigation refused (navigate_domains_limit)"),
            "{}",
            error.message
        );
        assert!(error.message.contains("one domain"), "{}", error.message);
    }

    #[test]
    fn a_string_code_without_a_message_becomes_the_message() {
        let error = decode(r#"{"code": "some_new_code"}"#);
        assert_eq!(error.message, "some_new_code");
    }

    #[test]
    fn structured_data_is_kept_as_text() {
        let error = decode(r#"{"code": 1, "message": "m", "data": {"reason": "r"}}"#);
        assert_eq!(error.data.as_deref(), Some(r#"{"reason":"r"}"#));
    }
}
