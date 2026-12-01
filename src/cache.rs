use std::{
    collections::BinaryHeap,
    fs::{self, DirBuilder, File, FileTimes, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use xattr::FileExt;

const EXPIRATION_ATTR: &str = "user.garmin_mcp.expires";
const EVICTION_BATCH: usize = 32;
const CANDIDATE_LIMIT: usize = 32 * EVICTION_BATCH;

pub struct Cache {
    dir: PathBuf,
    max: u64,
    target: u64,
    history_ttl: u64,
    today_ttl: u64,
}

#[derive(Eq, Ord, PartialEq, PartialOrd)]
struct Entry {
    live: bool,
    used: SystemTime,
    path: PathBuf,
    size: u64,
}

impl Cache {
    pub fn new(
        dir: PathBuf,
        max: u64,
        target: u64,
        history_ttl: u64,
        today_ttl: u64,
    ) -> io::Result<Self> {
        if target >= max
            || today_ttl >= history_ttl
            || today_ttl == 0
            || SystemTime::now()
                .checked_add(Duration::from_secs(history_ttl))
                .is_none()
        {
            return Err(io::Error::other(
                "Cache target must be below maximum and today's positive TTL must be shorter than history's TTL",
            ));
        }
        DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
        let metadata = fs::symlink_metadata(&dir)?;
        if !metadata.is_dir() || metadata.permissions().mode() & 0o077 != 0 {
            return Err(io::Error::other(
                "Cache directory must have private permissions (0700)",
            ));
        }
        Ok(Self {
            dir,
            max,
            target,
            history_ttl,
            today_ttl,
        })
    }

    fn lock(&self) -> io::Result<File> {
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .mode(0o600)
            .read(true)
            .write(true)
            .open(self.dir.join(".lock"))?;
        lock.lock()?;
        Ok(lock)
    }

    pub fn get(&self, key: &str, limit: usize) -> Option<Vec<u8>> {
        let _lock = self.lock().ok()?;
        let mut file = File::open(self.dir.join(key)).ok()?;
        let now = SystemTime::now();
        let metadata = file.metadata().ok()?;
        let size = metadata.len();
        let expiration = decode_expiration(file.get_xattr(EXPIRATION_ATTR).ok().flatten())?;
        if size > limit as u64 || expiration <= millis(now)? {
            return None;
        }
        let mut data = Vec::with_capacity(size as usize);
        (&mut file).take(size).read_to_end(&mut data).ok()?;
        if data.len() as u64 != size {
            return None;
        }
        // Explicit mtime avoids filesystem read-ahead or indexing changing LRU order.
        let _ = file.set_times(FileTimes::new().set_modified(SystemTime::now()));
        Some(data)
    }

    pub fn put(&self, key: &str, data: &[u8], includes_today: bool) {
        let _ = self.write(key, data, includes_today);
    }

    fn write(&self, key: &str, data: &[u8], includes_today: bool) -> io::Result<()> {
        let incoming = data.len() as u64;
        if incoming >= self.max {
            return Ok(());
        }
        let _lock = self.lock()?;
        let now = SystemTime::now();
        let pending = self.dir.join(".pending");
        // A previous process may have crashed while holding the lock.
        match fs::remove_file(&pending) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
        // Include the complete pending version even when replacing an existing entry.
        let mut projected = incoming;
        self.visit_entries(|_, metadata| projected = projected.saturating_add(metadata.len()))?;
        if projected >= self.max && (incoming > self.target || !self.cleanup(projected, now)?) {
            return Ok(());
        }
        let ttl = if includes_today {
            self.today_ttl
        } else {
            self.history_ttl
        };
        let expiration = now
            .checked_add(Duration::from_secs(ttl))
            .and_then(millis)
            .ok_or_else(|| io::Error::other("Cache TTL overflow"))?;
        let result = (|| {
            let mut file = OpenOptions::new()
                .create_new(true)
                .mode(0o600)
                .write(true)
                .open(&pending)?;
            file.write_all(data)?;
            file.set_xattr(EXPIRATION_ATTR, &expiration.to_be_bytes())?;
            file.set_times(FileTimes::new().set_modified(SystemTime::now()))?;
            file.sync_all()?;
            fs::rename(&pending, self.dir.join(key))
        })();
        if result.is_err() {
            let _ = fs::remove_file(pending);
        }
        result
    }

    fn cleanup(&self, mut projected: u64, now: SystemTime) -> io::Result<bool> {
        while projected > self.target {
            let mut candidates = BinaryHeap::with_capacity(CANDIDATE_LIMIT + 1);
            self.visit_entries(|path, metadata| {
                let live = decode_expiration(xattr::get(&path, EXPIRATION_ATTR).ok().flatten())
                    .zip(millis(now))
                    .is_some_and(|(expiration, now)| expiration > now);
                candidates.push(Entry {
                    path,
                    size: metadata.len(),
                    used: metadata.modified().unwrap_or(UNIX_EPOCH),
                    live,
                });
                if candidates.len() > CANDIDATE_LIMIT {
                    candidates.pop();
                }
            })?;
            let candidates = candidates.into_sorted_vec();
            let before = projected;
            for batch in candidates.chunks(EVICTION_BATCH) {
                for entry in batch {
                    if fs::remove_file(&entry.path).is_ok() {
                        projected = projected.saturating_sub(entry.size);
                    }
                    if projected <= self.target {
                        return Ok(true);
                    }
                }
            }
            if before == projected {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn visit_entries(&self, mut visit: impl FnMut(PathBuf, fs::Metadata)) -> io::Result<()> {
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            let path = entry.path();
            if path
                .extension()
                .is_some_and(|ext| ext == "json" || ext == "fit")
                && entry.file_type()?.is_file()
            {
                visit(path, entry.metadata()?);
            }
        }
        Ok(())
    }
}

fn millis(time: SystemTime) -> Option<u64> {
    time.duration_since(UNIX_EPOCH)
        .ok()?
        .as_millis()
        .try_into()
        .ok()
}

fn decode_expiration(bytes: Option<Vec<u8>>) -> Option<u64> {
    bytes?.try_into().ok().map(u64::from_be_bytes)
}

pub fn default_dir() -> PathBuf {
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|dir| Path::new(&dir).join(".cache")))
        .unwrap_or_else(std::env::temp_dir)
        .join("garmin-mcp")
}
