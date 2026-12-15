//! Platform abstraction layer separating desktop and embedded TV (LG webOS 3.5) backends.

use std::path::Path;

#[cfg(feature = "webos")]
pub mod webos;

/// OpenGL / OpenGL ES capabilities negotiated by the active windowing shell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GraphicsCapabilities {
    pub gl_es_version: (u8, u8),
    pub vendor: String,
    pub renderer: String,
}

/// Application directory contract across desktop and webOS platforms.
pub trait PlatformPaths {
    fn config_dir(&self) -> &Path;
    fn state_dir(&self) -> &Path;
    fn cache_dir(&self) -> &Path;
}

/// Authenticated encryption sealer for durable credential storage.
pub trait CredentialSealer: Send + Sync {
    fn seal(&self, secret: &[u8], context: &[u8]) -> Result<Vec<u8>, String>;
    fn unseal(&self, sealed: &[u8], context: &[u8]) -> Result<Vec<u8>, String>;
}

/// Power and screensaver inhibition contract.
pub trait PowerInhibitor: Send + Sync {
    fn set_keep_awake(&self, active: bool, reason: &str);
}
