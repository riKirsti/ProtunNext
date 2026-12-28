#![cfg(unix)]

use protun_next::api::{cache::MemoryCache, connection::*};
use std::{
    sync::{Mutex, mpsc},
    time::Duration,
};

const WAIT: Duration = Duration::from_secs(4);
const LOGIN: &str = "https://login.example.test/session?destination=vpn";

fn offline_connection() -> Connection {
    Connection::unix_connect(
        InitialConnectionConfig {
            peers: Vec::new(),
            network_available: false,
            pcap_file: None,
            connection_mode: ConnectionMode::NoLocalAgent {
                wg_private_key: Some(WgClientPrivateKey([7; 32])),
            },
            sni_strategy: SniStrategy::Random,
            coordination: None,
        },
        None,
        Box::new(|_| {}),
        Box::new(|_| {}),
        None,
        Box::new(MemoryCache::default()),
    )
}

struct Detector {
    configure: mpsc::Sender<Option<CaptivePortalCanary>>,
    release: Option<Mutex<mpsc::Receiver<()>>>,
    detected: mpsc::Sender<String>,
}

impl CaptivePortalHost for Detector {
    fn configure_canary(&self, canary: Option<CaptivePortalCanary>) {
        self.configure.send(canary).unwrap();
        if let Some(release) = &self.release {
            let _ = release.lock().unwrap().recv_timeout(WAIT);
        }
    }

    fn on_captive_portal_detected(&self, captive_portal_url: String) {
        self.detected.send(captive_portal_url).unwrap();
    }
}

#[test]
fn selected_canary_reaches_host_detector() {
    for canary in [
        None,
        Some(CaptivePortalCanary::Apple),
        Some(CaptivePortalCanary::Google),
        Some(CaptivePortalCanary::Firefox),
        Some(CaptivePortalCanary::Microsoft),
    ] {
        let connection = offline_connection();
        let (configure, selection) = mpsc::channel();
        let (detected, _urls) = mpsc::channel();
        let host = Detector {
            configure,
            release: None,
            detected,
        };

        assert!(connection.configure_captive_portal(canary, Box::new(host)));
        assert_eq!(selection.recv_timeout(WAIT).unwrap(), canary);
    }
}

#[test]
fn portal_url_reaches_host_callback_while_tunnel_is_offline() {
    let connection = offline_connection();
    assert!(!connection.report_captive_portal(LOGIN.into()));
    let (configure, selection) = mpsc::channel();
    let (detected, urls) = mpsc::channel();
    let (resume, release) = mpsc::channel();
    let host = Detector {
        configure,
        release: Some(Mutex::new(release)),
        detected,
    };

    assert!(connection.configure_captive_portal(None, Box::new(host)));
    assert_eq!(selection.recv_timeout(WAIT).unwrap(), None);
    assert!(connection.report_captive_portal(LOGIN.into()));
    assert!(!connection.report_captive_portal("https://other.example.test/".into()));
    resume.send(()).unwrap();

    assert_eq!(urls.recv_timeout(WAIT).unwrap(), LOGIN);
    connection.disconnect_and_wait();
    assert!(!connection.report_captive_portal(LOGIN.into()));
    assert_eq!(urls.try_recv(), Err(mpsc::TryRecvError::Disconnected));
}

#[test]
fn portal_registration_and_utf8_byte_limits() {
    let connection = offline_connection();
    let (configure, selection) = mpsc::channel();
    let (detected, urls) = mpsc::channel();
    let host = || {
        Box::new(Detector {
            configure: configure.clone(),
            release: None,
            detected: detected.clone(),
        })
    };
    assert!(connection.configure_captive_portal(None, host()));
    assert_eq!(selection.recv_timeout(WAIT).unwrap(), None);
    assert!(!connection.configure_captive_portal(Some(CaptivePortalCanary::Apple), host()));
    assert!(!connection.report_captive_portal(String::new()));
    let limit = format!("{LOGIN}{}", "a".repeat(8192 - LOGIN.len() - 2));
    assert!(!connection.report_captive_portal(format!("{limit}\u{20ac}")));
    let accepted = format!("{limit}\u{e9}");
    assert!(connection.report_captive_portal(accepted.clone()));
    assert_eq!(urls.recv_timeout(WAIT).unwrap(), accepted);
    connection.disconnect_and_wait();
    assert!(!connection.configure_captive_portal(None, host()));
}
