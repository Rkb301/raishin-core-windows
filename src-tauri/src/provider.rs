use crate::observation::Observation;
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Read,
    net::{Ipv4Addr, SocketAddrV4},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const RESPONSE_LIMIT: u64 = 262144;
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Model {
    pub name: String,
    pub size: u64,
    pub source: String,
}
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderInfo {
    pub installed: bool,
    pub version: Option<String>,
    pub models: Vec<Model>,
    pub model_source: String,
}
#[derive(Deserialize)]
struct Version {
    version: String,
}
#[derive(Deserialize)]
struct Tags {
    models: Vec<ApiModel>,
}
#[derive(Deserialize)]
struct ApiModel {
    name: String,
    size: u64,
}

fn valid_text(value: &str, max: usize) -> bool {
    !value.is_empty() && value.len() <= max && !value.chars().any(char::is_control)
}
fn json_get<T: serde::de::DeserializeOwned>(client: &Client, url: &str) -> Result<T, String> {
    let response = client.get(url).send().map_err(|_| "offline")?;
    if !response.status().is_success() {
        return Err("unavailable".into());
    }
    if response
        .content_length()
        .is_some_and(|length| length > RESPONSE_LIMIT)
    {
        return Err("malformed".into());
    }
    let mut bytes = Vec::new();
    response
        .take(RESPONSE_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "unavailable")?;
    if bytes.len() as u64 > RESPONSE_LIMIT {
        return Err("malformed".into());
    }
    serde_json::from_slice(&bytes).map_err(|_| "malformed".into())
}
fn api(address: SocketAddrV4) -> Result<(String, Vec<Model>), String> {
    if *address.ip() != Ipv4Addr::LOCALHOST {
        return Err("unavailable".into());
    }
    let client = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_millis(350))
        .timeout(Duration::from_millis(900))
        .build()
        .map_err(|_| "unavailable")?;
    let base = format!("http://{address}");
    let version: Version = json_get(&client, &format!("{base}/api/version"))?;
    if !valid_text(&version.version, 128) {
        return Err("malformed".into());
    }
    let tags: Tags = json_get(&client, &format!("{base}/api/tags"))?;
    if tags.models.len() > 200 || tags.models.iter().any(|m| !valid_text(&m.name, 256)) {
        return Err("malformed".into());
    }
    Ok((
        version.version,
        tags.models
            .into_iter()
            .map(|m| Model {
                name: m.name,
                size: m.size,
                source: "api".into(),
            })
            .collect(),
    ))
}
fn linked(path: &Path) -> Result<bool, String> {
    use std::os::windows::fs::MetadataExt;
    fs::symlink_metadata(path)
        .map(|m| m.file_attributes() & 0x400 != 0)
        .map_err(|_| "Manifest path missing or inaccessible".into())
}
fn manifests(root: &Path) -> Result<Vec<Model>, String> {
    for ancestor in root.ancestors() {
        if linked(ancestor)? {
            return Err("Linked model metadata directories are excluded".into());
        }
    }
    let started = Instant::now();
    let mut queue = vec![(root.to_path_buf(), 0)];
    let mut count = 0;
    let mut models = Vec::new();
    while let Some((directory, depth)) = queue.pop() {
        for entry in fs::read_dir(&directory).map_err(|_| "Manifest directory is unreadable")? {
            count += 1;
            if count > 500 || started.elapsed() > Duration::from_secs(1) {
                return Err("Manifest discovery reached its safety limit".into());
            }
            let entry = entry.map_err(|_| "Manifest entry is unreadable")?;
            let path = entry.path();
            if linked(&path)? {
                return Err("Linked manifest entries are excluded".into());
            }
            let metadata = entry
                .metadata()
                .map_err(|_| "Manifest metadata is unreadable")?;
            if metadata.is_dir() {
                if depth < 4 {
                    queue.push((path, depth + 1));
                } else {
                    return Err("Manifest directory depth exceeded".into());
                }
                continue;
            }
            if !metadata.is_file() || metadata.len() > RESPONSE_LIMIT {
                return Err("Manifest is not a bounded regular file".into());
            }
            let mut bytes = Vec::new();
            fs::File::open(&path)
                .map_err(|_| "Manifest cannot be opened")?
                .take(RESPONSE_LIMIT + 1)
                .read_to_end(&mut bytes)
                .map_err(|_| "Manifest cannot be read")?;
            if bytes.len() as u64 > RESPONSE_LIMIT {
                return Err("Manifest exceeds metadata limit".into());
            }
            let value: serde_json::Value =
                serde_json::from_slice(&bytes).map_err(|_| "Manifest JSON is malformed")?;
            let layers = value
                .get("layers")
                .and_then(|v| v.as_array())
                .ok_or("Manifest layers are missing")?;
            if layers.len() > 100 {
                return Err("Manifest layer limit exceeded".into());
            }
            let size = layers.iter().try_fold(0u64, |total, layer| {
                total
                    .checked_add(
                        layer
                            .get("size")
                            .and_then(|s| s.as_u64())
                            .ok_or("Manifest layer size is invalid")?,
                    )
                    .ok_or("Manifest size overflow")
            })?;
            let relative = path
                .strip_prefix(root)
                .map_err(|_| "Manifest path escaped root")?;
            let parts: Vec<_> = relative
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect();
            if parts.len() < 3 {
                return Err("Manifest naming is invalid".into());
            }
            let name = format!(
                "{}:{}",
                parts[1..parts.len() - 1].join("/"),
                parts.last().unwrap()
            );
            let name = name.strip_prefix("library/").unwrap_or(&name).to_string();
            if !valid_text(&name, 256) || models.len() >= 200 {
                return Err("Manifest name or model count exceeds limit".into());
            }
            models.push(Model {
                name,
                size,
                source: "manifest".into(),
            });
        }
    }
    models.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(models)
}
pub fn collect(allow_files: bool) -> Observation<ProviderInfo> {
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let installed = local.is_some_and(|p| p.join("Programs/Ollama/ollama.exe").is_file());
    match api(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 11434)) {
        Ok((version, models)) => Observation::ready(
            "Ollama loopback /api/version + /api/tags",
            ProviderInfo {
                installed,
                version: Some(version),
                models,
                model_source: "Local API; loaded state not queried".into(),
            },
        ),
        Err(status) => {
            let mut error = match status.as_str() {
                "offline" => {
                    "Ollama did not respond within the bounded local probe. No server was started."
                }
                "malformed" => "Ollama returned invalid or oversized metadata.",
                _ => "Ollama metadata request was unsuccessful; no redirect followed.",
            }
            .to_string();
            let mut models = Vec::new();
            let mut source = "Not permitted / API unavailable".to_string();
            if allow_files {
                match std::env::var_os("USERPROFILE")
                    .map(PathBuf::from)
                    .ok_or("Windows user profile unavailable".to_string())
                    .and_then(|p| manifests(&p.join(".ollama/models/manifests")))
                {
                    Ok(found) => {
                        models = found;
                        source = "On-disk manifests; not loaded-state evidence".into();
                    }
                    Err(e) => {
                        error.push_str(&format!(" Manifest discovery: {e}."));
                        source = "Manifest metadata unavailable".into();
                    }
                }
            }
            let mut result = Observation::error(
                &status,
                "Ollama loopback; optional on-disk metadata",
                &error,
            );
            result.data = Some(ProviderInfo {
                installed,
                version: None,
                models,
                model_source: source,
            });
            result
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Write, net::TcpListener, thread};
    fn fixture(responses: Vec<(&'static str, Duration)>) -> SocketAddrV4 {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = match listener.local_addr().unwrap() {
            std::net::SocketAddr::V4(a) => a,
            _ => unreachable!(),
        };
        thread::spawn(move || {
            for (body, delay) in responses {
                if let Ok((mut socket, _)) = listener.accept() {
                    let mut buffer = [0; 2048];
                    let _ = socket.read(&mut buffer);
                    thread::sleep(delay);
                    let _ = write!(
                        socket,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                }
            }
        });
        address
    }
    #[test]
    fn online_empty_and_valid_models() {
        let a = fixture(vec![
            (r#"{"version":"fixture"}"#, Duration::ZERO),
            (
                r#"{"models":[{"name":"test:1b","size":42}]}"#,
                Duration::ZERO,
            ),
        ]);
        let (v, m) = api(a).unwrap();
        assert_eq!(v, "fixture");
        assert_eq!(m[0].size, 42);
        let a = fixture(vec![
            (r#"{"version":"fixture"}"#, Duration::ZERO),
            (r#"{"models":[]}"#, Duration::ZERO),
        ]);
        assert!(api(a).unwrap().1.is_empty());
    }
    #[test]
    fn malformed_slow_offline_and_non_loopback() {
        assert_eq!(
            api(fixture(vec![("not-json", Duration::ZERO)])).unwrap_err(),
            "malformed"
        );
        assert_eq!(
            api(fixture(vec![("{}", Duration::from_secs(2))])).unwrap_err(),
            "offline"
        );
        assert!(api(SocketAddrV4::new(Ipv4Addr::new(192, 168, 0, 1), 11434)).is_err());
        let l = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = l.local_addr().unwrap().port();
        drop(l);
        assert_eq!(
            api(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port)).unwrap_err(),
            "offline"
        );
    }
    #[test]
    fn manifests_validate_metadata_and_never_open_weights() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("registry/library/test");
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("1b"), r#"{"layers":[{"size":123}]}"#).unwrap();
        let m = manifests(root.path()).unwrap();
        assert_eq!(m[0].name, "test:1b");
        assert_eq!(m[0].size, 123);
        fs::write(path.join("1b"), b"broken").unwrap();
        assert!(manifests(root.path()).is_err());
    }
}
