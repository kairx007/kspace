use std::collections::HashMap;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

/// Remembers what was found out about folders, so that threads sharing it find
/// out each only once.
pub(crate) struct Memo<T>(Mutex<HashMap<PathBuf, Arc<OnceLock<T>>>>);

impl<T> Default for Memo<T> {
    fn default() -> Self {
        Self(Mutex::default())
    }
}

impl<T> Memo<T> {
    /// Other folders can be looked up while `find_out` runs.
    pub(crate) fn get(&self, folder: &Path, find_out: impl FnOnce() -> T) -> Known<T> {
        let mut folders = self.0.lock().expect("no panics while looking up");
        let known = match folders.get(folder) {
            Some(known) => Arc::clone(known),
            None => Arc::clone(folders.entry(folder.into()).or_default()),
        };
        drop(folders);
        known.get_or_init(find_out);
        Known(known)
    }
}

pub(crate) struct Known<T>(Arc<OnceLock<T>>);

impl<T> Deref for Known<T> {
    type Target = T;

    fn deref(&self) -> &T {
        self.0.get().expect("set before this was made")
    }
}
