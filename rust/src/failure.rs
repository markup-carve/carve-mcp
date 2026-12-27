//! The failure of a tool call: the message a person reads and the fields a
//! client can act on.

use serde_json::{Value, json};

#[derive(Debug)]
pub(crate) struct ToolFailure {
    pub message: String,
    /// An object with `reason` and further fields; null for a plain message.
    pub details: Value,
}

impl ToolFailure {
    pub(crate) fn refusal(reason: &str, message: impl Into<String>, details: Value) -> Self {
        let mut fields = json!({"reason": reason});
        if let (Some(target), Value::Object(details)) = (fields.as_object_mut(), details) {
            target.extend(details);
        }
        Self {
            message: message.into(),
            details: fields,
        }
    }

    /// The structured content of the failed call.
    pub(crate) fn content(self) -> (String, Value) {
        let mut fields = json!({"error": self.message});
        if let (Some(target), Value::Object(details)) = (fields.as_object_mut(), self.details) {
            target.extend(details);
        }
        (self.message, fields)
    }
}

impl From<String> for ToolFailure {
    fn from(message: String) -> Self {
        Self {
            message,
            details: Value::Null,
        }
    }
}

impl From<&str> for ToolFailure {
    fn from(message: &str) -> Self {
        message.to_owned().into()
    }
}
