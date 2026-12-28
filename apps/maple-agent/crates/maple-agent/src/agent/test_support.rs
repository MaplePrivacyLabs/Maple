use super::*;
use pi_ai::faux::FauxProvider;

/// Side-model requests to their own script, the rest to the task's.
pub(super) struct SplitStream {
    pub(super) task: FauxProvider,
    pub(super) side: FauxProvider,
}

impl pi_ai::StreamFn for SplitStream {
    fn stream(
        &self,
        model: &pi_ai::Model,
        context: pi_ai::Context,
        options: pi_ai::StreamOptions,
    ) -> pi_ai::AssistantMessageStream {
        if side_models::SIDE_MODELS.contains(&model.id.as_str()) {
            self.side.stream(model, context, options)
        } else {
            self.task.stream(model, context, options)
        }
    }
}

#[cfg(feature = "test-support")]
impl AgentRuntimeHandle {
    /// Run host integration tests with a scripted provider and a loopback API.
    pub async fn start_scripted(&self, project: &std::path::Path) -> FauxProvider {
        self.start(
            crate::maple_api::test_maple_api_session(&self.user_id),
            Some(AgentStartRequest {
                project_root: Some(project.to_string_lossy().into_owned()),
                model: Some("glm-5-3".into()),
            }),
        )
        .await
        .unwrap();
        let provider = FauxProvider::new();
        self.runtime()
            .await
            .unwrap()
            .use_stream_fn(Arc::new(SplitStream {
                task: provider.clone(),
                side: FauxProvider::new(),
            }));
        provider
    }
}
