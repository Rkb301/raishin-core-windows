use crate::{
    conversation_provider::{ConversationProvider, Ollama},
    llamacpp_provider::LlamaCpp,
};
use serde::Serialize;
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Capabilities {
    streaming: bool,
    cancellation: bool,
    model_inventory: bool,
    request_context: bool,
    request_gpu_offload: bool,
    server_context: bool,
}
#[derive(Serialize)]
pub struct ProviderMetadata {
    id: &'static str,
    name: &'static str,
    endpoint: &'static str,
    capabilities: Capabilities,
    description: &'static str,
}
pub fn metadata() -> Vec<ProviderMetadata> {
    vec![
        ProviderMetadata {
            id: "ollama",
            name: "Ollama",
            endpoint: "http://127.0.0.1:11434",
            capabilities: Capabilities {
                streaming: true,
                cancellation: true,
                model_inventory: true,
                request_context: true,
                request_gpu_offload: true,
                server_context: false,
            },
            description: "Installed local models; context requested per generation. Start Ollama manually.",
        },
        ProviderMetadata {
            id: "llamacpp",
            name: "llama.cpp",
            endpoint: "http://127.0.0.1:8081",
            capabilities: Capabilities {
                streaming: true,
                cancellation: true,
                model_inventory: false,
                request_context: false,
                request_gpu_offload: false,
                server_context: true,
            },
            description: "One manually loaded server model. Server context must cover the selected budget. No runtime/model lifecycle control.",
        },
    ]
}
pub struct LocalProviders {
    pub ollama: Result<Ollama, String>,
    pub llamacpp: Result<LlamaCpp, String>,
}
impl Default for LocalProviders {
    fn default() -> Self {
        Self {
            ollama: Ollama::new(),
            llamacpp: LlamaCpp::new(),
        }
    }
}
impl LocalProviders {
    pub fn get(&self, id: &str) -> Result<&dyn ConversationProvider, String> {
        match id {
            "ollama" => self
                .ollama
                .as_ref()
                .map(|p| p as &dyn ConversationProvider)
                .map_err(Clone::clone),
            "llamacpp" => self
                .llamacpp
                .as_ref()
                .map(|p| p as &dyn ConversationProvider)
                .map_err(Clone::clone),
            _ => Err("Unknown local inference provider".into()),
        }
    }
}
