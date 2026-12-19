//! Provider layer: the provider trait, the four wire adapters, the model catalogue and
//! key lookup. Every call to a remote model goes through this crate.

pub mod batch;
pub mod cache;
pub mod catalogue;
pub mod decision_family;
pub mod decisions;
pub mod error;
pub mod fallback;
pub mod gemini_decision;
pub mod http;
pub mod key_failover;
pub mod key_migrate;
pub mod keys;
pub mod model_list;
pub mod pace;
pub mod probe;
pub mod provider;
pub mod types;
pub mod wire;

pub use cache::CacheMode;
pub use error::ProviderError;
pub use catalogue::Price;
pub use keys::{KeySource, Secret, mask};
pub use provider::{
    Capabilities, ModelEntry, ModelSettings, Provider, ProviderEntry, ProviderSettings, Registry,
    Turn, collect,
};
pub use types::*;
pub use wire::chat::ChatCompletions;
