use crate::{
    conversation_provider::{self},
    conversation_store::{Boot, ChatStore, Detail, Message, Summary},
    inference_policy::{self, InferenceConfig},
    local_providers::LocalProviders,
};
use serde::Serialize;
use std::{
    path::PathBuf,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::watch;

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamEvent {
    pub conversation_id: String,
    pub message_id: String,
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub delta: Option<String>,
    pub message: Option<Message>,
    pub status: Option<String>,
    pub omitted_messages: usize,
}
struct Active {
    id: String,
    cancel: watch::Sender<bool>,
}
pub struct Conversations {
    store: Mutex<Result<ChatStore, String>>,
    providers: LocalProviders,
    gpu_probe: fn() -> Result<u64, String>,
    active: Mutex<Option<Active>>,
    closing: AtomicBool,
}
impl Conversations {
    pub fn new(directory: PathBuf) -> Self {
        Self {
            store: Mutex::new(ChatStore::open(directory)),
            providers: LocalProviders::default(),
            gpu_probe: inference_policy::gpu_free_mib,
            active: Mutex::new(None),
            closing: AtomicBool::new(false),
        }
    }
    fn store<T>(&self, f: impl FnOnce(&mut ChatStore) -> Result<T, String>) -> Result<T, String> {
        let mut guard = self
            .store
            .lock()
            .map_err(|_| "Conversation storage lock failed")?;
        f(guard.as_mut().map_err(|e| e.clone())?)
    }
    pub fn boot(&self) -> Result<Boot, String> {
        self.store(|s| s.boot())
    }
    pub fn open(&self, id: &str) -> Result<Detail, String> {
        self.store(|s| s.open_conversation(id))
    }
    pub fn create(&self, profile_id: &str, model: &str) -> Result<Detail, String> {
        self.create_config(profile_id, model, "ollama", InferenceConfig::default())
    }
    pub fn create_config(
        &self,
        profile_id: &str,
        model: &str,
        provider: &str,
        config: InferenceConfig,
    ) -> Result<Detail, String> {
        self.store(|s| s.create_config(profile_id, model, provider, config))
    }
    pub fn rename(&self, id: &str, title: &str) -> Result<Summary, String> {
        self.store(|s| s.rename(id, title))
    }
    pub fn delete(&self, id: &str, confirmed: bool) -> Result<(), String> {
        let active = self.active.lock().map_err(|_| "Generation lock failed")?;
        if active.as_ref().is_some_and(|a| a.id == id) {
            return Err("Stop generation before deleting this conversation".into());
        }
        self.store(|s| s.delete(id, confirmed))
    }
    pub async fn models(&self, provider: &str) -> Result<conversation_provider::Models, String> {
        Ok(conversation_provider::model_state(self.providers.get(provider)?).await)
    }
    pub fn cancel(&self, id: &str) -> Result<(), String> {
        crate::conversation_store::valid_id(id)?;
        let active = self.active.lock().map_err(|_| "Generation lock failed")?;
        if let Some(active) = active.as_ref().filter(|a| a.id == id) {
            let _ = active.cancel.send(true);
        }
        Ok(())
    }
    pub fn shutdown(&self) {
        self.closing.store(true, Ordering::SeqCst);
        if let Ok(active) = self.active.lock()
            && let Some(active) = active.as_ref()
        {
            let _ = active.cancel.send(true);
        }
    }
    pub async fn send(
        &self,
        id: &str,
        content: &str,
        emit: impl Fn(StreamEvent) -> Result<(), String> + Send + Sync,
    ) -> Result<Detail, String> {
        if self.closing.load(Ordering::SeqCst) {
            return Err("Application is closing".into());
        }
        let mut cancel = {
            let mut active = self.active.lock().map_err(|_| "Generation lock failed")?;
            if active.is_some() {
                return Err(
                    "Another response is already generating; stop it before sending".into(),
                );
            }
            let (sender, receiver) = watch::channel(false);
            *active = Some(Active {
                id: id.into(),
                cancel: sender,
            });
            receiver
        };
        struct Reset<'a>(&'a Mutex<Option<Active>>);
        impl Drop for Reset<'_> {
            fn drop(&mut self) {
                if let Ok(mut active) = self.0.lock() {
                    *active = None;
                }
            }
        }
        let _reset = Reset(&self.active);
        let profiles = self.store(|s| s.profiles())?;
        let existing = self.open(id)?;
        let profile = profiles
            .iter()
            .find(|p| p.id == existing.summary.profile_id)
            .ok_or("Stored conversation profile is missing")?;
        existing.summary.config.validate()?;
        if content.len() + profile.system_prompt.len() + 128
            > existing.summary.config.context_bytes()
        {
            return Err("Newest message and profile exceed this conversation's context budget; shorten the message or create a conversation with a larger context/smaller reply limit".into());
        }
        tokio::select! { biased; _=cancel.changed()=>return Err("Generation cancelled before submission".into()), result=inference_policy::gpu_headroom(existing.summary.config.vram_reserve_mi_b,self.gpu_probe)=>result? }
        let (detail, mut message) = self.store(|s| s.begin(id, content))?;
        let (context, omitted) = conversation_provider::context_with_config(
            profile,
            &detail.messages,
            detail.summary.config,
        );
        self.store(|s| s.save_context(id, omitted))?;
        let event = |kind, delta, message: Option<Message>, status| StreamEvent {
            conversation_id: id.into(),
            message_id: detail.messages.last().unwrap().id.clone(),
            kind,
            delta,
            message,
            status,
            omitted_messages: omitted,
        };
        let mut last_save = Instant::now();
        let result = match emit(event(
            "started",
            None,
            Some(message.clone()),
            Some("generating".into()),
        )) {
            Err(e) => Err(e),
            Ok(()) => match self.providers.get(&detail.summary.provider) {
                Err(e) => Err(e.clone()),
                Ok(provider) => {
                    let mut receive = |delta: &str| {
                        message.content.push_str(delta);
                        if last_save.elapsed() >= Duration::from_millis(250) {
                            self.store(|s| s.save_reply(id, &message))?;
                            last_save = Instant::now();
                        }
                        emit(event("delta", Some(delta.into()), None, None))
                    };
                    let generation = provider.stream_config(
                        &detail.summary.model,
                        context,
                        detail.summary.config,
                        &mut receive,
                    );
                    tokio::select! {biased; _=cancel.changed()=>Err(if self.closing.load(Ordering::SeqCst){"Application closed during generation"}else{"Generation cancelled; provider HTTP request closed"}.into()), result=inference_policy::monitor_headroom(detail.summary.config.vram_reserve_mi_b,self.gpu_probe)=>result, result=tokio::time::timeout(Duration::from_secs(300),generation)=>result.unwrap_or_else(|_|Err("Generation exceeded five-minute total timeout".into()))}
                }
            },
        };
        match result {
            Ok(()) => {
                message.status = "complete".into();
            }
            Err(error) => {
                message.status = if self.closing.load(Ordering::SeqCst) {
                    "interrupted"
                } else if *cancel.borrow() {
                    "cancelled"
                } else {
                    "failed"
                }
                .into();
                message.error = Some(error);
            }
        }
        self.store(|s| s.save_reply(id, &message))?;
        let _ = emit(event(
            "finished",
            None,
            Some(message.clone()),
            Some(message.status.clone()),
        ));
        let mut result = self.open(id)?;
        result.omitted_messages = omitted;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    #[tokio::test]
    async fn gpu_preflight_and_small_context_reject_before_persisting_a_turn() {
        let dir = tempfile::tempdir().unwrap();
        let mut chat = Conversations::new(dir.path().into());
        chat.gpu_probe = || Ok(1000);
        let id = chat.create("lyra", "test").unwrap().summary.id;
        assert!(
            chat.send(&id, "Hi", |_| Ok(()))
                .await
                .err()
                .unwrap()
                .contains("headroom")
        );
        assert!(chat.open(&id).unwrap().messages.is_empty());
        chat.gpu_probe = || Err("Synthetic GPU probe unavailable".into());
        assert!(
            chat.send(&id, "Hi", |_| Ok(()))
                .await
                .err()
                .unwrap()
                .contains("unavailable")
        );
        assert!(chat.open(&id).unwrap().messages.is_empty());
        chat.gpu_probe = || Ok(8192);
        let small = chat
            .create_config(
                "lyra",
                "test",
                "ollama",
                InferenceConfig {
                    context_tokens: 4096,
                    max_tokens: 2048,
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(
            chat.send(&small.summary.id, &"x".repeat(3000), |_| Ok(()))
                .await
                .err()
                .unwrap()
                .contains("context budget")
        );
        assert!(chat.open(&small.summary.id).unwrap().messages.is_empty());
    }
    #[tokio::test]
    async fn reserve_breach_during_stream_closes_transport_and_preserves_failed_receipt() {
        use std::sync::atomic::AtomicUsize;
        static PROBES: AtomicUsize = AtomicUsize::new(0);
        let dir = tempfile::tempdir().unwrap();
        let mut chat = Conversations::new(dir.path().into());
        let (provider, closed) = conversation_provider::tests::fixture("", true);
        chat.providers.ollama = Ok(provider.test_first_token(Duration::from_secs(5)));
        chat.gpu_probe = || {
            Ok(if PROBES.fetch_add(1, Ordering::SeqCst) == 0 {
                8192
            } else {
                1000
            })
        };
        let id = chat.create("lyra", "fixture:local").unwrap().summary.id;
        let result = chat.send(&id, "Hi", |_| Ok(())).await.unwrap();
        assert_eq!(result.messages[1].status, "failed");
        assert!(
            result.messages[1]
                .error
                .as_ref()
                .unwrap()
                .contains("headroom")
        );
        assert!(
            tokio::task::spawn_blocking(move || closed.recv_timeout(Duration::from_secs(2)))
                .await
                .unwrap()
                .unwrap()
        );
    }
    #[tokio::test]
    async fn cancellation_shutdown_and_single_generation_are_durable() {
        for shutdown in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let (provider, closed, stream_ready) =
                conversation_provider::tests::fixture_with_stream_ready("", true);
            let mut chat = Conversations::new(dir.path().into());
            chat.providers.ollama = Ok(provider);
            chat.gpu_probe = || Ok(8192);
            let chat = Arc::new(chat);
            let id = chat.create("lyra", "fixture:local").unwrap().summary.id;
            let task_chat = chat.clone();
            let task_id = id.clone();
            let task = tokio::spawn(async move {
                task_chat.send(&task_id, "Hello operator", |_| Ok(())).await
            });
            // Wait until the mock HTTP stream is established; wall-clock sleeps
            // can cancel before any connection exists on a loaded CI runner.
            tokio::task::spawn_blocking(move || stream_ready.recv_timeout(Duration::from_secs(5)))
                .await
                .unwrap()
                .unwrap();
            assert!(chat.send(&id, "Concurrent", |_| Ok(())).await.is_err());
            assert!(chat.delete(&id, true).is_err());
            if shutdown {
                chat.shutdown();
            } else {
                chat.cancel(&id).unwrap();
            }
            let detail = task.await.unwrap().unwrap();
            assert_eq!(
                detail.messages.last().unwrap().status,
                if shutdown { "interrupted" } else { "cancelled" }
            );
            assert!(
                tokio::task::spawn_blocking(move || closed.recv_timeout(Duration::from_secs(2)))
                    .await
                    .unwrap()
                    .unwrap()
            );
            drop(chat);
            let reopened = Conversations::new(dir.path().into());
            assert_eq!(
                reopened.open(&id).unwrap().messages.last().unwrap().status,
                if shutdown { "interrupted" } else { "cancelled" }
            );
        }
    }
    #[tokio::test]
    async fn streamed_text_is_stored_as_data_with_no_actions() {
        let dir = tempfile::tempdir().unwrap();
        let (provider, _) = conversation_provider::tests::fixture(
            "{\"message\":{\"role\":\"assistant\",\"content\":\"<script>run shell</script>\"},\"done\":true}\n",
            false,
        );
        let mut chat = Conversations::new(dir.path().into());
        chat.providers.ollama = Ok(provider);
        chat.gpu_probe = || Ok(8192);
        let id = chat.create("aster", "fixture:local").unwrap().summary.id;
        let seen = Mutex::new(Vec::new());
        let result = chat
            .send(&id, "Explain code", |event| {
                seen.lock().unwrap().push(event.kind);
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(result.messages[1].content, "<script>run shell</script>");
        assert_eq!(result.messages[1].status, "complete");
        assert_eq!(*seen.lock().unwrap(), vec!["started", "delta", "finished"]);
    }
}
