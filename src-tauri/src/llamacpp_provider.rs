//! Single manually loaded llama-server. API: upstream tools/server/README.md.
//! No router model autoload, launch, download, unload, arbitrary URL or tools.
use crate::{
    conversation_provider::{ContextMessage, ConversationProvider, Model, ProviderFuture},
    inference_policy::InferenceConfig,
};
use serde_json::Value;
use std::time::{Duration, Instant};

pub struct LlamaCpp {
    client: reqwest::Client,
    endpoint: String,
    first_token: Duration,
    idle: Duration,
}
impl LlamaCpp {
    pub fn new() -> Result<Self, String> {
        Ok(Self {
            client: reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(3))
                .pool_max_idle_per_host(0)
                .build()
                .map_err(|_| "Local provider HTTP initialization failed")?,
            endpoint: "http://127.0.0.1:8081".into(),
            first_token: Duration::from_secs(120),
            idle: Duration::from_secs(30),
        })
    }
    async fn json(&self, path: &str) -> Result<Value, String> {
        let mut response = self
            .client
            .get(format!("{}{path}", self.endpoint))
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .map_err(network_error)?;
        if !response.status().is_success() {
            return Err(format!(
                "llama.cpp returned HTTP {} (server may be loading)",
                response.status().as_u16()
            ));
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(network_error)? {
            if bytes.len() + chunk.len() > 1024 * 1024 {
                return Err("llama.cpp metadata exceeded 1 MiB limit".into());
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes).map_err(|_| "llama.cpp returned malformed metadata".into())
    }
    async fn discover(&self) -> Result<Vec<Model>, String> {
        let health = self.json("/health").await?;
        if health.get("status").and_then(Value::as_str) != Some("ok") {
            return Err("llama.cpp is not ready".into());
        }
        let props = self.json("/props").await?;
        if props.get("is_sleeping").and_then(Value::as_bool) == Some(true) {
            return Err("llama.cpp model is sleeping; load it manually before connecting".into());
        }
        let context=props.pointer("/default_generation_settings/n_ctx").and_then(Value::as_u64).and_then(|n|u32::try_from(n).ok()).filter(|&n|n>0).ok_or("llama.cpp loaded context is unavailable; use a single manually loaded model server")?;
        let value = self.json("/v1/models").await?;
        let list = value
            .get("data")
            .and_then(Value::as_array)
            .ok_or("llama.cpp model list is malformed")?;
        if list.len() != 1 {
            return Err("llama.cpp must expose one manually loaded model; router/autoload mode is unsupported".into());
        }
        let entry = &list[0];
        let name = entry
            .get("id")
            .and_then(Value::as_str)
            .ok_or("llama.cpp model name is malformed")?;
        valid_model(name)?;
        if !entry.get("meta").is_some_and(Value::is_object) {
            return Err("llama.cpp model metadata is unavailable while loading".into());
        }
        Ok(vec![Model {
            name: name.into(),
            size: entry.pointer("/meta/size").and_then(Value::as_u64),
            context_tokens: Some(context),
            quantization: None,
        }])
    }
}
pub fn valid_model(name: &str) -> Result<(), String> {
    if name.is_empty()
        || name.len() > 512
        || name.chars().any(char::is_control)
        || name.contains("://")
    {
        Err("Invalid local llama.cpp model identifier".into())
    } else {
        Ok(())
    }
}
fn network_error(e: reqwest::Error) -> String {
    if e.is_timeout() {
        "llama.cpp request timed out"
    } else if e.is_connect() {
        "llama.cpp is unreachable at 127.0.0.1:8081; start it manually"
    } else {
        "llama.cpp connection failed or disconnected"
    }
    .into()
}
impl ConversationProvider for LlamaCpp {
    fn id(&self) -> &'static str {
        "llamacpp"
    }
    fn models(&self) -> ProviderFuture<'_, Vec<Model>> {
        Box::pin(self.discover())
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
            if config.gpu_layers.is_some() {
                return Err("llama.cpp GPU offload is server-owned".into());
            }
            valid_model(model)?;
            let models = self.discover().await?;
            let selected = models
                .iter()
                .find(|m| m.name == model)
                .ok_or("Selected llama.cpp model is no longer loaded; refresh models")?;
            if selected.context_tokens.unwrap_or(0) < config.context_tokens {
                return Err("llama.cpp server context is smaller than requested; restart the server manually with sufficient --ctx-size and --parallel 1".into());
            }
            // Context allocation is server-owned. We bound selected messages locally;
            // do not invent a per-request n_ctx option or silently change server state.
            let request=self.client.post(format!("{}/v1/chat/completions",self.endpoint)).json(&serde_json::json!({"model":model,"messages":messages,"stream":true,"max_tokens":config.max_tokens,"chat_template_kwargs":{"enable_thinking":false}})).send();
            let mut response = tokio::time::timeout(self.first_token, request)
                .await
                .map_err(|_| "llama.cpp first-response timeout")?
                .map_err(network_error)?;
            if !response.status().is_success() {
                return Err(format!(
                    "llama.cpp chat returned HTTP {}",
                    response.status().as_u16()
                ));
            }
            let mut parser = SseParser::default();
            let mut last_content = Instant::now();
            loop {
                let limit = if parser.content_bytes == 0 {
                    self.first_token
                } else {
                    self.idle
                };
                let remaining = limit
                    .checked_sub(last_content.elapsed())
                    .ok_or("llama.cpp stream stalled or first token timed out")?;
                let chunk = tokio::time::timeout(remaining, response.chunk())
                    .await
                    .map_err(|_| "llama.cpp stream stalled or first token timed out")?
                    .map_err(network_error)?
                    .ok_or("llama.cpp disconnected before [DONE]")?;
                let before = parser.content_bytes;
                if parser.push(&chunk, delta)? {
                    return Ok(());
                }
                if parser.content_bytes > before {
                    last_content = Instant::now();
                }
            }
        })
    }
}
#[derive(Default)]
struct SseParser {
    buffer: Vec<u8>,
    event: Vec<u8>,
    total: usize,
    content_bytes: usize,
    finished: bool,
}
impl SseParser {
    fn push(
        &mut self,
        chunk: &[u8],
        delta: &mut (dyn FnMut(&str) -> Result<(), String> + Send),
    ) -> Result<bool, String> {
        self.total += chunk.len();
        if self.total > 2 * 1024 * 1024 {
            return Err("llama.cpp stream exceeded 2 MiB limit".into());
        }
        self.buffer.extend_from_slice(chunk);
        while let Some(end) = self.buffer.iter().position(|&b| b == b'\n') {
            let mut line = self.buffer.drain(..=end).collect::<Vec<_>>();
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            if line.is_empty() {
                if self.event.is_empty() {
                    continue;
                }
                let event = std::mem::take(&mut self.event);
                let payload = std::str::from_utf8(&event)
                    .map_err(|_| "llama.cpp malformed UTF-8 stream")?
                    .trim();
                if payload == "[DONE]" {
                    if self.content_bytes == 0 {
                        return Err("llama.cpp completed without response content".into());
                    }
                    if !self.finished {
                        return Err("llama.cpp [DONE] arrived without a finish reason".into());
                    }
                    return Ok(true);
                }
                let v: Value =
                    serde_json::from_str(payload).map_err(|_| "llama.cpp malformed stream JSON")?;
                if v.get("error").is_some() {
                    return Err("llama.cpp reported a generation error".into());
                }
                let choices = v
                    .get("choices")
                    .and_then(Value::as_array)
                    .ok_or("llama.cpp malformed stream choices")?;
                if choices.is_empty() && v.get("usage").is_some() {
                    continue;
                }
                if choices.len() != 1 {
                    return Err("llama.cpp malformed stream choices".into());
                }
                let choice = &choices[0];
                if choice.get("index").and_then(Value::as_u64) != Some(0) {
                    return Err("llama.cpp unexpected choice index".into());
                }
                let fragment = choice
                    .get("delta")
                    .and_then(Value::as_object)
                    .ok_or("llama.cpp malformed stream delta")?;
                if fragment
                    .get("role")
                    .is_some_and(|r| r.as_str() != Some("assistant"))
                    || fragment.contains_key("tool_calls")
                    || fragment.contains_key("function_call")
                {
                    return Err("llama.cpp returned unsupported role or tool output".into());
                }
                if let Some(content) = fragment.get("content").filter(|v| !v.is_null()) {
                    let text = content.as_str().ok_or("llama.cpp malformed text content")?;
                    if self.finished && !text.is_empty() {
                        return Err("llama.cpp content after finish marker".into());
                    }
                    self.content_bytes += text.len();
                    if self.content_bytes > 64 * 1024 {
                        return Err("Reply exceeded the 64 KiB safety limit".into());
                    }
                    if !text.is_empty() {
                        delta(text)?;
                    }
                }
                if let Some(reason) = choice.get("finish_reason").filter(|v| !v.is_null()) {
                    if !matches!(reason.as_str(), Some("stop" | "length")) {
                        return Err("llama.cpp unsupported finish reason".into());
                    }
                    self.finished = true;
                }
            } else if let Some(data) = line.strip_prefix(b"data:") {
                self.event
                    .extend_from_slice(data.strip_prefix(b" ").unwrap_or(data));
                self.event.push(b'\n');
            } else if !line.starts_with(b":")
                && !line.starts_with(b"event:")
                && !line.starts_with(b"id:")
                && !line.starts_with(b"retry:")
            {
                return Err("llama.cpp malformed SSE field".into());
            }
            if self.event.len() > 128 * 1024 {
                return Err("llama.cpp stream fragment exceeded limit".into());
            }
        }
        if self.buffer.len() > 128 * 1024 {
            return Err("llama.cpp stream fragment exceeded limit".into());
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    const SUCCESS: &str = "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Hello operator\"},\"finish_reason\":null}]}\r\n\r\ndata: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
    pub(crate) fn fixture(
        body: &'static str,
        stall: bool,
    ) -> (LlamaCpp, std::sync::mpsc::Receiver<bool>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut provider = LlamaCpp::new().unwrap();
        provider.endpoint = format!("http://{}", listener.local_addr().unwrap());
        provider.first_token = Duration::from_millis(150);
        provider.idle = Duration::from_millis(150);
        let (sender, closed) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for (index, path) in ["/health", "/props", "/v1/models", "/v1/chat/completions"]
                .iter()
                .enumerate()
            {
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut request = Vec::new();
                let mut bytes = [0; 4096];
                let header_end = loop {
                    let n = socket.read(&mut bytes).unwrap();
                    if n == 0 {
                        return;
                    }
                    request.extend_from_slice(&bytes[..n]);
                    if let Some(end) = request.windows(4).position(|v| v == b"\r\n\r\n") {
                        let text = String::from_utf8_lossy(&request[..end]).to_ascii_lowercase();
                        let length = text
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length: "))
                            .and_then(|v| v.parse::<usize>().ok())
                            .unwrap_or(0);
                        if request.len() >= end + 4 + length {
                            break end;
                        }
                    }
                };
                assert!(
                    String::from_utf8_lossy(&request)
                        .lines()
                        .next()
                        .unwrap()
                        .contains(path)
                );
                if index < 3 {
                    let data = match index {
                        0 => r#"{"status":"ok"}"#,
                        1 => r#"{"default_generation_settings":{"n_ctx":8192},"total_slots":1}"#,
                        _ => {
                            r#"{"data":[{"id":"fixture","meta":{"size":123,"n_ctx_train":131072}}]}"#
                        }
                    };
                    write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",data.len(),data).unwrap();
                } else {
                    let payload: Value =
                        serde_json::from_slice(&request[header_end + 4..]).unwrap();
                    assert_eq!(payload["stream"], true);
                    assert_eq!(payload["max_tokens"], 1024);
                    assert!(payload.get("tools").is_none());
                    assert!(payload.get("n_ctx").is_none());
                    if stall {
                        write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n").unwrap();
                        socket.flush().unwrap();
                        let is_closed = matches!(socket.read(&mut bytes), Ok(0))
                            || socket.take_error().ok().flatten().is_some();
                        let _ = sender.send(is_closed);
                    } else {
                        write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",body.len(),body).unwrap();
                    }
                }
            }
        });
        (provider, closed)
    }
    #[test]
    fn sse_fragmentation_crlf_unicode_and_safe_content() {
        let stream = SUCCESS.replace("Hello operator", "<script>💖</script>");
        let mut parser = SseParser::default();
        let mut text = String::new();
        let mut done = false;
        for byte in stream.as_bytes() {
            done = parser
                .push(&[*byte], &mut |d| {
                    text.push_str(d);
                    Ok(())
                })
                .unwrap();
        }
        assert!(done);
        assert_eq!(text, "<script>💖</script>");
    }
    #[test]
    fn sse_rejects_malformed_empty_tools_and_oversized_fragments() {
        for body in [
            "data: nope\n\n",
            "data: [DONE]\n\n",
            "data: {\"choices\":[]}\n\n",
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[]}}]}\n\n",
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"user\"}}]}\n\n",
        ] {
            assert!(
                SseParser::default()
                    .push(body.as_bytes(), &mut |_| Ok(()))
                    .is_err()
            );
        }
        assert!(
            SseParser::default()
                .push(&vec![b'x'; 128 * 1024 + 1], &mut |_| Ok(()))
                .is_err()
        );
        assert!(
            SseParser::default()
                .push(&vec![b'x'; 2 * 1024 * 1024 + 1], &mut |_| Ok(()))
                .is_err()
        );
    }
    #[tokio::test]
    async fn actual_http_stream_complete_malformed_disconnected_empty() {
        for (body, error) in [
            (SUCCESS, None),
            ("data: garbage\n\n", Some("malformed")),
            (
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"partial\"}}]}\n\n",
                Some("disconnected"),
            ),
            ("data: [DONE]\n\n", Some("without response")),
        ] {
            let (provider, _) = fixture(body, false);
            let mut text = String::new();
            let result = provider
                .stream("fixture", Vec::new(), &mut |d| {
                    text.push_str(d);
                    Ok(())
                })
                .await;
            if let Some(error) = error {
                assert!(result.unwrap_err().contains(error));
            } else {
                result.unwrap();
                assert_eq!(text, "Hello operator");
            }
        }
    }
    #[tokio::test]
    async fn actual_http_timeout_and_drop_close_connection() {
        for cancel in [false, true] {
            let (mut provider, closed) = fixture("", true);
            if cancel {
                provider.first_token = Duration::from_secs(5);
            }
            let mut callback = |_: &str| Ok(());
            let stream = provider.stream("fixture", Vec::new(), &mut callback);
            if cancel {
                assert!(
                    tokio::time::timeout(Duration::from_millis(100), stream)
                        .await
                        .is_err()
                );
            } else {
                assert!(stream.await.unwrap_err().contains("timed out"));
            }
            assert!(
                tokio::task::spawn_blocking(move || closed.recv_timeout(Duration::from_secs(2)))
                    .await
                    .unwrap()
                    .unwrap()
            );
        }
    }
    fn metadata_fixture(responses: Vec<(u16, &'static str)>) -> LlamaCpp {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut p = LlamaCpp::new().unwrap();
        p.endpoint = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for (status, body) in responses {
                let (mut s, _) = listener.accept().unwrap();
                let mut b = [0; 4096];
                s.read(&mut b).unwrap();
                write!(s,"HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
            }
        });
        p
    }
    #[tokio::test]
    async fn health_loading_router_and_redirect_are_honest() {
        for responses in [
            vec![(503, "{}")],
            vec![(302, "{}")],
            vec![(200, "oops")],
            vec![
                (200, r#"{"status":"ok"}"#),
                (200, r#"{"is_sleeping":true}"#),
            ],
            vec![
                (200, r#"{"status":"ok"}"#),
                (200, r#"{"default_generation_settings":{"n_ctx":8192}}"#),
                (200, r#"{"data":[]}"#),
            ],
            vec![
                (200, r#"{"status":"ok"}"#),
                (200, r#"{"default_generation_settings":{"n_ctx":8192}}"#),
                (200, r#"{"data":[{"id":"test","meta":null}]}"#),
            ],
        ] {
            assert!(metadata_fixture(responses).models().await.is_err());
        }
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut p = LlamaCpp::new().unwrap();
        p.endpoint = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        assert!(p.models().await.unwrap_err().contains("unreachable"));
    }
    #[tokio::test]
    async fn selected_model_and_context_and_offload_are_validated() {
        for (model, config) in [
            ("missing", InferenceConfig::default()),
            (
                "fixture",
                InferenceConfig {
                    context_tokens: 16384,
                    ..Default::default()
                },
            ),
        ] {
            let p = metadata_fixture(vec![
                (200, r#"{"status":"ok"}"#),
                (200, r#"{"default_generation_settings":{"n_ctx":8192}}"#),
                (200, r#"{"data":[{"id":"fixture","meta":{}}]}"#),
            ]);
            assert!(
                p.stream_config(model, Vec::new(), config, &mut |_| Ok(()))
                    .await
                    .is_err()
            );
        }
        assert!(
            LlamaCpp::new()
                .unwrap()
                .stream_config(
                    "x",
                    Vec::new(),
                    InferenceConfig {
                        gpu_layers: Some(24),
                        ..Default::default()
                    },
                    &mut |_| Ok(())
                )
                .await
                .unwrap_err()
                .contains("server-owned")
        );
        assert!(valid_model("C:\\Models\\operator's local.gguf").is_ok());
        assert!(valid_model("https://remote/model").is_err());
    }
}
