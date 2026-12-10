//! Wire adapters, one module per format, and the dispatch that connects to one.

use std::sync::Arc;

use crate::error::ProviderError;
use crate::keys::Secret;
use crate::provider::{ModelEntry, Provider, ProviderEntry};
use crate::types::WireFormat;

pub mod chat;
pub mod gemini;
pub mod messages;
pub mod responses;

pub use chat::ChatCompletions;
pub use messages::Messages;

/// Builds the adapter for `model.format`: the one entry point for connecting to a model.
/// The format is a property of the model, not of the provider (OpenCode Zen serves four).
pub fn connect(
    entry: &ProviderEntry,
    model: &ModelEntry,
    key: Option<Secret>,
) -> Result<Arc<dyn Provider>, ProviderError> {
    match model.format {
        WireFormat::ChatCompletions => {
            Ok(Arc::new(chat::ChatCompletions::new(entry.clone(), key)?))
        }
        WireFormat::Messages => Ok(Arc::new(messages::Messages::new(entry.clone(), key)?)),
        WireFormat::Responses => Ok(Arc::new(responses::Responses::new(entry.clone(), key)?)),
        WireFormat::Gemini => Ok(Arc::new(gemini::Gemini::new(entry.clone(), key)?)),
        WireFormat::Decisions => Err(ProviderError::BadRequest {
            message: "a decisions provider serves typed decisions only".into(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dummy_entry(format: WireFormat) -> ProviderEntry {
        ProviderEntry {
            id: "test".into(),
            name: "test".into(),
            base_url: "https://example.com/v1".into(),
            key_env: vec![],
            format,
            local: false,
            headers: Default::default(),
            models: vec![],
        }
    }

    #[test]
    fn every_format_has_an_adapter() {
        for format in [
            WireFormat::ChatCompletions,
            WireFormat::Messages,
            WireFormat::Responses,
            WireFormat::Gemini,
        ] {
            let entry = dummy_entry(format);
            let model = entry.model_or_default("m");
            assert_eq!(model.format, format);
            assert!(connect(&entry, &model, None).is_ok(), "{format:?}");
        }
    }
}
