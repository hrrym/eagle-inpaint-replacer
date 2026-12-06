use serde::Serialize;
use serde_json::Value;

pub type Result<T> = std::result::Result<T, AppError>;

#[derive(Debug, Clone, Serialize)]
pub struct AppError {
    pub status: u16,
    pub code: Option<&'static str>,
    pub message: String,
}

impl AppError {
    pub fn new(status: u16, message: impl Into<String>) -> Self {
        Self {
            status,
            code: None,
            message: message.into(),
        }
    }

    pub fn coded(status: u16, code: &'static str, message: &str) -> Self {
        Self {
            status,
            code: Some(code),
            message: message.into(),
        }
    }

    pub fn invalid(message: &str) -> Self {
        Self::new(400, message)
    }

    pub fn conflict(message: &str) -> Self {
        Self::coded(409, "image_conflict", message)
    }

    pub fn internal() -> Self {
        Self::new(500, "Inpaint operation failed")
    }

    pub fn eagle() -> Self {
        Self::coded(502, "eagle_api", "Eagle API request failed")
    }

    pub fn busy() -> Self {
        Self::coded(409, "generation_busy", "Generation is already in progress")
    }
}

impl From<std::io::Error> for AppError {
    fn from(error: std::io::Error) -> Self {
        use std::io::ErrorKind::*;
        match error.kind() {
            NotFound => Self::new(404, "File not found"),
            PermissionDenied => Self::new(403, "File access denied"),
            _ => Self::internal(),
        }
    }
}

pub fn redact(message: &str, token: &str) -> String {
    if token.is_empty() {
        message.to_owned()
    } else {
        message.replace(token, "[REDACTED]")
    }
}

pub fn redact_json(value: &mut Value, token: &str) {
    match value {
        Value::String(message) => *message = redact(message, token),
        Value::Array(values) => values
            .iter_mut()
            .for_each(|value| redact_json(value, token)),
        Value::Object(fields) => {
            for (key, mut value) in std::mem::take(fields) {
                redact_json(&mut value, token);
                fields.insert(redact(&key, token), value);
            }
        }
        _ => {}
    }
}
