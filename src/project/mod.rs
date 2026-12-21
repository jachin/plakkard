//! A gallery project: a directory on disk (usually on a shared drive) holding
//! media files in real folders plus a `gallery.json`. See DESIGN.md.

pub mod gallery;
pub mod lock;
pub mod naming;

use std::collections::HashSet;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

pub use gallery::{GALLERY_FILE, GalleryFile, Item, join_key};

/// File extensions (lower-case) that count as gallery items. After import,
/// every photo is a JPEG and every video an MP4.
const MEDIA_EXTENSIONS: &[&str] = &["jpg", "jpeg", "mp4"];

/// Hidden folder in a project where removed pictures go. Reconcile skips
/// names starting with a dot, so they stay out of the gallery.
pub const REMOVED_DIR: &str = ".removed";

#[derive(Debug, thiserror::Error)]
pub enum ProjectError {
    #[error("{0} is not a gallery project (no {GALLERY_FILE})")]
    NotAProject(PathBuf),
    #[error("{0} already exists and is not empty")]
    AlreadyExists(PathBuf),
    #[error("gallery.json has format version {0}, newer than this app supports")]
    UnsupportedVersion(u32),
    #[error("gallery.json is invalid: {0}")]
    Json(#[from] serde_json::Error),
    #[error("{0}")]
    Io(#[from] io::Error),
}

#[derive(Debug, Default, PartialEq)]
pub struct ReconcileReport {
    /// Whether reconciliation changed the persisted gallery contents.
    pub changed: bool,
    /// Media files found on disk that had no entry (added with blank text).
    pub added_items: Vec<String>,
    /// Folders found on disk that had no entry.
    pub added_folders: Vec<String>,
    /// Entries in gallery.json whose file is gone.
    pub missing_items: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct Project {
    pub root: PathBuf,
    pub gallery: GalleryFile,
    /// Item keys whose files are missing on disk (from the last reconcile).
    pub missing: Vec<String>,
}

impl Project {
    /// An owned copy for filesystem work that must outlive the UI update.
    pub fn snapshot(&self) -> Self {
        self.clone()
    }
    /// Creates a new project directory at `root` (which must not exist, or be
    /// an empty directory) and writes an initial gallery.json.
    pub fn create(root: &Path, title: &str) -> Result<Self, ProjectError> {
        if root.exists() && fs::read_dir(root)?.next().is_some() {
            return Err(ProjectError::AlreadyExists(root.to_path_buf()));
        }
        fs::create_dir_all(root)?;
        let project = Self {
            root: root.to_path_buf(),
            gallery: GalleryFile::new(title),
            missing: Vec::new(),
        };
        project.save()?;
        Ok(project)
    }

    /// Opens an existing project and reconciles it with what is on disk.
    pub fn open(root: &Path) -> Result<(Self, ReconcileReport), ProjectError> {
        let gallery = Self::load_gallery(root)?;
        let mut project = Self {
            root: root.to_path_buf(),
            gallery,
            missing: Vec::new(),
        };
        let report = project.reconcile()?;
        Ok((project, report))
    }

    /// Reads the persisted gallery without reconciling it against media files.
    pub fn load_gallery(root: &Path) -> Result<GalleryFile, ProjectError> {
        let path = root.join(GALLERY_FILE);
        let bytes = match fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Err(ProjectError::NotAProject(root.to_path_buf()));
            }
            Err(e) => return Err(e.into()),
        };
        let gallery: GalleryFile = serde_json::from_slice(&bytes)?;
        if gallery.format_version > gallery::FORMAT_VERSION {
            return Err(ProjectError::UnsupportedVersion(gallery.format_version));
        }
        Ok(gallery)
    }

    /// Writes gallery.json atomically.
    pub fn save(&self) -> Result<(), ProjectError> {
        let mut json = serde_json::to_vec_pretty(&self.gallery)?;
        json.push(b'\n');
        write_atomic(&self.root.join(GALLERY_FILE), &json)?;
        Ok(())
    }

    /// Brings gallery.json in line with the folders and files on disk.
    ///
    /// Matches by path only for now; matching moved files by content hash is
    /// still to do (DESIGN.md, "Reconciling with the filesystem").
    pub fn reconcile(&mut self) -> io::Result<ReconcileReport> {
        let before = self.gallery.clone();
        let mut report = ReconcileReport::default();
        let mut seen_folders = Vec::new();
        let mut seen_items = Vec::new();
        self.reconcile_folder("", &mut report, &mut seen_folders, &mut seen_items)?;

        self.gallery.folders.retain(|k, _| seen_folders.contains(k));
        report.missing_items = self
            .gallery
            .items
            .keys()
            .filter(|k| !seen_items.contains(*k))
            .cloned()
            .collect();
        self.missing = report.missing_items.clone();
        report.changed = self.gallery != before;
        Ok(report)
    }

    fn reconcile_folder(
        &mut self,
        key: &str,
        report: &mut ReconcileReport,
        seen_folders: &mut Vec<String>,
        seen_items: &mut Vec<String>,
    ) -> io::Result<()> {
        seen_folders.push(key.to_string());
        let mut dirs = Vec::new();
        let mut files = Vec::new();
        for entry in fs::read_dir(self.path_of(key))? {
            let entry = entry?;
            let Ok(name) = entry.file_name().into_string() else {
                continue; // Non-UTF-8 names can't be keys; ignore them.
            };
            if name.starts_with('.') {
                continue;
            }
            let file_type = entry.file_type()?;
            if file_type.is_dir() {
                dirs.push(name);
            } else if file_type.is_file() && is_media(&name) {
                files.push(name);
            }
        }

        let present: Vec<&String> = dirs.iter().chain(files.iter()).collect();
        let folder = self.gallery.folders.entry(key.to_string()).or_default();
        folder.order.retain(|n| present.contains(&n));
        let mut new: Vec<String> = present
            .into_iter()
            .filter(|n| !folder.order.contains(n))
            .cloned()
            .collect();
        new.sort_by_key(|n| n.to_lowercase());
        folder.order.extend(new);

        for name in files {
            let item_key = join_key(key, &name);
            if !self.gallery.items.contains_key(&item_key) {
                self.gallery.items.insert(item_key.clone(), Item::default());
                report.added_items.push(item_key.clone());
            }
            seen_items.push(item_key);
        }
        for name in dirs {
            let child = join_key(key, &name);
            if !self.gallery.folders.contains_key(&child) {
                report.added_folders.push(child.clone());
            }
            self.reconcile_folder(&child, report, seen_folders, seen_items)?;
        }
        Ok(())
    }

    /// Absolute path of a project-relative key.
    pub fn path_of(&self, key: &str) -> PathBuf {
        key.split('/')
            .filter(|s| !s.is_empty())
            .fold(self.root.clone(), |p, s| p.join(s))
    }

    pub fn is_folder(&self, key: &str) -> bool {
        self.gallery.folders.contains_key(key)
    }

    /// Ordered child names of a folder.
    pub fn children(&self, folder: &str) -> &[String] {
        self.gallery
            .folders
            .get(folder)
            .map(|f| f.order.as_slice())
            .unwrap_or(&[])
    }

    /// Moves the children of `folder` named in `names` one place earlier
    /// (`earlier`) or later, together: each one swaps with its neighbour
    /// unless that one moves too. A run that reaches the end stays there,
    /// and the others close up behind it. Returns false if nothing moved.
    pub fn move_children(&mut self, folder: &str, names: &[String], earlier: bool) -> bool {
        let Some(f) = self.gallery.folders.get_mut(folder) else {
            return false;
        };
        let order = &mut f.order;
        let mut moving: Vec<bool> = order.iter().map(|n| names.contains(n)).collect();
        let mut moved = false;
        let mut swap = |i: usize, j: usize, moving: &mut Vec<bool>| {
            order.swap(i, j);
            moving.swap(i, j);
            moved = true;
        };
        if earlier {
            for i in 1..moving.len() {
                if moving[i] && !moving[i - 1] {
                    swap(i - 1, i, &mut moving);
                }
            }
        } else {
            for i in (1..moving.len()).rev() {
                if moving[i - 1] && !moving[i] {
                    swap(i - 1, i, &mut moving);
                }
            }
        }
        moved
    }

    /// Takes pictures and folders out of the gallery: pictures with their
    /// captions and descriptions, folders with everything in them. Their
    /// files move into [`REMOVED_DIR`] under the same relative path (" 2",
    /// " 3"… added if something of that name was removed before), so they
    /// are out of the gallery but can still be got back by hand. The root
    /// can't be removed. Stops at the first file that can't be moved;
    /// everything before it is already removed.
    pub fn remove_items(&mut self, keys: &[String]) -> io::Result<()> {
        for key in keys {
            let is_folder = !key.is_empty() && self.is_folder(key);
            if !is_folder && !self.gallery.items.contains_key(key) {
                continue;
            }
            let from = self.path_of(key);
            if from.exists() {
                let to = key
                    .split('/')
                    .fold(self.root.join(REMOVED_DIR), |p, s| p.join(s));
                let to = if is_folder {
                    unused_dir_path(&to)
                } else {
                    unused_path(&to)
                };
                if let Some(dir) = to.parent() {
                    fs::create_dir_all(dir)?;
                }
                hide(&self.root.join(REMOVED_DIR));
                fs::rename(&from, &to)?;
            }
            if is_folder {
                self.gallery.items.retain(|k, _| !is_within(k, key));
                self.gallery.folders.retain(|k, _| !is_within(k, key));
                self.missing.retain(|k| !is_within(k, key));
            } else {
                self.gallery.items.remove(key);
                self.missing.retain(|k| k != key);
            }
            let (folder, name) = key.rsplit_once('/').unwrap_or(("", key));
            if let Some(f) = self.gallery.folders.get_mut(folder) {
                f.order.retain(|n| n != name);
            }
        }
        Ok(())
    }

    /// Moves pictures and folders into the folder `to`. Pictures keep their
    /// captions, descriptions and Immich links; a folder takes everything in
    /// it along. They go at the end of `to`'s order; a name already taken
    /// there gets " 2", " 3"…. Skipped: keys that are neither, ones already
    /// in `to`, and folders that `to` is inside of (a folder can't go into
    /// itself). Each move is recorded in `moved` as (old key, new key); keys
    /// inside a moved folder change with it. Stops at the first one that
    /// can't be moved; everything before it has moved.
    pub fn move_items(
        &mut self,
        keys: &[String],
        to: &str,
        moved: &mut Vec<(String, String)>,
    ) -> io::Result<()> {
        if !self.is_folder(to) {
            return Err(io::Error::new(io::ErrorKind::NotFound, "no such folder"));
        }
        for key in keys {
            let (folder, name) = key.rsplit_once('/').unwrap_or(("", key));
            let is_folder = self.is_folder(key) && !key.is_empty();
            if folder == to
                || !(is_folder || self.gallery.items.contains_key(key))
                || (is_folder && is_within(to, key))
            {
                continue;
            }
            let target = if is_folder {
                unused_dir_path(&self.path_of(to).join(name))
            } else {
                unused_path(&self.path_of(to).join(name))
            };
            let new_name = target
                .file_name()
                .and_then(|n| n.to_str())
                .expect("made from a UTF-8 name")
                .to_string();
            let from = self.path_of(key);
            if from.exists() {
                fs::rename(&from, &target)?;
            }
            let new_key = join_key(to, &new_name);
            let rekey = |k: &str| -> Option<String> {
                if k == key {
                    Some(new_key.clone())
                } else {
                    k.strip_prefix(key.as_str())
                        .filter(|rest| is_folder && rest.starts_with('/'))
                        .map(|rest| format!("{new_key}{rest}"))
                }
            };
            self.gallery.items = std::mem::take(&mut self.gallery.items)
                .into_iter()
                .map(|(k, v)| (rekey(&k).unwrap_or(k), v))
                .collect();
            self.gallery.folders = std::mem::take(&mut self.gallery.folders)
                .into_iter()
                .map(|(k, v)| (rekey(&k).unwrap_or(k), v))
                .collect();
            for missing in &mut self.missing {
                if let Some(k) = rekey(missing) {
                    *missing = k;
                }
            }
            if let Some(f) = self.gallery.folders.get_mut(folder) {
                f.order.retain(|n| n != name);
            }
            let order = &mut self
                .gallery
                .folders
                .get_mut(to)
                .expect("checked above")
                .order;
            order.push(new_name);
            moved.push((key.clone(), new_key));
        }
        Ok(())
    }

    /// Renames the pictures' files to match their captions (see [`naming`]),
    /// in every folder. `keep` is left as it is (the picture whose caption
    /// is being typed). Each rename is recorded in `renamed` as (old key,
    /// new key), in the order they happened; a picture may be renamed twice
    /// when two swap names. Stops at the first file that can't be renamed;
    /// the gallery matches the files at every step.
    pub fn name_by_captions(
        &mut self,
        keep: Option<&str>,
        renamed: &mut Vec<(String, String)>,
    ) -> io::Result<()> {
        let folders: Vec<String> = self.gallery.folders.keys().cloned().collect();
        for folder in folders {
            let dir = self.path_of(&folder);
            let mut pictures = Vec::new();
            let mut fixed = HashSet::new();
            for name in self.children(&folder) {
                let key = join_key(&folder, name);
                match self.gallery.items.get(&key) {
                    Some(item)
                        if keep != Some(key.as_str())
                            && !self.missing.contains(&key)
                            && dir.join(name).is_file() =>
                    {
                        pictures.push((name.as_str(), item));
                    }
                    _ => {
                        fixed.insert(name.to_lowercase());
                    }
                }
            }
            // Other files on disk keep their names too.
            if let Ok(entries) = fs::read_dir(&dir) {
                for entry in entries.flatten() {
                    if let Ok(name) = entry.file_name().into_string()
                        && !pictures.iter().any(|(n, _)| *n == name)
                    {
                        fixed.insert(name.to_lowercase());
                    }
                }
            }
            let mut pending = naming::plan(&pictures, &fixed);
            while !pending.is_empty() {
                let before = pending.len();
                let mut i = 0;
                while i < pending.len() {
                    let (old, new) = &pending[i];
                    let same_file = old.eq_ignore_ascii_case(new);
                    if !same_file && dir.join(new).exists() {
                        i += 1; // Still taken by a picture that's yet to move.
                        continue;
                    }
                    self.rename_item(&folder, old, new, renamed)?;
                    pending.remove(i);
                }
                if pending.len() == before {
                    // Pictures swapping names: move one aside first.
                    let (old, new) = &pending[0];
                    let aside = unused_path(&dir.join(format!("renaming-{new}")));
                    let aside = aside
                        .file_name()
                        .and_then(|n| n.to_str())
                        .expect("made from a UTF-8 name")
                        .to_string();
                    let old = old.clone();
                    self.rename_item(&folder, &old, &aside, renamed)?;
                    pending[0].0 = aside;
                }
            }
        }
        Ok(())
    }

    /// Renames one picture's file in `folder`, keeping its place, caption
    /// and the rest.
    fn rename_item(
        &mut self,
        folder: &str,
        old: &str,
        new: &str,
        renamed: &mut Vec<(String, String)>,
    ) -> io::Result<()> {
        let dir = self.path_of(folder);
        fs::rename(dir.join(old), dir.join(new))?;
        let (old_key, new_key) = (join_key(folder, old), join_key(folder, new));
        if let Some(item) = self.gallery.items.remove(&old_key) {
            self.gallery.items.insert(new_key.clone(), item);
        }
        if let Some(f) = self.gallery.folders.get_mut(folder)
            && let Some(n) = f.order.iter_mut().find(|n| *n == old)
        {
            *n = new.to_string();
        }
        renamed.push((old_key, new_key));
        Ok(())
    }

    /// Registers a file that is already on disk in `folder`, appending it to
    /// the folder's order. Returns its key.
    pub fn add_item(&mut self, folder: &str, file_name: &str, item: Item) -> String {
        let key = join_key(folder, file_name);
        self.gallery.items.insert(key.clone(), item);
        let order = &mut self
            .gallery
            .folders
            .entry(folder.to_string())
            .or_default()
            .order;
        if !order.iter().any(|n| n == file_name) {
            order.push(file_name.to_string());
        }
        key
    }

    /// Why `name` can't be the new name of the folder `key`, if it can't,
    /// in words for the user. Names are compared ignoring case, as macOS and
    /// Windows do; only the folder itself may differ in case alone.
    pub fn folder_name_problem(&self, key: &str, name: &str) -> Option<String> {
        let name = name.trim();
        if name.is_empty() {
            return Some("Type a name for the folder.".into());
        }
        if name.starts_with('.') {
            return Some("A name can't start with a dot: the folder would be hidden.".into());
        }
        // `/` and `\` would make it a path; the rest aren't allowed on Windows.
        const NOT_ALLOWED: &[char] = &['/', '\\', ':', '*', '?', '"', '<', '>', '|'];
        if let Some(c) = name
            .chars()
            .find(|c| NOT_ALLOWED.contains(c) || c.is_control())
        {
            return Some(format!(
                "A name can't contain “{}”. These can't be used: / \\ : * ? \" < > |",
                c.escape_default()
            ));
        }
        let (parent, current) = key.rsplit_once('/').unwrap_or(("", key));
        let lower = name.to_lowercase();
        if lower == current.to_lowercase() {
            return None;
        }
        let on_disk = fs::read_dir(self.path_of(parent))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok());
        let taken = self
            .children(parent)
            .iter()
            .cloned()
            .chain(on_disk)
            .find(|n| n.to_lowercase() == lower)?;
        let place = match parent {
            "" => "the gallery".to_string(),
            p => format!("“{}”", p.rsplit('/').next().unwrap_or(p)),
        };
        let taken_key = join_key(parent, &taken);
        let what = if self.is_folder(&taken_key) {
            "a folder"
        } else if self.gallery.items.contains_key(&taken_key) {
            "a picture"
        } else {
            "a file"
        };
        Some(format!(
            "There's already {what} called “{taken}” in {place}. Two things in one folder \
             can't have the same name (capitals don't count)."
        ))
    }

    /// Renames the folder `key` to `name`, on disk and in the gallery:
    /// everything in it keeps its captions and order, and the folder keeps
    /// its place. Returns its new key. Fails, changing nothing, if
    /// [`Self::folder_name_problem`] finds a problem.
    pub fn rename_folder(&mut self, key: &str, name: &str) -> Result<String, ProjectError> {
        if key.is_empty() || !self.is_folder(key) {
            return Err(io::Error::new(io::ErrorKind::NotFound, "no such folder").into());
        }
        if let Some(problem) = self.folder_name_problem(key, name) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, problem).into());
        }
        let name = name.trim();
        let (parent, current) = key.rsplit_once('/').unwrap_or(("", key));
        if name == current {
            return Ok(key.to_string());
        }
        let new_key = join_key(parent, name);
        fs::rename(self.path_of(key), self.path_of(&new_key))?;
        let rekey = |k: &str| -> Option<String> {
            is_within(k, key).then(|| format!("{new_key}{}", &k[key.len()..]))
        };
        self.gallery.items = std::mem::take(&mut self.gallery.items)
            .into_iter()
            .map(|(k, v)| (rekey(&k).unwrap_or(k), v))
            .collect();
        self.gallery.folders = std::mem::take(&mut self.gallery.folders)
            .into_iter()
            .map(|(k, v)| (rekey(&k).unwrap_or(k), v))
            .collect();
        for missing in &mut self.missing {
            if let Some(k) = rekey(missing) {
                *missing = k;
            }
        }
        if let Some(f) = self.gallery.folders.get_mut(parent)
            && let Some(n) = f.order.iter_mut().find(|n| *n == current)
        {
            *n = name.to_string();
        }
        Ok(new_key)
    }

    /// Creates a sub-folder on disk and appends it to the parent's order.
    pub fn create_folder(&mut self, parent: &str, name: &str) -> Result<String, ProjectError> {
        let name = name.trim();
        if name.is_empty() || name.starts_with('.') || name.contains(['/', '\\']) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid folder name").into());
        }
        let key = join_key(parent, name);
        fs::create_dir(self.path_of(&key))?;
        self.gallery.folders.insert(key.clone(), Default::default());
        self.gallery
            .folders
            .entry(parent.to_string())
            .or_default()
            .order
            .push(name.to_string());
        Ok(key)
    }
}

/// `path`, or if that exists, the first free "name 2.ext", "name 3.ext"….
fn unused_path(path: &Path) -> PathBuf {
    if !path.exists() {
        return path.to_path_buf();
    }
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("file");
    let ext = path.extension().and_then(|e| e.to_str());
    (2..)
        .map(|n| {
            let name = match ext {
                Some(ext) => format!("{stem} {n}.{ext}"),
                None => format!("{stem} {n}"),
            };
            path.with_file_name(name)
        })
        .find(|p| !p.exists())
        .expect("some number is free")
}

/// A folder `path`, or if that exists, the first free "name 2", "name 3"….
/// (Unlike [`unused_path`], a dot in a folder name isn't an extension.)
fn unused_dir_path(path: &Path) -> PathBuf {
    if !path.exists() {
        return path.to_path_buf();
    }
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("folder");
    (2..)
        .map(|n| path.with_file_name(format!("{name} {n}")))
        .find(|p| !p.exists())
        .expect("some number is free")
}

/// Whether the key `inner` is `folder` or somewhere inside it.
pub fn is_within(inner: &str, folder: &str) -> bool {
    folder.is_empty()
        || inner == folder
        || inner
            .strip_prefix(folder)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn is_media(name: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| MEDIA_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
}

/// Writes `bytes` to a temporary sibling of `path`, syncs it, then renames it
/// over `path`, so a crash or dropped connection never leaves a half-written file.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut tmp_name = path
        .file_name()
        .expect("path has a file name")
        .to_os_string();
    tmp_name.push(".tmp");
    let tmp = path.with_file_name(tmp_name);
    {
        let mut file = fs::File::create(&tmp)?;
        file.write_all(bytes)?;
        sync(&file)?;
    }
    fs::rename(&tmp, path)
}

/// Writes `file` through to the disk, or as far as the disk allows.
///
/// On macOS `sync_all` asks for a full sync (`F_FULLFSYNC`, past the drive's
/// own cache), which network drives (SMB, NFS) refuse with "Operation not
/// supported". There a plain `fsync` is the best there is, so it falls back
/// to that.
///
/// `file` must be open for writing: Windows refuses to flush a read-only
/// handle ("Access is denied").
pub fn sync(file: &fs::File) -> io::Result<()> {
    match file.sync_all() {
        Err(e) if is_unsupported(&e) => plain_fsync(file).or(Err(e)),
        other => other,
    }
}

/// Hides a folder whose name starts with "." in File Explorer, as macOS
/// and Linux hide it by its name. Best effort: a visible folder does no harm.
#[cfg(windows)]
fn hide(path: &Path) {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, SetFileAttributesW};

    let Ok(meta) = fs::metadata(path) else { return };
    let attributes = meta.file_attributes();
    if attributes & FILE_ATTRIBUTE_HIDDEN != 0 {
        return;
    }
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: `wide` is a NUL-terminated path that outlives the call.
    unsafe { SetFileAttributesW(wide.as_ptr(), attributes | FILE_ATTRIBUTE_HIDDEN) };
}

#[cfg(not(windows))]
fn hide(_: &Path) {}

/// "Operation not supported", which Rust doesn't count as `Unsupported`.
fn is_unsupported(e: &io::Error) -> bool {
    #[cfg(unix)]
    if e.raw_os_error() == Some(libc::ENOTSUP) {
        return true;
    }
    e.kind() == io::ErrorKind::Unsupported
}

#[cfg(unix)]
fn plain_fsync(file: &fs::File) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    // SAFETY: a valid descriptor for as long as `file` lives.
    match unsafe { libc::fsync(file.as_raw_fd()) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

#[cfg(not(unix))]
fn plain_fsync(_: &fs::File) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touch(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, b"x").unwrap();
    }

    #[test]
    fn create_then_open_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Trip.gallery");
        let mut p = Project::create(&root, "Trip").unwrap();
        p.gallery.description = "Hello ✨".into();
        p.save().unwrap();

        let (opened, report) = Project::open(&root).unwrap();
        assert_eq!(opened.gallery.title, "Trip");
        assert_eq!(opened.gallery.description, "Hello ✨");
        assert_eq!(report, ReconcileReport::default());
        assert!(!root.join("gallery.json.tmp").exists());
    }

    #[test]
    fn create_refuses_non_empty_directory() {
        let dir = tempfile::tempdir().unwrap();
        touch(&dir.path().join("something.txt"));
        assert!(matches!(
            Project::create(dir.path(), "x"),
            Err(ProjectError::AlreadyExists(_))
        ));
    }

    #[test]
    fn open_rejects_plain_folder() {
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(
            Project::open(dir.path()),
            Err(ProjectError::NotAProject(_))
        ));
    }

    #[test]
    fn reconcile_picks_up_new_files_and_folders_and_keeps_order() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("p");
        let mut p = Project::create(&root, "p").unwrap();

        touch(&root.join("Day 1/b.jpg"));
        touch(&root.join("Day 1/a.MP4"));
        touch(&root.join("Day 1/Sunset/c.jpeg"));
        touch(&root.join("Day 1/notes.txt")); // not media
        touch(&root.join("Day 1/.DS_Store")); // hidden

        let report = p.reconcile().unwrap();
        assert_eq!(report.added_folders, vec!["Day 1", "Day 1/Sunset"]);
        assert_eq!(
            report.added_items,
            vec!["Day 1/a.MP4", "Day 1/b.jpg", "Day 1/Sunset/c.jpeg"]
        );
        assert_eq!(p.children(""), ["Day 1"]);
        assert_eq!(p.children("Day 1"), ["a.MP4", "b.jpg", "Sunset"]);

        // User reorders; a new file appears; order is preserved, new file appended.
        let sunset = ["Sunset".to_string()];
        assert!(p.move_children("Day 1", &sunset, true));
        assert!(p.move_children("Day 1", &sunset, true));
        touch(&root.join("Day 1/0-new.jpg"));
        p.reconcile().unwrap();
        assert_eq!(
            p.children("Day 1"),
            ["Sunset", "a.MP4", "b.jpg", "0-new.jpg"]
        );
    }

    #[test]
    fn reconcile_reports_missing_files_without_dropping_text() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("p");
        let mut p = Project::create(&root, "p").unwrap();
        touch(&root.join("a.jpg"));
        p.reconcile().unwrap();
        p.gallery.items.get_mut("a.jpg").unwrap().caption = "keep me".into();

        fs::remove_file(root.join("a.jpg")).unwrap();
        let report = p.reconcile().unwrap();
        assert_eq!(report.missing_items, vec!["a.jpg"]);
        assert!(p.children("").is_empty());
        assert_eq!(p.gallery.items["a.jpg"].caption, "keep me");
    }

    #[test]
    fn move_children_moves_together_and_stops_at_the_ends() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("p");
        let mut p = Project::create(&root, "p").unwrap();
        for name in ["A", "B", "C", "D", "E"] {
            p.create_folder("", name).unwrap();
        }
        let names = |n: &[&str]| n.iter().map(|s| s.to_string()).collect::<Vec<_>>();

        assert!(p.move_children("", &names(&["B", "D"]), true));
        assert_eq!(p.children(""), ["B", "A", "D", "C", "E"]);
        // B is at the start; D closes up behind it.
        assert!(p.move_children("", &names(&["B", "D"]), true));
        assert_eq!(p.children(""), ["B", "D", "A", "C", "E"]);
        assert!(!p.move_children("", &names(&["B", "D"]), true));
        assert!(p.move_children("", &names(&["B", "D"]), false));
        assert_eq!(p.children(""), ["A", "B", "D", "C", "E"]);
        assert!(!p.move_children("", &names(&["E"]), false));
    }

    #[test]
    fn add_item_appends_once_and_survives_reconcile() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("p");
        let mut p = Project::create(&root, "p").unwrap();
        p.create_folder("", "Day 1").unwrap();
        touch(&root.join("Day 1/b.jpg"));
        p.reconcile().unwrap();

        touch(&root.join("Day 1/a.jpg"));
        let item = Item {
            caption: "added".into(),
            ..Default::default()
        };
        assert_eq!(p.add_item("Day 1", "a.jpg", item.clone()), "Day 1/a.jpg");
        p.add_item("Day 1", "a.jpg", item);
        assert_eq!(p.children("Day 1"), ["b.jpg", "a.jpg"]);

        p.reconcile().unwrap();
        assert_eq!(p.children("Day 1"), ["b.jpg", "a.jpg"]);
        assert_eq!(p.gallery.items["Day 1/a.jpg"].caption, "added");
    }

    #[test]
    fn create_folder_rejects_bad_names() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("p");
        let mut p = Project::create(&root, "p").unwrap();
        for bad in ["", "  ", ".hidden", "a/b", "a\\b"] {
            assert!(
                p.create_folder("", bad).is_err(),
                "{bad:?} should be rejected"
            );
        }
    }

    #[test]
    fn removing_moves_files_aside_and_drops_them_from_the_gallery() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Trip.gallery");
        let mut project = Project::create(&root, "Trip").unwrap();
        let day = project.create_folder("", "Day 1").unwrap();
        for (folder, name) in [("", "a.jpg"), ("", "b.jpg"), (day.as_str(), "c.jpg")] {
            fs::write(project.path_of(&join_key(folder, name)), name).unwrap();
            project.add_item(folder, name, Item::default());
        }
        // A file of the same name was removed before: keep both.
        fs::create_dir_all(root.join(REMOVED_DIR)).unwrap();
        fs::write(root.join(REMOVED_DIR).join("a.jpg"), "older").unwrap();

        let keys = ["a.jpg".to_string(), "Day 1/c.jpg".into()];
        project.remove_items(&keys).unwrap();

        assert_eq!(project.children(""), ["Day 1", "b.jpg"]);
        assert!(project.children("Day 1").is_empty());
        assert!(!project.gallery.items.contains_key("a.jpg"));
        let removed = root.join(REMOVED_DIR);
        assert_eq!(
            fs::read_to_string(removed.join("a 2.jpg")).unwrap(),
            "a.jpg"
        );
        assert_eq!(fs::read_to_string(removed.join("a.jpg")).unwrap(), "older");
        assert!(removed.join("Day 1").join("c.jpg").exists());
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
            let attributes = fs::metadata(&removed).unwrap().file_attributes();
            assert_ne!(attributes & FILE_ATTRIBUTE_HIDDEN, 0, "hidden in Explorer");
        }

        // Reopening doesn't bring them back.
        project.save().unwrap();
        let (reopened, report) = Project::open(&root).unwrap();
        assert!(report.added_items.is_empty());
        assert_eq!(reopened.children(""), ["Day 1", "b.jpg"]);
    }

    #[test]
    fn moving_pictures_into_a_folder_keeps_their_text() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Trip.gallery");
        let mut project = Project::create(&root, "Trip").unwrap();
        let day = project.create_folder("", "Day 1").unwrap();
        let caption = |c: &str| Item {
            caption: c.into(),
            ..Default::default()
        };
        for (folder, name) in [("", "a.jpg"), ("", "b.jpg"), (day.as_str(), "a.jpg")] {
            fs::write(project.path_of(&join_key(folder, name)), name).unwrap();
            project.add_item(folder, name, caption(&format!("{folder}/{name}")));
        }

        let keys = ["a.jpg".to_string(), "b.jpg".into(), "Day 1".into()];
        let mut moved = Vec::new();
        project.move_items(&keys, "Day 1", &mut moved).unwrap();

        assert_eq!(
            moved,
            [
                ("a.jpg".to_string(), "Day 1/a 2.jpg".to_string()),
                ("b.jpg".into(), "Day 1/b.jpg".into()),
            ]
        );
        assert_eq!(project.children(""), ["Day 1"], "folders stay put");
        assert_eq!(project.children("Day 1"), ["a.jpg", "a 2.jpg", "b.jpg"]);
        assert_eq!(project.gallery.items["Day 1/a 2.jpg"].caption, "/a.jpg");
        assert_eq!(project.gallery.items["Day 1/a.jpg"].caption, "Day 1/a.jpg");
        assert!(!root.join("a.jpg").exists());
        assert!(root.join("Day 1").join("a 2.jpg").exists());

        // Back to the root: already-there pictures are skipped.
        moved.clear();
        let back = ["Day 1/b.jpg".to_string()];
        project.move_items(&back, "", &mut moved).unwrap();
        project
            .move_items(&["b.jpg".to_string()], "", &mut moved)
            .unwrap();
        assert_eq!(moved.len(), 1);
        assert_eq!(project.children(""), ["Day 1", "b.jpg"]);

        // Reopening finds everything where gallery.json says.
        project.save().unwrap();
        let (reopened, report) = Project::open(&root).unwrap();
        assert!(report.added_items.is_empty() && report.missing_items.is_empty());
        assert_eq!(reopened.children("Day 1"), ["a.jpg", "a 2.jpg"]);
    }

    #[test]
    fn moving_a_folder_takes_everything_in_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Trip.gallery");
        let mut project = Project::create(&root, "Trip").unwrap();
        let day1 = project.create_folder("", "Day 1").unwrap();
        let day2 = project.create_folder("", "Day 2").unwrap();
        let evening = project.create_folder(&day1, "Evening").unwrap();
        project.create_folder(&day2, "Evening").unwrap();
        for (folder, name) in [(day1.as_str(), "a.jpg"), (evening.as_str(), "b.jpg")] {
            fs::write(project.path_of(&join_key(folder, name)), name).unwrap();
            let item = Item {
                caption: name.into(),
                ..Default::default()
            };
            project.add_item(folder, name, item);
        }

        // Not into itself or its own sub-folder.
        let mut moved = Vec::new();
        project
            .move_items(std::slice::from_ref(&day1), &evening, &mut moved)
            .unwrap();
        project
            .move_items(std::slice::from_ref(&day1), &day1, &mut moved)
            .unwrap();
        assert!(moved.is_empty());

        // Day 1/Evening into Day 2, which has an Evening already.
        project
            .move_items(std::slice::from_ref(&evening), &day2, &mut moved)
            .unwrap();
        assert_eq!(moved, [(evening, "Day 2/Evening 2".to_string())]);
        assert_eq!(project.children("Day 1"), ["a.jpg"]);
        assert_eq!(project.children("Day 2"), ["Evening", "Evening 2"]);
        assert_eq!(project.children("Day 2/Evening 2"), ["b.jpg"]);
        assert_eq!(
            project.gallery.items["Day 2/Evening 2/b.jpg"].caption,
            "b.jpg"
        );
        assert!(root.join("Day 2/Evening 2/b.jpg").exists());

        // Day 2 (with both Evenings) into Day 1.
        moved.clear();
        project.move_items(&[day2], &day1, &mut moved).unwrap();
        assert_eq!(project.children(""), ["Day 1"]);
        assert_eq!(project.children("Day 1"), ["a.jpg", "Day 2"]);
        assert!(project.is_folder("Day 1/Day 2/Evening 2"));
        assert!(
            project
                .gallery
                .items
                .contains_key("Day 1/Day 2/Evening 2/b.jpg")
        );

        project.save().unwrap();
        let (reopened, report) = Project::open(&root).unwrap();
        assert!(report.added_items.is_empty() && report.missing_items.is_empty());
        assert!(report.added_folders.is_empty());
        assert_eq!(reopened.gallery, project.gallery);
    }

    #[test]
    fn within() {
        assert!(is_within("Day 1/Evening", "Day 1"));
        assert!(is_within("Day 1", "Day 1"));
        assert!(is_within("Day 1", ""));
        assert!(!is_within("Day 10", "Day 1"));
        assert!(!is_within("", "Day 1"));
    }

    #[test]
    fn sync_writes_through() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.json");
        write_atomic(&path, b"{}").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"{}");
        // Opened for writing: Windows only flushes through a handle that may write.
        let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
        sync(&file).unwrap();
    }

    /// Creating, saving, reopening, and locking a project. Uses a local
    /// temporary directory by default; set `PLAKKARD_NETWORK_DIR` to exercise
    /// the same operations on a mounted share.
    #[test]
    fn creates_saves_reopens_project_and_lock() {
        let scratch = match std::env::var_os("PLAKKARD_NETWORK_DIR") {
            Some(dir) => tempfile::Builder::new()
                .prefix(".plakkard-test-")
                .tempdir_in(dir)
                .unwrap(),
            None => tempfile::tempdir().unwrap(),
        };
        let root = scratch.path().join("Trip.gallery");
        let mut project = Project::create(&root, "Trip").unwrap();
        project.create_folder("", "Day 1").unwrap();
        project.save().unwrap();
        let lock = lock::ProjectLock::acquire(&root).unwrap();
        drop(lock);
        let (reopened, _) = Project::open(&root).unwrap();
        assert_eq!(reopened.children(""), ["Day 1"]);
    }

    #[test]
    fn removing_a_folder_takes_everything_in_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Trip.gallery");
        let mut project = Project::create(&root, "Trip").unwrap();
        let day = project.create_folder("", "Day 1").unwrap();
        let beach = project.create_folder(&day, "Beach").unwrap();
        project.create_folder("", "Day 10").unwrap();
        for (folder, name) in [
            ("", "a.jpg"),
            (day.as_str(), "b.jpg"),
            (beach.as_str(), "c.jpg"),
            ("Day 10", "d.jpg"),
        ] {
            fs::write(project.path_of(&join_key(folder, name)), name).unwrap();
            project.add_item(folder, name, Item::default());
        }
        // A folder of that name was removed before: keep both.
        fs::create_dir_all(root.join(REMOVED_DIR).join("Day 1")).unwrap();

        project.remove_items(&["Day 1".into()]).unwrap();

        assert_eq!(project.children(""), ["Day 10", "a.jpg"]);
        let mut items: Vec<_> = project.gallery.items.keys().cloned().collect();
        items.sort();
        // "Day 10" isn't inside "Day 1".
        assert_eq!(items, ["Day 10/d.jpg", "a.jpg"]);
        let mut folders: Vec<_> = project.gallery.folders.keys().cloned().collect();
        folders.sort();
        assert_eq!(folders, ["", "Day 10"]);
        let removed = root.join(REMOVED_DIR).join("Day 1 2");
        assert_eq!(
            fs::read_to_string(removed.join("Beach/c.jpg")).unwrap(),
            "c.jpg"
        );
        assert!(removed.join("b.jpg").exists());
        assert!(!root.join("Day 1").exists());

        // The root can't go.
        project.remove_items(&["".into()]).unwrap();
        assert!(root.join("a.jpg").exists());

        project.save().unwrap();
        let (reopened, report) = Project::open(&root).unwrap();
        assert!(report.added_items.is_empty() && report.added_folders.is_empty());
        assert_eq!(reopened.children(""), ["Day 10", "a.jpg"]);
    }

    #[test]
    fn renaming_a_folder_keeps_everything_in_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Trip.gallery");
        let mut project = Project::create(&root, "Trip").unwrap();
        let day = project.create_folder("", "Day 1").unwrap();
        let beach = project.create_folder(&day, "Beach").unwrap();
        project.create_folder("", "Day 10").unwrap();
        for (folder, name) in [
            ("", "a.jpg"),
            (day.as_str(), "b.jpg"),
            (beach.as_str(), "c.jpg"),
        ] {
            fs::write(project.path_of(&join_key(folder, name)), name).unwrap();
            let item = Item {
                caption: format!("caption of {name}"),
                ..Item::default()
            };
            project.add_item(folder, name, item);
        }
        fs::write(root.join("Day 10/x.jpg"), "x").unwrap();
        project.add_item("Day 10", "x.jpg", Item::default());

        // Taken names are refused and explained, ignoring case.
        let problem = |p: &Project, name: &str| p.folder_name_problem("Day 1", name);
        let taken = problem(&project, "day 10").unwrap();
        assert!(
            taken.contains("already a folder called “Day 10” in the gallery"),
            "{taken}"
        );
        assert!(
            problem(&project, "A.JPG")
                .unwrap()
                .contains("a picture called “a.jpg”")
        );
        assert!(problem(&project, "  ").is_some());
        assert!(problem(&project, ".hidden").unwrap().contains("dot"));
        assert!(problem(&project, "a/b").unwrap().contains("“/”"));
        assert!(problem(&project, "why?").unwrap().contains("“?”"));
        // Its own name, or just different capitals, is fine.
        assert_eq!(problem(&project, "Day 1"), None);
        assert_eq!(problem(&project, "DAY 1"), None);
        assert_eq!(
            project.folder_name_problem(&beach, "Day 10"),
            None,
            "only siblings count"
        );
        assert!(project.rename_folder("Day 1", "Day 10").is_err());
        assert!(root.join("Day 1").exists(), "nothing changed");

        let new = project.rename_folder("Day 1", " Arrival ").unwrap();
        assert_eq!(new, "Arrival");
        assert_eq!(
            project.children(""),
            ["Arrival", "Day 10", "a.jpg"],
            "same place"
        );
        assert_eq!(project.children("Arrival"), ["Beach", "b.jpg"]);
        assert_eq!(
            project.gallery.items["Arrival/Beach/c.jpg"].caption,
            "caption of c.jpg"
        );
        assert!(project.is_folder("Arrival/Beach"));
        assert!(!project.is_folder("Day 1") && !project.is_folder("Day 1/Beach"));
        assert!(root.join("Arrival/Beach/c.jpg").exists() && !root.join("Day 1").exists());
        // "Day 10" isn't inside "Day 1".
        assert!(project.gallery.items.contains_key("Day 10/x.jpg"));

        // Only capitals: allowed, even though the disk ignores them.
        assert_eq!(
            project.rename_folder("Arrival", "ARRIVAL").unwrap(),
            "ARRIVAL"
        );
        let names: Vec<String> = fs::read_dir(&root)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert!(names.contains(&"ARRIVAL".to_string()), "{names:?}");

        project.save().unwrap();
        let (reopened, report) = Project::open(&root).unwrap();
        assert!(report.added_items.is_empty() && report.missing_items.is_empty());
        assert_eq!(reopened.children(""), ["ARRIVAL", "Day 10", "a.jpg"]);
    }
}
