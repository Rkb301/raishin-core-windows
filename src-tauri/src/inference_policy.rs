//! Local inference policy is application-owned; provider/model output grants no authority.
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InferenceConfig {
    pub context_tokens: u32,
    #[serde(default)]
    pub gpu_layers: Option<u32>,
    pub max_tokens: u32,
    pub vram_reserve_mi_b: u32,
}
impl Default for InferenceConfig {
    fn default() -> Self {
        Self {
            context_tokens: 8192,
            gpu_layers: None,
            max_tokens: 1024,
            vram_reserve_mi_b: 1536,
        }
    }
}
impl InferenceConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.gpu_layers.is_some_and(|n| n > 128)
            || ![4096, 8192, 12288, 16384].contains(&self.context_tokens)
            || !(128..=2048).contains(&self.max_tokens)
            || ![1024, 1536, 2048].contains(&self.vram_reserve_mi_b)
        {
            return Err("Unsupported inference configuration: context 4096/8192/12288/16384, reply 128–2048, reserve 1024/1536/2048 MiB".into());
        }
        Ok(())
    }
    pub fn context_bytes(&self) -> usize {
        (self.context_tokens - self.max_tokens - 512).min(6000) as usize
    }
}
pub fn valid_provider(id: &str) -> Result<(), String> {
    if matches!(id, "ollama" | "llamacpp") {
        Ok(())
    } else {
        Err("Unknown local inference provider".into())
    }
}
pub fn check_headroom(free_mib: u64, reserve_mib: u32) -> Result<(), String> {
    if free_mib < u64::from(reserve_mib) {
        Err(format!(
            "GPU headroom policy stopped this request: {free_mib} MiB free, {reserve_mib} MiB reserve required. Reduce runtime offload/context manually. No model unload was requested."
        ))
    } else {
        Ok(())
    }
}
pub fn gpu_free_mib() -> Result<u64, String> {
    // NVIDIA reserves memory beyond memory.used. Never infer free as total-used.
    let result = crate::process::run(
        std::path::Path::new("C:\\Windows\\System32\\nvidia-smi.exe"),
        &[
            "--id=0",
            "--query-gpu=memory.free",
            "--format=csv,noheader,nounits",
        ],
        std::time::Duration::from_secs(2),
        4096,
    )
    .map_err(|e| format!("GPU reserve cannot be verified: {e}"))?;
    if !result.success {
        return Err("GPU reserve cannot be verified: NVIDIA query failed".into());
    }
    parse_free_mib(&String::from_utf8_lossy(&result.stdout))
}
fn parse_free_mib(text: &str) -> Result<u64, String> {
    text.trim()
        .parse::<u64>()
        .ok()
        .filter(|&n| n <= 1_048_576)
        .ok_or_else(|| {
            "GPU reserve cannot be verified: NVIDIA free-memory counter unavailable or malformed"
                .into()
        })
}
pub async fn gpu_headroom(
    reserve_mib: u32,
    probe: fn() -> Result<u64, String>,
) -> Result<(), String> {
    check_headroom(
        tokio::task::spawn_blocking(probe)
            .await
            .map_err(|_| "GPU reserve probe failed")??,
        reserve_mib,
    )
}
pub async fn monitor_headroom(
    reserve_mib: u32,
    probe: fn() -> Result<u64, String>,
) -> Result<(), String> {
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        gpu_headroom(reserve_mib, probe).await?;
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn uses_reported_free_memory_not_total_minus_used() {
        assert_eq!(parse_free_mib("6375\r\n").unwrap(), 6375);
        assert_ne!(parse_free_mib("6375").unwrap(), 8188 - 1582);
        for value in ["N/A", "-1", "8192,123", "1\n2", ""] {
            assert!(parse_free_mib(value).is_err());
        }
        assert!(check_headroom(parse_free_mib("1400").unwrap(), 1536).is_err());
    }
    #[test]
    fn finite_config_and_reserve_boundaries() {
        assert!(InferenceConfig::default().validate().is_ok());
        assert!(check_headroom(1536, 1536).is_ok());
        assert!(check_headroom(1535, 1536).is_err());
        assert!(valid_provider("http://example.com").is_err());
        for config in [
            InferenceConfig {
                context_tokens: 0,
                ..Default::default()
            },
            InferenceConfig {
                max_tokens: 0,
                ..Default::default()
            },
            InferenceConfig {
                vram_reserve_mi_b: 0,
                ..Default::default()
            },
        ] {
            assert!(config.validate().is_err());
        }
        let config = InferenceConfig {
            context_tokens: 4096,
            ..Default::default()
        };
        assert_eq!(config.context_bytes(), 2560);
        let value = serde_json::to_value(config).unwrap();
        assert_eq!(value["vramReserveMiB"], 1536);
    }
}
