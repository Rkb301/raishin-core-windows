use crate::inference_policy::InferenceConfig;
use crate::{
    conversation_store::{Message, Profile, valid_model},
    observation::now,
};
use serde::{Deserialize, Serialize};
use std::{future::Future, pin::Pin, time::Duration};

const ENDPOINT: &str = "http://127.0.0.1:11434";
#[derive(Clone, Debug, Serialize)]
pub struct Model {
    pub name: String,
    pub size: Option<u64>,
    #[serde(rename = "contextTokens")]
    pub context_tokens: Option<u32>,
    pub quantization: Option<String>,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Models {
    pub provider: String,
    pub status: String,
    pub models: Vec<Model>,
    pub error: Option<String>,
    pub observed_at: u64,
}
#[derive(Clone, Serialize)]
pub struct ContextMessage {
    pub role: String,
    pub content: String,
}
pub fn context(profile: &Profile, history: &[Message]) -> (Vec<ContextMessage>, usize) {
    context_with_config(profile, history, InferenceConfig::default())
}
pub fn context_with_config(
    profile: &Profile,
    history: &[Message],
    config: InferenceConfig,
) -> (Vec<ContextMessage>, usize) {
    let mut budget = config
        .context_bytes()
        .saturating_sub(profile.system_prompt.len() + 64);
    // begin() appends the current user turn and an empty generating assistant.
    // Keep this user, but only include *complete pairs* from earlier history:
    // omitting an unfinished reply alone would leave its old request active.
    let pending = match history.last() {
        Some(last) if last.role == "assistant" && last.status == "generating" => history
            .len()
            .checked_sub(2)
            .filter(|&i| history[i].role == "user" && history[i].status == "complete"),
        Some(last) if last.role == "user" && last.status == "complete" => Some(history.len() - 1),
        _ => None,
    };
    let mut selected = Vec::new();
    if let Some(index) = pending {
        let current = &history[index];
        // Native input/profile validation guarantees this current turn fits.
        budget = budget.saturating_sub(current.content.len() + 64);
        selected.push(current);
    }
    let earlier = &history[..pending.unwrap_or(history.len())];
    for pair in earlier.windows(2).rev() {
        if pair[0].role != "user"
            || pair[1].role != "assistant"
            || pair.iter().any(|m| m.status != "complete")
        {
            continue;
        }
        let cost = pair.iter().map(|m| m.content.len() + 64).sum::<usize>();
        if selected.len() + 2 > 24 || cost > budget {
            break;
        }
        budget -= cost;
        selected.extend([&pair[1], &pair[0]]);
    }
    selected.reverse();
    let mut selected = selected
        .into_iter()
        .map(|m| ContextMessage {
            role: m.role.clone(),
            content: m.content.clone(),
        })
        .collect::<Vec<_>>();
    let omitted = history
        .iter()
        .filter(|m| m.status != "generating")
        .count()
        .saturating_sub(selected.len());
    selected.insert(
        0,
        ContextMessage {
            role: "system".into(),
            content: profile.system_prompt.clone(),
        },
    );
    (selected, omitted)
}
pub(crate) type ProviderFuture<'a, T> =
    Pin<Box<dyn Future<Output = Result<T, String>> + Send + 'a>>;
pub trait ConversationProvider: Send + Sync {
    fn id(&self) -> &'static str;
    fn models(&self) -> ProviderFuture<'_, Vec<Model>>;
    fn stream<'a>(
        &'a self,
        model: &'a str,
        messages: Vec<ContextMessage>,
        delta: &'a mut (dyn FnMut(&str) -> Result<(), String> + Send),
    ) -> ProviderFuture<'a, ()> {
        self.stream_config(model, messages, InferenceConfig::default(), delta)
    }
    fn stream_config<'a>(
        &'a self,
        model: &'a str,
        messages: Vec<ContextMessage>,
        config: InferenceConfig,
        delta: &'a mut (dyn FnMut(&str) -> Result<(), String> + Send),
    ) -> ProviderFuture<'a, ()>;
}
pub struct Ollama {
    client: reqwest::Client,
    endpoint: String,
    first_token: Duration,
    idle: Duration,
}
impl Ollama {
    pub fn new() -> Result<Self, String> {
        Ok(Self {
            client: reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(3))
                .pool_max_idle_per_host(0)
                .build()
                .map_err(|_| "Local provider HTTP initialization failed")?,
            endpoint: ENDPOINT.into(),
            first_token: Duration::from_secs(120),
            idle: Duration::from_secs(30),
        })
    }
    #[cfg(test)]
    pub(crate) fn test_first_token(mut self, duration: Duration) -> Self {
        self.first_token = duration;
        self
    }
    async fn json(
        &self,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> Result<serde_json::Value, String> {
        let request = if let Some(body) = body {
            self.client
                .post(format!("{}{path}", self.endpoint))
                .json(&body)
        } else {
            self.client.get(format!("{}{path}", self.endpoint))
        };
        let mut response = request
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .map_err(network_error)?;
        if !response.status().is_success() {
            return Err(format!(
                "Ollama returned HTTP {}",
                response.status().as_u16()
            ));
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(network_error)? {
            if bytes.len() + chunk.len() > 1024 * 1024 {
                return Err("Ollama metadata exceeded 1 MiB limit".into());
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes).map_err(|_| "Ollama returned malformed metadata".into())
    }
    async fn validate_model(&self, name: &str, config: InferenceConfig) -> Result<(), String> {
        valid_model(name)?;
        if !self.models().await?.iter().any(|m| m.name == name) {
            return Err("Selected local model is no longer available; refresh models and choose an installed local model".into());
        }
        let show = self
            .json("/api/show", Some(serde_json::json!({"model":name})))
            .await?;
        if remote(&show) {
            return Err("Remote/cloud model routing is forbidden".into());
        }
        if let Some(capabilities) = show.get("capabilities").and_then(|v| v.as_array())
            && !capabilities
                .iter()
                .any(|v| v.as_str() == Some("completion"))
        {
            return Err("Selected model does not support conversation completion".into());
        }
        if let Some(info) = show.get("model_info").and_then(|v| v.as_object()) {
            for (key, value) in info {
                if key.ends_with(".context_length")
                    && value
                        .as_u64()
                        .is_some_and(|n| n < u64::from(config.context_tokens))
                {
                    return Err("Selected model reports less than the requested context".into());
                }
            }
        }
        Ok(())
    }
}
fn network_error(e: reqwest::Error) -> String {
    if e.is_timeout() {
        "Ollama request timed out"
    } else if e.is_connect() {
        "Ollama is unreachable at 127.0.0.1:11434; start it manually"
    } else {
        "Ollama connection failed or disconnected"
    }
    .into()
}
fn remote(value: &serde_json::Value) -> bool {
    ["remote_host", "remote_model"].iter().any(|key| {
        value
            .get(key)
            .is_some_and(|v| !v.is_null() && v.as_str() != Some(""))
    })
}
impl ConversationProvider for Ollama {
    fn id(&self) -> &'static str {
        "ollama"
    }
    fn models(&self) -> ProviderFuture<'_, Vec<Model>> {
        Box::pin(async move {
            let value = self.json("/api/tags", None).await?;
            let list = value
                .get("models")
                .and_then(|v| v.as_array())
                .ok_or("Ollama model list is malformed")?;
            if list.len() > 500 {
                return Err("Ollama model list exceeds 500 entries".into());
            }
            let mut result = Vec::new();
            for value in list {
                let name = value
                    .get("name")
                    .and_then(|v| v.as_str())
                    .ok_or("Ollama model name is malformed")?;
                let size = value
                    .get("size")
                    .and_then(|v| v.as_u64())
                    .ok_or("Ollama model size is malformed")?;
                if !remote(value) && valid_model(name).is_ok() && size > 0 {
                    result.push(Model {
                        name: name.into(),
                        size: Some(size),
                        context_tokens: None,
                        quantization: value
                            .pointer("/details/quantization_level")
                            .and_then(|v| v.as_str())
                            .filter(|s| s.len() <= 100)
                            .map(str::to_owned),
                    });
                }
            }
            Ok(result)
        })
    }
    fn stream_config<'a>(
        &'a self,
        model: &'a str,
        messages: Vec<ContextMessage>,
        config: InferenceConfig,
        delta: &'a mut (dyn FnMut(&str) -> Result<(), String> + Send),
    ) -> ProviderFuture<'a, ()> {
        Box::pin(async move {
            config.validate()?;
            self.validate_model(model, config).await?;
            let mut options = serde_json::json!({"num_ctx":config.context_tokens,"num_predict":config.max_tokens});
            if let Some(layers) = config.gpu_layers {
                options["num_gpu"] = layers.into();
            }
            let request=self.client.post(format!("{}/api/chat",self.endpoint)).json(&serde_json::json!({"model":model,"messages":messages,"stream":true,"think":false,"options":options})).send();
            let mut response = tokio::time::timeout(self.first_token, request)
                .await
                .map_err(|_| "Ollama first-response timeout (120 seconds)")?
                .map_err(network_error)?;
            if !response.status().is_success() {
                return Err(format!(
                    "Ollama chat returned HTTP {}",
                    response.status().as_u16()
                ));
            }
            let mut buffer = Vec::new();
            let mut total = 0usize;
            let mut first = true;
            let mut content_bytes = 0usize;
            loop {
                let timeout = if first { self.first_token } else { self.idle };
                let chunk = tokio::time::timeout(timeout, response.chunk())
                    .await
                    .map_err(|_| {
                        if first {
                            "Ollama first-token timeout"
                        } else {
                            "Ollama stream stalled (30-second idle timeout)"
                        }
                    })?
                    .map_err(network_error)?;
                let Some(chunk) = chunk else {
                    return Err("Ollama disconnected before a completion marker".into());
                };
                total += chunk.len();
                if total > 2 * 1024 * 1024 {
                    return Err("Ollama stream exceeded 2 MiB limit".into());
                }
                buffer.extend_from_slice(&chunk);
                while let Some(end) = buffer.iter().position(|b| *b == b'\n') {
                    let line = buffer.drain(..=end).collect::<Vec<_>>();
                    if line.len() > 128 * 1024 {
                        return Err("Ollama stream fragment exceeded limit".into());
                    }
                    if line.iter().all(u8::is_ascii_whitespace) {
                        continue;
                    }
                    let fragment: Fragment = serde_json::from_slice(&line)
                        .map_err(|_| "Ollama returned a malformed stream fragment")?;
                    if fragment.error.is_some() {
                        return Err("Ollama reported a generation error".into());
                    }
                    if !fragment.done && fragment.message.is_none() {
                        return Err("Ollama returned a malformed stream fragment".into());
                    }
                    if let Some(message) = fragment.message {
                        if message.role != "assistant" {
                            return Err("Ollama returned an unexpected message role".into());
                        }
                        if !message.content.is_empty() {
                            content_bytes += message.content.len();
                            if content_bytes > 64 * 1024 {
                                return Err("Reply exceeded the 64 KiB safety limit".into());
                            }
                            delta(&message.content)?;
                            first = false;
                        }
                    }
                    if fragment.done {
                        if content_bytes == 0 {
                            return Err("Ollama completed without response content".into());
                        }
                        return Ok(());
                    }
                }
                if buffer.len() > 128 * 1024 {
                    return Err("Ollama stream fragment exceeded limit".into());
                }
            }
        })
    }
}
#[derive(Deserialize)]
struct Fragment {
    done: bool,
    message: Option<FragmentMessage>,
    error: Option<serde_json::Value>,
}
#[derive(Deserialize)]
struct FragmentMessage {
    role: String,
    #[serde(default)]
    content: String,
}

pub async fn model_state(provider: &dyn ConversationProvider) -> Models {
    match provider.models().await {
        Ok(models) => Models {
            provider: provider.id().into(),
            status: "ready".into(),
            models,
            error: None,
            observed_at: now(),
        },
        Err(error) => Models {
            provider: provider.id().into(),
            status: if error.contains("malformed") {
                "malformed"
            } else {
                "unavailable"
            }
            .into(),
            models: Vec::new(),
            error: Some(error),
            observed_at: now(),
        },
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::{Read, Write};
    fn metadata_fixture(body: &'static str) -> Ollama {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut request = [0u8; 4096];
            assert!(socket.read(&mut request).unwrap() > 0);
            write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",body.len(),body).unwrap();
        });
        let mut provider = Ollama::new().unwrap();
        provider.endpoint = endpoint;
        provider
    }
    #[tokio::test]
    async fn discovery_offline_malformed_and_model_removed() {
        let provider = metadata_fixture(
            r#"{"models":[{"name":"local","size":123},{"name":"alias","size":1,"remote_host":"https://ollama.com"},{"name":"bad:cloud","size":1}]}"#,
        );
        let models = provider.models().await.unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].name, "local");
        let provider = metadata_fixture(r#"{"models":[]}"#);
        assert!(
            provider
                .stream("gone:local", Vec::new(), &mut |_| Ok(()))
                .await
                .unwrap_err()
                .contains("no longer available")
        );
        let provider = metadata_fixture(r#"{"unexpected":true}"#);
        assert!(provider.models().await.unwrap_err().contains("malformed"));
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut provider = Ollama::new().unwrap();
        provider.endpoint = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        assert!(provider.models().await.unwrap_err().contains("unreachable"));
    }
    pub(crate) fn fixture(
        stream: &'static str,
        stall: bool,
    ) -> (Ollama, std::sync::mpsc::Receiver<bool>) {
        let (provider, closed, _stream_ready) = fixture_with_stream_ready(stream, stall);
        (provider, closed)
    }
    pub(crate) fn fixture_with_stream_ready(
        stream: &'static str,
        stall: bool,
    ) -> (
        Ollama,
        std::sync::mpsc::Receiver<bool>,
        std::sync::mpsc::Receiver<()>,
    ) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for index in 0..3 {
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut request = Vec::new();
                let mut bytes = [0u8; 4096];
                loop {
                    let n = socket.read(&mut bytes).unwrap();
                    if n == 0 {
                        return;
                    }
                    request.extend_from_slice(&bytes[..n]);
                    if let Some(end) = request.windows(4).position(|v| v == b"\r\n\r\n") {
                        let header = String::from_utf8_lossy(&request[..end]).to_ascii_lowercase();
                        let length = header
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length: "))
                            .and_then(|s| s.parse::<usize>().ok())
                            .unwrap_or(0);
                        if request.len() >= end + 4 + length {
                            break;
                        }
                    }
                }
                if index < 2 {
                    let body = if index == 0 {
                        r#"{"models":[{"name":"fixture:local","size":123}]}"#
                    } else {
                        r#"{"capabilities":["completion"],"model_info":{"fixture.context_length":8192}}"#
                    };
                    write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",body.len(),body).unwrap();
                } else {
                    let header = if stall {
                        "HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n".into()
                    } else {
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            stream.len(),
                            stream
                        )
                    };
                    socket.write_all(header.as_bytes()).unwrap();
                    socket.flush().unwrap();
                    let _ = ready_tx.send(());
                    if stall {
                        let closed = matches!(socket.read(&mut bytes), Ok(0))
                            || socket.take_error().ok().flatten().is_some();
                        let _ = tx.send(closed);
                    }
                }
            }
        });
        let mut provider = Ollama::new().unwrap();
        provider.endpoint = endpoint;
        provider.first_token = Duration::from_millis(100);
        provider.idle = Duration::from_millis(100);
        (provider, rx, ready_rx)
    }
    #[tokio::test]
    async fn normal_malformed_disconnect_empty_and_timeout() {
        for (body, expected) in [
            (
                "{\"message\":{\"role\":\"assistant\",\"content\":\"Hello \"},\"done\":false}\n{\"message\":{\"role\":\"assistant\",\"content\":\"operator\"},\"done\":true}\n",
                None,
            ),
            ("not json\n", Some("malformed")),
            (
                "{\"message\":{\"role\":\"assistant\",\"content\":\"partial\"},\"done\":false}\n",
                Some("disconnected"),
            ),
            (
                "{\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true}\n",
                Some("without response"),
            ),
        ] {
            let (provider, _) = fixture(body, false);
            let mut content = String::new();
            let result = provider
                .stream("fixture:local", Vec::new(), &mut |d| {
                    content.push_str(d);
                    Ok(())
                })
                .await;
            if let Some(expected) = expected {
                assert!(result.unwrap_err().contains(expected));
            } else {
                result.unwrap();
                assert_eq!(content, "Hello operator");
            }
        }
        let (provider, closed) = fixture("", true);
        assert!(
            provider
                .stream("fixture:local", Vec::new(), &mut |_| Ok(()))
                .await
                .unwrap_err()
                .contains("timeout")
        );
        assert!(
            tokio::task::spawn_blocking(move || closed.recv_timeout(Duration::from_secs(2)))
                .await
                .unwrap()
                .unwrap()
        );
    }
    #[tokio::test]
    async fn cancelling_first_token_closes_real_http_request() {
        let (mut provider, closed) = fixture("", true);
        provider.first_token = Duration::from_secs(5);
        let mut callback = |_: &str| Ok(());
        let stream = provider.stream("fixture:local", Vec::new(), &mut callback);
        assert!(
            tokio::time::timeout(Duration::from_millis(150), stream)
                .await
                .is_err()
        );
        assert!(
            tokio::task::spawn_blocking(move || closed.recv_timeout(Duration::from_secs(2)))
                .await
                .unwrap()
                .unwrap()
        );
    }
    #[test]
    fn remote_routes_and_cloud_names_are_rejected() {
        assert!(remote(
            &serde_json::json!({"remote_host":"https://ollama.com"})
        ));
        assert!(remote(&serde_json::json!({"remote_model":"model"})));
        assert!(valid_model("model:cloud").is_err());
        assert!(!remote(&serde_json::json!({"model":"local"})));
    }
    #[test]
    fn context_is_bounded_and_profiles_distinct() {
        let p: Vec<Profile> = serde_json::from_str(include_str!("profiles.json")).unwrap();
        assert_ne!(p[0].system_prompt, p[1].system_prompt);
        let history = (0..30)
            .map(|i| Message {
                id: i.to_string(),
                role: if i % 2 == 0 { "user" } else { "assistant" }.into(),
                content: "x".repeat(1000),
                status: "complete".into(),
                created_at: 0,
                error: None,
            })
            .collect::<Vec<_>>();
        let (ctx, omitted) = context(&p[0], &history);
        assert!(omitted > 0);
        assert!(ctx.iter().map(|m| m.content.len() + 64).sum::<usize>() <= 6000);
        assert_eq!(ctx[1].role, "user");
    }
    fn history_message(role: &str, status: &str, content: &str) -> Message {
        Message {
            id: String::new(),
            role: role.into(),
            content: content.into(),
            status: status.into(),
            created_at: 0,
            error: None,
        }
    }
    fn test_profile() -> Profile {
        serde_json::from_str::<Vec<Profile>>(include_str!("profiles.json"))
            .unwrap()
            .remove(0)
    }
    #[test]
    fn context_drops_entire_unfinished_exchange_and_keeps_newest_request() {
        for status in ["cancelled", "failed", "interrupted"] {
            let history = vec![
                history_message("user", "complete", "A completed question"),
                history_message("assistant", "complete", "A completed answer"),
                history_message("user", "complete", "Write an old story"),
                history_message("assistant", status, "An unfinished story"),
                history_message("user", "complete", "What is two plus two?"),
                history_message("assistant", "generating", ""),
            ];
            let (context, omitted) = context(&test_profile(), &history);
            assert_eq!(
                context.iter().map(|m| m.role.as_str()).collect::<Vec<_>>(),
                vec!["system", "user", "assistant", "user"]
            );
            assert_eq!(
                context
                    .iter()
                    .skip(1)
                    .map(|m| m.content.as_str())
                    .collect::<Vec<_>>(),
                vec![
                    "A completed question",
                    "A completed answer",
                    "What is two plus two?"
                ]
            );
            assert_eq!(
                omitted, 2,
                "Both members of the {status} exchange must be omitted"
            );
            assert_eq!(history[2].content, "Write an old story");
        }
    }
    #[test]
    fn context_budget_never_splits_a_pair_and_preserves_pending_user() {
        let history = vec![
            history_message("user", "complete", "Older small request"),
            history_message("assistant", "complete", "Older small answer"),
            history_message("user", "complete", &"u".repeat(1000)),
            history_message("assistant", "complete", &"a".repeat(3000)),
            history_message("user", "complete", &"n".repeat(3000)),
            history_message("assistant", "generating", ""),
        ];
        let (context, omitted) = context(&test_profile(), &history);
        assert_eq!(context.len(), 2);
        assert_eq!(context[1].content, "n".repeat(3000));
        assert_eq!(omitted, 4);
        assert!(context.iter().map(|m| m.content.len() + 64).sum::<usize>() <= 6000);
    }
    #[test]
    fn context_message_limit_selects_recent_whole_pairs() {
        let mut history = Vec::new();
        for i in 0..20 {
            history.push(history_message("user", "complete", &format!("user{i}")));
            history.push(history_message(
                "assistant",
                "complete",
                &format!("reply{i}"),
            ));
        }
        history.push(history_message("user", "complete", "newest"));
        // Also supports a newest user before its generating placeholder exists.
        let (context, omitted) = context(&test_profile(), &history);
        assert_eq!(context.len(), 24);
        assert_eq!(omitted, 18);
        assert_eq!(context[1].content, "user9");
        assert_eq!(context.last().unwrap().content, "newest");
        for (i, m) in context.iter().skip(1).enumerate() {
            assert_eq!(m.role, if i % 2 == 0 { "user" } else { "assistant" });
        }
    }
}
