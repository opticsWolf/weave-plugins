// Copyright (c) 2026 opticsWolf
// SPDX-License-Identifier: AGPL-3.0-only

//! Per-user discovery files for plugin services.
//!
//! A plugin that binds its own endpoint publishes a small JSON record under
//! the user's state directory (`<state_dir>/weave-plugins/<name>.json`):
//! `url`, `pid`, `version`, `ort_version` and `started_at`. Weave's plugin host
//! does not publish service addresses to other sets yet, so both `--weave-node`
//! and standalone `--listen` starts write one; standalone clients use
//! [`find_running`] / [`connect_or_spawn`] to find a healthy instance instead
//! of starting a second copy.
//!
//! A record is written atomically and removed on clean exit. A record whose
//! process is gone, or whose `GET /health` does not answer, is treated as
//! stale: [`find_running`] returns `None` (and deletes a record whose pid is
//! gone) so the caller can start a fresh host.
//!
//! `WEAVE_PLUGINS_STATE_DIR` overrides the directory holding the records; it
//! exists so tests and portable installs can isolate state.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// Environment variable that overrides the discovery directory.
pub const STATE_ENV: &str = "WEAVE_PLUGINS_STATE_DIR";

/// Bound on the `/health` probe used by [`find_running`].
pub const HEALTH_TIMEOUT: Duration = Duration::from_millis(750);

/// Default bound [`connect_or_spawn`] waits for a started host to appear.
pub const SPAWN_TIMEOUT: Duration = Duration::from_secs(60);

/// The JSON record one plugin writes for itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceRecord {
    /// Base URL of the loopback HTTP endpoint, no trailing slash.
    pub url: String,
    /// Process id that owns the endpoint.
    pub pid: u32,
    /// The plugin binary's version.
    pub version: String,
    /// The linked inference engine version, when there is one (`embroider`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine_version: Option<String>,
    /// The ONNX Runtime version when the engine exposes one; `null` otherwise
    /// (`ort` 2.0-rc exposes no version string through its public API).
    #[serde(default)]
    pub ort_version: Option<String>,
    /// Unix seconds when the endpoint came up.
    pub started_at: u64,
}

impl ServiceRecord {
    /// A record for `url` owned by `pid`, stamped with the current time.
    pub fn new(url: impl Into<String>, pid: u32, version: impl Into<String>) -> Self {
        ServiceRecord {
            url: url.into(),
            pid,
            version: version.into(),
            engine_version: None,
            ort_version: None,
            started_at: unix_secs(),
        }
    }
}

/// Unix seconds since the epoch (0 if the clock is before it).
pub fn unix_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Directory holding all plugins' discovery records.
pub fn state_dir() -> PathBuf {
    if let Some(raw) = std::env::var_os(STATE_ENV).filter(|value| !value.is_empty()) {
        return PathBuf::from(raw);
    }
    dirs::state_dir().or_else(dirs::data_local_dir).unwrap_or_else(std::env::temp_dir).join("weave-plugins")
}

/// Path of *name*'s discovery record in [`state_dir`].
pub fn record_path(name: &str) -> PathBuf {
    record_path_in(&state_dir(), name)
}

/// Path of *name*'s discovery record in *dir*.
pub fn record_path_in(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}.json"))
}

/// Write the record for *name* atomically and return its path.
pub fn write_record(name: &str, record: &ServiceRecord) -> std::io::Result<PathBuf> {
    write_record_in(&state_dir(), name, record)
}

/// Write *name*'s record atomically into *dir*: a temporary sibling is written
/// and renamed over the target so a reader sees either the old record or the
/// complete new one, never a partial file.
pub fn write_record_in(dir: &Path, name: &str, record: &ServiceRecord) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let path = record_path_in(dir, name);
    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
    let unique = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(".{name}.json.{}.{}.tmp", std::process::id(), unique));
    let mut bytes = serde_json::to_vec_pretty(record)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    bytes.push(b'\n');
    let result = (|| -> std::io::Result<()> {
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(&bytes)?;
        let _ = file.sync_all();
        std::fs::rename(&tmp, &path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result.map(|()| path)
}

/// Read *name*'s record from [`state_dir`], or `None` when it is missing or
/// unreadable.
pub fn read_record(name: &str) -> Option<ServiceRecord> {
    read_record_in(&state_dir(), name)
}

/// Read *name*'s record from *dir*.
pub fn read_record_in(dir: &Path, name: &str) -> Option<ServiceRecord> {
    let bytes = std::fs::read(record_path_in(dir, name)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Remove *name*'s record if its pid is *pid*.
pub fn remove_record_if_owner(name: &str, pid: u32) {
    remove_record_if_owner_in(&state_dir(), name, pid);
}

/// Remove *name*'s record in *dir* if its pid is *pid*.
pub fn remove_record_if_owner_in(dir: &Path, name: &str, pid: u32) {
    if read_record_in(dir, name).is_some_and(|record| record.pid == pid) {
        let _ = std::fs::remove_file(record_path_in(dir, name));
    }
}

/// Removes its own record on drop, never another process's.
///
/// A plugin holds this from the moment it has written its record, so every
/// normal return (including an error after bind) cleans up. A crashed process
/// leaves the record behind; [`find_running`] treats it as stale.
pub struct RecordGuard {
    dir: PathBuf,
    name: String,
    pid: u32,
}

impl RecordGuard {
    /// A guard for *name* in [`state_dir`] owned by *pid*.
    pub fn new(name: &str, pid: u32) -> Self {
        RecordGuard { dir: state_dir(), name: name.to_string(), pid }
    }

    /// A guard for *name* in *dir* owned by *pid*.
    pub fn in_dir(dir: &Path, name: &str, pid: u32) -> Self {
        RecordGuard { dir: dir.to_path_buf(), name: name.to_string(), pid }
    }

    /// Write this process's record; it is removed when the guard drops.
    pub fn publish(&self, record: &ServiceRecord) -> std::io::Result<()> {
        if record.pid != self.pid {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("record pid {} does not match guard pid {}", record.pid, self.pid),
            ));
        }
        write_record_in(&self.dir, &self.name, record).map(|_| ())
    }

    /// Remove the record now (also done by `Drop`).
    pub fn remove(&self) {
        remove_record_if_owner_in(&self.dir, &self.name, self.pid);
    }
}

impl Drop for RecordGuard {
    fn drop(&mut self) {
        self.remove();
    }
}

/// Find a healthy running instance of *name*, or `None`.
///
/// A readable record is live only when its pid is alive **and** `GET
/// {url}/health` answers 200 within [`HEALTH_TIMEOUT`]. A dead pid's record is
/// deleted as stale; a live pid with no healthy endpoint is left alone (it may
/// still be starting) but not returned.
pub fn find_running(name: &str) -> Option<ServiceRecord> {
    find_running_in(&state_dir(), name)
}

/// [`find_running`] against an explicit discovery directory.
pub fn find_running_in(dir: &Path, name: &str) -> Option<ServiceRecord> {
    let record = read_record_in(dir, name)?;
    if record.pid == 0 || record.url.is_empty() {
        remove_record_if_owner_in(dir, name, record.pid);
        return None;
    }
    if !process_alive(record.pid) {
        remove_record_if_owner_in(dir, name, record.pid);
        return None;
    }
    if !health_answers(&record.url) {
        return None;
    }
    Some(record)
}

/// Start *name* through *spawn* only when no healthy instance is already
/// running; return the running instance's record.
///
/// *spawn* starts the process (detached from the caller in whatever way the
/// plugin's supervisor needs). This blocks until the discovery record appears
/// and answers `/health`, bounded by [`SPAWN_TIMEOUT`].
pub fn connect_or_spawn(
    name: &str,
    spawn: impl FnOnce() -> Result<(), String>,
) -> Result<ServiceRecord, String> {
    connect_or_spawn_in(&state_dir(), name, SPAWN_TIMEOUT, spawn)
}

/// [`connect_or_spawn`] against an explicit directory and timeout.
pub fn connect_or_spawn_in(
    dir: &Path,
    name: &str,
    timeout: Duration,
    spawn: impl FnOnce() -> Result<(), String>,
) -> Result<ServiceRecord, String> {
    if let Some(record) = find_running_in(dir, name) {
        return Ok(record);
    }
    let deadline = Instant::now() + timeout;
    let lock = acquire_spawn_lock(dir, name, deadline)?;
    // Another caller may have spawned while this one waited for the lock.
    if let Some(record) = find_running_in(dir, name) {
        drop(lock);
        return Ok(record);
    }
    let spawn_result = spawn();
    if let Err(message) = spawn_result {
        drop(lock);
        return Err(message);
    }
    loop {
        if let Some(record) = find_running_in(dir, name) {
            return Ok(record);
        }
        if Instant::now() >= deadline {
            return Err(format!("{name}: no healthy instance appeared within {} ms", timeout.as_millis()));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A per-service spawn lock file, removed on drop only if this holder still
/// owns it. One caller spawns while others wait and then find the running
/// instance.
struct SpawnLock {
    path: PathBuf,
    token: String,
}

impl Drop for SpawnLock {
    fn drop(&mut self) {
        let _ = remove_lock_if_matches(&self.path, &self.token);
    }
}

fn next_lock_nonce() -> u64 {
    static NEXT_NONCE: AtomicU64 = AtomicU64::new(0);
    NEXT_NONCE.fetch_add(1, Ordering::Relaxed)
}

fn parse_lock_pid(contents: &str) -> Option<u32> {
    let head = contents.trim().split(':').next()?;
    head.parse::<u32>().ok()
}

/// Remove *path* only when its contents still equal *expected*.
///
/// Moving the file to a unique sibling first avoids deleting a replacement lock
/// created by another process between read and unlink. If the moved file turns
/// out to hold a different owner's token, restore it without overwriting any
/// newer lockfile via `hard_link`.
fn remove_lock_if_matches(path: &Path, expected: &str) -> bool {
    let Some(parent) = path.parent() else {
        return false;
    };
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("spawn.lock");
    let stale = parent.join(format!("{name}.{}.{}.stale", std::process::id(), next_lock_nonce()));
    if std::fs::rename(path, &stale).is_err() {
        return false;
    }
    let matches = std::fs::read_to_string(&stale).is_ok_and(|contents| contents.trim() == expected.trim());
    if !matches {
        // Another process replaced the lock before our rename: restore it if
        // nothing else has taken `path` yet, then clean up our temp link.
        let _ = std::fs::hard_link(&stale, path);
        let _ = std::fs::remove_file(&stale);
        return false;
    }
    let _ = std::fs::remove_file(&stale);
    true
}

fn acquire_spawn_lock(dir: &Path, name: &str, deadline: Instant) -> Result<SpawnLock, String> {
    std::fs::create_dir_all(dir).map_err(|err| format!("cannot create discovery directory: {err}"))?;
    let path = dir.join(format!(".{name}.spawn.lock"));
    loop {
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut file) => {
                let token = format!("{}:{}", std::process::id(), next_lock_nonce());
                let _ = file.write_all(token.as_bytes());
                return Ok(SpawnLock { path, token });
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                // A lock whose owner died is stale; remove only if its token
                // has not changed so we never delete a concurrent winner's lock.
                if let Ok(contents) = std::fs::read_to_string(&path) {
                    let trimmed = contents.trim();
                    if let Some(pid) = parse_lock_pid(trimmed) {
                        if pid != 0 && !process_alive(pid) {
                            let _ = remove_lock_if_matches(&path, trimmed);
                            continue;
                        }
                    }
                }
                if Instant::now() >= deadline {
                    return Err(format!("{name}: timed out waiting for another instance to start"));
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(err) => return Err(format!("cannot lock spawn for {name}: {err}")),
        }
    }
}

/// Whether *pid* names a live process (best effort; `EPERM` counts as alive).
pub fn process_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    platform_alive(pid)
}

#[cfg(unix)]
fn platform_alive(pid: u32) -> bool {
    // A pid outside `pid_t` (or 0) is not a process; `kill(-1, 0)` would answer
    // "permission" and falsely look alive.
    if pid == 0 || pid > i32::MAX as u32 {
        return false;
    }
    // SAFETY: kill(pid, 0) only checks for existence and permission.
    let result = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if result == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(windows)]
fn platform_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    // SAFETY: OpenProcess returns a handle or null; the handle is closed once.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle == 0 {
            // Access denied for another user's process still means it exists;
            // ERROR_ACCESS_DENIED is 5.
            return std::io::Error::last_os_error().raw_os_error() == Some(5);
        }
        let mut code: u32 = 0;
        let read = GetExitCodeProcess(handle, &mut code);
        CloseHandle(handle);
        read != 0 && code == STILL_ACTIVE as u32
    }
}

#[cfg(not(any(unix, windows)))]
fn platform_alive(_pid: u32) -> bool {
    true
}

/// Whether `GET {url}/health` answers 200 within [`HEALTH_TIMEOUT`].
fn health_answers(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("http://") else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or("");
    if authority.is_empty() {
        return false;
    }
    let Ok(addrs) = crate::http::resolve_authority(authority, HEALTH_TIMEOUT) else {
        return false;
    };
    let Some(addr) = addrs.into_iter().next() else {
        return false;
    };
    let mut stream = match TcpStream::connect_timeout(&addr, HEALTH_TIMEOUT) {
        Ok(stream) => stream,
        Err(_) => return false,
    };
    let _ = stream.set_read_timeout(Some(HEALTH_TIMEOUT));
    let _ = stream.set_write_timeout(Some(HEALTH_TIMEOUT));
    let request = format!(
        "GET /health HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
    );
    if stream.write_all(request.as_bytes()).is_err() {
        return false;
    }
    let mut response = Vec::new();
    let mut buffer = [0u8; 1024];
    loop {
        match stream.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                response.extend_from_slice(&buffer[..read]);
                if response.len() >= 64 * 1024 {
                    break;
                }
                if response.windows(4).any(|window| window == b"\r\n\r\n") {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    let head = String::from_utf8_lossy(&response);
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok());
    status == Some(200)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::thread;

    /// A loopback server answering `200` to `/health` until dropped.
    struct HealthServer {
        url: String,
        stop: Arc<AtomicBool>,
        handle: Option<thread::JoinHandle<()>>,
    }

    impl HealthServer {
        fn start() -> HealthServer {
            let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind");
            let addr = listener.local_addr().expect("local_addr");
            listener.set_nonblocking(true).expect("nonblocking");
            let stop = Arc::new(AtomicBool::new(false));
            let flag = Arc::clone(&stop);
            let handle = thread::spawn(move || {
                while !flag.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let mut scratch = [0u8; 512];
                            let _ = stream.read(&mut scratch);
                            let _ = stream.write_all(
                                b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                                  Content-Length: 2\r\nConnection: close\r\n\r\n{}",
                            );
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => break,
                    }
                }
            });
            HealthServer { url: format!("http://{addr}"), stop, handle: Some(handle) }
        }
    }

    impl Drop for HealthServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    fn record(url: &str, pid: u32) -> ServiceRecord {
        let mut record = ServiceRecord::new(url, pid, "0.1.0");
        record.engine_version = Some("0.17.1".to_string());
        record
    }

    #[test]
    fn a_record_round_trips_with_the_required_fields() {
        let dir = tempfile::tempdir().expect("tempdir");
        let record = record("http://127.0.0.1:12345", std::process::id());
        let path = write_record_in(dir.path(), "embroider", &record).expect("write");
        assert!(path.is_file());
        let raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).expect("read")).expect("json");
        assert_eq!(raw["url"], record.url);
        assert_eq!(raw["pid"], record.pid);
        assert_eq!(raw["version"], "0.1.0");
        assert_eq!(raw["engine_version"], "0.17.1");
        assert!(raw.get("ort_version").is_some(), "ort_version field present: {raw}");
        assert!(raw["started_at"].as_u64().unwrap_or(0) > 0);
        assert_eq!(read_record_in(dir.path(), "embroider"), Some(record));
    }

    #[test]
    fn a_dead_pid_record_is_stale_and_removed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let dead = record("http://127.0.0.1:1", u32::MAX);
        assert!(!process_alive(dead.pid));
        write_record_in(dir.path(), "embroider", &dead).expect("write");
        assert_eq!(find_running_in(dir.path(), "embroider"), None);
        assert!(!record_path_in(dir.path(), "embroider").exists(), "stale file was not removed");
    }

    #[test]
    fn a_live_pid_without_a_healthy_endpoint_is_not_running() {
        let dir = tempfile::tempdir().expect("tempdir");
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind");
        let addr = listener.local_addr().expect("addr");
        drop(listener);
        let record = record(&format!("http://{addr}"), std::process::id());
        write_record_in(dir.path(), "embroider", &record).expect("write");
        assert_eq!(find_running_in(dir.path(), "embroider"), None);
        assert!(record_path_in(dir.path(), "embroider").exists(), "live pid's file is left alone");
    }

    #[test]
    fn find_running_accepts_a_live_pid_and_healthy_endpoint() {
        let dir = tempfile::tempdir().expect("tempdir");
        let server = HealthServer::start();
        let record = record(&server.url, std::process::id());
        write_record_in(dir.path(), "embroider", &record).expect("write");
        assert_eq!(find_running_in(dir.path(), "embroider"), Some(record));
    }

    #[test]
    fn find_running_refuses_a_server_that_answers_non_200() {
        let dir = tempfile::tempdir().expect("tempdir");
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind");
        let addr = listener.local_addr().expect("addr");
        let handle = thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut scratch = [0u8; 512];
                let _ = stream.read(&mut scratch);
                let _ = stream.write_all(
                    b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
            }
        });
        let record = record(&format!("http://{addr}"), std::process::id());
        write_record_in(dir.path(), "embroider", &record).expect("write");
        assert_eq!(find_running_in(dir.path(), "embroider"), None);
        handle.join().expect("server thread");
    }

    #[test]
    fn a_guard_publishes_and_removes_only_its_own_record() {
        let dir = tempfile::tempdir().expect("tempdir");
        let own = record("http://127.0.0.1:1", 111);
        let other = record("http://127.0.0.1:2", 222);
        {
            let stranger = RecordGuard::in_dir(dir.path(), "embroider", 222);
            stranger.publish(&other).expect("publish other");
        }
        {
            let guard = RecordGuard::in_dir(dir.path(), "embroider", 111);
            assert!(guard.publish(&other).is_err(), "a guard refuses another pid");
            guard.publish(&own).expect("publish own");
            assert_eq!(read_record_in(dir.path(), "embroider"), Some(own.clone()));
        }
        assert!(!record_path_in(dir.path(), "embroider").exists(), "record removed on drop");

        // A later guard for another pid does not remove the current owner's file.
        let owner = RecordGuard::in_dir(dir.path(), "embroider", 111);
        owner.publish(&own).expect("publish own again");
        {
            let other_guard = RecordGuard::in_dir(dir.path(), "embroider", 222);
            other_guard.remove();
        }
        assert_eq!(read_record_in(dir.path(), "embroider"), Some(own));
    }

    #[test]
    fn connect_or_spawn_reuses_a_running_instance_without_spawning() {
        let dir = tempfile::tempdir().expect("tempdir");
        let server = HealthServer::start();
        let running = record(&server.url, std::process::id());
        write_record_in(dir.path(), "embroider", &running).expect("write");
        let mut spawned = false;
        let found = connect_or_spawn_in(dir.path(), "embroider", Duration::from_secs(1), || {
            spawned = true;
            Err("must not spawn".to_string())
        })
        .expect("reuses running");
        assert_eq!(found, running);
        assert!(!spawned);
    }

    #[test]
    fn connect_or_spawn_starts_one_when_nothing_runs() {
        let dir = tempfile::tempdir().expect("tempdir");
        let server = HealthServer::start();
        let url = server.url.clone();
        let started = connect_or_spawn_in(dir.path(), "embroider", Duration::from_secs(5), || {
            let record = record(&url, std::process::id());
            write_record_in(dir.path(), "embroider", &record).map(|_| ()).map_err(|err| err.to_string())
        })
        .expect("spawned one");
        assert_eq!(started.url, server.url);
        let dir = tempfile::tempdir().expect("tempdir");
        let err = connect_or_spawn_in(dir.path(), "embroider", Duration::from_millis(100), || Ok(()))
            .expect_err("nothing appeared");
        assert!(err.contains("no healthy instance"), "{err}");
    }

    #[test]
    fn concurrent_spawners_elect_one_spawner_and_waiter_reuses_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        // Hold the spawn lock as if another live process owns the start.
        let path = dir.path().join(".embroider.spawn.lock");
        std::fs::write(&path, std::process::id().to_string()).expect("write live lock");
        let start = Instant::now();
        let err = connect_or_spawn_in(dir.path(), "embroider", Duration::from_millis(150), || {
            panic!("must wait on the live spawn lock instead of spawning")
        })
        .expect_err("busy spawn lock times out");
        assert!(start.elapsed() >= Duration::from_millis(100), "{err}");
        assert!(err.contains("timed out"), "{err}");
        assert!(path.is_file(), "a live owner's lock stays");

        // A lock whose pid is dead is stale and recovered.
        std::fs::write(&path, u32::MAX.to_string()).expect("write dead lock");
        let server = HealthServer::start();
        let url = server.url.clone();
        let record = record(&url, std::process::id());
        let started = connect_or_spawn_in(dir.path(), "embroider", Duration::from_secs(5), || {
            write_record_in(dir.path(), "embroider", &record).map(|_| ()).map_err(|err| err.to_string())
        })
        .expect("stale lock recovered");
        assert_eq!(started.url, server.url);
        assert!(!path.exists(), "spawn lock is removed after use");
    }

    #[test]
    fn remove_lock_if_matches_preserves_other_owners_lock() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(".embroider.spawn.lock");
        std::fs::write(&path, "200:7").expect("write live lock");
        assert!(!remove_lock_if_matches(&path, "100:1"), "must not remove another owner's lock");
        assert_eq!(std::fs::read_to_string(&path).expect("lock preserved"), "200:7");
        assert!(remove_lock_if_matches(&path, "200:7"), "matching owner lock is removed");
        assert!(!path.exists());
        assert_eq!(parse_lock_pid("200:7"), Some(200));
        assert_eq!(parse_lock_pid("200"), Some(200));
        assert_eq!(parse_lock_pid("bad"), None);
    }

    #[test]
    fn writes_leave_no_temporary_files_and_readers_see_complete_records() {
        let dir = tempfile::tempdir().expect("tempdir");
        let a = record("http://127.0.0.1:1111", std::process::id());
        let b = record("http://127.0.0.1:2222", std::process::id());
        let writer_dir = dir.path().to_path_buf();
        let writer = thread::spawn(move || {
            for i in 0..50 {
                write_record_in(&writer_dir, "embroider", if i % 2 == 0 { &a } else { &b }).expect("write");
            }
        });
        for _ in 0..50 {
            if let Some(read) = read_record_in(dir.path(), "embroider") {
                assert!(
                    read.url == "http://127.0.0.1:1111" || read.url == "http://127.0.0.1:2222",
                    "{}",
                    read.url
                );
            }
        }
        writer.join().expect("writer thread");
        let leftovers: Vec<String> = std::fs::read_dir(dir.path())
            .expect("read dir")
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "temporary files left behind: {leftovers:?}");
    }
}
