//! One bounded catalog read per account session. The host still decides
//! which IDs it offers. Never use a display name in a task command.
use super::AccountServices;
use maple_sdk::ModelCatalogResponse;
use std::collections::HashMap;

#[derive(Clone, uniffi::Record)]
pub struct WorkCatalog {
    pub speech: bool,
    pub transcription: bool,
    pub names: HashMap<String, String>,
}

impl From<ModelCatalogResponse> for WorkCatalog {
    fn from(catalog: ModelCatalogResponse) -> Self {
        let audio = catalog.audio.unwrap_or_default();
        // Same precedence as Maple Work's desktop catalog_model_labels,
        // without pulling the local execution runtime into a controller.
        let mut names = HashMap::new();
        let mut insert = |id: String, short: Option<String>, full: Option<String>| {
            if let Some(name) = short.into_iter().chain(full).find(|s| !s.trim().is_empty()) {
                names.insert(id, name);
            }
        };
        for model in catalog.data {
            insert(model.id, model.short_name, model.display_name);
        }
        for alias in catalog.aliases {
            insert(alias.id, alias.short_name, alias.label);
        }
        Self {
            speech: audio.speech.is_some_and(|item| item.available),
            transcription: audio.transcription.is_some_and(|item| item.available),
            names,
        }
    }
}

#[uniffi::export]
impl AccountServices {
    pub async fn work_catalog(&self) -> Option<WorkCatalog> {
        self.model_catalog()
            .await
            .map(|catalog| WorkCatalog::from((*catalog).clone()))
    }
}

impl AccountServices {
    pub(crate) async fn model_catalog(&self) -> Option<std::sync::Arc<ModelCatalogResponse>> {
        self.catalog
            .get_or_try_init(|| async {
                self.run(20, |client| async move {
                    client
                        .get_model_catalog()
                        .await
                        .ok()
                        .map(std::sync::Arc::new)
                })
                .await
                .flatten()
                .ok_or(())
            })
            .await
            .ok()
            .cloned()
    }
}

#[test]
fn names_and_voice_are_advisory_and_preserve_the_hosts_ids() {
    let view = WorkCatalog::from(
        serde_json::from_value::<ModelCatalogResponse>(serde_json::json!({
            "object": "list",
            "data": [
                {"id":"long-a", "short_name":"A", "display_name":"Long A"},
                {"id":"long-b", "short_name":" ", "display_name":"Long B"},
                {"id":"unchanged"}
            ],
            "aliases":[{"id":"alias-a","label":"Also A","target_model":"long-a"}],
            "audio":{"speech":{"available":true,"model":"voice"}}
        }))
        .unwrap(),
    );
    assert_eq!(view.names["long-a"], "A");
    assert_eq!(view.names["long-b"], "Long B");
    assert_eq!(view.names["alias-a"], "Also A");
    assert!(!view.names.contains_key("unchanged"));
    assert!(view.speech && !view.transcription);
}
