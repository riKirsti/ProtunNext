use super::{Connection, Services};
use crate::api::supervisor::Command;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Enum))]
pub enum CaptivePortalCanary {
    Apple,
    Google,
    Firefox,
    Microsoft,
}

/// Callbacks run on the connection's control thread. Schedule probe I/O on the
/// host's network executor and report detections for the current uplink only.
#[cfg_attr(feature = "uniffi", uniffi::export(callback_interface))]
pub trait CaptivePortalHost: Send + Sync {
    /// `None` leaves the detector at its default.
    fn configure_canary(&self, canary: Option<CaptivePortalCanary>);
    /// The detector's URL is passed through for the application to display.
    fn on_captive_portal_detected(&self, captive_portal_url: String);
}

#[derive(Default)]
pub(super) struct PendingPortal {
    registered: bool,
    detection_queued: bool,
}

pub(in crate::api::supervisor) enum PortalCommand {
    Configure(
        Arc<Services>,
        Option<CaptivePortalCanary>,
        Box<dyn CaptivePortalHost>,
    ),
    Detected(Arc<Services>, String),
}

impl PortalCommand {
    pub(in crate::api::supervisor) fn deliver(self, host: &mut Option<Box<dyn CaptivePortalHost>>) {
        match self {
            Self::Configure(services, canary, next) => {
                let open = !services.0.lock().unwrap().closed;
                if open {
                    next.configure_canary(canary);
                    *host = Some(next);
                }
            }
            Self::Detected(services, url) => {
                let open = {
                    let mut state = services.0.lock().unwrap();
                    state.portal.detection_queued = false;
                    !state.closed
                };
                if open && let Some(host) = host {
                    host.on_captive_portal_detected(url);
                }
            }
        }
    }
}

#[cfg_attr(feature = "uniffi", uniffi::export)]
impl Connection {
    /// Registers the detector and detection callback once for this connection.
    /// Returns false if already registered or the connection is closed.
    pub fn configure_captive_portal(
        &self,
        canary: Option<CaptivePortalCanary>,
        host: Box<dyn CaptivePortalHost>,
    ) -> bool {
        let mut state = self.services.0.lock().unwrap();
        if state.closed || state.portal.registered {
            return false;
        }
        let command = PortalCommand::Configure(self.services.clone(), canary, host);
        let sent = self.sender.send(Command::CaptivePortal(command));
        state.portal.registered = sent.is_ok();
        drop(state);
        sent.is_ok()
    }

    /// Called by the host detector. At most one detection waits for delivery.
    /// Returns false when unavailable, busy, or given an empty or oversized URL.
    pub fn report_captive_portal(&self, captive_portal_url: String) -> bool {
        if captive_portal_url.is_empty() || captive_portal_url.len() > 8192 {
            return false;
        }
        let mut state = self.services.0.lock().unwrap();
        if state.closed || !state.portal.registered || state.portal.detection_queued {
            return false;
        }
        let command = PortalCommand::Detected(self.services.clone(), captive_portal_url);
        state.portal.detection_queued = self.sender.send(Command::CaptivePortal(command)).is_ok();
        state.portal.detection_queued
    }
}
