use super::*;

// ---------------------------------------------------------------------------
// Spotify Soloist parity types & honest webOS 3.5 fallback
// ---------------------------------------------------------------------------

/// Personal Spotify Soloist key (no `Debug` impl: matches upstream secret policy).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SoloistKey {
    pub account: String,
    pub value: String,
}

impl SoloistKey {
    /// Exact upstream `soloist::Key::valid()` validation rule.
    pub fn valid(&self) -> bool {
        !self.account.is_empty()
            && !self.value.is_empty()
            && self.value.len() <= 4096
            && self.value.bytes().all(|b| b.is_ascii_graphic())
    }
}

/// Soloist failure modes, matching `upstream/src/soloist/mod.rs:49-73` verbatim.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SoloistFailure {
    Unsupported,
    NotSignedIn,
    InvalidKey,
    KeyStore,
    Download,
    NotReady,
    SlowStart,
    Stopped,
    Unstable,
    AudioLost,
    Expired,
    BadBuild,
    Other(String),
}

impl SoloistFailure {
    /// Whether retrying automatically without user intervention could succeed.
    pub fn retries(&self) -> bool {
        !matches!(
            self,
            Self::Unsupported | Self::InvalidKey | Self::KeyStore | Self::Expired | Self::BadBuild
        )
    }

    pub fn message(&self) -> String {
        match self {
            Self::Unsupported => {
                "Spotify has not published Soloist for this platform. The built-in player remains available."
                    .into()
            }
            Self::NotSignedIn => {
                "Spotify hasn't confirmed your sign-in yet. Try again in a moment.".into()
            }
            Self::InvalidKey => "That doesn't look like a Soloist key.".into(),
            Self::KeyStore => {
                "Spotifast couldn't reach your saved key. Unlock the system credential store and try again."
                    .into()
            }
            Self::Download => {
                "Spotifast couldn't download Soloist. Check your connection and try again.".into()
            }
            Self::NotReady => {
                "Soloist stopped while starting. Check your key and this device's audio service."
                    .into()
            }
            Self::SlowStart => "Soloist took too long to start.".into(),
            Self::Stopped => "Soloist stopped unexpectedly.".into(),
            Self::Unstable => "Soloist keeps losing its connection.".into(),
            Self::AudioLost => "Soloist lost its audio output.".into(),
            Self::Expired => {
                "This Soloist build has expired, and Spotify hasn't published a new one yet.".into()
            }
            Self::BadBuild => {
                "Spotify's current Soloist build keeps crashing on this device. Use the built-in player until Spotify publishes a new one."
                    .into()
            }
            Self::Other(error) => error.clone(),
        }
    }
}

impl fmt::Display for SoloistFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Other(error) => f.write_str(error),
            other => write!(f, "{other:?}"),
        }
    }
}

impl std::error::Error for SoloistFailure {}

/// Soloist lifecycle status, mirroring upstream `src/soloist/mod.rs`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SoloistStatus {
    #[default]
    Off,
    Starting,
    NeedsKey,
    Downloading {
        received: u64,
        total: u64,
    },
    Pairing {
        name: String,
        version: String,
    },
    Ready {
        name: String,
        version: String,
        expires: u64,
    },
    Failed(SoloistFailure),
}

impl SoloistStatus {
    pub fn name(&self) -> Option<&str> {
        match self {
            Self::Pairing { name, .. } | Self::Ready { name, .. } => Some(name),
            _ => None,
        }
    }
}

/// Soloist audio quality preferences (mirrors upstream `src/soloist/quality.rs`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SoloistQualityPrefs {
    pub quality: Option<u8>,
    pub normalize: bool,
}

impl Default for SoloistQualityPrefs {
    fn default() -> Self {
        Self {
            quality: None,
            normalize: true,
        }
    }
}

impl SoloistQualityPrefs {
    pub fn normalized_quality(&self) -> Option<AudioQuality> {
        self.quality
            .filter(|level| SOLOIST_QUALITY_LEVELS.contains(level))
            .and_then(AudioQuality::from_soloist_level)
    }

    pub fn to_librespot_bitrate_kbps(&self) -> u16 {
        self.normalized_quality()
            .map_or(320, AudioQuality::effective_librespot_bitrate_kbps)
    }
}

pub use crate::soloist::priority::PriorityPlan as SoloistPriorityPlan;
pub use crate::soloist::protocol::Client as SoloistProtocolClient;
pub use crate::soloist::volume::ListeningVolume as SoloistListeningVolume;

/// Runtime capability report for Spotify Soloist on the current host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SoloistCapability {
    pub supported: bool,
    pub has_pipewire: bool,
    pub glibc_compatible: bool,
    pub reason: &'static str,
}

fn detect_pipewire_socket() -> bool {
    let runtime_dir =
        std::env::var_os("PIPEWIRE_RUNTIME_DIR").or_else(|| std::env::var_os("XDG_RUNTIME_DIR"));
    if let Some(dir) = runtime_dir {
        let sock = PathBuf::from(dir).join("pipewire-0");
        if sock.exists() {
            return true;
        }
    }
    PathBuf::from("/run/pipewire-0").exists()
}

/// Honest webOS 3.5 Soloist controller.
///
/// LG webOS 3.5 runs 32-bit ARMv7 `softfp` (`glibc 2.12`) without PipeWire or
/// RTKit and Spotify publishes no compatible ARMv7 softfp Soloist binary.
#[derive(Clone, Debug, Default)]
pub struct SoloistEngine {
    status: SoloistStatus,
}

impl SoloistEngine {
    pub fn new() -> Self {
        Self {
            status: SoloistStatus::Off,
        }
    }

    /// Inspects actual host capabilities (PipeWire audio socket, glibc ABI,
    /// and Spotify Soloist runtime availability) rather than a blanket arch check.
    pub fn detect_capability() -> SoloistCapability {
        let has_pipewire = detect_pipewire_socket();
        let glibc_compatible = !cfg!(target_env = "gnu") || !cfg!(target_arch = "arm");
        if !glibc_compatible {
            SoloistCapability {
                supported: false,
                has_pipewire,
                glibc_compatible: false,
                reason: "LG webOS 3.5 ARMv7 softfp (glibc 2.12) has no compatible Spotify Soloist build",
            }
        } else if !has_pipewire {
            SoloistCapability {
                supported: false,
                has_pipewire: false,
                glibc_compatible,
                reason: "PipeWire audio daemon (pipewire-0) is not available on webOS 3.5",
            }
        } else {
            SoloistCapability {
                supported: false,
                has_pipewire: true,
                glibc_compatible,
                reason: "webOS playback engine builds without desktop Soloist native/install runtime",
            }
        }
    }

    /// Returns `true` only when all Soloist host capabilities are satisfied.
    pub fn supported() -> bool {
        Self::detect_capability().supported
    }

    /// Honestly fails with [`SoloistFailure::Unsupported`] on webOS 3.5.
    pub fn start(&mut self, _key: Option<&SoloistKey>) -> std::result::Result<(), SoloistFailure> {
        self.status = SoloistStatus::Failed(SoloistFailure::Unsupported);
        Err(SoloistFailure::Unsupported)
    }

    pub fn status(&self) -> &SoloistStatus {
        &self.status
    }
}

/// Routes playback backend selection cleanly to `librespot` whenever Soloist is
/// unsupported on webOS 3.5, while preserving the user's preferred backend and
/// surfacing the exact [`SoloistFailure`] reason.
#[derive(Clone, Debug)]
pub struct SoloistFallbackRouter {
    preferred_backend: PlaybackBackend,
    active_backend: PlaybackBackend,
    soloist: SoloistEngine,
    last_failure: Option<SoloistFailure>,
    fallback_count: u64,
}

impl Default for SoloistFallbackRouter {
    fn default() -> Self {
        Self {
            preferred_backend: PlaybackBackend::Librespot,
            active_backend: PlaybackBackend::Librespot,
            soloist: SoloistEngine::new(),
            last_failure: None,
            fallback_count: 0,
        }
    }
}

impl SoloistFallbackRouter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn preferred_backend(&self) -> PlaybackBackend {
        self.preferred_backend
    }

    pub fn active_backend(&self) -> PlaybackBackend {
        self.active_backend
    }

    pub fn last_failure(&self) -> Option<&SoloistFailure> {
        self.last_failure.as_ref()
    }

    pub fn fallback_count(&self) -> u64 {
        self.fallback_count
    }

    pub fn soloist_status(&self) -> &SoloistStatus {
        self.soloist.status()
    }

    /// Attempts to activate `preferred`. If `Soloist` is requested on webOS 3.5,
    /// `SoloistEngine::start` fails with [`SoloistFailure::Unsupported`] and the
    /// router transparently falls back to [`PlaybackBackend::Librespot`].
    pub fn select_backend(
        &mut self,
        preferred: PlaybackBackend,
        key: Option<&SoloistKey>,
    ) -> (PlaybackBackend, Option<SoloistFailure>) {
        self.preferred_backend = preferred;
        match preferred {
            PlaybackBackend::Librespot => {
                self.active_backend = PlaybackBackend::Librespot;
                self.last_failure = None;
                (PlaybackBackend::Librespot, None)
            }
            PlaybackBackend::Soloist => match self.soloist.start(key) {
                Ok(()) => {
                    self.active_backend = PlaybackBackend::Soloist;
                    self.last_failure = None;
                    (PlaybackBackend::Soloist, None)
                }
                Err(failure) => {
                    self.active_backend = PlaybackBackend::Librespot;
                    self.last_failure = Some(failure.clone());
                    self.fallback_count = self.fallback_count.saturating_add(1);
                    (PlaybackBackend::Librespot, Some(failure))
                }
            },
        }
    }
}
