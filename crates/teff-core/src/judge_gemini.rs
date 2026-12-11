//! The Gemini Decision transport: typed questions to one wire request, and the reply back to probabilities.

use std::time::Duration;

use futures_util::future::BoxFuture;
use teff_gate::judge::JudgeRequest;
use teff_provider::gemini_decision::{GeminiClient, GeminiError, GeminiReply, GeminiRequest};
use teff_provider::{ProviderEntry, Secret};

use crate::judge_transport::{DecisionTransport, Source, TransportError, TransportLimits, TransportReply};

// [SOT:judge:gemini-transport] Source Google: `r{i}q{j}` keys, `o000..` option keys, an extra `other`, cards between `<<<DATA` and `DATA>>>`.
#[allow(dead_code)]
pub struct GeminiTransport {
    entry: ProviderEntry,
    key: Option<Secret>,
    client: GeminiClient,
}

impl GeminiTransport {
    pub fn new(entry: ProviderEntry, key: Option<Secret>, client: GeminiClient) -> Self {
        let _ = (entry, key, client);
        unimplemented!()
    }
}

// [SOT:judge:gemini-map] Questions to wire questions (keys, `other`, card placement) and the reply back in option order.
pub fn build_request(reqs: &[JudgeRequest<'_>]) -> GeminiRequest {
    let _ = reqs;
    unimplemented!()
}

pub fn map_reply(reqs: &[JudgeRequest<'_>], reply: &GeminiReply) -> Vec<Vec<Option<Vec<f32>>>> {
    let _ = (reqs, reply);
    unimplemented!()
}

pub fn map_error(err: GeminiError) -> TransportError {
    let _ = err;
    unimplemented!()
}

impl DecisionTransport for GeminiTransport {
    fn source(&self) -> Source {
        unimplemented!()
    }

    fn model(&self) -> &str {
        unimplemented!()
    }

    fn limits(&self) -> TransportLimits {
        unimplemented!()
    }

    fn send<'a>(
        &'a self,
        reqs: &'a [JudgeRequest<'a>],
        timeout: Duration,
    ) -> BoxFuture<'a, Result<TransportReply, TransportError>> {
        let _ = (reqs, timeout);
        unimplemented!()
    }
}
