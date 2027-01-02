//! Opt-in, project-local discovery for CLX/1 snapshots. No command output,
//! command arguments or environment are recorded.
use super::protocol::Session;
use std::{
    env,
    fs::{self, File},
    hash::{Hash, Hasher},
    io::{self, Seek, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const RETAIN: usize = 20;
const CAP: u64 = 8 * 1024 * 1024;
/// For all directories together.
const TOTAL: u64 = 512 * 1024 * 1024;

pub fn enabled() -> bool {
    env::var("CLX_HISTORY").is_ok_and(|s| s == "1" || s.eq_ignore_ascii_case("true"))
}

fn root() -> io::Result<PathBuf> {
    env::var_os("CLX_HISTORY_DIR")
        .map(PathBuf::from)
        .or_else(|| env::var_os("XDG_STATE_HOME").map(|v| PathBuf::from(v).join("clx")))
        .or_else(|| env::var_os("HOME").map(|v| PathBuf::from(v).join(".local/state/clx")))
        .filter(|p| p.is_absolute())
        .ok_or_else(|| io::Error::other("no absolute CLX history directory"))
}

fn private(dir: &Path) -> bool {
    fs::symlink_metadata(dir).is_ok_and(|meta| {
        meta.is_dir()
            && meta.mode() & 0o077 == 0
            && meta.uid() == nix::unistd::Uid::effective().as_raw()
    })
}

fn directory() -> io::Result<PathBuf> {
    let root = root()?;
    let mut key = std::hash::DefaultHasher::new();
    env::current_dir()?.hash(&mut key);
    let dir = root.join(format!("{:016x}", key.finish()));
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)?;
    if !private(&dir) {
        return Err(io::Error::other("CLX history directory must be private"));
    }
    Ok(dir)
}

fn id_valid(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The recordings made in the current directory, newest first.
pub fn list() -> io::Result<Vec<PathBuf>> {
    let mut files = recordings(&directory()?)?;
    files.sort_unstable_by(|a, b| b.cmp(a));
    Ok(files)
}

/// The recordings made in every directory, newest first.
pub fn list_all() -> io::Result<Vec<PathBuf>> {
    let root = match fs::read_dir(root()?) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
        entries => entries?,
    };
    let mut files = vec![];
    for dir in root.flatten().map(|entry| entry.path()) {
        let named = dir
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.len() == 16 && s.bytes().all(|b| b.is_ascii_hexdigit()));
        if named && private(&dir) {
            // Another run can remove what it prunes while this looks.
            files.extend(recordings(&dir).unwrap_or_default());
        }
    }
    files.sort_unstable_by(|a, b| b.file_name().cmp(&a.file_name()));
    Ok(files)
}

/// Whether `path` is one of these recordings, and not a file from somewhere else.
pub fn is_managed(path: &Path) -> bool {
    let (Ok(path), Ok(root)) = (path.canonicalize(), root().and_then(|r| r.canonicalize())) else {
        return false;
    };
    path.parent()
        .is_some_and(|dir| dir.parent() == Some(&root) && private(dir))
}

fn recordings(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(dir)? {
        // One that can't be read, such as a file that was just pruned, hides no others.
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        if entry.file_type().is_ok_and(|kind| kind.is_file())
            && path.extension().is_some_and(|s| s == "jsonl")
            && path
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(id_valid)
        {
            files.push(path);
        }
    }
    Ok(files)
}

/// Find a recording by its ID in any directory, or the last or previous one in this one.
pub fn resolve(path: &Path) -> io::Result<PathBuf> {
    match path.to_str() {
        Some(name @ ("--last" | "--previous")) => list()?
            .into_iter()
            .nth(usize::from(name == "--previous"))
            .ok_or_else(|| {
                io::Error::other(
                    "no matching recording here; use clx run --history or set CLX_HISTORY=1",
                )
            }),
        Some(id) if id_valid(id) => {
            let name = format!("{id}.jsonl");
            // It can be elsewhere, even if this directory can't have a history.
            let here = directory().map(|dir| dir.join(&name));
            if let Ok(here) = &here
                && here.exists()
            {
                return Ok(here.clone());
            }
            list_all()?
                .into_iter()
                .find(|p| p.file_name().is_some_and(|f| *f == *name))
                .map_or(here, Ok)
        }
        _ => Ok(path.to_owned()),
    }
}

/// The newest earlier recording here that [`explain`](super::explain::explain)
/// can compare `run` with, where `run` is the last snapshot of the recording `path`.
/// `None` if there is no such run or `path` is not a recording kept here.
pub fn baseline(path: &Path, run: &serde_json::Value) -> Option<serde_json::Value> {
    let target = path.canonicalize().ok()?;
    if !is_managed(&target) {
        return None;
    }
    let mut files = recordings(target.parent()?).ok()?;
    files.sort_unstable_by(|a, b| b.cmp(a));
    let index = files.iter().position(|p| *p == target)?;
    files
        .iter()
        .skip(index + 1)
        .filter_map(|p| super::snapshot::latest(p).ok())
        .find(|previous| super::explain::comparable_runs(run, previous))
}

// No reader can observe a new recording before the writer holds the lock.
// A hard link publishes the same locked inode without replacing any existing run.
fn create_locked(path: &Path) -> io::Result<File> {
    let pending = path.with_extension("pending");
    let file = File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&pending)?;
    let published = file
        .try_lock()
        .map_err(io::Error::from)
        .and_then(|()| fs::hard_link(&pending, path));
    let _ = fs::remove_file(pending);
    published?;
    Ok(file)
}

fn remove_finished(path: &Path) {
    if let Ok(f) = File::open(path)
        && f.try_lock().is_ok()
    {
        let _ = fs::remove_file(path);
    }
}

// The newest files that fit in `limit` stay.
fn prune(files: Vec<PathBuf>, limit: u64) {
    let mut total = 0u64;
    for path in files {
        total = total.saturating_add(fs::metadata(&path).map_or(0, |meta| meta.len()));
        if total > limit {
            remove_finished(&path);
        }
    }
}

pub struct Recorder {
    cwd: Option<String>,
    id: String,
    file: File,
    revision: Option<u64>,
    last: u32,
    seq: u64,
    truncated: bool,
}

impl Recorder {
    pub fn create() -> io::Result<Self> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let id = format!("{nanos:024x}{:08x}", std::process::id());
        let path = directory()?.join(format!("{id}.jsonl"));
        let file = create_locked(&path)?;
        for old in list().unwrap_or_default().into_iter().skip(RETAIN) {
            remove_finished(&old);
        }
        // Leave room for this one to grow.
        prune(list_all().unwrap_or_default(), TOTAL - CAP);
        Ok(Self {
            cwd: env::current_dir()
                .ok()
                .map(|dir| dir.to_string_lossy().into_owned()),
            id,
            file,
            revision: None,
            last: 0,
            seq: 0,
            truncated: false,
        })
    }
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Call on the display clock and once on exit. A final sample always
    /// survives rotation. A long-lived observer can reconnect by run ID.
    pub fn capture(
        &mut self,
        session: &Session,
        t: u32,
        exit: Option<i32>,
        redact: fn(&str) -> String,
    ) -> io::Result<()> {
        let revision = session.run.sequence + session.rejected + session.history.revision;
        if exit.is_none() && self.revision == Some(revision) && t.saturating_sub(self.last) < 5 {
            return Ok(());
        }
        self.revision = Some(revision);
        self.last = t;
        self.seq += 1;
        let mut data = session.snapshot(t);
        data["seq"] = self.seq.into();
        data["run_id"] = self.id.as_str().into();
        data["exit_code"] = exit.into();
        data["cwd"] = self.cwd.as_deref().into();
        data["pid"] = std::process::id().into();
        if let Some(code) = exit {
            super::snapshot::finish(&mut data, code);
        }
        scrub(&mut data, redact);
        let mut bytes = serde_json::to_vec(&data)?;
        if self.file.stream_position()? + bytes.len() as u64 + 1 > CAP {
            self.truncated = true;
            self.file.rewind()?;
            self.file.set_len(0)?;
        }
        if self.truncated {
            data["truncated"] = true.into();
            bytes = serde_json::to_vec(&data)?;
        }
        bytes.push(b'\n');
        self.file.write_all(&bytes)
    }
}

fn scrub(value: &mut serde_json::Value, redact: fn(&str) -> String) {
    match value {
        serde_json::Value::Object(map) => {
            for (key, item) in map {
                if matches!(
                    key.as_str(),
                    "label" | "message" | "path" | "unit" | "detail" | "cwd" | "log"
                ) && let Some(s) = item.as_str()
                {
                    *item = redact(s).into();
                } else {
                    scrub(item, redact)
                }
            }
        }
        serde_json::Value::Array(items) => {
            for v in items {
                scrub(v, redact);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_oldest_finished_recordings_make_room() {
        let dir = tempfile::tempdir().unwrap();
        let files: Vec<_> = ["new", "live", "old"]
            .iter()
            .map(|name| {
                let path = dir.path().join(name);
                fs::write(&path, [0; 10]).unwrap();
                path
            })
            .collect();
        let live = File::open(&files[1]).unwrap();
        live.try_lock().unwrap();
        prune(files.clone(), 10);
        assert!(files[0].exists());
        assert!(files[1].exists(), "a run that is still going");
        assert!(!files[2].exists());
    }

    #[test]
    fn visible_recordings_are_locked_and_never_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("run.jsonl");
        let mut writer = create_locked(&path).unwrap();
        writer.write_all(b"first").unwrap();
        let reader = File::open(&path).unwrap();
        assert!(matches!(
            reader.try_lock(),
            Err(std::fs::TryLockError::WouldBlock)
        ));
        assert_eq!(
            create_locked(&path).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert!(!path.with_extension("pending").exists());
        assert_eq!(fs::read(&path).unwrap(), b"first");
        drop(writer);
        // A process that another test is starting can hold a copy for a moment.
        let start = std::time::Instant::now();
        while reader.try_lock().is_err() {
            assert!(start.elapsed() < std::time::Duration::from_secs(5));
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
}
