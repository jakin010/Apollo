use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use super::FileStamp;

/// The BLAKE3 of each `path` model file, keyed by the file's path, size and
/// modified time, kept in `path-hashes.json` in a base folder, so applying a
/// config again reads only the files that changed. Several instances may
/// share the file: each writes a whole new one and renames it in place, and
/// the last writer wins. A missing or corrupt file is rebuilt, and one that
/// can't be written is only warned about: the hashes are still right, the
/// next apply just reads the files again.
#[derive(Debug)]
pub struct FileHashCache {
    file: PathBuf,
    entries: BTreeMap<String, Entry>,
    changed: bool,
    #[cfg(test)]
    reads: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    stamp: FileStamp,
    blake3: String,
}

impl FileHashCache {
    pub const FILE_NAME: &'static str = "path-hashes.json";
    const VERSION: u64 = 1;

    /// The cache kept in `base`, read now.
    pub fn open(base: &Path) -> Self {
        let file = base.join(Self::FILE_NAME);
        let entries = match std::fs::read(&file) {
            Ok(bytes) => Self::parse(&bytes).unwrap_or_else(|| {
                tracing::warn!(path = %file.display(), "rebuilding a corrupt path hash cache");
                BTreeMap::new()
            }),
            Err(e) if e.kind() == ErrorKind::NotFound => BTreeMap::new(),
            Err(e) => {
                tracing::warn!(error = %e, path = %file.display(), "rebuilding an unreadable path hash cache");
                BTreeMap::new()
            }
        };
        Self {
            file,
            entries,
            changed: false,
            #[cfg(test)]
            reads: 0,
        }
    }

    /// The BLAKE3 hex of the file at `path` (a symlink's target's content),
    /// and its stamp as hashed. The content is read only when the cache has
    /// no entry for the file with that stamp.
    pub(crate) fn hash(&mut self, path: &Path) -> io::Result<(FileStamp, String)> {
        let key = std::fs::canonicalize(path)?.display().to_string();
        let mut file = File::open(path)?;
        let meta = file.metadata()?;
        let stamp = FileStamp {
            size: meta.len(),
            modified: meta.modified().ok(),
        };
        if let Some(entry) = self.entries.get(&key)
            && entry.stamp == stamp
        {
            return Ok((stamp, entry.blake3.clone()));
        }
        let mut hasher = blake3::Hasher::new();
        hasher.update_reader(&mut file)?;
        #[cfg(test)]
        {
            self.reads += 1;
        }
        let blake3 = hasher.finalize().to_hex().to_string();
        self.entries.insert(
            key,
            Entry {
                stamp,
                blake3: blake3.clone(),
            },
        );
        self.changed = true;
        Ok((stamp, blake3))
    }

    /// Write the cache when it changed: to a temp file beside it, renamed
    /// over it. A failure is logged, not returned.
    pub fn save(&mut self) {
        if !self.changed {
            return;
        }
        match self.write() {
            Ok(()) => self.changed = false,
            Err(e) => {
                tracing::warn!(error = %e, path = %self.file.display(), "could not write the path hash cache; the files are hashed again at the next apply");
            }
        }
    }

    /// How many files' contents were read, so tests can tell a cache hit.
    #[cfg(test)]
    pub(crate) fn reads(&self) -> usize {
        self.reads
    }

    fn write(&self) -> io::Result<()> {
        let base = self
            .file
            .parent()
            .ok_or_else(|| io::Error::other("the cache file has no folder"))?;
        std::fs::create_dir_all(base)?;
        let files: serde_json::Map<String, Value> = self
            .entries
            .iter()
            .map(|(path, entry)| (path.clone(), entry.to_json()))
            .collect();
        let body = json!({ "version": Self::VERSION, "files": files });
        // Containers sharing the folder may all be pid 1, so the name adds the
        // time, and `create_new` refuses a name another writer holds.
        static SAVES: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_nanos());
        let mut tries = 0;
        let (temp, mut file) = loop {
            let temp = base.join(format!(
                ".{}.{}.{nanos}.{}.tmp",
                Self::FILE_NAME,
                std::process::id(),
                SAVES.fetch_add(1, Ordering::Relaxed)
            ));
            match File::options().write(true).create_new(true).open(&temp) {
                Ok(file) => break (temp, file),
                Err(e) if e.kind() == ErrorKind::AlreadyExists && tries < 4 => tries += 1,
                Err(e) => return Err(e),
            }
        };
        let written = file.write_all(body.to_string().as_bytes()).and_then(|()| {
            drop(file);
            std::fs::rename(&temp, &self.file)
        });
        if written.is_err() {
            let _ = std::fs::remove_file(&temp);
        }
        written
    }

    /// The entries of a cache file; `None` when it isn't one.
    fn parse(bytes: &[u8]) -> Option<BTreeMap<String, Entry>> {
        let body: Value = serde_json::from_slice(bytes).ok()?;
        if body.get("version")?.as_u64()? != Self::VERSION {
            return None;
        }
        body.get("files")?
            .as_object()?
            .iter()
            .map(|(path, entry)| Some((path.clone(), Entry::from_json(entry)?)))
            .collect()
    }
}

impl Entry {
    fn to_json(&self) -> Value {
        let modified = self
            .stamp
            .modified
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|since| json!([since.as_secs(), since.subsec_nanos()]));
        json!({
            "size": self.stamp.size,
            "modified": modified,
            "blake3": self.blake3,
        })
    }

    fn from_json(value: &Value) -> Option<Self> {
        let modified = match value.get("modified")? {
            Value::Null => None,
            Value::Array(parts) => match parts.as_slice() {
                [secs, nanos] => {
                    let nanos = u32::try_from(nanos.as_u64()?).ok()?;
                    Some(UNIX_EPOCH + Duration::new(secs.as_u64()?, nanos))
                }
                _ => return None,
            },
            _ => return None,
        };
        let blake3 = value.get("blake3")?.as_str()?;
        if blake3.len() != 64 || !blake3.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        Some(Self {
            stamp: FileStamp {
                size: value.get("size")?.as_u64()?,
                modified,
            },
            blake3: blake3.to_string(),
        })
    }
}
