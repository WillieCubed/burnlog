//! In-memory cache of serialized API responses, valid only for the exact on-disk inputs that
//! produced them.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::SystemTime;

use axum::body::Bytes;

use crate::ApiFilter;

/// Enough for every cached route across several date and device filters, while a long-lived server
/// still holds only a few megabytes of JSON.
pub(crate) const MAX_ENTRIES: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct FileStamp {
    path: PathBuf,
    modified: SystemTime,
    len: u64,
}

impl FileStamp {
    /// Returns `None` for an empty file as well as a missing one, because SQLite creates and
    /// removes a zero-length WAL as connections open and close without any data changing.
    fn read(path: &Path) -> Option<Self> {
        let meta = std::fs::metadata(path).ok()?;
        if meta.len() == 0 {
            return None;
        }
        Some(Self {
            path: path.to_path_buf(),
            modified: meta.modified().ok()?,
            len: meta.len(),
        })
    }
}

/// State of every file a cached response is computed from.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct InputStamps {
    index: Option<FileStamp>,
    wal: Option<FileStamp>,
    manifest: Option<FileStamp>,
    rules: Option<FileStamp>,
}

impl InputStamps {
    pub(crate) fn read(
        index_path: &Path,
        manifest_path: Option<&Path>,
        rules_path: Option<&Path>,
    ) -> Self {
        let mut wal_path = OsString::from(index_path);
        wal_path.push("-wal");
        Self {
            index: FileStamp::read(index_path),
            wal: FileStamp::read(Path::new(&wal_path)),
            manifest: manifest_path.and_then(FileStamp::read),
            rules: rules_path.and_then(FileStamp::read),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct CacheKey {
    pub(crate) route: &'static str,
    pub(crate) filter: ApiFilter,
    pub(crate) inputs: InputStamps,
}

#[derive(Default)]
struct Inner {
    /// Ordered from least to most recently used.
    entries: VecDeque<(CacheKey, Bytes)>,
    generation: u64,
}

/// Bounded least-recently-used cache of JSON response bodies.
#[derive(Default)]
pub(crate) struct ResponseCache {
    inner: Mutex<Inner>,
}

impl ResponseCache {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Identifies the period between two clears. Read it before computing a response.
    pub(crate) fn generation(&self) -> u64 {
        self.lock().generation
    }

    pub(crate) fn get(&self, key: &CacheKey) -> Option<Bytes> {
        let mut inner = self.lock();
        let position = inner.entries.iter().position(|(k, _)| k == key)?;
        let entry = inner.entries.remove(position)?;
        let body = entry.1.clone();
        inner.entries.push_back(entry);
        Some(body)
    }

    /// Stores `body` unless the cache was cleared after the caller read `generation`.
    ///
    /// A refresh can change pricing without changing any stamped file, so a response that was
    /// already being computed when the refresh finished would otherwise be served as current.
    pub(crate) fn insert(&self, key: CacheKey, body: Bytes, generation: u64) {
        let mut inner = self.lock();
        if inner.generation != generation {
            return;
        }
        inner.entries.retain(|(k, _)| *k != key);
        while inner.entries.len() >= MAX_ENTRIES {
            inner.entries.pop_front();
        }
        inner.entries.push_back((key, body));
    }

    pub(crate) fn clear(&self) {
        let mut inner = self.lock();
        inner.entries.clear();
        inner.generation += 1;
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.lock().entries.len()
    }
}
