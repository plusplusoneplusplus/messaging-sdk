use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// How long and how much history a store keeps. The default keeps 90 days
/// or 1 GiB, whichever limit is hit first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Retention {
    pub max_age: Duration,
    pub max_bytes: u64,
}

impl Default for Retention {
    fn default() -> Self {
        Self { max_age: Duration::from_secs(90 * 24 * 60 * 60), max_bytes: 1 << 30 }
    }
}

/// A database key from the platform key store (Keychain on iOS and macOS,
/// Credential Manager or DPAPI on Windows). No `Debug`; zeroed on drop.
pub struct StoreKey(Vec<u8>);

impl StoreKey {
    pub fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }
    pub fn bytes(&self) -> &[u8] {
        &self.0
    }
}

impl Drop for StoreKey {
    fn drop(&mut self) {
        for byte in self.0.iter_mut() {
            // Volatile so the wipe is not optimized away.
            unsafe { std::ptr::write_volatile(byte, 0) };
        }
    }
}

/// Supplies the database key. The host owns where the key lives and creates
/// it on first use; the store never writes it anywhere.
pub trait KeyProvider: Send + Sync {
    fn database_key(&self) -> crate::Result<StoreKey>;
}

/// What the app gives a persistent backend when it opens a store.
#[derive(Clone)]
pub struct StoreHost {
    /// Directory the store owns. iOS: the app's (or app group's) Application
    /// Support folder, with file protection that allows reads after first
    /// unlock; macOS: `~/Library/Application Support/<app>`; Windows:
    /// `%LOCALAPPDATA%\<app>`; a server: its data directory.
    pub directory: PathBuf,
    /// Set to encrypt the store with a key from the platform key store. Unset
    /// means the store relies on OS file protection.
    pub key: Option<Arc<dyn KeyProvider>>,
    pub retention: Retention,
}

impl StoreHost {
    pub fn new(directory: impl Into<PathBuf>) -> Self {
        Self { directory: directory.into(), key: None, retention: Retention::default() }
    }
}

impl fmt::Debug for StoreHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoreHost")
            .field("directory", &self.directory)
            .field("encrypted", &self.key.is_some())
            .field("retention", &self.retention)
            .finish()
    }
}
