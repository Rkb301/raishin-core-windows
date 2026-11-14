//! Explicit project registration, bounded discovery, read-only Git and one fixed launch profile.
use crate::process;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const GIT: &str = "C:\\Program Files\\Git\\cmd\\git.exe";
const CODE: &str = "C:\\Users\\ASUS\\AppData\\Local\\Programs\\Microsoft VS Code\\Code.exe";
const MARKERS: &[&str] = &[
    ".git",
    "Cargo.toml",
    "package.json",
    "pyproject.toml",
    "requirements.txt",
    "CMakeLists.txt",
    "go.mod",
    "pom.xml",
];

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    pub id: String,
    pub name: String,
    pub path: String,
    pub markers: Vec<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitStatus {
    pub status: String,
    pub branch: Option<String>,
    pub head_state: String,
    pub dirty: usize,
    pub staged: usize,
    pub unstaged: usize,
    pub untracked: usize,
    pub ahead: Option<usize>,
    pub behind: Option<usize>,
    pub source: String,
    pub observed_at: u64,
    pub error: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanResult {
    pub projects: Vec<Project>,
    pub visited: usize,
    pub partial: bool,
    pub cancelled: bool,
    pub errors: Vec<String>,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn reparse(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

fn allowed_local_path(path: &Path, directory: bool) -> Result<PathBuf, String> {
    let text = path.to_str().ok_or("Path must be valid Unicode")?;
    let bytes = text.as_bytes();
    if bytes.len() < 4
        || !matches!(bytes[0].to_ascii_uppercase(), b'C' | b'D' | b'E')
        || bytes[1] != b':'
        || !matches!(bytes[2], b'\\' | b'/')
        || text[2..].contains(':')
        || text.contains('\0')
    {
        return Err("Select a folder on a fixed local C:, D: or E: volume; roots, network and device paths are not allowed".into());
    }
    if path
        .components()
        .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
        || text[3..]
            .split(['\\', '/'])
            .any(|part| part.ends_with(' ') || part.ends_with('.'))
    {
        return Err("Path traversal and ambiguous path segments are not allowed".into());
    }
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetDriveTypeW(root: *const u16) -> u32;
        }
        let root = [bytes[0] as u16, b':' as u16, b'\\' as u16, 0];
        // DRIVE_FIXED = 3. Only query volume type; never open disks or mount filesystems.
        if unsafe { GetDriveTypeW(root.as_ptr()) } != 3 {
            return Err("Project volume is not an accessible fixed local drive".into());
        }
    }
    for ancestor in path.ancestors() {
        let meta =
            fs::symlink_metadata(ancestor).map_err(|_| "Path is missing or access is denied")?;
        if reparse(&meta) {
            return Err("Links, junctions and reparse paths are not allowed".into());
        }
    }
    let meta = fs::metadata(path).map_err(|_| "Path is missing or access is denied")?;
    if (directory && !meta.is_dir()) || (!directory && !meta.is_file()) {
        return Err("Path has the wrong file type".into());
    }
    let canonical = fs::canonicalize(path).map_err(|_| "Could not canonicalize path")?;
    let plain = canonical
        .to_str()
        .ok_or("Path must be valid Unicode")?
        .strip_prefix("\\\\?\\")
        .unwrap_or(canonical.to_str().unwrap());
    if plain.len() <= 3 {
        return Err("Volume roots cannot be registered".into());
    }
    Ok(PathBuf::from(plain))
}

fn id_for(path: &Path) -> String {
    let mut hash = 0xcbf29ce484222325_u64;
    for byte in path.to_string_lossy().to_lowercase().bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("project-{hash:016x}")
}

fn project(path: PathBuf) -> Project {
    let markers = MARKERS
        .iter()
        .filter(|marker| {
            // Fixed marker names only: no content reads, wildcard traversal or scripts.
            fs::symlink_metadata(path.join(marker))
                .map(|meta| !reparse(&meta))
                .unwrap_or(false)
        })
        .map(|marker| (*marker).to_string())
        .collect();
    Project {
        id: id_for(&path),
        name: path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        path: path.to_string_lossy().into_owned(),
        markers,
    }
}

pub fn register(path: &str) -> Result<Project, String> {
    Ok(project(allowed_local_path(Path::new(path), true)?))
}

pub fn validate_project(project: &Project) -> Result<PathBuf, String> {
    let canonical = allowed_local_path(Path::new(&project.path), true)?;
    if id_for(&canonical) != project.id {
        return Err("Project identity no longer matches its canonical path".into());
    }
    Ok(canonical)
}

fn excluded(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        ".git"
            | "node_modules"
            | "target"
            | "dist"
            | "build"
            | ".venv"
            | "venv"
            | "__pycache__"
            | ".cache"
            | ".next"
            | ".turbo"
            | "vendor"
            | ".tools"
            | "$recycle.bin"
            | "system volume information"
    )
}

pub fn scan(path: &str, cancel: &AtomicBool) -> Result<ScanResult, String> {
    let root = allowed_local_path(Path::new(path), true)?;
    let mut result = ScanResult {
        projects: Vec::new(),
        visited: 0,
        partial: false,
        cancelled: false,
        errors: Vec::new(),
    };
    let start = Instant::now();
    let mut queue = vec![(root, 0_usize)];
    'scan: while let Some((directory, depth)) = queue.pop() {
        if cancel.load(Ordering::Relaxed) {
            result.cancelled = true;
            result.partial = true;
            break;
        }
        if start.elapsed() >= Duration::from_secs(5)
            || result.visited >= 1000
            || result.projects.len() >= 100
        {
            result.partial = true;
            result
                .errors
                .push("Discovery reached a time or result limit".into());
            break;
        }
        if allowed_local_path(&directory, true).is_err() {
            result.partial = true;
            if result.errors.len() < 20 {
                result
                    .errors
                    .push("A changed, inaccessible or linked directory was skipped".into());
            }
            continue;
        }
        let candidate = project(directory.clone());
        if !candidate.markers.is_empty() {
            result.projects.push(candidate);
        }
        let entries = match fs::read_dir(directory) {
            Ok(entries) => entries,
            Err(_) => {
                result.partial = true;
                if result.errors.len() < 20 {
                    result
                        .errors
                        .push("An inaccessible directory was skipped".into());
                }
                continue;
            }
        };
        for entry in entries {
            if cancel.load(Ordering::Relaxed) {
                result.cancelled = true;
                result.partial = true;
                break 'scan;
            }
            if start.elapsed() >= Duration::from_secs(5) || result.visited >= 1000 {
                result.partial = true;
                result
                    .errors
                    .push("Discovery reached a time or entry limit".into());
                break 'scan;
            }
            result.visited += 1;
            let entry = match entry {
                Ok(entry) => entry,
                Err(_) => {
                    result.partial = true;
                    continue;
                }
            };
            if excluded(&entry.file_name().to_string_lossy()) {
                continue;
            }
            let meta = match fs::symlink_metadata(entry.path()) {
                Ok(meta) => meta,
                Err(_) => {
                    result.partial = true;
                    continue;
                }
            };
            if reparse(&meta) {
                continue;
            }
            if meta.is_dir() {
                if depth < 3 {
                    queue.push((entry.path(), depth + 1));
                } else {
                    result.partial = true;
                }
            }
        }
    }
    result.projects.sort_by(|a, b| a.path.cmp(&b.path));
    if result.partial && result.errors.is_empty() && !result.cancelled {
        result
            .errors
            .push("Discovery was limited by depth or inaccessible entries".into());
    }
    Ok(result)
}

fn empty_git() -> GitStatus {
    GitStatus {
        status: "unavailable".into(),
        branch: None,
        head_state: "unknown".into(),
        dirty: 0,
        staged: 0,
        unstaged: 0,
        untracked: 0,
        ahead: None,
        behind: None,
        source: "Git porcelain v2 (local refs only)".into(),
        observed_at: now(),
        error: None,
    }
}

fn parse_git(bytes: &[u8]) -> Result<GitStatus, String> {
    let mut status = empty_git();
    let mut entries = bytes.split(|byte| *byte == 0);
    let mut oid_seen = false;
    let mut head_seen = false;
    while let Some(entry) = entries.next() {
        if entry.is_empty() {
            continue;
        }
        if let Some(oid) = entry.strip_prefix(b"# branch.oid ") {
            oid_seen = true;
            status.head_state = if oid == b"(initial)" {
                "unborn"
            } else {
                "attached"
            }
            .into();
        } else if let Some(head) = entry.strip_prefix(b"# branch.head ") {
            head_seen = true;
            if head == b"(detached)" {
                status.head_state = "detached".into();
            } else {
                status.branch = Some(String::from_utf8_lossy(head).into_owned());
            }
        } else if let Some(ab) = entry.strip_prefix(b"# branch.ab ") {
            let text = std::str::from_utf8(ab).map_err(|_| "Malformed Git divergence")?;
            let (a, b) = text.split_once(' ').ok_or("Malformed Git divergence")?;
            status.ahead = Some(
                a.strip_prefix('+')
                    .ok_or("Malformed Git divergence")?
                    .parse()
                    .map_err(|_| "Malformed Git divergence")?,
            );
            status.behind = Some(
                b.strip_prefix('-')
                    .ok_or("Malformed Git divergence")?
                    .parse()
                    .map_err(|_| "Malformed Git divergence")?,
            );
        } else if matches!(entry.first(), Some(b'1' | b'2' | b'u')) {
            let xy = entry.get(2..4).ok_or("Malformed Git change record")?;
            status.dirty += 1;
            status.staged += usize::from(xy[0] != b'.');
            status.unstaged += usize::from(xy[1] != b'.');
            if entry[0] == b'2' && entries.next().is_none() {
                return Err("Malformed Git rename record".into());
            }
        } else if entry.starts_with(b"? ") {
            status.dirty += 1;
            status.untracked += 1;
        } else if !entry.starts_with(b"# ") && !entry.starts_with(b"! ") {
            return Err("Malformed Git status output".into());
        }
    }
    if !oid_seen || !head_seen {
        return Err("Git branch metadata is missing".into());
    }
    status.status = "ready".into();
    Ok(status)
}

// Git status can run clean/process filters while refreshing its index. Inspect
// configuration without following includes before allowing that operation.
fn validate_git_metadata(root: &Path) -> Result<(), String> {
    let meta = fs::symlink_metadata(root).map_err(|_| "Git metadata is inaccessible")?;
    if reparse(&meta) || !meta.is_dir() {
        return Err("Redirected or linked Git metadata is not supported in v0.1".into());
    }
    let started = Instant::now();
    let mut pending = vec![root.to_path_buf()];
    let mut count = 0usize;
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(directory).map_err(|_| "Git metadata is inaccessible")? {
            count += 1;
            if count > 20_000 || started.elapsed() > Duration::from_secs(2) {
                return Err("Git metadata safety inspection exceeded its bounded limit".into());
            }
            let path = entry.map_err(|_| "Git metadata is inaccessible")?.path();
            let meta = fs::symlink_metadata(&path).map_err(|_| "Git metadata is inaccessible")?;
            if reparse(&meta) {
                return Err("Linked Git metadata is not permitted".into());
            }
            if meta.is_dir() {
                pending.push(path);
            }
        }
    }
    for relative in [
        "commondir",
        "objects/info/alternates",
        "objects/info/http-alternates",
    ] {
        if root
            .join(relative)
            .try_exists()
            .map_err(|_| "Git metadata is inaccessible")?
        {
            return Err("External Git metadata redirection is not supported in v0.1".into());
        }
    }
    let config = root.join("config");
    if !config
        .try_exists()
        .map_err(|_| "Git configuration is inaccessible")?
    {
        return Ok(());
    }
    let output = process::run(
        Path::new(GIT),
        &[
            "config",
            "--file",
            &config.to_string_lossy(),
            "--no-includes",
            "--null",
            "--name-only",
            "--list",
        ],
        Duration::from_secs(2),
        262_144,
    )?;
    if !output.success {
        return Err("Git configuration could not be safely inspected".into());
    }
    for record in output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|r| !r.is_empty())
    {
        let key = String::from_utf8_lossy(record).to_ascii_lowercase();
        if key.starts_with("include.")
            || key.starts_with("includeif.")
            || key == "extensions.worktreeconfig"
            || (key.starts_with("filter.")
                && (key.ends_with(".clean") || key.ends_with(".process")))
        {
            return Err("Git includes, worktree configuration and executable content filters require a later reviewed profile; status was not run".into());
        }
    }
    Ok(())
}

pub fn git_status(project: &Project) -> GitStatus {
    let mut failure = empty_git();
    let path = match validate_project(project) {
        Ok(path) => path,
        Err(error) => {
            failure.error = Some(error);
            return failure;
        }
    };
    // Prevent Git from silently reporting an ancestor repository for a nested non-repository.
    let git_marker = path.join(".git");
    match git_marker.try_exists() {
        Ok(false) => {
            failure.status = "notRepository".into();
            failure.error = Some("Selected folder has no Git repository marker".into());
            return failure;
        }
        Err(_) => {
            failure.error = Some("Git repository marker is inaccessible".into());
            return failure;
        }
        Ok(true) => {}
    }
    if let Err(error) = validate_git_metadata(&git_marker) {
        failure.error = Some(error);
        return failure;
    }
    let path_text = path.to_string_lossy();
    let worktree = format!("core.worktree={path_text}");
    let args = [
        "--no-optional-locks",
        "-c",
        "core.fsmonitor=false",
        "-c",
        "core.untrackedCache=false",
        "-c",
        "core.hooksPath=NUL",
        "-c",
        &worktree,
        "-C",
        &path_text,
        "status",
        "--porcelain=v2",
        "--branch",
        "-z",
        "--untracked-files=normal",
        "--ignore-submodules=all",
    ];
    match process::run(Path::new(GIT), &args, Duration::from_secs(4), 1024 * 1024) {
        Ok(output) if output.success => match parse_git(&output.stdout) {
            Ok(status) => status,
            Err(error) => {
                failure.status = "malformed".into();
                failure.error = Some(error);
                failure
            }
        },
        Ok(output) => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            failure.error = Some(
                if stderr.contains("dubious ownership") {
                    "Git rejected repository ownership; no safe-directory configuration was changed"
                } else {
                    "Git status failed; repository metadata may be unavailable or invalid"
                }
                .into(),
            );
            failure
        }
        Err(error) => {
            failure.error = Some(error);
            failure
        }
    }
}

pub fn known_workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crate has workspace parent")
        .to_path_buf()
}

pub fn vscode_path() -> PathBuf {
    PathBuf::from(CODE)
}

pub fn validate_launch(project: &Project, granted: bool, executable: &Path) -> Result<(), String> {
    if !granted {
        return Err("VS Code launch permission is not granted or has been revoked".into());
    }
    let path = validate_project(project)?;
    let workspace = allowed_local_path(&known_workspace(), true)?;
    if path != workspace {
        return Err("This launch profile permits only the known Raishin Core workspace".into());
    }
    let approved_exe = allowed_local_path(&vscode_path(), false)?;
    if allowed_local_path(executable, false)? != approved_exe {
        return Err("Executable is outside the approved VS Code launch profile".into());
    }
    let config = path.join(".vscode");
    if let Ok(meta) = fs::symlink_metadata(&config)
        && reparse(&meta)
    {
        return Err("Linked VS Code configuration is not permitted".into());
    }
    // Conservative until a later mission supports reviewed per-task permission grants.
    if path
        .join(".vscode/tasks.json")
        .try_exists()
        .map_err(|_| "Could not review workspace tasks")?
    {
        return Err("Workspace task configuration requires review before launch".into());
    }
    Ok(())
}

pub fn launch(project: &Project, granted: bool) -> Result<u32, String> {
    let executable = vscode_path();
    validate_launch(project, granted, &executable)?;
    let mut child = process::command(&executable)
        .env_remove("ELECTRON_RUN_AS_NODE")
        .env_remove("NODE_OPTIONS")
        .env_remove("NODE_PATH")
        .arg("--new-window")
        .arg(&project.path)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "VS Code process creation failed")?;
    let pid = child.id();
    // Reap without blocking the UI; no task invocation or Workspace Trust override.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(pid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_and_unusual_git_records() {
        assert!(parse_git(b"garbage\0").is_err());
        let unborn =
            parse_git(b"# branch.oid (initial)\0# branch.head main\0? file with spaces.txt\0")
                .unwrap();
        assert_eq!(unborn.head_state, "unborn");
        assert_eq!(unborn.untracked, 1);
        let detached =
            parse_git(b"# branch.oid abc\0# branch.head (detached)\0# branch.ab +2 -3\0").unwrap();
        assert_eq!(detached.head_state, "detached");
        assert_eq!(detached.ahead, Some(2));
        assert_eq!(detached.behind, Some(3));
        let rename = parse_git(b"# branch.oid abc\0# branch.head main\x002 R. x y z a b R100 new\0? original name\0? actual untracked\0").unwrap();
        assert_eq!(rename.dirty, 2);
        assert_eq!(rename.staged, 1);
        assert_eq!(rename.untracked, 1);
    }

    #[test]
    fn rejects_unsafe_paths_and_revoked_permissions() {
        for path in [
            "C:\\",
            "C:\\Users\\..\\Windows",
            "\\\\server\\share",
            "\\\\?\\C:\\Users",
            "C:\\Users:secret",
            "relative",
            "F:\\robotics",
            "C:\\Users.\\ASUS",
        ] {
            assert!(register(path).is_err(), "accepted {path}");
        }
        let project = Project {
            id: "forged".into(),
            path: "C:\\missing".into(),
            name: "fixture".into(),
            markers: vec![],
        };
        assert!(
            validate_launch(&project, false, &vscode_path())
                .unwrap_err()
                .contains("revoked")
        );
        assert!(validate_project(&project).is_err());
    }

    #[test]
    fn actual_workspace_identity_cancel_and_scope() {
        let workspace = known_workspace();
        let project = register(workspace.to_str().unwrap()).unwrap();
        assert_eq!(
            validate_project(&project).unwrap(),
            fs::canonicalize(&workspace)
                .unwrap()
                .to_str()
                .unwrap()
                .strip_prefix("\\\\?\\")
                .map(PathBuf::from)
                .unwrap_or(workspace.clone())
        );
        let result = scan(&project.path, &AtomicBool::new(true)).unwrap();
        assert!(result.cancelled && result.partial);
        assert!(result.projects.is_empty());
        assert!(validate_launch(&project, true, Path::new(GIT)).is_err());
        let mut forged = project.clone();
        forged.id.push('x');
        assert!(validate_project(&forged).is_err());
    }

    struct Fixture {
        path: PathBuf,
    }

    impl Fixture {
        fn new(label: &str) -> Self {
            let path = known_workspace()
                .join("target")
                .join("project-test-fixtures")
                .join(format!(
                    "{label} 日本語 spaces-{}-{}",
                    std::process::id(),
                    SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap()
                        .as_nanos()
                ));
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }

        fn git(&self, args: &[&str]) {
            let path = self.path.to_str().unwrap();
            let mut full_args = vec![
                "-c",
                "user.name=Raishin synthetic test",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgSign=false",
                "-c",
                "core.hooksPath=NUL",
                "-C",
                path,
            ];
            full_args.extend_from_slice(args);
            let output =
                process::run(Path::new(GIT), &full_args, Duration::from_secs(5), 65536).unwrap();
            assert!(
                output.success,
                "synthetic git operation failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }

        fn status(&self) -> GitStatus {
            git_status(&register(self.path.to_str().unwrap()).unwrap())
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let fixture_root = known_workspace()
                .join("target")
                .join("project-test-fixtures");
            // Only synthetic per-test directories in this workspace may be deleted.
            if self.path.starts_with(&fixture_root) && self.path != fixture_root {
                let _ = fs::remove_dir_all(&self.path);
            }
        }
    }

    #[test]
    fn git_filters_and_metadata_redirection_are_rejected_without_execution() {
        let fixture = Fixture::new("unsafe-git");
        fixture.git(&["init", "--initial-branch=main"]);
        fs::write(fixture.path.join("tracked.txt"), "initial").unwrap();
        fixture.git(&["add", "."]);
        fixture.git(&["commit", "--no-verify", "-m", "synthetic"]);
        fs::write(fixture.path.join(".gitattributes"), "*.txt filter=probe\n").unwrap();
        fs::write(fixture.path.join("tracked.txt"), "changed data").unwrap();
        fixture.git(&["config", "filter.probe.clean", "echo ran > filter-ran.txt"]);
        let status = fixture.status();
        assert_eq!(status.status, "unavailable");
        assert!(status.error.unwrap().contains("filters"));
        assert!(!fixture.path.join("filter-ran.txt").exists());
        fixture.git(&["config", "--remove-section", "filter.probe"]);
        fixture.git(&["config", "include.path", "C:/unapproved-missing/config"]);
        assert!(fixture.status().error.unwrap().contains("includes"));
        fixture.git(&["config", "--unset", "include.path"]);
        fs::write(
            fixture.path.join(".git/objects/info/alternates"),
            "C:/unapproved-missing/objects",
        )
        .unwrap();
        assert!(fixture.status().error.unwrap().contains("redirection"));
        fs::remove_file(fixture.path.join(".git/objects/info/alternates")).unwrap();
        let pointer = Fixture::new("gitdir-pointer");
        fs::write(
            pointer.path.join(".git"),
            "gitdir: C:/unapproved-missing/git\n",
        )
        .unwrap();
        assert!(pointer.status().error.unwrap().contains("Redirected"));
        let project = register(known_workspace().to_str().unwrap()).unwrap();
        assert!(validate_launch(&project, true, Path::new("C:/missing-editor.exe")).is_err());
    }

    #[test]
    fn synthetic_git_clean_dirty_unborn_detached_and_non_repository() {
        let fixture = Fixture::new("git");
        assert_eq!(fixture.status().status, "notRepository");
        fixture.git(&["init", "--initial-branch=main"]);
        let unborn = fixture.status();
        assert_eq!(unborn.status, "ready");
        assert_eq!(unborn.head_state, "unborn");
        assert_eq!(unborn.branch.as_deref(), Some("main"));
        fs::write(fixture.path.join("tracked 日本語.txt"), "first\n").unwrap();
        fixture.git(&["add", "--", "tracked 日本語.txt"]);
        fixture.git(&["commit", "--no-verify", "-m", "synthetic fixture only"]);
        let clean = fixture.status();
        assert_eq!(clean.status, "ready");
        assert_eq!(clean.dirty, 0);
        fs::write(fixture.path.join("tracked 日本語.txt"), "changed\n").unwrap();
        fs::write(fixture.path.join("new spaces.txt"), "untracked\n").unwrap();
        let dirty = fixture.status();
        assert_eq!((dirty.dirty, dirty.unstaged, dirty.untracked), (2, 1, 1));
        fixture.git(&["add", "--", "tracked 日本語.txt"]);
        assert_eq!(fixture.status().staged, 1);
        fixture.git(&["checkout", "--detach"]);
        assert_eq!(fixture.status().head_state, "detached");
        let project = register(fixture.path.to_str().unwrap()).unwrap();
        assert!(
            validate_launch(&project, true, &vscode_path())
                .unwrap_err()
                .contains("known Raishin")
        );
    }

    #[test]
    fn discovery_is_bounded_and_skips_dependency_trees() {
        let fixture = Fixture::new("scan");
        fs::create_dir_all(fixture.path.join("node_modules/hidden")).unwrap();
        fs::write(fixture.path.join("node_modules/hidden/package.json"), "{}").unwrap();
        fs::create_dir_all(fixture.path.join("visible 日本語")).unwrap();
        fs::write(fixture.path.join("visible 日本語/Cargo.toml"), "").unwrap();
        fs::create_dir_all(fixture.path.join("a/b/c/d")).unwrap();
        fs::write(fixture.path.join("a/b/c/d/package.json"), "{}").unwrap();
        let result = scan(fixture.path.to_str().unwrap(), &AtomicBool::new(false)).unwrap();
        assert_eq!(result.projects.len(), 1);
        assert!(result.projects[0].name.contains("visible"));
        assert!(result.partial);
        for n in 0..1010 {
            fs::write(fixture.path.join(format!("entry-{n}")), "").unwrap();
        }
        let limited = scan(fixture.path.to_str().unwrap(), &AtomicBool::new(false)).unwrap();
        assert!(limited.partial);
        assert!(limited.visited <= 1000);
    }

    #[test]
    fn missing_project_and_unavailable_git_metadata_are_honest() {
        let fixture = Fixture::new("missing");
        let project = register(fixture.path.to_str().unwrap()).unwrap();
        fs::write(fixture.path.join(".git"), "malformed git marker").unwrap();
        assert_eq!(git_status(&project).status, "unavailable");
        fs::remove_file(fixture.path.join(".git")).unwrap();
        fs::remove_dir(&fixture.path).unwrap();
        let missing = git_status(&project);
        assert_eq!(missing.status, "unavailable");
        assert!(missing.error.is_some());
        assert!(validate_launch(&project, true, &vscode_path()).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn junctions_are_rejected_and_not_traversed() {
        let fixture = Fixture::new("junction");
        let outside = Fixture::new("junction-target");
        fs::write(outside.path.join("package.json"), "{}").unwrap();
        let link = fixture.path.join("linked");
        // Synthetic test setup only. Discovery and launch never invoke cmd or project scripts.
        let output = process::run(
            Path::new("C:\\Windows\\System32\\cmd.exe"),
            &[
                "/d",
                "/c",
                "mklink",
                "/J",
                link.to_str().unwrap(),
                outside.path.to_str().unwrap(),
            ],
            Duration::from_secs(3),
            4096,
        )
        .unwrap();
        assert!(output.success, "could not create synthetic junction");
        assert!(
            validate_git_metadata(&fixture.path)
                .unwrap_err()
                .contains("Linked")
        );
        assert!(
            register(link.to_str().unwrap())
                .unwrap_err()
                .contains("reparse")
        );
        let result = scan(fixture.path.to_str().unwrap(), &AtomicBool::new(false)).unwrap();
        assert!(result.projects.is_empty());
        fs::remove_dir(&link).unwrap();
        assert!(outside.path.join("package.json").exists());
    }

    #[cfg(windows)]
    #[test]
    fn inaccessible_directory_reports_partial_discovery() {
        let fixture = Fixture::new("acl");
        let denied = fixture.path.join("denied");
        fs::create_dir(&denied).unwrap();
        fs::write(denied.join("package.json"), "{}").unwrap();
        let icacls = Path::new("C:\\Windows\\System32\\icacls.exe");
        let deny = process::run(
            icacls,
            &[denied.to_str().unwrap(), "/deny", "*S-1-1-0:(RD)"],
            Duration::from_secs(3),
            4096,
        )
        .unwrap();
        assert!(deny.success, "could not set synthetic directory permission");
        let result = scan(fixture.path.to_str().unwrap(), &AtomicBool::new(false));
        // Restore ACL before asserting so a failed assertion cannot leave an inaccessible fixture.
        let restore = process::run(
            icacls,
            &[denied.to_str().unwrap(), "/remove:d", "*S-1-1-0"],
            Duration::from_secs(3),
            4096,
        )
        .unwrap();
        assert!(
            restore.success,
            "could not restore synthetic directory permission"
        );
        assert!(
            result.unwrap().partial,
            "denied directory must never be presented as a complete scan"
        );
    }
}
