//! Shared, bounded cache of indexed repository handles for browsing and downloads.
//!
//! Opening a repository derives its key (deliberately slow) and loading the index reads every
//! index file, so doing both for each tree request would make browsing unusable. A handle is
//! reused while (1) the repository configuration is unchanged and (2) the repository's index
//! files are the ones that were loaded: one listing request per use, so a backup, forget or
//! prune that changed the index is noticed. At most [`MAX_ENTRIES`] handles are kept and idle
//! ones are dropped after [`IDLE`]; each holds a full index plus Rustic's 32 MiB blob cache.
//!
//! All methods block: call them on blocking threads.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use uuid::Uuid;

use crate::engine::{EngineError, IndexedRepo};

pub const MAX_ENTRIES: usize = 2;
pub const IDLE: Duration = Duration::from_secs(300);

struct Entry {
    /// Repository configuration the handle was opened with.
    key: String,
    handle: Arc<IndexedRepo>,
    last_used: Instant,
}

#[derive(Default)]
pub struct ReadCache {
    entries: Mutex<HashMap<Uuid, Entry>>,
}

impl ReadCache {
    /// A current handle for repository `id` configured as `key`, opening one with `open`
    /// when there is none or it is stale.
    pub fn get<E: From<EngineError>>(
        &self,
        id: Uuid,
        key: &str,
        open: impl FnOnce() -> Result<IndexedRepo, E>,
    ) -> Result<Arc<IndexedRepo>, E> {
        let cached = {
            let mut map = self.entries.lock().expect("cache lock");
            match map.get_mut(&id) {
                Some(e) if e.key == key => {
                    e.last_used = Instant::now();
                    Some(e.handle.clone())
                }
                _ => None,
            }
        };
        if let Some(h) = cached {
            if h.is_current()? {
                return Ok(h);
            }
            tracing::debug!(repository = %id, "repository index changed; reloading");
            self.remove_if(id, &h);
        }
        let handle = Arc::new(open()?);
        let mut map = self.entries.lock().expect("cache lock");
        map.insert(
            id,
            Entry {
                key: key.to_string(),
                handle: handle.clone(),
                last_used: Instant::now(),
            },
        );
        while map.len() > MAX_ENTRIES {
            let oldest = map
                .iter()
                .min_by_key(|(_, e)| e.last_used)
                .map(|(k, _)| *k)
                .expect("non-empty");
            map.remove(&oldest);
        }
        Ok(handle)
    }

    fn remove_if(&self, id: Uuid, h: &Arc<IndexedRepo>) {
        let mut map = self.entries.lock().expect("cache lock");
        if map.get(&id).is_some_and(|e| Arc::ptr_eq(&e.handle, h)) {
            map.remove(&id);
        }
    }

    /// Drops the handle of a repository (configuration changed or removed).
    pub fn forget(&self, id: Uuid) {
        self.entries.lock().expect("cache lock").remove(&id);
    }

    /// Drops handles unused for [`IDLE`]. Requests still using one keep it alive until they end.
    pub fn evict_idle(&self) {
        self.entries
            .lock()
            .expect("cache lock")
            .retain(|_, e| e.last_used.elapsed() < IDLE);
    }

    pub fn len(&self) -> usize {
        self.entries.lock().expect("cache lock").len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}
