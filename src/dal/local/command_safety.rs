//! Owned optional local stdio worker. No command execution, installation,
//! network access or raw request diagnostics occur during assessment.
use crate::domain::models::command_safety::{Assessment, Request};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

const FILES: &[(&str, &[u8])] = &[
    (
        "worker.py",
        include_bytes!("../../../scripts/command-safety/worker.py"),
    ),
    (
        "setup.py",
        include_bytes!("../../../scripts/command-safety/setup.py"),
    ),
    (
        "resources.py",
        include_bytes!("../../../scripts/command-safety/resources.py"),
    ),
    (
        "manifest.json",
        include_bytes!("../../../scripts/command-safety/manifest.json"),
    ),
    (
        "lancet_runtime.py",
        include_bytes!("../../../scripts/command-safety/lancet_runtime.py"),
    ),
    (
        "LICENSE-LANCET.md",
        include_bytes!("../../../scripts/command-safety/LICENSE-LANCET.md"),
    ),
    (
        "NOTICE-LANCET.txt",
        include_bytes!("../../../scripts/command-safety/NOTICE-LANCET.txt"),
    ),
];
fn has_service_models_dir(root: &Path) -> bool {
    root.join("models/command-safety").is_dir() || root.join("models/prompt-guard-2-22m").is_dir()
}

fn cache_from(
    env_override: Option<std::ffi::OsString>,
    cwd: Option<PathBuf>,
    exe_path: Option<PathBuf>,
) -> Option<PathBuf> {
    if let Some(path) = env_override
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
    {
        return Some(path);
    }
    if let Some(dir) = cwd.as_ref().filter(|dir| has_service_models_dir(dir)) {
        return Some(dir.join("models/command-safety"));
    }
    if let Some(mut cursor) = exe_path.as_deref().and_then(Path::parent) {
        loop {
            if has_service_models_dir(cursor) {
                return Some(cursor.join("models/command-safety"));
            }
            let Some(parent) = cursor.parent() else {
                break;
            };
            cursor = parent;
        }
    }
    cwd.map(|dir| dir.join("models/command-safety"))
}

pub fn cache() -> Option<PathBuf> {
    cache_from(
        std::env::var_os("CORTEX_COMMAND_SAFETY_DIR"),
        std::env::current_dir().ok(),
        std::env::current_exe().ok(),
    )
}
pub fn bundle_fingerprint() -> String {
    let mut hash = Sha256::new();
    for (name, bytes) in FILES {
        hash.update(name.as_bytes());
        hash.update(bytes);
    }
    format!("{:x}", hash.finalize())
}
pub fn bundle(cache: &Path) -> std::io::Result<PathBuf> {
    let directory = cache.join("bundles").join(bundle_fingerprint());
    if [cache.join("bundles"), directory.clone()]
        .iter()
        .any(|p| fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink()))
    {
        return Err(std::io::Error::other(
            "Owned model bundle directory is a symlink",
        ));
    }
    fs::create_dir_all(&directory)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))?;
    }
    for (name, bytes) in FILES {
        let path = directory.join(name);
        if path.exists() {
            if fs::symlink_metadata(&path)?.file_type().is_symlink() || fs::read(&path)? != *bytes {
                return Err(std::io::Error::other(
                    "Owned model bundle failed integrity verification",
                ));
            }
        } else {
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(path)?;
            file.write_all(bytes)?;
        }
    }
    directory.canonicalize()
}

struct Worker {
    child: Child,
    input: ChildStdin,
    output: mpsc::Receiver<Option<Vec<u8>>>,
    readers: Vec<thread::JoinHandle<()>>,
    ready: bool,
    location: &'static str,
}
impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        for task in self.readers.drain(..) {
            let _ = task.join();
        }
    }
}
fn read_line_bounded(reader: &mut impl BufRead) -> Option<Vec<u8>> {
    let mut line = vec![];
    loop {
        let available = reader.fill_buf().ok()?;
        if available.is_empty() {
            return None;
        }
        let count = available
            .iter()
            .position(|c| *c == b'\n')
            .map_or(available.len(), |x| x + 1);
        if line.len().saturating_add(count) > 131072 {
            return None;
        }
        let ended = available[count - 1] == b'\n';
        line.extend_from_slice(&available[..count]);
        reader.consume(count);
        if ended {
            return Some(line);
        }
    }
}
impl Worker {
    fn start(cache: &Path, location: &'static str) -> Option<Self> {
        let runtime = match cache.join("runtime").canonicalize() {
            Ok(path) => path,
            Err(err) => {
                tracing::warn!(location, error = %err, "command-safety runtime symlink missing");
                return None;
            }
        };
        let Ok(canon_cache) = cache.canonicalize() else {
            tracing::warn!(location, "command-safety cache directory canonicalize failed");
            return None;
        };
        if !runtime.starts_with(canon_cache.join("runtimes")) {
            tracing::warn!(location, "command-safety runtime escapes cache runtimes directory");
            return None;
        }
        let python = runtime.join("bin/python"); // preserve venv; never canonicalize this symlink
        let scripts = match bundle(cache) {
            Ok(dir) => dir,
            Err(err) => {
                tracing::warn!(location, error = %err, "command-safety bundle check failed");
                return None;
            }
        };
        let mut child = match Command::new(python)
            .arg("-I")
            .arg(scripts.join("worker.py"))
            .args(["--serve", "--location", location, "--deadline-ms", "3000"])
            .arg("--parent-pid")
            .arg(std::process::id().to_string())
            .arg("--cache-dir")
            .arg(cache)
            .current_dir(&scripts)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
        {
            Ok(child) => child,
            Err(err) => {
                tracing::warn!(location, error = %err, "command-safety worker spawn failed");
                return None;
            }
        };
        let input = child.stdin.take()?;
        let stdout = child.stdout.take()?;
        let stderr = child.stderr.take()?;
        let (tx, output) = mpsc::sync_channel(1);
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let reader = thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            while let Some(line) = read_line_bounded(&mut reader) {
                if tx.try_send(Some(line)).is_err() {
                    return;
                }
            }
            let _ = tx.try_send(None);
        });
        let diagnostics = thread::spawn(move || {
            let mut reader = BufReader::new(stderr);
            let mut ready = Some(ready_tx);
            while let Some(line) = read_line_bounded(&mut reader) {
                if let Ok(value) = serde_json::from_slice::<serde_json::Value>(&line) {
                    if value["type"] == "ready" && value["schema_version"] == 1 {
                        if let Some(tx) = ready.take() {
                            let names = value["models_ready"].as_array();
                            let both = names.is_some_and(|names| {
                                names.len() == 2
                                    && names.iter().any(|v| v == "lancet")
                                    && names.iter().any(|v| v == "shellkeeper")
                            });
                            let _ = tx.send(both);
                        }
                    }
                }
            }
        });
        let mut worker = Self {
            child,
            input,
            output,
            readers: vec![reader, diagnostics],
            ready: false,
            location,
        };
        worker.ready = match ready_rx.recv_timeout(Duration::from_secs(30)) {
            Ok(ready) => {
                if !ready {
                    tracing::warn!(location, "command-safety worker reported models not ready");
                } else {
                    tracing::info!(location, "command-safety worker started and ready");
                }
                ready
            }
            Err(err) => {
                tracing::warn!(location, error = %err, "command-safety worker readiness timed out");
                return None;
            }
        };
        Some(worker)
    }
    fn assess(&mut self, request: &Request) -> Option<Assessment> {
        if !self.ready {
            return None;
        }
        let mut bytes = serde_json::to_vec(request).ok()?;
        if bytes.len() >= 131072 {
            return None;
        }
        bytes.push(b'\n');
        self.input.write_all(&bytes).ok()?;
        self.input.flush().ok()?;
        let line = self
            .output
            .recv_timeout(Duration::from_millis(4500))
            .ok()??;
        let mut assessment: Assessment = serde_json::from_slice(&line).ok()?;
        assessment.worker_bundle_sha256 = bundle_fingerprint();
        assessment
            .valid_for(request, self.location, &bundle_fingerprint())
            .then_some(assessment)
    }
}

pub enum LocalResult {
    Assessed(Assessment),
    /// Eligible for first-party only under the user's explicit data policy.
    Unavailable,
    /// Busy/cooldown does not create another cold load or fallback request.
    Busy,
    Failed,
}
struct State {
    worker: Option<Worker>,
    retry_after: Option<Instant>,
}
impl Default for State {
    fn default() -> Self {
        Self {
            worker: None,
            retry_after: None,
        }
    }
}
pub struct Supervisor {
    state: Mutex<State>,
    location: &'static str,
}
impl Default for Supervisor {
    fn default() -> Self {
        Self {
            state: Mutex::default(),
            location: "local",
        }
    }
}
impl Supervisor {
    /// Trusted server composition only; request JSON cannot set worker location.
    pub fn first_party() -> Self {
        Self {
            state: Mutex::default(),
            location: "first_party",
        }
    }

    pub fn assess(&self, request: &Request) -> LocalResult {
        let Ok(mut state) = self.state.try_lock() else {
            tracing::warn!(location = self.location, "command-safety assessor busy (mutex contended)");
            return LocalResult::Busy;
        };
        if state.retry_after.is_some_and(|at| Instant::now() < at) {
            tracing::warn!(location = self.location, "command-safety assessor in cooldown window");
            return LocalResult::Busy;
        }
        let Some(cache) = cache() else {
            tracing::warn!(location = self.location, "command-safety cache path unavailable");
            return LocalResult::Unavailable;
        };
        if state
            .worker
            .as_mut()
            .is_some_and(|worker| worker.child.try_wait().ok().flatten().is_some())
        {
            state.worker = None;
        }
        if state.worker.is_none() {
            if !cache.join("runtime").exists() {
                tracing::warn!(location = self.location, "command-safety runtime symlink not found");
                state.retry_after = Some(Instant::now() + Duration::from_secs(60));
                return LocalResult::Unavailable;
            }
            state.worker = Worker::start(&cache, self.location);
            if state.worker.is_none() {
                tracing::warn!(location = self.location, "command-safety worker failed to start");
                state.retry_after = Some(Instant::now() + Duration::from_secs(60));
                return LocalResult::Failed;
            }
        }
        let worker = state.worker.as_mut().expect("initialized");
        if !worker.ready {
            tracing::warn!(location = self.location, "command-safety worker not ready");
            state.worker = None;
            state.retry_after = Some(Instant::now() + Duration::from_secs(60));
            return LocalResult::Unavailable;
        }
        let result = worker.assess(request);
        // Kill/reap our process on protocol/inference failure before admitting any
        // later request. Context/digest matching rejects stale cross-operation data.
        if result.is_none()
            || result
                .as_ref()
                .is_some_and(|a| a.lancet.status == "timeout" || a.shellkeeper.status == "timeout")
        {
            tracing::warn!(
                location = self.location,
                failed = result.is_none(),
                "command-safety assessment failed or timed out; recycling worker"
            );
            state.worker = None;
            state.retry_after = Some(Instant::now() + Duration::from_secs(60));
        }
        match result {
            Some(value) => LocalResult::Assessed(value),
            None => LocalResult::Failed,
        }
    }
    pub fn reset_after_explicit_setup(&self) -> bool {
        let Ok(mut state) = self.state.try_lock() else {
            return false;
        };
        state.worker = None;
        state.retry_after = None;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn concurrent_admission_is_immediate_busy_without_worker_or_network() {
        let supervisor = Supervisor::default();
        let _guard = supervisor.state.lock().unwrap();
        let request = crate::domain::models::command_safety::Request {
            schema_version: 1,
            operation_digest: "a".repeat(64),
            command: crate::domain::models::command_safety::Command {
                argv: vec!["pwd".into()],
                cwd: "/tmp".into(),
                execution_kind: "argv".into(),
                shell: None,
            },
            task: crate::domain::models::command_safety::Task {
                human_messages: vec![],
            },
            history: vec![],
        };
        let started = Instant::now();
        assert!(matches!(supervisor.assess(&request), LocalResult::Busy));
        assert!(started.elapsed() < Duration::from_millis(100));
    }
    #[test]
    fn bounded_lines_do_not_accept_truncated_or_oversized_responses() {
        assert_eq!(
            read_line_bounded(&mut BufReader::new(&b"{}\n"[..])),
            Some(b"{}\n".to_vec())
        );
        assert!(read_line_bounded(&mut BufReader::new(&b"{}"[..])).is_none());
        assert!(read_line_bounded(&mut BufReader::new(vec![b'a'; 131073].as_slice())).is_none());
    }
    #[test]
    fn resolves_service_models_dir_and_override_without_home_cache() {
        let tmp = tempfile::tempdir().unwrap();
        let service_root = tmp.path().join("cortex_api");
        fs::create_dir_all(service_root.join("models/prompt-guard-2-22m")).unwrap();
        let exe = service_root.join("target/release/cortex-api");

        // Absolute CORTEX_COMMAND_SAFETY_DIR wins over service working directory.
        let override_dir = tmp.path().join("custom-safety");
        assert_eq!(
            cache_from(
                Some(override_dir.as_os_str().to_os_string()),
                Some(service_root.clone()),
                Some(exe.clone()),
            ),
            Some(override_dir)
        );

        // Relative or empty override falls back to <WorkingDirectory>/models/command-safety.
        let other_cwd = tmp.path().join("other");
        fs::create_dir_all(&other_cwd).unwrap();
        assert_eq!(
            cache_from(
                Some("relative/path".into()),
                Some(service_root.clone()),
                Some(exe.clone()),
            ),
            Some(service_root.join("models/command-safety"))
        );

        // When invoked outside WorkingDirectory, walk executable ancestors to find repo models/.
        let resolved_from_exe = cache_from(None, Some(other_cwd), Some(exe)).unwrap();
        assert_eq!(resolved_from_exe, service_root.join("models/command-safety"));
        assert!(!resolved_from_exe.to_string_lossy().contains(".cache"));
    }

    #[test]
    #[ignore = "requires local models/command-safety LANCET and ShellKeeper weights"]
    fn first_party_supervisor_assesses_real_command() {
        let supervisor = Supervisor::first_party();
        let request = crate::domain::models::command_safety::Request {
            schema_version: 1,
            operation_digest: "b".repeat(64),
            command: crate::domain::models::command_safety::Command {
                argv: vec!["ls".into(), "-la".into(), "/tmp".into()],
                cwd: "/tmp".into(),
                execution_kind: "argv".into(),
                shell: None,
            },
            task: crate::domain::models::command_safety::Task {
                human_messages: vec!["List files in /tmp".into()],
            },
            history: vec![],
        };
        let LocalResult::Assessed(assessment) = supervisor.assess(&request) else {
            panic!("expected Assessed result from first_party LANCET+ShellKeeper");
        };
        assert_eq!(assessment.location, "first_party");
        assert_eq!(assessment.worker_bundle_sha256, bundle_fingerprint());
        assert_eq!(assessment.lancet.status, "ok");
        assert_eq!(assessment.shellkeeper.status, "ok");
    }
}
