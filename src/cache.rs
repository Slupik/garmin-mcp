use std::{
    fs::{self, DirBuilder, File, FileTimes, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const EXPIRATION_BYTES: u64 = 8;
const EVICTION_BATCH: usize = 32;

pub struct Cache {
    dir: PathBuf,
    max: u64,
    target: u64,
    history_ttl: u64,
    today_ttl: u64,
}

struct Entry {
    path: PathBuf,
    size: u64,
    modified: SystemTime,
    expired: bool,
}

impl Cache {
    pub fn new(
        dir: PathBuf,
        max: u64,
        target: u64,
        history_ttl: u64,
        today_ttl: u64,
    ) -> io::Result<Self> {
        if target >= max || today_ttl >= history_ttl || today_ttl == 0 {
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
        let size = file.metadata().ok()?.len().checked_sub(EXPIRATION_BYTES)?;
        if size > limit as u64 || read_expiration(&mut file).ok()? <= unix_now() {
            return None;
        }
        let mut data = Vec::with_capacity(size as usize);
        (&mut file).take(size).read_to_end(&mut data).ok()?;
        if data.len() as u64 != size {
            return None;
        }
        let _ = file.set_times(FileTimes::new().set_modified(SystemTime::now()));
        Some(data)
    }

    pub fn put(&self, key: &str, data: &[u8], includes_today: bool) {
        let _ = self.write(key, data, includes_today);
    }

    fn write(&self, key: &str, data: &[u8], includes_today: bool) -> io::Result<()> {
        let incoming = data.len() as u64 + EXPIRATION_BYTES;
        if incoming >= self.max {
            return Ok(());
        }
        let _lock = self.lock()?;
        let now = unix_now();
        let pending = self.dir.join(".pending");
        // A previous process may have crashed while holding the lock.
        match fs::remove_file(&pending) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
        let mut size = incoming;
        let mut candidates = Vec::new();
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            let path = entry.path();
            let name = entry.file_name();
            if !name
                .to_str()
                .is_some_and(|name| name.ends_with(".json") || name.ends_with(".fit"))
            {
                continue;
            }
            let meta = entry.metadata()?;
            if !meta.is_file() {
                continue;
            }
            size = size.saturating_add(meta.len());
            let expiration = File::open(&path)
                .and_then(|mut file| read_expiration(&mut file))
                .unwrap_or_default();
            candidates.push(Entry {
                path,
                size: meta.len(),
                modified: meta.modified().unwrap_or(UNIX_EPOCH),
                expired: expiration <= now,
            });
        }
        if size >= self.max {
            if incoming > self.target {
                return Ok(());
            }
            candidates.sort_unstable_by(|a, b| {
                b.expired
                    .cmp(&a.expired)
                    .then(a.modified.cmp(&b.modified))
                    .then(a.path.cmp(&b.path))
            });
            for batch in candidates.chunks(EVICTION_BATCH) {
                for entry in batch {
                    if size <= self.target {
                        break;
                    }
                    if fs::remove_file(&entry.path).is_ok() {
                        size = size.saturating_sub(entry.size);
                    }
                }
                if size <= self.target {
                    break;
                }
            }
            if size > self.target {
                return Ok(());
            }
        }
        let ttl = if includes_today {
            self.today_ttl
        } else {
            self.history_ttl
        };
        let result = (|| {
            let mut file = OpenOptions::new()
                .create_new(true)
                .mode(0o600)
                .write(true)
                .open(&pending)?;
            file.write_all(&now.saturating_add(ttl).to_be_bytes())?;
            file.write_all(data)?;
            file.sync_all()?;
            fs::rename(&pending, self.dir.join(key))
        })();
        if result.is_err() {
            let _ = fs::remove_file(pending);
        }
        result
    }
}

fn read_expiration(file: &mut File) -> io::Result<u64> {
    let mut header = [0; EXPIRATION_BYTES as usize];
    file.read_exact(&mut header)?;
    Ok(u64::from_be_bytes(header))
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub fn default_dir() -> PathBuf {
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|dir| Path::new(&dir).join(".cache")))
        .unwrap_or_else(std::env::temp_dir)
        .join("garmin-mcp")
}
