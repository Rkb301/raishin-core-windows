pub mod conversation;
pub mod conversation_provider;
pub mod conversation_store;
pub mod inference_policy;
pub mod llamacpp_provider;
pub mod local_providers;
pub mod observation;
pub mod process;
pub mod projects;
pub mod provider;
pub mod store;
pub mod system;

use observation::{Observation, now};
use serde::Serialize;
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use store::{Receipt, Settings, Store};
use tauri::{Manager, WebviewWindow};

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Boot {
    pub settings: Settings,
    pub receipts: Vec<Receipt>,
    pub recovery_notice: Option<String>,
    pub vscode_path: String,
    pub state_path: String,
    pub known_workspace: String,
}
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub observed_at: u64,
    pub system: Observation<system::SystemInfo>,
    pub gpu: Observation<system::GpuInfo>,
    pub storage: Observation<Vec<system::Volume>>,
    pub ollama: Observation<provider::ProviderInfo>,
}
#[derive(Default)]
struct Collector {
    system: Option<system::SystemCollector>,
    gpu: Option<(Instant, Observation<system::GpuInfo>)>,
    provider: Option<(Instant, bool, Observation<provider::ProviderInfo>)>,
}
pub struct Core {
    store: Mutex<Result<Store, String>>,
    collector: Mutex<Collector>,
    scanning: AtomicBool,
    cancel: AtomicBool,
    sequence: AtomicU64,
    started: Instant,
    ready_ms: AtomicU64,
}
impl Core {
    pub fn new(directory: PathBuf) -> Self {
        Self {
            store: Mutex::new(Store::open(directory)),
            collector: Mutex::default(),
            scanning: AtomicBool::new(false),
            cancel: AtomicBool::new(false),
            sequence: AtomicU64::new(0),
            started: Instant::now(),
            ready_ms: AtomicU64::new(0),
        }
    }
    fn with_store<T>(&self, f: impl FnOnce(&mut Store) -> Result<T, String>) -> Result<T, String> {
        let mut lock = self.store.lock().map_err(|_| "Local state lock failed")?;
        let store = lock.as_mut().map_err(|e| e.clone())?;
        f(store)
    }
    fn boot_from(store: &Store) -> Boot {
        let mut receipts = store.receipts.clone();
        receipts.reverse();
        Boot {
            settings: store.settings.clone(),
            receipts,
            recovery_notice: store.recovery_notice.clone(),
            vscode_path: projects::vscode_path().to_string_lossy().into(),
            state_path: store.state_path().to_string_lossy().into(),
            known_workspace: projects::known_workspace().to_string_lossy().into(),
        }
    }
    pub fn boot(&self) -> Result<Boot, String> {
        self.with_store(|s| Ok(Self::boot_from(s)))
    }
    pub fn preferences(&self, observe: bool, files: bool) -> Result<Boot, String> {
        self.with_store(|s| {
            s.transact(|settings, _| {
                settings.observation_enabled = observe;
                settings.model_files_enabled = files;
                Ok(())
            })?;
            Ok(Self::boot_from(s))
        })
    }
    pub fn register(&self, path: &str) -> Result<Boot, String> {
        let project = projects::register(path)?;
        self.with_store(|s| {
            s.transact(|settings, _| {
                if !settings.projects.iter().any(|p| p.id == project.id) {
                    settings.projects.push(project);
                }
                Ok(())
            })?;
            Ok(Self::boot_from(s))
        })
    }
    pub fn remove(&self, id: &str) -> Result<Boot, String> {
        self.with_store(|s| {
            s.transact(|settings, _| {
                settings.projects.retain(|p| p.id != id);
                settings.launch_grants.retain(|p| p != id);
                Ok(())
            })?;
            Ok(Self::boot_from(s))
        })
    }
    fn project(&self, id: &str) -> Result<projects::Project, String> {
        self.with_store(|s| {
            s.settings
                .projects
                .iter()
                .find(|p| p.id == id)
                .cloned()
                .ok_or("Project is not registered".into())
        })
    }
    pub fn git(&self, id: &str) -> Result<projects::GitStatus, String> {
        Ok(projects::git_status(&self.project(id)?))
    }
    pub fn grant(&self, id: &str, enabled: bool) -> Result<Boot, String> {
        self.with_store(|s| {
            let project = s
                .settings
                .projects
                .iter()
                .find(|p| p.id == id)
                .ok_or("Project is not registered")?;
            if enabled {
                projects::validate_launch(project, true, &projects::vscode_path())?;
            }
            s.transact(|settings, _| {
                settings.launch_grants.retain(|p| p != id);
                if enabled {
                    settings.launch_grants.push(id.into());
                }
                Ok(())
            })?;
            Ok(Self::boot_from(s))
        })
    }
    pub fn launch(&self, id: &str) -> Result<Receipt, String> {
        self.with_store(|s|{
        let project=s.settings.projects.iter().find(|p|p.id==id).cloned();let granted=s.settings.launch_grants.iter().any(|p|p==id);
        let mut receipt=Receipt{id:format!("action-{}-{}",now(),self.sequence.fetch_add(1,Ordering::Relaxed)),action:"Open workspace in VS Code".into(),project_id:id.chars().take(128).filter(|c|!c.is_control()).collect(),observed_at:now(),outcome:"requested".into(),detail:"Launch requested. Execution outcome is not yet known.".into()};
        s.transact(|_,r|{r.push(receipt.clone());Ok(())})?;
        let result=project.ok_or("Project is not registered".to_string()).and_then(|p|projects::launch(&p,granted));
        match result {Ok(pid)=>{receipt.outcome="started".into();receipt.detail=format!("VS Code process created (PID {pid}). Editor readiness and extension activity are not verified by this receipt.");},Err(error)=>{receipt.outcome=if !granted{"denied"}else{"failed"}.into();receipt.detail=error;}}
        receipt.observed_at=now();s.transact(|_,r|{if let Some(existing)=r.iter_mut().find(|r|r.id==receipt.id){*existing=receipt.clone();}Ok(())}).map_err(|_|"Launch outcome could not be persisted. The requested receipt was preserved; do not assume the action failed or retry blindly.")?;Ok(receipt)
    })
    }
    pub fn snapshot(&self) -> Result<Snapshot, String> {
        let settings = self.with_store(|s| Ok(s.settings.clone()))?;
        if !settings.observation_enabled {
            return Ok(disabled_snapshot());
        }
        let mut c = self
            .collector
            .try_lock()
            .map_err(|_| "An observation is already in progress")?;
        let system = c
            .system
            .get_or_insert_with(system::SystemCollector::default)
            .collect();
        let storage = system::volumes();
        if c.gpu
            .as_ref()
            .is_none_or(|(at, _)| at.elapsed() >= Duration::from_secs(15))
        {
            c.gpu = Some((Instant::now(), system::gpu()));
        }
        if c.provider.as_ref().is_none_or(|(at, files, _)| {
            at.elapsed() >= Duration::from_secs(15) || *files != settings.model_files_enabled
        }) {
            c.provider = Some((
                Instant::now(),
                settings.model_files_enabled,
                provider::collect(settings.model_files_enabled),
            ));
        }
        let result = Snapshot {
            observed_at: now(),
            system,
            storage,
            gpu: c.gpu.as_ref().unwrap().1.clone(),
            ollama: c.provider.as_ref().unwrap().2.clone(),
        };
        let current = self.with_store(|s| {
            Ok((
                s.settings.observation_enabled,
                s.settings.model_files_enabled,
            ))
        })?;
        if current != (true, settings.model_files_enabled) {
            c.provider = None;
            return Ok(disabled_snapshot());
        }
        Ok(result)
    }
    pub fn scan(&self, path: &str) -> Result<projects::ScanResult, String> {
        if self.scanning.swap(true, Ordering::SeqCst) {
            return Err("A project scan is already in progress".into());
        }
        self.cancel.store(false, Ordering::SeqCst);
        struct Reset<'a>(&'a AtomicBool);
        impl Drop for Reset<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::SeqCst);
            }
        }
        let _reset = Reset(&self.scanning);
        projects::scan(path, &self.cancel)
    }
}
fn disabled_snapshot() -> Snapshot {
    Snapshot {
        observed_at: now(),
        system: Observation::error("disabled", "Windows", "Observation permission is off"),
        gpu: Observation::error("disabled", "NVIDIA", "Observation permission is off"),
        storage: Observation::error(
            "disabled",
            "Windows volumes",
            "Observation permission is off",
        ),
        ollama: Observation::error("disabled", "Ollama", "Observation permission is off"),
    }
}
fn trusted(window: &WebviewWindow) -> Result<(), String> {
    if window.label() != "main" {
        return Err("This window is not authorized".into());
    }
    let url = window.url().map_err(|_| "Window origin unavailable")?;
    let packaged = (url.scheme() == "tauri" && url.host_str() == Some("localhost"))
        || (url.scheme() == "http" && url.host_str() == Some("tauri.localhost"));
    let development = cfg!(debug_assertions)
        && url.scheme() == "http"
        && url.host_str() == Some("127.0.0.1")
        && url.port() == Some(1420);
    if !packaged && !development {
        return Err("Window origin is not authorized".into());
    }
    Ok(())
}
fn allowed_navigation(url: &tauri::Url) -> bool {
    (url.scheme() == "tauri" && url.host_str() == Some("localhost"))
        || (url.scheme() == "http" && url.host_str() == Some("tauri.localhost"))
        || (cfg!(debug_assertions)
            && url.scheme() == "http"
            && url.host_str() == Some("127.0.0.1")
            && url.port() == Some(1420))
}
async fn work<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|_| "Native worker failed")?
}
#[tauri::command]
async fn get_boot(
    window: WebviewWindow,
    state: tauri::State<'_, Arc<Core>>,
) -> Result<Boot, String> {
    trusted(&window)?;
    let core = state.inner().clone();
    work(move || core.boot()).await
}
#[tauri::command]
async fn set_preferences(
    window: WebviewWindow,
    state: tauri::State<'_, Arc<Core>>,
    observation_enabled: bool,
    model_files_enabled: bool,
) -> Result<Boot, String> {
    trusted(&window)?;
    let core = state.inner().clone();
    work(move || core.preferences(observation_enabled, model_files_enabled)).await
}
#[tauri::command]
async fn collect_snapshot(
    window: WebviewWindow,
    state: tauri::State<'_, Arc<Core>>,
) -> Result<Snapshot, String> {
    trusted(&window)?;
    if window.is_minimized().unwrap_or(false) {
        return Err("Sampling paused while window is minimized".into());
    }
    let core = state.inner().clone();
    work(move || core.snapshot()).await
}
#[tauri::command]
async fn register_project(
    window: WebviewWindow,
    state: tauri::State<'_, Arc<Core>>,
    path: String,
) -> Result<Boot, String> {
    trusted(&window)?;
    let core = state.inner().clone();
    work(move || core.register(&path)).await
}
#[tauri::command]
async fn remove_project(
    window: WebviewWindow,
    state: tauri::State<'_, Arc<Core>>,
    id: String,
) -> Result<Boot, String> {
    trusted(&window)?;
    let core = state.inner().clone();
    work(move || core.remove(&id)).await
}
#[tauri::command]
async fn scan_projects(
    window: WebviewWindow,
    state: tauri::State<'_, Arc<Core>>,
    path: String,
) -> Result<projects::ScanResult, String> {
    trusted(&window)?;
    let core = state.inner().clone();
    work(move || core.scan(&path)).await
}
#[tauri::command]
fn cancel_scan(window: WebviewWindow, state: tauri::State<'_, Arc<Core>>) -> Result<(), String> {
    trusted(&window)?;
    state.cancel.store(true, Ordering::SeqCst);
    Ok(())
}
#[tauri::command]
async fn project_status(
    window: WebviewWindow,
    state: tauri::State<'_, Arc<Core>>,
    id: String,
) -> Result<projects::GitStatus, String> {
    trusted(&window)?;
    let core = state.inner().clone();
    work(move || core.git(&id)).await
}
#[tauri::command]
async fn set_launch_grant(
    window: WebviewWindow,
    state: tauri::State<'_, Arc<Core>>,
    id: String,
    enabled: bool,
) -> Result<Boot, String> {
    trusted(&window)?;
    let core = state.inner().clone();
    work(move || core.grant(&id, enabled)).await
}
#[tauri::command]
async fn launch_project(
    window: WebviewWindow,
    state: tauri::State<'_, Arc<Core>>,
    id: String,
) -> Result<Receipt, String> {
    trusted(&window)?;
    let core = state.inner().clone();
    work(move || core.launch(&id)).await
}
#[tauri::command]
fn ui_ready(window: WebviewWindow, state: tauri::State<'_, Arc<Core>>) -> Result<u64, String> {
    trusted(&window)?;
    let elapsed = (state.started.elapsed().as_millis() as u64).max(1);
    if state
        .ready_ms
        .compare_exchange(0, elapsed, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok()
    {
        println!("RAISHIN_UI_READY_MS={elapsed}");
    }
    Ok(state.ready_ms.load(Ordering::SeqCst))
}

#[tauri::command]
async fn chat_boot(
    window: WebviewWindow,
    state: tauri::State<'_, Arc<conversation::Conversations>>,
) -> Result<conversation_store::Boot, String> {
    trusted(&window)?;
    let chat = state.inner().clone();
    work(move || chat.boot()).await
}
#[tauri::command]
async fn chat_models(
    provider: Option<String>,
    window: WebviewWindow,
    state: tauri::State<'_, Arc<conversation::Conversations>>,
) -> Result<conversation_provider::Models, String> {
    trusted(&window)?;
    state.models(provider.as_deref().unwrap_or("ollama")).await
}
#[tauri::command]
async fn chat_create(
    window: WebviewWindow,
    state: tauri::State<'_, Arc<conversation::Conversations>>,
    profile_id: String,
    model: String,
    provider: Option<String>,
    config: Option<inference_policy::InferenceConfig>,
) -> Result<conversation_store::Detail, String> {
    trusted(&window)?;
    let chat = state.inner().clone();
    work(move || {
        chat.create_config(
            &profile_id,
            &model,
            provider.as_deref().unwrap_or("ollama"),
            config.unwrap_or_default(),
        )
    })
    .await
}
#[tauri::command]
async fn chat_open(
    window: WebviewWindow,
    state: tauri::State<'_, Arc<conversation::Conversations>>,
    id: String,
) -> Result<conversation_store::Detail, String> {
    trusted(&window)?;
    let chat = state.inner().clone();
    work(move || chat.open(&id)).await
}
#[tauri::command]
async fn chat_rename(
    window: WebviewWindow,
    state: tauri::State<'_, Arc<conversation::Conversations>>,
    id: String,
    title: String,
) -> Result<conversation_store::Summary, String> {
    trusted(&window)?;
    let chat = state.inner().clone();
    work(move || chat.rename(&id, &title)).await
}
#[tauri::command]
async fn chat_delete(
    window: WebviewWindow,
    state: tauri::State<'_, Arc<conversation::Conversations>>,
    id: String,
    confirmed: bool,
) -> Result<(), String> {
    trusted(&window)?;
    let chat = state.inner().clone();
    work(move || chat.delete(&id, confirmed)).await
}
#[tauri::command]
async fn chat_send(
    window: WebviewWindow,
    state: tauri::State<'_, Arc<conversation::Conversations>>,
    id: String,
    content: String,
    on_event: tauri::ipc::Channel<conversation::StreamEvent>,
) -> Result<conversation_store::Detail, String> {
    trusted(&window)?;
    state
        .send(&id, &content, move |event| {
            on_event
                .send(event)
                .map_err(|_| "Conversation view disconnected; provider request stopped".into())
        })
        .await
}
#[tauri::command]
fn chat_cancel(
    window: WebviewWindow,
    state: tauri::State<'_, Arc<conversation::Conversations>>,
    id: String,
) -> Result<(), String> {
    trusted(&window)?;
    state.cancel(&id)
}

struct Instance(*mut std::ffi::c_void);
#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateMutexW(
        attributes: *const std::ffi::c_void,
        owner: i32,
        name: *const u16,
    ) -> *mut std::ffi::c_void;
    fn GetLastError() -> u32;
    fn CloseHandle(handle: *mut std::ffi::c_void) -> i32;
}
impl Instance {
    fn acquire() -> Option<Self> {
        let name: Vec<u16> = "Local\\operator.RaishinCore.v01"
            .encode_utf16()
            .chain(Some(0))
            .collect();
        let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
        if handle.is_null() {
            return None;
        }
        if unsafe { GetLastError() } == 183 {
            unsafe { CloseHandle(handle) };
            return None;
        }
        Some(Self(handle))
    }
}
impl Drop for Instance {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}
pub fn run() {
    let started = Instant::now();
    let Some(_instance) = Instance::acquire() else {
        return;
    };
    tauri::Builder::default()
        .setup(move |app| {
            let directory = std::env::var_os("LOCALAPPDATA")
                .map(PathBuf::from)
                .ok_or("Windows local application data directory unavailable")?
                .join("RaishinCore");
            app.manage(Arc::new(conversation::Conversations::new(
                directory.clone(),
            )));
            let mut core = Core::new(directory);
            core.started = started;
            app.manage(Arc::new(core));
            tauri::WebviewWindowBuilder::from_config(app, &app.config().app.windows[0])?
                .on_navigation(allowed_navigation)
                .on_new_window(|_, _| tauri::webview::NewWindowResponse::Deny)
                .build()?;
            Ok(())
        })
        .on_window_event(|window, event| {
            if matches!(
                event,
                tauri::WindowEvent::CloseRequested { .. } | tauri::WindowEvent::Destroyed
            ) {
                window
                    .state::<Arc<conversation::Conversations>>()
                    .shutdown();
            }
        })
        .invoke_handler(tauri::generate_handler![
            get_boot,
            set_preferences,
            collect_snapshot,
            register_project,
            remove_project,
            scan_projects,
            cancel_scan,
            project_status,
            set_launch_grant,
            launch_project,
            ui_ready,
            chat_boot,
            chat_models,
            chat_create,
            chat_open,
            chat_rename,
            chat_delete,
            chat_send,
            chat_cancel
        ])
        .run(tauri::generate_context!())
        .expect("Raishin Core native runtime failed");
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unauthorized_requests_and_persistence() {
        let dir = tempfile::tempdir().unwrap();
        let core = Core::new(dir.path().into());
        assert!(core.grant("unknown", true).is_err());
        assert!(core.git("unknown").is_err());
        let receipt = core.launch("unknown").unwrap();
        assert_eq!(receipt.outcome, "denied");
        assert_eq!(core.boot().unwrap().receipts.len(), 1);
        assert_eq!(core.snapshot().unwrap().system.status, "disabled");
        core.preferences(true, false).unwrap();
        let restarted = Core::new(dir.path().into());
        assert!(restarted.boot().unwrap().settings.observation_enabled);
        assert_eq!(restarted.boot().unwrap().receipts.len(), 1);
    }
    #[test]
    fn real_registration_revoke_and_denial() {
        let dir = tempfile::tempdir().unwrap();
        let core = Core::new(dir.path().into());
        let path = projects::known_workspace();
        let boot = core.register(path.to_str().unwrap()).unwrap();
        let id = &boot.settings.projects[0].id;
        core.grant(id, false).unwrap();
        assert_eq!(core.launch(id).unwrap().outcome, "denied");
        core.remove(id).unwrap();
        assert!(core.boot().unwrap().settings.projects.is_empty());
    }
}
