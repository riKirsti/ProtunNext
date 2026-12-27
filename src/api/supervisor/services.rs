//! Connection-scoped authorization for local services.
use super::*;
use std::{collections::HashMap, sync::atomic::AtomicU64};

mod captive_portal;
pub use captive_portal::{CaptivePortalCanary, CaptivePortalHost};
pub(super) use captive_portal::PortalCommand;

#[cfg(feature = "control-plane")]
mod portal;
#[cfg(feature = "control-plane")]
pub(crate) use portal::Portal;

#[derive(Clone)]
pub(super) struct Gate {
    pub(super) services: Arc<Services>,
    pub(super) sender: mpsc::Sender<Command>,
}
type Reply = Box<dyn FnOnce(bool) + Send>;
type Peer = (PvpnClientLocalServiceKind, IpAddress, u16);
static NEXT: AtomicU64 = AtomicU64::new(1);
const TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Default)]
pub(super) struct Services(Mutex<State>);
#[derive(Default)]
struct State {
    closed: bool,
    dns: Option<LocalServiceDns>,
    pending: HashMap<u64, (Peer, Reply)>,
    portal: captive_portal::PendingPortal,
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

#[derive(Clone)]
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

struct Ticket(Request);
impl Ticket {
    fn current(&self) -> bool {
        Instant::now() < self.0.deadline && !self.0.services.0.lock().unwrap().closed
    }
}
impl Drop for Ticket {
    fn drop(&mut self) {
        self.0.services.0.lock().unwrap().pending.remove(&self.0.id);
    }
}
impl Gate {
    fn ask(&self, peer: Peer, reply: Reply) -> Option<Ticket> {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let mut state = self.services.0.lock().unwrap();
        if state.closed || state.pending.len() >= 64 || state.pending.values().any(|p| p.0 == peer)
        {
            return None;
        }
        state.pending.insert(id, (peer, reply));
        drop(state);
        let request = Request {
            id,
            deadline: Instant::now() + TIMEOUT,
            services: self.services.clone(),
        };
        let ticket = Ticket(request);
        self.sender.send(Command::Service(ticket.0.clone())).ok()?;
        Some(ticket)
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
        let (tx, rx) = mpsc::channel();
        let gate = Gate {
            services: self.services.clone(),
            sender: self.sender.clone(),
        };
        let Some(ticket) = gate.ask(
            (service, peer_ip, peer_port),
            Box::new(move |ok| {
                let _ = tx.send(ok);
            }),
        ) else {
            return false;
        };
        rx.recv_timeout(TIMEOUT).unwrap_or(false) && ticket.current()
    }
    /// A unique request ID prevents late replies from authorizing a reused socket address.
    pub fn local_service_decide_connection_accepted(&self, request_id: u64, decision: bool) {
        if let Some((_, reply)) = self.services.0.lock().unwrap().pending.remove(&request_id) {
            reply(decision);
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
        let connection = Connection::spawn_control(None, false, move |commands, _| {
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
