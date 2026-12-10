use std::collections::BTreeMap;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use super::BatchError;

const SNAPSHOT: &str = include_str!("../../catalogue/batch.json");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Shape {
    ChatCompletionsFile,
    MessagesBatch,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BatchSupport {
    pub shape: Shape,
    pub discount: f64,
    pub window_hours: u32,
    pub max_requests: u32,
}

pub fn parse_support(text: &str) -> Result<BTreeMap<String, BatchSupport>, BatchError> {
    #[derive(Deserialize)]
    struct Data {
        version: u32,
        providers: BTreeMap<String, BatchSupport>,
    }
    let data: Data = serde_json::from_str(text).map_err(super::decode)?;
    if data.version != 1 {
        return Err(BatchError::Decode("unsupported batch data version".into()));
    }
    for row in data.providers.values() {
        if !row.discount.is_finite()
            || !(0.0..=0.95).contains(&row.discount)
            || row.window_hours == 0
            || row.max_requests == 0
        {
            return Err(BatchError::Decode("invalid batch support data".into()));
        }
    }
    Ok(data.providers)
}

// [SOT:batch:support] Batch availability and discount come from embedded catalogue data.
pub fn support_for(provider_id: &str) -> Option<BatchSupport> {
    static SUPPORT: OnceLock<Option<BTreeMap<String, BatchSupport>>> = OnceLock::new();
    SUPPORT
        .get_or_init(|| parse_support(SNAPSHOT).ok())
        .as_ref()?
        .get(provider_id)
        .cloned()
}
