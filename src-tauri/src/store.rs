//! Bounded, versioned local state. Callers must acquire the application-instance
//! lock before opening this store and hold it for the process lifetime.
use crate::projects::Project;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

const SCHEMA_VERSION: u32 = 1;
const MAX_BYTES: u64 = 1024 * 1024;
const MAX_PROJECTS: usize = 200;
const MAX_RECEIPTS: usize = 200;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Settings {
    pub schema_version: u32,
    pub observation_enabled: bool,
    pub model_files_enabled: bool,
    pub projects: Vec<Project>,
    pub launch_grants: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            observation_enabled: false,
            model_files_enabled: false,
            projects: Vec::new(),
            launch_grants: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Receipt {
    pub id: String,
    pub action: String,
    pub project_id: String,
    pub observed_at: u64,
    pub outcome: String,
    pub detail: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct State {
    settings: Settings,
    receipts: Vec<Receipt>,
}

pub struct Store {
    pub settings: Settings,
    pub receipts: Vec<Receipt>,
    pub recovery_notice: Option<String>,
    dir: PathBuf,
    committed: State,
}

impl Store {
    pub fn open(dir: PathBuf) -> Result<Self, String> {
        check_directory(&dir)?;
        fs::create_dir_all(&dir).map_err(|_| "Cannot create local state directory.")?;
        check_directory(&dir)?;
        let primary = dir.join("state.json");
        let backup = dir.join("state.last-good.json");
        // Reject links even when the other copy is valid: never recover through
        // an attacker-controlled filesystem indirection.
        check_file(&primary)?;
        check_file(&backup)?;
        let (mut state, recovery_notice) = if !primary.exists() && !backup.exists() {
            let defaults = State::default();
            let bytes = encode(&defaults)?;
            atomic_write(&backup, &bytes)?;
            atomic_write(&primary, &bytes)?;
            (defaults, None)
        } else {
            match read_state(&primary) {
                Ok(state) => (state, None),
                Err(primary_error) => {
                    let mut recovered = read_state(&backup).map_err(|backup_error| {
                        format!("Local state cannot be loaded ({primary_error}); last-good state is also unusable ({backup_error}). Both files were preserved. Close Raishin Core and review its state directory before recovery.")
                    })?;
                    recovered.settings.launch_grants.clear();
                    if primary.exists() {
                        archive_file(&primary)?;
                    }
                    atomic_write(&primary, &encode(&recovered)?)?;
                    (
                        recovered,
                        Some(format!(
                            "Recovered last-good local state because {primary_error}. The original file was preserved when present. All launch grants were revoked; review and authorize them again."
                        )),
                    )
                }
            }
        };
        // Recovered state is also the source of the next backup, never the
        // invalid primary bytes and never a backup containing obsolete grants.
        validate(&state)?;
        let committed = state.clone();
        Ok(Self {
            settings: std::mem::take(&mut state.settings),
            receipts: std::mem::take(&mut state.receipts),
            recovery_notice,
            dir,
            committed,
        })
    }

    pub fn state_path(&self) -> PathBuf {
        self.dir.join("state.json")
    }

    /// Apply a mutation to a private draft. Neither live memory nor the primary
    /// file changes if validation or persistence fails. Receipts append oldest
    /// first; retention drops only the oldest entries beyond the explicit cap.
    pub fn transact<F, T>(&mut self, change: F) -> Result<T, String>
    where
        F: FnOnce(&mut Settings, &mut Vec<Receipt>) -> Result<T, String>,
    {
        let mut draft = self.committed.clone();
        let result = change(&mut draft.settings, &mut draft.receipts)?;
        if draft.receipts.len() > MAX_RECEIPTS {
            draft.receipts.drain(..draft.receipts.len() - MAX_RECEIPTS);
        }
        let bytes = encode(&draft)?;
        let previous = encode(&self.committed)?;
        check_directory(&self.dir)?;
        let primary = self.state_path();
        let backup = self.dir.join("state.last-good.json");
        check_file(&primary)?;
        check_file(&backup)?;
        // Preserve unexpected invalid changes made outside this process too.
        for path in [&primary, &backup] {
            if path.exists() && read_state(path).is_err() {
                archive_file(path)?;
            }
        }
        atomic_write(&backup, &previous)?;
        atomic_write(&primary, &bytes)?;
        self.settings = draft.settings.clone();
        self.receipts = draft.receipts.clone();
        self.committed = draft;
        Ok(result)
    }
}

fn text_valid(value: &str, maximum: usize, allow_empty: bool) -> bool {
    (allow_empty || !value.trim().is_empty())
        && value.len() <= maximum
        && !value.chars().any(char::is_control)
}

fn validate(state: &State) -> Result<(), String> {
    if state.settings.schema_version != SCHEMA_VERSION {
        return Err("unsupported state schema version".into());
    }
    if state.settings.projects.len() > MAX_PROJECTS
        || state.receipts.len() > MAX_RECEIPTS
        || state.settings.launch_grants.len() > MAX_PROJECTS
    {
        return Err("state exceeds collection limits".into());
    }
    let mut ids = HashSet::new();
    let mut paths = HashSet::new();
    for project in &state.settings.projects {
        if !text_valid(&project.id, 128, false)
            || !text_valid(&project.name, 256, false)
            || !text_valid(&project.path, 32768, false)
            || !Path::new(&project.path).is_absolute()
            || !ids.insert(project.id.as_str())
            || !paths.insert(project.path.to_lowercase())
            || project.markers.len() > 32
            || project.markers.iter().any(|m| !text_valid(m, 128, false))
        {
            return Err("state contains invalid or duplicate projects".into());
        }
    }
    let mut grants = HashSet::new();
    for grant in &state.settings.launch_grants {
        if !ids.contains(grant.as_str()) || !grants.insert(grant.as_str()) {
            return Err("state contains invalid or duplicate launch grants".into());
        }
    }
    let mut receipt_ids = HashSet::new();
    for receipt in &state.receipts {
        if !text_valid(&receipt.id, 128, false)
            || !receipt_ids.insert(receipt.id.as_str())
            || !text_valid(&receipt.action, 128, false)
            || !text_valid(&receipt.project_id, 128, true)
            || !text_valid(&receipt.outcome, 128, false)
            || !text_valid(&receipt.detail, 2048, true)
            || receipt.observed_at > 9_007_199_254_740_991
        {
            return Err("state contains invalid receipts".into());
        }
    }
    Ok(())
}

fn encode(state: &State) -> Result<Vec<u8>, String> {
    validate(state)?;
    let bytes = serde_json::to_vec_pretty(state).map_err(|_| "Cannot serialize local state.")?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err("state exceeds the 1 MiB size limit".into());
    }
    Ok(bytes)
}

fn read_state(path: &Path) -> Result<State, String> {
    check_file(path)?;
    let file = File::open(path).map_err(|_| "state file is missing or unreadable")?;
    if file
        .metadata()
        .map_err(|_| "state metadata is unreadable")?
        .len()
        > MAX_BYTES
    {
        return Err("state exceeds the 1 MiB size limit".into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "state file cannot be read")?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err("state exceeds the 1 MiB size limit".into());
    }
    let state: State = serde_json::from_slice(&bytes).map_err(|_| "state JSON is malformed")?;
    validate(&state)?;
    Ok(state)
}

fn is_link(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0 // FILE_ATTRIBUTE_REPARSE_POINT
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

fn check_directory(path: &Path) -> Result<(), String> {
    // Check ancestors as well as the final directory before create/open/write.
    for ancestor in path.ancestors() {
        match fs::symlink_metadata(ancestor) {
            Ok(metadata) if is_link(&metadata) || !metadata.is_dir() => {
                return Err(
                    "Local state directory must not contain links or reparse points.".into(),
                );
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err("Cannot inspect local state directory.".into()),
        }
    }
    Ok(())
}

fn check_file(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if is_link(&metadata) || !metadata.is_file() => {
            Err("Local state file must be a regular file, without links or reparse points.".into())
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err("Cannot inspect local state file.".into()),
    }
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    check_file(path)?;
    let parent = path.parent().ok_or("State path has no parent directory.")?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)
        .map_err(|_| "Cannot create atomic state temporary file.")?;
    temporary
        .write_all(bytes)
        .map_err(|_| "Cannot write local state.")?;
    temporary
        .as_file()
        .sync_all()
        .map_err(|_| "Cannot synchronize local state.")?;
    // tempfile persists via an atomic replacement on Windows. The temporary
    // file is on the same volume and is synced before the commit point.
    temporary
        .persist(path)
        .map_err(|_| "Cannot atomically replace local state.")?;
    Ok(())
}

fn archive_file(path: &Path) -> Result<(), String> {
    check_file(path)?;
    let parent = path.parent().ok_or("State path has no parent directory.")?;
    let reserved = tempfile::Builder::new()
        .prefix("state.preserved-")
        .suffix(".json")
        .tempfile_in(parent)
        .map_err(|_| "Cannot reserve preserved state filename.")?;
    let destination = reserved.path().to_path_buf();
    reserved
        .close()
        .map_err(|_| "Cannot prepare preserved state filename.")?;
    // Move rather than copy: even an oversized corrupt file is preserved with
    // no unbounded read or duplicate allocation. Windows rename never replaces
    // an existing destination. Fail closed if preservation cannot complete.
    fs::rename(path, destination)
        .map_err(|_| "Cannot preserve invalid state; recovery stopped.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn receipt(n: usize) -> Receipt {
        Receipt {
            id: n.to_string(),
            action: "launch".into(),
            project_id: "p".into(),
            observed_at: 1,
            outcome: "started".into(),
            detail: "Process created.".into(),
        }
    }

    #[test]
    fn first_run_opts_out_and_restart_preserves_state() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path().into()).unwrap();
        assert!(!store.settings.observation_enabled);
        store
            .transact(|s, r| {
                s.observation_enabled = true;
                r.push(receipt(1));
                Ok(())
            })
            .unwrap();
        let reopened = Store::open(dir.path().into()).unwrap();
        assert!(reopened.settings.observation_enabled);
        assert_eq!(reopened.receipts.len(), 1);
        assert!(reopened.recovery_notice.is_none());
    }

    #[test]
    fn corrupt_primary_recovers_and_repeated_saves_keep_valid_backup() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path().into()).unwrap();
        store
            .transact(|s, _| {
                s.observation_enabled = true;
                Ok(())
            })
            .unwrap();
        store
            .transact(|s, _| {
                s.model_files_enabled = true;
                Ok(())
            })
            .unwrap();
        fs::write(store.state_path(), b"{truncated").unwrap();
        let mut recovered = Store::open(dir.path().into()).unwrap();
        assert!(recovered.settings.observation_enabled);
        assert!(!recovered.settings.model_files_enabled);
        assert!(recovered.recovery_notice.is_some());
        let preserved: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("state.preserved-")
            })
            .collect();
        assert_eq!(preserved.len(), 1);
        assert_eq!(fs::read(preserved[0].path()).unwrap(), b"{truncated");
        for _ in 0..2 {
            recovered
                .transact(|s, _| {
                    s.model_files_enabled = true;
                    Ok(())
                })
                .unwrap();
        }
        assert!(read_state(&dir.path().join("state.last-good.json")).is_ok());
    }

    #[test]
    fn recovery_never_resurrects_revoked_grants() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path().into()).unwrap();
        store
            .transact(|s, _| {
                s.projects.push(Project {
                    id: "p".into(),
                    name: "Fixture".into(),
                    path: dir.path().to_string_lossy().into_owned(),
                    markers: vec![],
                });
                s.launch_grants.push("p".into());
                Ok(())
            })
            .unwrap();
        store
            .transact(|s, _| {
                s.launch_grants.clear();
                Ok(())
            })
            .unwrap();
        fs::write(store.state_path(), b"{").unwrap();
        let recovered = Store::open(dir.path().into()).unwrap();
        assert_eq!(recovered.settings.projects.len(), 1);
        assert!(recovered.settings.launch_grants.is_empty());
    }

    #[test]
    fn both_corrupt_are_preserved_and_fail_closed() {
        let dir = tempfile::tempdir().unwrap();
        Store::open(dir.path().into()).unwrap();
        for name in ["state.json", "state.last-good.json"] {
            fs::write(dir.path().join(name), b"broken").unwrap();
        }
        assert!(Store::open(dir.path().into()).is_err());
        for name in ["state.json", "state.last-good.json"] {
            assert_eq!(fs::read(dir.path().join(name)).unwrap(), b"broken");
        }
    }

    #[test]
    fn untrusted_state_schema_size_and_shape_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fixture.json");
        let mut state = State::default();
        state.settings.schema_version = 99;
        fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
        assert!(read_state(&path).unwrap_err().contains("schema"));
        fs::write(&path, vec![b' '; MAX_BYTES as usize + 1]).unwrap();
        assert!(read_state(&path).unwrap_err().contains("size"));
        state.settings.schema_version = 1;
        state.settings.launch_grants.push("unregistered".into());
        assert!(validate(&state).is_err());
    }

    #[test]
    fn transaction_failures_do_not_mutate_memory_or_primary() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path().into()).unwrap();
        let original = fs::read(store.state_path()).unwrap();
        assert!(
            store
                .transact(|s, _| {
                    s.observation_enabled = true;
                    Err::<(), String>("abort".into())
                })
                .is_err()
        );
        assert!(
            store
                .transact(|s, _| {
                    s.schema_version = 99;
                    Ok(())
                })
                .is_err()
        );
        // Block backup replacement using a directory, a platform-independent
        // filesystem failure fixture that does not require ACL manipulation.
        fs::remove_file(dir.path().join("state.last-good.json")).unwrap();
        fs::create_dir(dir.path().join("state.last-good.json")).unwrap();
        assert!(
            store
                .transact(|s, _| {
                    s.observation_enabled = true;
                    Ok(())
                })
                .is_err()
        );
        assert!(!store.settings.observation_enabled);
        assert_eq!(fs::read(store.state_path()).unwrap(), original);
    }

    #[test]
    fn receipt_retention_is_bounded_and_keeps_newest() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path().into()).unwrap();
        store
            .transact(|_, r| {
                r.extend((0..205).map(receipt));
                Ok(())
            })
            .unwrap();
        assert_eq!(store.receipts.len(), 200);
        assert_eq!(store.receipts[0].id, "5");
        assert_eq!(Store::open(dir.path().into()).unwrap().receipts.len(), 200);
    }
}
