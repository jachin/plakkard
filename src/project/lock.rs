//! Single-editor locking via a `.lock` file in the project root.
//! See DESIGN.md, "Locking".

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, Once};

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use super::write_atomic;

pub const LOCK_FILE: &str = ".lock";

/// How often the holder refreshes `heartbeatAt`.
pub const HEARTBEAT_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);

/// A lock whose heartbeat is older than this is considered stale.
pub fn stale_after() -> Duration {
    Duration::minutes(3)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LockInfo {
    pub user: String,
    pub host: String,
    pub pid: u32,
    pub acquired_at: DateTime<Utc>,
    pub heartbeat_at: DateTime<Utc>,
}

impl LockInfo {
    fn for_this_process(now: DateTime<Utc>) -> Self {
        Self {
            user: whoami::username().unwrap_or_else(|_| "unknown".into()),
            host: whoami::hostname().unwrap_or_else(|_| "unknown".into()),
            pid: std::process::id(),
            acquired_at: now,
            heartbeat_at: now,
        }
    }

    pub fn is_stale(&self, now: DateTime<Utc>) -> bool {
        now - self.heartbeat_at > stale_after()
    }

    /// True if this lock was left by a program of ours that no longer runs
    /// (it crashed or quit without cleaning up, e.g. Cmd+Q on macOS). Only
    /// decidable for locks taken on this machine by this user.
    fn is_abandoned_by_us(&self) -> bool {
        let me = Self::for_this_process(Utc::now());
        self.user == me.user && self.host == me.host && !process_running(self.pid)
    }

    fn is_same_holder(&self, other: &LockInfo) -> bool {
        self.host == other.host && self.pid == other.pid && self.acquired_at == other.acquired_at
    }
}

#[derive(Debug, thiserror::Error)]
pub enum LockError {
    #[error("project is locked by {} on {}", .0.user, .0.host)]
    Held(LockInfo),
    #[error("the lock file exists but can't be read: {0}")]
    Unreadable(String),
    #[error("lock file I/O failed: {0}")]
    Io(#[from] io::Error),
}

/// A held lock. Dropping it releases the lock (if it is still ours), and so
/// does the process exiting without dropping it (see [`HELD`]).
#[derive(Debug)]
pub struct ProjectLock {
    path: PathBuf,
    info: LockInfo,
}

impl ProjectLock {
    /// Tries to take the lock for `project_root`.
    pub fn acquire(project_root: &Path) -> Result<Self, LockError> {
        match Self::try_create(project_root) {
            Err(LockError::Io(e)) if e.kind() == io::ErrorKind::AlreadyExists => {
                match read(project_root)? {
                    Some(holder) if holder.is_abandoned_by_us() => {
                        break_lock(project_root)?;
                        Self::try_create(project_root)
                    }
                    Some(holder) => Err(LockError::Held(holder)),
                    // Released between our create attempt and the read: retry once.
                    None => Self::try_create(project_root),
                }
            }
            other => other,
        }
    }

    /// Creates the lock file with exclusive-create semantics.
    fn try_create(project_root: &Path) -> Result<Self, LockError> {
        let path = project_root.join(LOCK_FILE);
        let info = LockInfo::for_this_process(Utc::now());
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        file.write_all(&serde_json::to_vec_pretty(&info).expect("lock info serializes"))?;
        super::sync(&file)?;
        hold(&path, &info);
        Ok(Self { path, info })
    }

    #[cfg(test)]
    pub fn info(&self) -> &LockInfo {
        &self.info
    }

    /// Refreshes `heartbeatAt`. Fails if someone else has taken the lock
    /// (e.g. after breaking it as stale), in which case we must stop editing.
    pub fn heartbeat(&mut self) -> Result<(), LockError> {
        let root = self.path.parent().expect("lock file has a parent");
        match read(root)? {
            Some(current) if current.is_same_holder(&self.info) => {}
            Some(other) => return Err(LockError::Held(other)),
            None => {
                return Err(LockError::Io(io::Error::new(
                    io::ErrorKind::NotFound,
                    "lock file was removed",
                )));
            }
        }
        let mut next = self.info.clone();
        next.heartbeat_at = Utc::now();
        write_atomic(
            &self.path,
            &serde_json::to_vec_pretty(&next).expect("lock info serializes"),
        )?;
        self.info = next;
        Ok(())
    }
}

impl Drop for ProjectLock {
    fn drop(&mut self) {
        if let Ok(mut held) = HELD.lock() {
            held.retain(|(path, _)| *path != self.path);
        }
        release(&self.path, &self.info);
    }
}

/// Removes the lock file at `path` if it's still the one `info` took.
fn release(path: &Path, info: &LockInfo) {
    let Some(root) = path.parent() else {
        return;
    };
    if let Ok(Some(current)) = read(root)
        && current.is_same_holder(info)
    {
        let _ = fs::remove_file(path);
    }
}

/// The locks this process holds, released when it exits without dropping
/// them. On macOS that's how the app ends when it's quit from the Dock, at
/// logout or shutdown, or by ⌘Q while a sheet is up: AppKit calls `exit`,
/// which runs `atexit` handlers but no Rust destructors. Without this, the
/// lock stays until it goes stale, and other computers can only break it.
/// (Windows ends a process without `atexit` handlers; there the window is
/// closed properly instead, see src/app/session.rs.)
static HELD: Mutex<Vec<(PathBuf, LockInfo)>> = Mutex::new(Vec::new());

fn hold(path: &Path, info: &LockInfo) {
    static AT_EXIT: Once = Once::new();
    AT_EXIT.call_once(|| {
        unsafe extern "C" {
            fn atexit(callback: extern "C" fn()) -> std::ffi::c_int;
        }
        // SAFETY: registers a function that lives as long as the program.
        unsafe { atexit(release_held) };
    });
    if let Ok(mut held) = HELD.lock() {
        held.push((path.to_path_buf(), info.clone()));
    }
}

/// Releases every lock still held. Run at exit; never panics or blocks.
extern "C" fn release_held() {
    release_held_where(|_| true);
}

fn release_held_where(which: impl Fn(&Path) -> bool) {
    let held = match HELD.try_lock() {
        Ok(mut held) => {
            let (go, stay) = std::mem::take(&mut *held)
                .into_iter()
                .partition(|(path, _)| which(path));
            *held = stay;
            go
        }
        Err(_) => return,
    };
    for (path, info) in held {
        release(&path, &info);
    }
}

/// Reads the current lock, if any.
pub fn read(project_root: &Path) -> Result<Option<LockInfo>, LockError> {
    match fs::read(project_root.join(LOCK_FILE)) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|e| LockError::Unreadable(e.to_string())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn process_running(pid: u32) -> bool {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
    let pid = Pid::from_u32(pid);
    // If we can't look, assume it's running: keeping a lock is the safe mistake.
    let Ok(mut system) = System::new() else {
        return true;
    };
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        true,
        ProcessRefreshKind::nothing(),
    );
    system.process(pid).is_some()
}

/// Removes someone else's lock. Callers must confirm with the user first,
/// and should only offer this for stale or unreadable locks.
pub fn break_lock(project_root: &Path) -> io::Result<()> {
    match fs::remove_file(project_root.join(LOCK_FILE)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_acquire_sees_the_holder() {
        let dir = tempfile::tempdir().unwrap();
        let first = ProjectLock::acquire(dir.path()).unwrap();

        match ProjectLock::acquire(dir.path()) {
            Err(LockError::Held(info)) => assert_eq!(&info, first.info()),
            other => panic!("expected Held, got {other:?}"),
        }
    }

    #[test]
    fn reclaims_our_own_abandoned_lock() {
        let dir = tempfile::tempdir().unwrap();
        // As if this user's app on this machine was killed while holding the lock.
        let mut dead = LockInfo::for_this_process(Utc::now());
        dead.pid = dead_pid();
        fs::write(
            dir.path().join(LOCK_FILE),
            serde_json::to_vec(&dead).unwrap(),
        )
        .unwrap();

        let lock = ProjectLock::acquire(dir.path()).unwrap();
        assert_eq!(lock.info().pid, std::process::id());
    }

    #[test]
    fn keeps_locks_of_running_programs_and_other_machines() {
        let dir = tempfile::tempdir().unwrap();
        // Another program of ours that is still running (this test process).
        let mut running = LockInfo::for_this_process(Utc::now());
        running.acquired_at -= Duration::seconds(5);
        fs::write(
            dir.path().join(LOCK_FILE),
            serde_json::to_vec(&running).unwrap(),
        )
        .unwrap();
        assert!(matches!(
            ProjectLock::acquire(dir.path()),
            Err(LockError::Held(_))
        ));

        // A dead pid, but on another machine: we can't tell, so it stays held.
        let mut elsewhere = LockInfo::for_this_process(Utc::now());
        elsewhere.pid = dead_pid();
        elsewhere.host = "someone-elses-laptop".into();
        fs::write(
            dir.path().join(LOCK_FILE),
            serde_json::to_vec(&elsewhere).unwrap(),
        )
        .unwrap();
        assert!(matches!(
            ProjectLock::acquire(dir.path()),
            Err(LockError::Held(_))
        ));
    }

    /// A pid that isn't running: a child we started and waited for.
    fn dead_pid() -> u32 {
        let mut child = std::process::Command::new(if cfg!(windows) { "cmd" } else { "true" })
            .args(if cfg!(windows) {
                &["/C", "exit"][..]
            } else {
                &[][..]
            })
            .spawn()
            .unwrap();
        let pid = child.id();
        child.wait().unwrap();
        pid
    }

    #[test]
    fn drop_releases_the_lock() {
        let dir = tempfile::tempdir().unwrap();
        drop(ProjectLock::acquire(dir.path()).unwrap());
        assert!(read(dir.path()).unwrap().is_none());
        ProjectLock::acquire(dir.path()).unwrap();
    }

    #[test]
    fn locks_not_dropped_are_released_at_exit() {
        let dir = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let lock = ProjectLock::acquire(dir.path()).unwrap();
        let kept = ProjectLock::acquire(other.path()).unwrap();
        drop(kept);
        // As if the process ended without running destructors.
        std::mem::forget(lock);
        release_held_where(|p| p.starts_with(dir.path()));
        assert!(read(dir.path()).unwrap().is_none());
        // Only ours: one taken over by someone else is left alone.
        let mut again = ProjectLock::acquire(dir.path()).unwrap();
        again.info.pid += 1;
        let stolen = again.info.clone();
        write_atomic(
            &dir.path().join(LOCK_FILE),
            &serde_json::to_vec(&stolen).unwrap(),
        )
        .unwrap();
        std::mem::forget(again);
        release_held_where(|p| p.starts_with(dir.path()));
        assert_eq!(read(dir.path()).unwrap(), Some(stolen));
    }

    /// Run by `exiting_releases_the_lock`, in a process of its own.
    #[test]
    #[ignore]
    fn take_the_lock_and_exit() {
        if let Some(dir) = std::env::var_os("PLAKKARD_LOCK_AND_EXIT") {
            std::mem::forget(ProjectLock::acquire(Path::new(&dir)).unwrap());
            std::process::exit(0);
        }
    }

    /// The process exiting (as AppKit ends the app) releases its lock.
    #[cfg(unix)]
    #[test]
    fn exiting_releases_the_lock() {
        let dir = tempfile::tempdir().unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "project::lock::tests::take_the_lock_and_exit"])
            .args(["--ignored", "--quiet"])
            .env("PLAKKARD_LOCK_AND_EXIT", dir.path())
            .status()
            .unwrap();
        assert!(status.success());
        assert!(read(dir.path()).unwrap().is_none());
    }

    #[test]
    fn heartbeat_advances_and_detects_takeover() {
        let dir = tempfile::tempdir().unwrap();
        let mut lock = ProjectLock::acquire(dir.path()).unwrap();
        let before = lock.info().heartbeat_at;
        lock.heartbeat().unwrap();
        assert!(read(dir.path()).unwrap().unwrap().heartbeat_at >= before);

        // Someone breaks the lock and takes it.
        break_lock(dir.path()).unwrap();
        let other = ProjectLock::acquire(dir.path()).unwrap();
        assert!(matches!(lock.heartbeat(), Err(LockError::Held(_))));

        // Dropping our stale handle must not remove their lock.
        drop(lock);
        assert_eq!(read(dir.path()).unwrap().as_ref(), Some(other.info()));
    }

    #[test]
    fn staleness_uses_heartbeat_age() {
        let now = Utc::now();
        let mut info = LockInfo::for_this_process(now);
        assert!(!info.is_stale(now));
        info.heartbeat_at = now - Duration::minutes(10);
        assert!(info.is_stale(now));
    }
}
