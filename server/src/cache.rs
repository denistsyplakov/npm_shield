//! Disk cache of metadata and tarballs, limited by total size.
//!
//! Every write creates a file with a new random name. The file belongs to the cache only once
//! the database refers to it, so an interrupted write leaves at most an unreferenced file,
//! which is removed at the next start.

use std::{
    collections::HashSet,
    fs::{self, File},
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use tempfile::{NamedTempFile, TempPath};

use crate::db::{CacheEntry, CacheKind, Db};

const CACHE_DIR: &str = "cache";

#[derive(Clone)]
pub struct Cache {
    inner: Arc<Inner>,
}

struct Inner {
    db: Arc<Db>,
    dir: PathBuf,
    /// Total size of all entries: summing them up in the database on every write is slow.
    /// The lock also serializes all changes to the set of entries.
    size: Mutex<u64>,
}

/// A cached object and its open file, which stays readable even if the entry is evicted.
pub(crate) struct Hit {
    pub entry: CacheEntry,
    pub file: File,
}

/// A completely downloaded object that is not in the cache yet.
pub(crate) struct NewEntry {
    pub kind: CacheKind,
    pub key: String,
    pub file: NamedTempFile,
    pub size: u64,
    pub etag: Option<String>,
}

/// Location of an object on disk.
pub(crate) struct StoredFile {
    pub path: PathBuf,
    /// Set if the object did not fit into the cache: the file is deleted together with this value.
    _temporary: Option<TempPath>,
}

impl Cache {
    /// Opens the cache in `data_dir` and brings its files and database entries into agreement.
    pub fn open(data_dir: &Path, db: Arc<Db>) -> Result<Self> {
        let dir = data_dir.join(CACHE_DIR);
        clean_up(&dir, &db)
            .with_context(|| format!("не удалось подготовить каталог кэша {}", dir.display()))?;
        let inner = Inner {
            size: Mutex::new(db.cache_size()?),
            db,
            dir,
        };
        inner.enforce_limit()?;
        Ok(Self {
            inner: Arc::new(inner),
        })
    }

    /// Evicts entries over the limit; to be called after the limit is lowered.
    pub async fn enforce_limit(&self) {
        if let Err(error) = self.run(Inner::enforce_limit).await {
            eprintln!("Не удалось уменьшить кэш: {error:#}");
        }
    }

    /// Finds an object and marks it as used. A lost or damaged file is a miss.
    pub(crate) async fn lookup(
        &self,
        kind: CacheKind,
        key: &str,
        now: DateTime<Utc>,
    ) -> Result<Option<Hit>> {
        let key = key.to_owned();
        self.run(move |inner| inner.lookup(kind, &key, now)).await
    }

    pub(crate) async fn temp_file(&self) -> Result<NamedTempFile> {
        self.run(|inner| Ok(NamedTempFile::new_in(&inner.dir)?))
            .await
    }

    /// Adds an object or replaces the one with the same key, evicting others to make room.
    pub(crate) async fn store(&self, new: NewEntry, now: DateTime<Utc>) -> Result<StoredFile> {
        self.run(move |inner| inner.store(new, now)).await
    }

    pub(crate) async fn mark_validated(
        &self,
        kind: CacheKind,
        key: &str,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let key = key.to_owned();
        self.run(move |inner| Ok(inner.db.mark_cache_entry_validated(kind, &key, now)?))
            .await
    }

    pub(crate) async fn remove(&self, kind: CacheKind, key: &str) -> Result<()> {
        let key = key.to_owned();
        self.run(move |inner| inner.remove(&mut inner.size(), kind, &key))
            .await
    }

    pub(crate) fn path(&self, entry: &CacheEntry) -> PathBuf {
        self.inner.dir.join(&entry.file)
    }

    /// Runs blocking file and database work outside the async threads.
    async fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Inner) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let inner = self.inner.clone();
        tokio::task::spawn_blocking(move || work(&inner)).await?
    }
}

impl StoredFile {
    pub(crate) fn cached(path: PathBuf) -> Self {
        Self {
            path,
            _temporary: None,
        }
    }
}

impl Inner {
    // The size is updated only after the database, so it stays correct even after a panic.
    fn size(&self) -> MutexGuard<'_, u64> {
        self.size.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn lookup(&self, kind: CacheKind, key: &str, now: DateTime<Utc>) -> Result<Option<Hit>> {
        let Some(entry) = self.db.cache_entry(kind, key)? else {
            return Ok(None);
        };
        let file = match File::open(self.dir.join(&entry.file)) {
            Ok(file) => Some(file),
            Err(error) if error.kind() == ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        if let Some(file) = file
            && file.metadata()?.len() == entry.size
        {
            self.db.touch_cache_entry(kind, key, now)?;
            return Ok(Some(Hit { entry, file }));
        }
        self.remove(&mut self.size(), kind, key)?;
        Ok(None)
    }

    fn store(&self, new: NewEntry, now: DateTime<Utc>) -> Result<StoredFile> {
        // The database must never refer to a file whose data a power failure can still destroy.
        new.file.as_file().sync_all()?;
        let temp = new.file.into_temp_path();

        let mut size = self.size();
        let limit = self.db.settings()?.cache_limit_bytes();
        let Some(limit_for_others) = limit.checked_sub(new.size) else {
            return Ok(StoredFile {
                path: temp.to_path_buf(),
                _temporary: Some(temp),
            });
        };
        // Room is made in advance: the limit is never exceeded and the new entry is not evicted.
        self.remove(&mut size, new.kind, &new.key)?;
        self.evict(&mut size, limit_for_others)?;

        let file = temp
            .file_name()
            .and_then(|name| name.to_str())
            .context("некорректное имя временного файла")?
            .to_owned();
        let path = temp.keep()?;
        let saved = self.db.save_cache_entry(&CacheEntry {
            kind: new.kind,
            key: new.key,
            file,
            size: new.size,
            last_access_at: now,
            etag: new.etag,
            validated_at: Some(now),
        });
        if let Err(error) = saved {
            delete_file(&path);
            return Err(error.into());
        }
        *size += new.size;
        Ok(StoredFile::cached(path))
    }

    fn enforce_limit(&self) -> Result<()> {
        // The limit is read under the lock, so that a concurrent write cannot use the old one.
        let mut size = self.size();
        let limit = self.db.settings()?.cache_limit_bytes();
        self.evict(&mut size, limit)
    }

    /// Deletes the least recently used entries until the total size is within `limit`.
    fn evict(&self, size: &mut u64, limit: u64) -> Result<()> {
        while *size > limit {
            let entries = self.db.oldest_cache_entries()?;
            if entries.is_empty() {
                *size = 0;
            }
            for entry in entries {
                if *size <= limit {
                    break;
                }
                self.delete(size, &entry)?;
            }
        }
        Ok(())
    }

    fn remove(&self, size: &mut u64, kind: CacheKind, key: &str) -> Result<()> {
        match self.db.cache_entry(kind, key)? {
            Some(entry) => self.delete(size, &entry),
            None => Ok(()),
        }
    }

    fn delete(&self, size: &mut u64, entry: &CacheEntry) -> Result<()> {
        self.db.delete_cache_entry(entry.kind, &entry.key)?;
        *size = size.saturating_sub(entry.size);
        delete_file(&self.dir.join(&entry.file));
        Ok(())
    }
}

fn clean_up(dir: &Path, db: &Db) -> Result<()> {
    fs::create_dir_all(dir)?;
    let known = db.cache_files()?;
    let mut existing = HashSet::new();
    for item in fs::read_dir(dir)? {
        let item = item?;
        match item.file_name().into_string() {
            Ok(name) if known.contains(&name) => {
                existing.insert(name);
            }
            _ => delete_file(&item.path()),
        }
    }
    db.delete_cache_entries_without_files(&existing)?;
    Ok(())
}

/// A file that cannot be deleted does no harm: the next start tries again.
fn delete_file(path: &Path) {
    if let Err(error) = fs::remove_file(path)
        && error.kind() != ErrorKind::NotFound
    {
        eprintln!("Не удалось удалить файл {}: {error}", path.display());
    }
}
