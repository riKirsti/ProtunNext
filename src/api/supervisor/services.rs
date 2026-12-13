//! Connection-scoped authorization for host-provided local services.
use super::*;
use std::{collections::HashMap, sync::atomic::AtomicU64};

type Peer = (PvpnClientLocalServiceKind, IpAddress, u16);
static NEXT: AtomicU64 = AtomicU64::new(1);
const TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Default)]
pub(super) struct Services(Mutex<State>);
#[derive(Default)]
struct State {
    closed: bool,
    dns: Option<LocalServiceDns>,
    pending: HashMap<u64, (Peer, mpsc::Sender<bool>)>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(feature = "uniffi", derive(uniffi::Record))]
pub struct LocalServiceDns {
    pub ip: IpAddress,
    pub port: u16,
}

impl Services {
    pub(super) fn close(&self) {
        let mut state = self.0.lock().unwrap();
        state.closed = true;
        state.pending.clear();
        state.dns = None;
    }
}

pub(crate) struct Request {
    id: u64,
    services: Arc<Services>,
    deadline: Instant,
}

impl Request {
    pub(super) fn deliver(self, emit: impl FnOnce(Event)) {
        let peer = self
            .services
            .0
            .lock()
            .unwrap()
            .pending
            .get(&self.id)
            .map(|item| item.0);
        if let Some((service, peer_ip, peer_port)) = peer.filter(|_| Instant::now() < self.deadline)
        {
            emit(Event::LocalServiceAuthorizationRequested {
                request_id: self.id,
                service,
                peer_ip,
                peer_port,
            });
        }
    }
}

#[cfg_attr(feature = "uniffi", uniffi::export)]
impl Connection {
    /// Called by a host listener on a separate thread. Deny on timeout or shutdown.
    pub fn authorize_local_service(
        &self,
        service: PvpnClientLocalServiceKind,
        peer_ip: IpAddress,
        peer_port: u16,
    ) -> bool {
        let deadline = Instant::now() + TIMEOUT;
        let peer = (service, peer_ip, peer_port);
        let (tx, rx) = mpsc::channel();
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        {
            let mut state = self.services.0.lock().unwrap();
            if state.closed
                || state.pending.len() >= 64
                || state.pending.values().any(|v| v.0 == peer)
            {
                return false;
            }
            state.pending.insert(id, (peer, tx));
        }
        let sent = self
            .sender
            .send(Command::Service(Request {
                id,
                services: self.services.clone(),
                deadline,
            }))
            .is_ok();
        let allowed = sent
            && rx
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap_or(false);
        let mut state = self.services.0.lock().unwrap();
        state.pending.remove(&id);
        allowed && !state.closed && Instant::now() < deadline
    }
    /// A unique request ID prevents late replies from authorizing a reused socket address.
    pub fn local_service_decide_connection_accepted(&self, request_id: u64, decision: bool) {
        if let Some((_, reply)) = self.services.0.lock().unwrap().pending.remove(&request_id) {
            let _ = reply.send(decision);
        }
    }
    pub fn local_service_set_out_of_tunnel_dns_server(
        &self,
        dns_server_ip: IpAddress,
        dns_server_port: u16,
    ) {
        let mut state = self.services.0.lock().unwrap();
        if !state.closed {
            state.dns = (dns_server_port != 0).then_some(LocalServiceDns {
                ip: dns_server_ip,
                port: dns_server_port,
            });
        }
    }
    pub fn local_service_dns_server(&self) -> Option<LocalServiceDns> {
        self.services.0.lock().unwrap().dns
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const KIND: PvpnClientLocalServiceKind = PvpnClientLocalServiceKind::OutOfTunnelProxy;
    fn ip() -> IpAddress {
        IpAddress(std::net::Ipv4Addr::LOCALHOST.into())
    }
    fn setup() -> (Arc<Connection>, mpsc::Receiver<u64>) {
        let (tx, rx) = mpsc::channel();
        let connection = Connection::spawn_control(None, false, move |commands| {
            while let Ok(Command::Service(request)) = commands.recv() {
                request.deliver(|event| {
                    let Event::LocalServiceAuthorizationRequested {
                        request_id,
                        service,
                        peer_ip,
                        peer_port,
                    } = event
                    else {
                        panic!()
                    };
                    assert_eq!((service, peer_ip, peer_port), (KIND, ip(), 1234));
                    tx.send(request_id).unwrap();
                });
            }
        });
        (Arc::new(connection), rx)
    }
    fn ask(c: &Arc<Connection>) -> JoinHandle<bool> {
        let c = c.clone();
        thread::spawn(move || c.authorize_local_service(KIND, ip(), 1234))
    }
    #[test]
    fn dns_is_connection_scoped() {
        let (c, _) = setup();
        c.local_service_set_out_of_tunnel_dns_server(ip(), 53);
        assert_eq!(
            c.local_service_dns_server(),
            Some(LocalServiceDns { ip: ip(), port: 53 })
        );
        c.disconnect();
        assert_eq!(c.local_service_dns_server(), None);
    }
    #[test]
    fn forwards_peer_and_honors_allow_and_deny() {
        let (c, rx) = setup();
        for allow in [true, false] {
            let result = ask(&c);
            let id = rx.recv_timeout(TIMEOUT).unwrap();
            assert!(!c.authorize_local_service(KIND, ip(), 1234));
            c.local_service_decide_connection_accepted(id, allow);
            assert_eq!(result.join().unwrap(), allow);
        }
    }
    #[test]
    fn timeout_reuse_and_shutdown_fail_closed() {
        let (c, rx) = setup();
        let first = ask(&c);
        let old = rx.recv_timeout(TIMEOUT).unwrap();
        assert!(!first.join().unwrap());
        let next = ask(&c);
        let new = rx.recv_timeout(TIMEOUT).unwrap();
        assert_ne!(old, new);
        c.local_service_decide_connection_accepted(old, true);
        c.local_service_decide_connection_accepted(new, false);
        assert!(!next.join().unwrap());
        let last = ask(&c);
        rx.recv_timeout(TIMEOUT).unwrap();
        c.disconnect();
        assert!(!last.join().unwrap());
    }
}
