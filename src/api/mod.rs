//! Host contracts and account management for the independent packet engine.
#[cfg(feature = "local-agent")]
pub mod account;
#[cfg(feature = "local-agent")]
pub(crate) mod account_material;
#[cfg(feature = "local-agent")]
pub(crate) mod account_os;
mod agent_connection_info;
#[cfg(feature = "local-agent")]
pub mod agent_state;
pub mod cache;
pub mod capture;
#[cfg(any(unix, windows))]
pub(crate) mod capture_worker;
#[cfg(feature = "local-agent")]
pub mod cert_refresh;
pub mod coordination;
#[cfg(feature = "control-plane")]
mod fragments;
#[cfg(feature = "local-agent")]
pub(crate) mod host;
#[cfg(feature = "control-plane")]
pub mod internal;
pub mod keys;
#[cfg(feature = "control-plane")]
pub(crate) mod local_http;
pub mod logger;
#[cfg(any(unix, windows))]
pub(crate) mod supervisor;
#[cfg(feature = "test_utils")]
pub mod test_utils;
pub mod types;
pub mod connection {
    #[cfg(any(unix, windows))]
    pub use super::supervisor::{
        CaptivePortalCanary, CaptivePortalHost, Connection, LocalServiceDns,
    };
    pub use super::types::*;
}
#[cfg(unix)]
pub mod connection_unix {
    pub use super::types::SocketProtector;
}
pub mod state {
    pub use super::types::{
        AgentConnectionWaitReason, ConnectionState, DisconnectReason, InterfaceError,
        InterfaceState, PeerConnectionInfo, PeerConnectionWaitReason, Protocol, VpnState,
    };
}
pub mod events {
    #[cfg(any(unix, windows))]
    pub use super::supervisor::CaptivePortalHost;
    pub use super::types::{
        ApiEndpoint, CaptureStopReason, ErrorEvent, Event, LocalAgentSettingType,
        PvpnClientLocalServiceKind,
    };
}
pub mod local_agent {
    pub use super::agent_connection_info::UserIspEndpoint;
    pub use super::types::{
        AgentConnectionInfo, Coordinates, LocalAgentSettings, NetshieldLevel, Restriction,
        WaitJail, WaitJailReason,
    };
}

#[cfg(windows)]
pub mod windows;
