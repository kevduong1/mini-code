//! HTTP client + Provider impl. (WP3)

use mini_core::config::ModelProfile;
use mini_core::provider::{CompletionRequest, DeltaStream, Provider, ProviderError};
use tokio_util::sync::CancellationToken;

/// OpenAI-compatible chat completions provider.
pub struct OpenAiProvider {
    profile: ModelProfile,
    // WP3: reqwest::Client etc.
}

impl OpenAiProvider {
    pub fn new(profile: ModelProfile) -> Self {
        Self { profile }
    }

    pub fn profile(&self) -> &ModelProfile {
        &self.profile
    }
}

#[async_trait::async_trait]
impl Provider for OpenAiProvider {
    fn name(&self) -> &str {
        "openai-compat"
    }

    async fn complete(
        &self,
        req: CompletionRequest,
        cancel: CancellationToken,
    ) -> Result<DeltaStream, ProviderError> {
        let _ = (req, cancel);
        unimplemented!("WP3: OpenAI-compatible streaming client")
    }
}
