//! Project transaction and per-picture locks in a gallery's root directory.
//! See DESIGN.md, "Locking".

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, Once};

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use super::write_atomic;

pub const LOCK_FILE: &str = ".lock";
const ITEM_LOCK_DIR: &str = ".locks";
static REKEYING: AtomicBool = AtomicBool::new(false);

pub fn is_rekeying() -> bool {
    REKEYING.load(Ordering::Acquire)
}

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

    pub fn is_same_holder(&self, other: &LockInfo) -> bool {
        self.host == other.host && self.pid == other.pid && self.acquired_at == other.acquired_at
    }
}

#[derive(Debug, thiserror::Error)]
pub enum LockError {
    #[error("project is locked by {} on {}", .0.user, .0.host)]
    Held(LockInfo),
    #[error("project transaction is in progress on {}", .0.host)]
    TransactionHeld(LockInfo),
    #[error("the project transaction lock can't be read: {0}")]
    TransactionUnreadable(String),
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
        Self::acquire_path(project_root.join(LOCK_FILE))
    }

    /// Locks one picture while its caption or description is being edited.
    /// The project transaction lock serializes creation with filesystem
    /// operations that need to check for open pictures.
    pub fn acquire_item(project_root: &Path, item_key: &str) -> Result<Self, LockError> {
        let transaction = Self::acquire(project_root).map_err(|error| match error {
            LockError::Held(info) => LockError::TransactionHeld(info),
            LockError::Unreadable(error) => LockError::TransactionUnreadable(error),
            other => other,
        })?;
        let directory = project_root.join(ITEM_LOCK_DIR);
        fs::create_dir_all(&directory)?;
        let lock = Self::acquire_path(item_lock_path(project_root, item_key));
        drop(transaction);
        lock
    }

    /// Tries to acquire an exclusive lock file at `path`.
    fn acquire_path(path: PathBuf) -> Result<Self, LockError> {
        match Self::try_create(&path) {
            Err(LockError::Io(e)) if e.kind() == io::ErrorKind::AlreadyExists => {
                match read_path(&path)? {
                    Some(holder) if holder.is_abandoned_by_us() => {
                        break_path(&path)?;
                        Self::try_create(&path)
                    }
                    Some(holder) => Err(LockError::Held(holder)),
                    // Released between our create attempt and the read: retry once.
                    None => Self::try_create(&path),
                }
            }
            other => other,
        }
    }

    /// Creates the lock file with exclusive-create semantics.
    fn try_create(path: &Path) -> Result<Self, LockError> {
        let info = LockInfo::for_this_process(Utc::now());
        let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
        file.write_all(&serde_json::to_vec_pretty(&info).expect("lock info serializes"))?;
        super::sync(&file)?;
        hold(path, &info);
        Ok(Self {
            path: path.to_path_buf(),
            info,
        })
    }

    pub fn info(&self) -> &LockInfo {
        &self.info
    }

    /// Updates this handle after a renamed picture's lock has been copied to
    /// its new key under the project transaction lock.
    pub fn retarget_item(&mut self, project_root: &Path, item_key: &str) {
        let next = item_lock_path(project_root, item_key);
        if next == self.path {
            return;
        }
        release(&self.path, &self.info);
        if let Ok(mut held) = HELD.lock() {
            held.retain(|(path, info)| *path != next || !info.is_same_holder(&self.info));
            for (path, info) in held.iter_mut() {
                if *path == self.path && info.is_same_holder(&self.info) {
                    *path = next.clone();
                    *info = self.info.clone();
                }
            }
        }
        self.path = next;
    }

    /// Refreshes `heartbeatAt`. Fails if someone else has taken the lock
    /// (e.g. after breaking it as stale), in which case we must stop editing.
    pub fn heartbeat(&mut self) -> Result<(), LockError> {
        match read_path(&self.path)? {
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
        if let Ok(mut held) = HELD.lock() {
            for (path, info) in held.iter_mut() {
                if *path == self.path && info.is_same_holder(&self.info) {
                    *info = next.clone();
                }
            }
        }
        self.info = next;
        Ok(())
    }
}

impl Drop for ProjectLock {
    fn drop(&mut self) {
        if let Ok(mut held) = HELD.lock() {
            held.retain(|(path, info)| *path != self.path || !info.is_same_holder(&self.info));
        }
        release(&self.path, &self.info);
    }
}

/// Removes the lock file at `path` if it's still the one `info` took.
fn release(path: &Path, info: &LockInfo) {
    if let Ok(Some(current)) = read_path(path)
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

fn unhold(path: &Path, info: &LockInfo) {
    if let Ok(mut held) = HELD.lock() {
        held.retain(|(held_path, held_info)| *held_path != path || !held_info.is_same_holder(info));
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
#[cfg(test)]
pub fn read(project_root: &Path) -> Result<Option<LockInfo>, LockError> {
    read_path(&project_root.join(LOCK_FILE))
}

/// Reads the current lock on one picture, if any.
pub fn read_item(project_root: &Path, item_key: &str) -> Result<Option<LockInfo>, LockError> {
    read_path(&item_lock_path(project_root, item_key))
}

/// Whether any picture locks exist other than those held for `except` keys.
/// Call while holding the project transaction lock to prevent new picture
/// locks from being created during a filesystem organization operation.
pub fn has_item_locks_except(project_root: &Path, except: &[String]) -> Result<bool, LockError> {
    let directory = project_root.join(ITEM_LOCK_DIR);
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    let except: std::collections::HashSet<_> = except
        .iter()
        .map(|key| item_lock_path(project_root, key))
        .collect();
    for entry in entries {
        let path = entry?.path();
        if !except.contains(&path) && path.extension().is_some_and(|ext| ext == "lock") {
            return Ok(true);
        }
    }
    Ok(false)
}

fn item_lock_path(project_root: &Path, item_key: &str) -> PathBuf {
    // Keep the lock filename stable across app versions and platforms. A
    // collision only serializes unrelated pictures; it cannot permit edits.
    let hash = item_key.bytes().fold(0xcbf29ce484222325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
    });
    project_root
        .join(ITEM_LOCK_DIR)
        .join(format!("{hash:016x}.lock"))
}

fn read_path(path: &Path) -> Result<Option<LockInfo>, LockError> {
    match fs::read(path) {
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
#[cfg(test)]
pub fn break_lock(project_root: &Path) -> io::Result<()> {
    break_path(&project_root.join(LOCK_FILE))
}

/// Removes a picture lock after explicit user confirmation.
#[cfg(test)]
pub fn break_item_lock(project_root: &Path, item_key: &str) -> io::Result<()> {
    break_path(&item_lock_path(project_root, item_key))
}

/// Removes a stale project transaction lock after confirming it still has the
/// owner shown to the user.
pub fn break_project_lock_if_holder(
    project_root: &Path,
    expected: Option<&LockInfo>,
) -> io::Result<()> {
    break_path_if_holder(&project_root.join(LOCK_FILE), expected)
}

/// Removes a stale picture lock after confirming it still has the owner shown
/// to the user. Callers should hold the project transaction lock.
pub fn break_item_lock_if_holder(
    project_root: &Path,
    item_key: &str,
    expected: Option<&LockInfo>,
) -> io::Result<()> {
    break_path_if_holder(&item_lock_path(project_root, item_key), expected)
}

fn break_path_if_holder(path: &Path, expected: Option<&LockInfo>) -> io::Result<()> {
    if let Some(expected) = expected {
        let current = read_path(path).map_err(|error| match error {
            LockError::Io(error) => error,
            LockError::Unreadable(error) => io::Error::new(io::ErrorKind::InvalidData, error),
            LockError::Held(_)
            | LockError::TransactionHeld(_)
            | LockError::TransactionUnreadable(_) => {
                unreachable!("reading a lock doesn't return ownership errors")
            }
        })?;
        if !current.is_some_and(|current| current.is_same_holder(expected)) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "the lock owner changed before the stale lock was broken",
            ));
        }
    }
    break_path(path)
}

/// Re-keys held picture leases after file renames, under the project
/// transaction lock. Temporary paths keep cycles (A → B and B → A) safe.
pub fn rekey_item_locks(
    project_root: &Path,
    renamed: &[(String, String)],
    held_locks: &[(String, LockInfo)],
) -> Result<(), LockError> {
    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
    let mut moves = Vec::new();
    for (old_key, new_key) in renamed {
        if old_key == new_key {
            continue;
        }
        let Some((_, expected)) = held_locks.iter().find(|(key, _)| key == old_key) else {
            continue;
        };
        let old_path = item_lock_path(project_root, old_key);
        let new_path = item_lock_path(project_root, new_key);
        if old_path == new_path {
            continue;
        }
        let current = read_path(&old_path)?;
        let Some(mut current) = current else {
            return Err(LockError::Io(io::Error::new(
                io::ErrorKind::NotFound,
                format!("picture lock for {old_key} was lost before its filename changed"),
            )));
        };
        if !current.is_same_holder(expected) {
            return Err(LockError::Io(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("picture lock for {old_key} changed before its filename changed"),
            )));
        }
        current.heartbeat_at = Utc::now();
        write_atomic(
            &old_path,
            &serde_json::to_vec_pretty(&current).expect("lock info serializes"),
        )?;
        let temporary = loop {
            let path = project_root.join(ITEM_LOCK_DIR).join(format!(
                ".rekey-{}-{}.tmp",
                std::process::id(),
                NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
            ));
            if !path.exists() {
                break path;
            }
        };
        moves.push((old_path, new_path, temporary, current));
    }
    if moves.is_empty() {
        return Ok(());
    }

    let source_paths: std::collections::HashSet<_> =
        moves.iter().map(|(old, _, _, _)| old.clone()).collect();
    for (_, destination, _, _) in &moves {
        if destination.exists() && !source_paths.contains(destination) {
            return Err(LockError::Io(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "the renamed picture's lock path is already occupied",
            )));
        }
    }

    REKEYING.store(true, Ordering::Release);
    let _reset = ResetRekeying;
    for (staged, (old, _, temporary, info)) in moves.iter().enumerate() {
        hold(temporary, info);
        if let Err(error) = fs::rename(old, temporary) {
            unhold(temporary, info);
            for (restore_old, _, restore_temp, restore_info) in moves[..staged].iter().rev() {
                let _ = fs::rename(restore_temp, restore_old);
                unhold(restore_temp, restore_info);
            }
            return Err(error.into());
        }
    }

    for (installed, (_, destination, temporary, info)) in moves.iter().enumerate() {
        hold(destination, info);
        if let Err(error) = fs::rename(temporary, destination) {
            unhold(destination, info);
            for (index, (old, new, temp, restore_info)) in moves.iter().enumerate().rev() {
                let current = if index < installed { new } else { temp };
                let _ = fs::rename(current, old);
                unhold(temp, restore_info);
                unhold(new, restore_info);
            }
            return Err(error.into());
        }
        unhold(temporary, info);
    }
    Ok(())
}

struct ResetRekeying;

impl Drop for ResetRekeying {
    fn drop(&mut self) {
        REKEYING.store(false, Ordering::Release);
    }
}

fn break_path(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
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
    fn different_pictures_can_be_locked_at_the_same_time() {
        let dir = tempfile::tempdir().unwrap();
        let first = ProjectLock::acquire_item(dir.path(), "Day 1/one.jpg").unwrap();
        let second = ProjectLock::acquire_item(dir.path(), "Day 1/two.jpg").unwrap();

        assert!(read_item(dir.path(), "Day 1/one.jpg").unwrap().is_some());
        assert!(read_item(dir.path(), "Day 1/two.jpg").unwrap().is_some());
        drop((first, second));
    }

    #[test]
    fn a_project_transaction_temporarily_blocks_new_picture_locks() {
        let dir = tempfile::tempdir().unwrap();
        let transaction = ProjectLock::acquire(dir.path()).unwrap();

        assert!(matches!(
            ProjectLock::acquire_item(dir.path(), "one.jpg"),
            Err(LockError::TransactionHeld(_))
        ));

        drop(transaction);
        assert!(ProjectLock::acquire_item(dir.path(), "one.jpg").is_ok());
    }

    #[test]
    fn the_same_picture_lock_is_exclusive() {
        let dir = tempfile::tempdir().unwrap();
        let first = ProjectLock::acquire_item(dir.path(), "one.jpg").unwrap();

        match ProjectLock::acquire_item(dir.path(), "one.jpg") {
            Err(LockError::Held(info)) => assert_eq!(&info, first.info()),
            other => panic!("expected Held, got {other:?}"),
        }
    }

    #[test]
    fn dropping_a_picture_lock_releases_it() {
        let dir = tempfile::tempdir().unwrap();
        let first = ProjectLock::acquire_item(dir.path(), "one.jpg").unwrap();
        drop(first);

        let second = ProjectLock::acquire_item(dir.path(), "one.jpg").unwrap();
        assert!(read_item(dir.path(), "one.jpg").unwrap().is_some());
        drop(second);
        assert!(read_item(dir.path(), "one.jpg").unwrap().is_none());
    }

    #[test]
    fn dropping_an_old_picture_lock_does_not_remove_a_new_owner() {
        let dir = tempfile::tempdir().unwrap();
        let first = ProjectLock::acquire_item(dir.path(), "one.jpg").unwrap();
        let first_info = first.info().clone();
        break_item_lock(dir.path(), "one.jpg").unwrap();
        let second = ProjectLock::acquire_item(dir.path(), "one.jpg").unwrap();
        let second_info = second.info().clone();

        drop(first);

        assert_ne!(first_info, second_info);
        assert_eq!(read_item(dir.path(), "one.jpg").unwrap(), Some(second_info));
    }

    #[test]
    fn stale_lock_confirmation_does_not_break_a_replacement_owner() {
        let dir = tempfile::tempdir().unwrap();
        let first = ProjectLock::acquire_item(dir.path(), "one.jpg").unwrap();
        let first_info = first.info().clone();
        break_item_lock(dir.path(), "one.jpg").unwrap();
        let second = ProjectLock::acquire_item(dir.path(), "one.jpg").unwrap();

        assert!(break_item_lock_if_holder(dir.path(), "one.jpg", Some(&first_info)).is_err());
        assert!(
            read_item(dir.path(), "one.jpg")
                .unwrap()
                .is_some_and(|info| info.is_same_holder(second.info()))
        );
    }

    #[test]
    fn a_picture_lock_follows_a_filename_change() {
        let dir = tempfile::tempdir().unwrap();
        let mut lock = ProjectLock::acquire_item(dir.path(), "old.jpg").unwrap();
        let info = lock.info().clone();

        rekey_item_locks(
            dir.path(),
            &[("old.jpg".into(), "new.jpg".into())],
            &[("old.jpg".into(), info.clone())],
        )
        .unwrap();
        lock.retarget_item(dir.path(), "new.jpg");
        lock.heartbeat().unwrap();

        assert!(read_item(dir.path(), "old.jpg").unwrap().is_none());
        assert!(read_item(dir.path(), "new.jpg").unwrap().is_some());
        drop(lock);
        assert!(read_item(dir.path(), "new.jpg").unwrap().is_none());
    }

    #[test]
    fn picture_locks_follow_swapped_filenames() {
        let dir = tempfile::tempdir().unwrap();
        let mut first = ProjectLock::acquire_item(dir.path(), "a.jpg").unwrap();
        let mut second = ProjectLock::acquire_item(dir.path(), "b.jpg").unwrap();
        let first_info = first.info().clone();
        let second_info = second.info().clone();
        let renamed = [
            ("a.jpg".into(), "b.jpg".into()),
            ("b.jpg".into(), "a.jpg".into()),
        ];
        let held = [
            ("a.jpg".into(), first_info.clone()),
            ("b.jpg".into(), second_info.clone()),
        ];

        rekey_item_locks(dir.path(), &renamed, &held).unwrap();
        first.retarget_item(dir.path(), "b.jpg");
        second.retarget_item(dir.path(), "a.jpg");

        assert!(
            read_item(dir.path(), "a.jpg")
                .unwrap()
                .is_some_and(|info| info.is_same_holder(&second_info))
        );
        assert!(
            read_item(dir.path(), "b.jpg")
                .unwrap()
                .is_some_and(|info| info.is_same_holder(&first_info))
        );
        drop((first, second));
        assert!(read_item(dir.path(), "a.jpg").unwrap().is_none());
        assert!(read_item(dir.path(), "b.jpg").unwrap().is_none());
    }

    #[test]
    fn picture_lock_heartbeat_still_updates_exit_cleanup() {
        let dir = tempfile::tempdir().unwrap();
        let mut lock = ProjectLock::acquire_item(dir.path(), "one.jpg").unwrap();
        lock.heartbeat().unwrap();
        std::mem::forget(lock);

        release_held_where(|path| path.starts_with(dir.path()));

        assert!(read_item(dir.path(), "one.jpg").unwrap().is_none());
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

    /// The process exiting (as AppKit ends the app) releases its lock.
    #[cfg(unix)]
    #[test]
    fn exiting_releases_the_lock() {
        if let Some(path) = std::env::var_os("PLAKKARD_LOCK_AND_EXIT") {
            let path = Path::new(&path);
            let _item_lock = ProjectLock::acquire_item(path, "exit.jpg").unwrap();
            let _project_lock = ProjectLock::acquire(path).unwrap();
            fs::write(path.join("child-ready"), b"locks acquired").unwrap();
            // Exercise the atexit handler without running Rust destructors.
            std::process::exit(0);
        }

        let dir = tempfile::tempdir().unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "project::lock::tests::exiting_releases_the_lock"])
            .args(["--nocapture"])
            .env("PLAKKARD_LOCK_AND_EXIT", dir.path())
            .status()
            .unwrap();
        assert!(status.success());
        assert_eq!(
            fs::read(dir.path().join("child-ready")).unwrap(),
            b"locks acquired"
        );
        assert!(read(dir.path()).unwrap().is_none());
        assert!(read_item(dir.path(), "exit.jpg").unwrap().is_none());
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
