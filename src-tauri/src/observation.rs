use serde::Serialize;
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Observation<T: Clone + Serialize> {
    pub status: String,
    pub source: String,
    pub observed_at: u64,
    pub data: Option<T>,
    pub error: Option<String>,
}
impl<T: Clone + Serialize> Observation<T> {
    pub fn ready(source: &str, data: T) -> Self {
        Self {
            status: "ready".into(),
            source: source.into(),
            observed_at: now(),
            data: Some(data),
            error: None,
        }
    }
    pub fn error(status: &str, source: &str, error: &str) -> Self {
        Self {
            status: status.into(),
            source: source.into(),
            observed_at: now(),
            data: None,
            error: Some(error.into()),
        }
    }
}
