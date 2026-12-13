//! Independent packet engine. Control operations do not traverse the packet path.
//! See docs/development.md and the runtime requirements ledger for verification scope.
#[cfg(all(windows, not(target_arch = "x86_64")))]
compile_error!("Windows production builds require x86_64");
#[cfg(all(target_vendor = "apple", not(target_arch = "aarch64")))]
compile_error!("Apple production and simulator builds require ARM64");
#[cfg(all(
    target_os = "linux",
    not(any(target_arch = "x86_64", target_arch = "aarch64"))
))]
compile_error!("Linux production builds require x64 or ARM64");
#[cfg(feature = "uniffi")]
uniffi::setup_scaffolding!();
pub mod addressing;
#[cfg(feature = "local-agent")]
pub mod agent;
pub mod api;
#[cfg(feature = "local-agent")]
mod cert_refresh;
mod coordination;
mod utils {
    pub(crate) mod hash;
    #[cfg(feature = "local-agent")]
    pub(crate) mod time;
}
pub mod capture;
pub mod config;
#[cfg(any(unix, windows))]
pub mod connection;
pub mod control;
#[cfg(any(unix, windows))]
mod engine;
pub mod framing;
#[cfg(unix)]
pub mod linux;
#[cfg(any(target_os = "linux", target_os = "android"))]
mod linux_batch;
#[cfg(any(unix, windows))]
mod network;
#[cfg(any(unix, windows))]
mod path_probe;
#[cfg(unix)]
pub use linux as unix;
pub mod natpmp;
pub mod packet;
pub mod performance;
#[cfg(any(unix, windows))]
mod platform;
pub mod routing;
pub mod session;
pub mod stealth;
pub mod stream;
pub mod tls;
#[cfg(any(windows, target_vendor = "apple"))]
mod tls_buffered;
pub mod tls_unbuffered;
pub mod transport;
#[cfg(any(target_os = "linux", test))]
mod tun_coalesce;
#[cfg(unix)]
mod tun_device;
#[cfg(windows)]
#[path = "windows/tun.rs"]
mod tun_device;
pub mod virtual_policy;
#[cfg(windows)]
pub mod windows;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid input: {0}")]
    Invalid(&'static str),
    #[error("bounded buffer full")]
    Full,
    #[error("feature not implemented and verified: {0}")]
    Unsupported(&'static str),
    #[error("protocol operation failed: {0}")]
    Protocol(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}
pub type Result<T> = std::result::Result<T, Error>;
