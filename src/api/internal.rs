//! Private control sockets use a separate TCP/IP stack. Ordinary TUN data does
//! not traverse this stack. Only explicitly registered control flows are demuxed.
use crate::{Error, Result};
use futures::{AsyncRead, AsyncWrite};
use proton_boringtun::proton_os_interface::{lock::strict::Strict, rand::SeedableRng};
use proton_vpn_netstack::{
    NetworkConfig, NetworkConfigV4, NetworkConfigV6, NetworkInterface, NetworkStack,
    TransportFactory,
    error::DeviceReadError,
    socket::{AsyncTcpConnect, ConnectedUdpSocket, TcpStream},
};
use rand_chacha::ChaCha20Rng;
use std::{
    collections::HashMap,
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll, Wake},
    time::Duration,
};

const PRIVILEGED: [u16; 16] = [4, 6, 8, 10, 12, 14, 15, 16, 26, 28, 30, 32, 34, 36, 40, 60];
// pvpnclient 4.4.1 conntrack.rs ENTRY_TIMEOUT, including idle customer TCP.
const FLOW_TIMEOUT: Duration = Duration::from_secs(15 * 60);
fn flow_now() -> Duration {
    #[cfg(any(unix, windows))]
    {
        crate::platform::boottime().expect("supported continuous monotonic clock")
    }
    #[cfg(not(any(unix, windows)))]
    {
        static ORIGIN: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        ORIGIN.get_or_init(std::time::Instant::now).elapsed()
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PacketDisposition {
    Private,
    Customer,
    Untracked,
    Drop,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Origin {
    Control,
    Customer,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Flow {
    origin: Origin,
    protocol: u8,
    local: SocketAddr,
    remote: SocketAddr,
}
type Reply = (u8, IpAddr, u16, SocketAddr);
impl Flow {
    fn reply(self, wire: u16) -> Reply {
        (self.protocol, self.local.ip(), wire, self.remote)
    }
}
struct Mapping {
    flow: Flow,
    expires: Option<Duration>,
    wire: u16,
    next: u16,
    prev: u16,
}
#[derive(Default)]
struct Flows {
    outgoing: HashMap<Flow, usize>,
    replies: Vec<Mapping>,
    // Reply bucket chains use one-based indices. Zero ends a chain.
    heads: Vec<u16>,
    earliest: Option<Duration>,
}
impl Flows {
    const LINEAR: usize = 16;
    const CAPACITY: usize = 4096;
    const BUCKETS: usize = Self::CAPACITY * 2;
    // The bucket only accelerates lookup. Every match checks the entire reply tuple.
    fn bucket((_, _, wire, remote): Reply) -> usize {
        let addr = match remote.ip() {
            IpAddr::V4(ip) => u32::from(ip),
            IpAddr::V6(ip) => ip
                .segments()
                .into_iter()
                .fold(0u32, |h, n| h.rotate_left(5) ^ u32::from(n)),
        };
        let ports = u32::from(wire) << 16 | u32::from(remote.port());
        ((addr ^ ports).wrapping_mul(0x9e3779b9) >> (u32::BITS - Self::BUCKETS.ilog2())) as usize
    }

    fn outgoing(&self, flow: &Flow) -> Option<usize> {
        if self.heads.is_empty() {
            self.replies.iter().position(|m| m.flow == *flow)
        } else {
            self.outgoing.get(flow).copied()
        }
    }
    fn index(&mut self, i: usize) {
        let m = &mut self.replies[i];
        if let Some(at) = m.expires {
            self.earliest = Some(self.earliest.unwrap_or(at).min(at));
        }
        if self.heads.is_empty() {
            return;
        }
        self.outgoing.insert(m.flow, i);
        m.prev = 0;
        let next = std::mem::replace(
            &mut self.heads[Self::bucket(m.flow.reply(m.wire))],
            (i + 1) as u16,
        );
        m.next = next;
        if next != 0 {
            self.replies[usize::from(next) - 1].prev = (i + 1) as u16;
        }
    }
    fn unlink(&mut self, i: usize) {
        let m = &self.replies[i];
        let next = m.next;
        let prev = m.prev;
        if prev == 0 {
            self.heads[Self::bucket(m.flow.reply(m.wire))] = next;
        } else {
            self.replies[usize::from(prev) - 1].next = next;
        }
        if next != 0 {
            self.replies[usize::from(next) - 1].prev = prev;
        }
    }
    fn remove(&mut self, i: usize) {
        if self.heads.is_empty() {
            self.replies.swap_remove(i);
            return;
        }
        let last = self.replies.len() - 1;
        self.unlink(i);
        if i != last {
            self.unlink(last);
        }
        let removed = self.replies.swap_remove(i);
        self.outgoing.remove(&removed.flow);
        if i != last {
            self.index(i);
        }
    }
    fn expire(&mut self, now: Duration) {
        if self.earliest.is_none_or(|at| at > now) {
            return;
        }
        self.earliest = None;
        // Reverse order means the entry moved into a hole was already checked.
        for i in (0..self.replies.len()).rev() {
            if let Some(at) = self.replies[i].expires {
                if at <= now {
                    self.remove(i);
                } else {
                    self.earliest = Some(self.earliest.unwrap_or(at).min(at));
                }
            }
        }
    }
    #[inline]
    fn find(&self, key: Reply) -> Option<usize> {
        let matches = |m: &Mapping| {
            m.wire == key.2
                && m.flow.protocol == key.0
                && m.flow.remote == key.3
                && m.flow.local.ip() == key.1
        };
        if self.replies.len() <= Self::LINEAR {
            return self.replies.iter().position(matches);
        }
        let mut link = *self.heads.get(Self::bucket(key))?;
        while link != 0 {
            let i = usize::from(link - 1);
            let m = &self.replies[i];
            if matches(m) {
                return Some(i);
            }
            link = m.next;
        }
        None
    }
    fn insert(&mut self, flow: Flow, wire: u16, expires: Option<Duration>) -> Result<()> {
        if self.replies.len() >= Self::CAPACITY
            || !reserved(wire)
            || self.find(flow.reply(wire)).is_some()
        {
            return Err(Error::Full);
        }
        if let Some(i) = self.outgoing(&flow) {
            // A new socket may reuse a local tuple while its old lease is draining.
            if expires.is_some() || self.replies[i].expires.is_none() {
                return Err(Error::Full);
            }
            self.remove(i);
        }
        if self.heads.is_empty() && self.replies.len() == Self::LINEAR {
            self.heads.resize(Self::BUCKETS, 0);
            for i in 0..self.replies.len() {
                self.index(i);
            }
        }
        self.replies.push(Mapping {
            flow,
            wire,
            expires,
            next: 0,
            prev: 0,
        });
        self.index(self.replies.len() - 1);
        Ok(())
    }
    fn incoming(&mut self, parsed: &Parsed, now: Duration) -> Option<(u16, Origin)> {
        let m = if self.replies.len() <= Self::LINEAR {
            self.replies.iter_mut().find(|m| {
                m.wire == parsed.destination_port
                    && m.flow.protocol == parsed.protocol
                    && m.flow.remote == SocketAddr::new(parsed.source, parsed.source_port)
                    && m.flow.local.ip() == parsed.destination
            })?
        } else {
            let i = self.find((
                parsed.protocol,
                parsed.destination,
                parsed.destination_port,
                SocketAddr::new(parsed.source, parsed.source_port),
            ))?;
            &mut self.replies[i]
        };
        if let Some(expiry) = &mut m.expires {
            if *expiry <= now {
                return None;
            }
            // The timestamp can predate a lease release that took the lock first.
            *expiry = (*expiry).max(now + FLOW_TIMEOUT);
        }
        Some((m.flow.local.port(), m.flow.origin))
    }
}
#[derive(Clone)]
pub struct InternalConnector {
    pub(crate) portal: Option<super::supervisor::services::Portal>,
    addresses: crate::addressing::Addresses,
    factory: TransportFactory,
    flows: Arc<Mutex<Flows>>,
}
impl std::fmt::Debug for InternalConnector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("InternalConnector")
    }
}
pub struct InternalNetwork {
    addresses: crate::addressing::Addresses,
    interface: NetworkInterface,
    flows: Arc<Mutex<Flows>>,
    fragments: super::fragments::FragmentRoutes,
}
impl std::fmt::Debug for InternalNetwork {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("InternalNetwork")
    }
}
impl InternalNetwork {
    pub fn might_send(packet: &[u8]) -> bool {
        transport(packet).is_some_and(|p| reserved(p.source_port))
    }
    pub fn might_receive(packet: &[u8]) -> bool {
        super::fragments::FragmentRoutes::later(packet)
            || transport(packet).is_some_and(|p| reserved(p.destination_port))
    }
    pub fn next_wakeup(&self, now: Duration) -> Option<Duration> {
        use proton_vpn_netstack::Deadline;
        self.interface
            .next_deadline(now.as_nanos().min(u64::MAX as u128) as u64)
    }
    pub fn new(
        now: Duration,
        wake: impl Wake + Send + Sync + 'static,
    ) -> Result<(InternalConnector, Self)> {
        Self::with_addresses(now, wake, Default::default())
    }
    pub fn with_addresses(
        now: Duration,
        wake: impl Wake + Send + Sync + 'static,
        addresses: crate::addressing::Addresses,
    ) -> Result<(InternalConnector, Self)> {
        let mut seed = [0; 32];
        getrandom::fill(&mut seed).map_err(|e| Error::Protocol(e.to_string()))?;
        let v4 = NetworkConfigV4::new(addresses.v4(2), 24, Some(addresses.v4(1)))
            .with_second_addr(addresses.v4(3), 24);
        let v6 = NetworkConfigV6::new(addresses.v6(2), 112, Some(addresses.v6(1)))
            .with_second_addr(addresses.v6(3), 112);
        let mut stack = NetworkStack::builder()
            .with_time(now.as_millis().min(i64::MAX as u128) as i64)
            .with_config(NetworkConfig::Both(v4, v6))
            .with_rng(ChaCha20Rng::from_seed(seed))
            .with_mtu(1420)
            .with_tcp_rx_buffer_size(65536)
            .with_tcp_tx_buffer_size(65536)
            .build::<Strict>();
        stack.register_waker(wake);
        let (factory, interface) = stack.into_sides();
        let flows = Arc::new(Mutex::new(Flows::default()));
        Ok((
            InternalConnector {
                portal: None,
                addresses,
                factory,
                flows: flows.clone(),
            },
            Self {
                addresses,
                interface,
                flows,
                fragments: Default::default(),
            },
        ))
    }
    pub fn read_packet(&mut self, output: &mut [u8], now: Duration) -> Result<Option<usize>> {
        let n = match self
            .interface
            .read_packet(output, now.as_micros().min(i64::MAX as u128) as i64)
        {
            Ok(n) => n,
            Err(DeviceReadError::WouldBlock) => return Ok(None),
            Err(_) => return Err(Error::Invalid("internal stack packet capacity")),
        };
        if local_service_source_with(&output[..n], self.addresses) {
            return Ok(Some(n));
        }
        let Some(parsed) = transport(&output[..n]) else {
            // The upstream drops locally generated non-TCP/UDP traffic. A
            // private UDP port-unreachable must not terminate the whole VPN.
            return Ok(None);
        };
        let flow = Flow {
            origin: Origin::Control,
            protocol: parsed.protocol,
            local: SocketAddr::new(parsed.source, parsed.source_port),
            remote: SocketAddr::new(parsed.destination, parsed.destination_port),
        };
        let mappings = self.flows.lock().unwrap_or_else(|e| e.into_inner());
        let Some(index) = mappings.outgoing(&flow) else {
            return Ok(None);
        };
        rewrite_port(
            &mut output[..n],
            parsed.offset,
            parsed.protocol,
            true,
            mappings.replies[index].wire,
        );
        Ok(Some(n))
    }
    /// True means the packet belongs to a registered private socket, never TUN.
    pub fn receive(&mut self, packet: &mut [u8], now: Duration) -> Result<bool> {
        Ok(matches!(
            self.receive_routed(packet, now)?,
            PacketDisposition::Private | PacketDisposition::Drop
        ))
    }
    pub fn receive_routed(
        &mut self,
        packet: &mut [u8],
        now: Duration,
    ) -> Result<PacketDisposition> {
        if let Some(owner) = self.fragments.lookup(packet, now) {
            if owner == PacketDisposition::Private {
                self.deliver_private(packet, now);
            }
            return Ok(owner);
        }
        let Some(parsed) = transport(packet) else {
            return Ok(PacketDisposition::Untracked);
        };
        if !reserved(parsed.destination_port) {
            return Ok(PacketDisposition::Untracked);
        }
        let flow_time = flow_now();
        let mapping = self
            .flows
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .incoming(&parsed, flow_time);
        let Some((original, origin)) = mapping else {
            // pvpnclient conntrack.rs: a new Tunnel-origin flow belongs to the
            // private stack, not the customer. Only SYN without ACK creates TCP.
            if (parsed.protocol == 6 && packet[parsed.offset + 13] & 0x12 != 0x02)
                || self.reserve_inbound(&parsed, flow_time).is_err()
            {
                self.fragments
                    .remember(packet, now, PacketDisposition::Drop);
                return Ok(PacketDisposition::Drop);
            }
            self.fragments
                .remember(packet, now, PacketDisposition::Private);
            self.deliver_private(packet, now);
            return Ok(PacketDisposition::Private);
        };
        let owner = if origin == Origin::Control {
            PacketDisposition::Private
        } else {
            PacketDisposition::Customer
        };
        self.fragments.remember(packet, now, owner);
        rewrite_port(packet, parsed.offset, parsed.protocol, false, original);
        if origin == Origin::Customer {
            return Ok(PacketDisposition::Customer);
        }
        self.deliver_private(packet, now);
        Ok(PacketDisposition::Private)
    }
    fn reserve_inbound(&mut self, parsed: &Parsed, now: Duration) -> Result<()> {
        let mut flows = self.flows.lock().unwrap_or_else(|e| e.into_inner());
        flows.expire(now);
        let flow = Flow {
            origin: Origin::Control,
            protocol: parsed.protocol,
            local: SocketAddr::new(parsed.destination, parsed.destination_port),
            remote: SocketAddr::new(parsed.source, parsed.source_port),
        };
        flows.insert(flow, parsed.destination_port, Some(now + FLOW_TIMEOUT))
    }
    fn deliver_private(&mut self, packet: &[u8], now: Duration) {
        // This SDK method can only return WouldBlock. A full private receive
        // queue drops its packet; it must neither stop the whole VPN nor leak
        // an account/DNS response into the customer's TUN.
        if self
            .interface
            .write_packet(packet, now.as_micros().min(i64::MAX as u128) as i64)
            .is_err()
        {
            log::debug!("private receive queue full; packet dropped");
        }
    }
    /// Only the small upstream addressable port range needs connection tracking.
    /// Ordinary application ports bypass this map and its lock entirely.
    pub fn customer_outbound(&mut self, packet: &mut [u8]) -> Result<()> {
        let Some(parsed) = transport(packet) else {
            return Ok(());
        };
        if !reserved(parsed.source_port) {
            return Ok(());
        }
        let new_allowed = parsed.protocol != 6 || packet[parsed.offset + 13] & 0x12 == 0x02;
        let port = self.reserve_customer(&parsed, new_allowed)?;
        rewrite_port(packet, parsed.offset, parsed.protocol, true, port);
        Ok(())
    }
    fn reserve_customer(&mut self, parsed: &Parsed, new_allowed: bool) -> Result<u16> {
        let now = flow_now();
        let flow = Flow {
            origin: Origin::Customer,
            protocol: parsed.protocol,
            local: SocketAddr::new(parsed.source, parsed.source_port),
            remote: SocketAddr::new(parsed.destination, parsed.destination_port),
        };
        let mut flows = self.flows.lock().unwrap_or_else(|e| e.into_inner());
        let expires = Some(now + FLOW_TIMEOUT);
        if let Some(i) = flows.outgoing(&flow) {
            let m = &mut flows.replies[i];
            if m.expires.is_none_or(|expiry| expiry > now) {
                m.expires = m.expires.max(expires);
                return Ok(m.wire);
            }
        }
        if !new_allowed {
            return Err(Error::Invalid("untracked TCP without SYN"));
        }
        flows.expire(now);
        let wire = std::iter::once(flow.local.port())
            .chain(1000..=2000)
            .find(|&port| flows.find(flow.reply(port)).is_none())
            .ok_or(Error::Full)?;
        flows.insert(flow, wire, expires)?;
        Ok(wire)
    }
    pub fn receive_local(&mut self, packet: &[u8], now: Duration) -> Result<bool> {
        if !local_service_destination_with(packet, self.addresses) {
            return Ok(false);
        }
        self.deliver_private(packet, now);
        Ok(true)
    }
}
fn reserved(port: u16) -> bool {
    (1000..=2000).contains(&port) || PRIVILEGED.contains(&port)
}
struct Lease {
    flow: Flow,
    flows: Arc<Mutex<Flows>>,
}
impl Drop for Lease {
    fn drop(&mut self) {
        let mut flows = self.flows.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = flows.outgoing(&self.flow) {
            let at = flow_now() + FLOW_TIMEOUT;
            flows.replies[i].expires = Some(at);
            flows.earliest = Some(flows.earliest.unwrap_or(at).min(at));
        }
    }
}
impl InternalConnector {
    pub fn addresses(&self) -> crate::addressing::Addresses {
        self.addresses
    }
    fn lease(
        &self,
        flows: &mut Flows,
        protocol: u8,
        local: SocketAddr,
        remote: SocketAddr,
    ) -> io::Result<Lease> {
        let now = flow_now();
        let flow = Flow {
            origin: Origin::Control,
            protocol,
            local,
            remote,
        };
        flows.expire(now);
        let mut used = [false; 2001];
        for m in &flows.replies {
            used[usize::from(m.wire)] = true;
        }
        let wire = PRIVILEGED
            .into_iter()
            .chain(1000..=2000)
            .find(|&port| !used[usize::from(port)])
            .ok_or(io::ErrorKind::OutOfMemory)?;
        flows
            .insert(flow, wire, None)
            .map_err(|_| io::ErrorKind::OutOfMemory)?;
        Ok(Lease {
            flow,
            flows: self.flows.clone(),
        })
    }
    pub async fn connect(&self, address: SocketAddr) -> io::Result<TrackedStream> {
        let (stream, lease) = {
            // The SDK can emit SYN as soon as tcp_connect returns Pending.
            // Install its mapping under the same lock the reader uses, before
            // it can consume that first packet on another thread.
            let mut flows = self.flows.lock().unwrap_or_else(|e| e.into_inner());
            let stream = self
                .factory
                .tcp_connect(address)
                .map_err(io::Error::other)?;
            let lease = self.lease(&mut flows, 6, stream.local_addr(), address)?;
            (stream, lease)
        };
        let stream = AsyncTcpConnect::Pending(stream)
            .await
            .map_err(io::Error::other)?;
        Ok(TrackedStream {
            stream,
            _lease: lease,
        })
    }
    pub fn udp(&self, address: SocketAddr) -> io::Result<TrackedDatagram> {
        let mut flows = self.flows.lock().unwrap_or_else(|e| e.into_inner());
        let socket = self
            .factory
            .udp_bind(SocketAddr::new(
                if address.is_ipv4() {
                    IpAddr::V4(self.addresses.v4(2))
                } else {
                    IpAddr::V6(self.addresses.v6(2))
                },
                0,
            ))
            .map_err(io::Error::other)?;
        let lease = self.lease(&mut flows, 17, socket.local_addr(), address)?;
        Ok(TrackedDatagram {
            socket: socket.connect(address),
            _lease: lease,
        })
    }
    pub fn factory(&self) -> &TransportFactory {
        &self.factory
    }
}
pub struct TrackedStream {
    stream: TcpStream,
    _lease: Lease,
}
impl AsyncRead for TrackedStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}
impl AsyncWrite for TrackedStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }
    fn poll_close(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_close(cx)
    }
}
pub struct TrackedDatagram {
    socket: ConnectedUdpSocket,
    _lease: Lease,
}
impl TrackedDatagram {
    pub async fn send(&self, bytes: &[u8]) -> io::Result<()> {
        self.socket.send(bytes).await.map_err(Into::into)
    }
    pub async fn recv(&self, bytes: &mut [u8]) -> io::Result<usize> {
        self.socket.recv(bytes).await.map_err(Into::into)
    }
}
struct Parsed {
    source: IpAddr,
    destination: IpAddr,
    protocol: u8,
    source_port: u16,
    destination_port: u16,
    offset: usize,
}
fn transport(p: &[u8]) -> Option<Parsed> {
    let (source, destination, protocol, offset) = match p.first()? >> 4 {
        4 if p.len() >= 20 => {
            let offset = (p[0] & 15) as usize * 4;
            if offset < 20 || p.len() < offset || u16::from_be_bytes([p[6], p[7]]) & 0x1fff != 0 {
                return None;
            }
            (
                IpAddr::V4(Ipv4Addr::from(<[u8; 4]>::try_from(&p[12..16]).ok()?)),
                IpAddr::V4(Ipv4Addr::from(<[u8; 4]>::try_from(&p[16..20]).ok()?)),
                p[9],
                offset,
            )
        }
        6 if p.len() >= 40 => (
            IpAddr::V6(Ipv6Addr::from(<[u8; 16]>::try_from(&p[8..24]).ok()?)),
            IpAddr::V6(Ipv6Addr::from(<[u8; 16]>::try_from(&p[24..40]).ok()?)),
            p[6],
            40,
        ),
        _ => return None,
    };
    let minimum = match protocol {
        6 => 20,
        17 => 8,
        _ => return None,
    };
    if p.len() < offset + minimum {
        return None;
    }
    Some(Parsed {
        source,
        destination,
        protocol,
        offset,
        source_port: u16::from_be_bytes([p[offset], p[offset + 1]]),
        destination_port: u16::from_be_bytes([p[offset + 2], p[offset + 3]]),
    })
}
fn rewrite_port(p: &mut [u8], offset: usize, protocol: u8, source: bool, port: u16) {
    let at = offset + if source { 0 } else { 2 };
    let old = u16::from_be_bytes([p[at], p[at + 1]]);
    let check = offset + if protocol == 6 { 16 } else { 6 };
    let original = u16::from_be_bytes([p[check], p[check + 1]]);
    p[at..at + 2].copy_from_slice(&port.to_be_bytes());
    if protocol == 17 && original == 0 && p[0] >> 4 == 4 {
        return;
    }
    // RFC 1624 incremental checksum update; IP addresses/payload are unchanged.
    let mut sum = (!original as u32 & 0xffff) + (!old as u32 & 0xffff) + port as u32;
    while sum > 0xffff {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    let adjusted = !(sum as u16);
    let adjusted = if protocol == 17 && adjusted == 0 {
        0xffff
    } else {
        adjusted
    };
    p[check..check + 2].copy_from_slice(&adjusted.to_be_bytes());
}
pub fn local_service_source(p: &[u8]) -> bool {
    local_service_source_with(p, Default::default())
}
pub fn local_service_source_with(p: &[u8], addresses: crate::addressing::Addresses) -> bool {
    address_is_local(p, true, addresses)
}
pub fn local_service_destination(p: &[u8]) -> bool {
    local_service_destination_with(p, Default::default())
}
pub fn local_service_destination_with(p: &[u8], addresses: crate::addressing::Addresses) -> bool {
    address_is_local(p, false, addresses)
}
fn address_is_local(p: &[u8], source: bool, addresses: crate::addressing::Addresses) -> bool {
    match p.first().map(|b| b >> 4) {
        Some(4) if p.len() >= 20 => {
            let at = if source { 12 } else { 16 };
            p[at..at + 4] == addresses.v4(3).octets()
        }
        Some(6) if p.len() >= 40 => {
            let at = if source { 8 } else { 24 };
            p[at..at + 16] == addresses.v6(3).octets()
        }
        _ => false,
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reply_index_preserves_ownership_and_expires_both_directions() {
        let mut flows = Flows::default();
        let now = Duration::from_secs(42);
        for i in 0..4096u16 {
            let (local, remote) = if i % 2 == 0 {
                ("192.0.2.1", "198.51.100.1")
            } else {
                ("2001:db8::1", "2001:db8::2")
            };
            let flow = Flow {
                origin: if i % 4 < 2 {
                    Origin::Control
                } else {
                    Origin::Customer
                },
                protocol: if i % 8 < 4 { 6 } else { 17 },
                local: SocketAddr::new(local.parse().unwrap(), 1000 + i % 500),
                remote: SocketAddr::new(remote.parse().unwrap(), i + 1),
            };
            let wire = 1500 + i % 500;
            let deadline = if flow.origin == Origin::Control {
                now + FLOW_TIMEOUT
            } else {
                now
            };
            flows.insert(flow, wire, Some(deadline)).unwrap();
            let mut reply = Parsed {
                source: flow.remote.ip(),
                destination: flow.local.ip(),
                protocol: flow.protocol,
                source_port: flow.remote.port(),
                destination_port: wire,
                offset: 0,
            };
            assert_eq!(
                flows.incoming(&reply, Duration::ZERO),
                Some((flow.local.port(), flow.origin))
            );
            assert_eq!(
                flows.replies[flows.outgoing(&flow).unwrap()].expires,
                Some(deadline.max(FLOW_TIMEOUT))
            );
            reply.protocol ^= 1;
            assert_eq!(flows.incoming(&reply, Duration::ZERO), None);
            assert_eq!(flows.replies[flows.outgoing(&flow).unwrap()].wire, wire);
        }
        assert_eq!(flows.replies.len(), 4096);
        flows.expire(now);
        assert_eq!(flows.replies.len(), 4096);
        flows.expire(FLOW_TIMEOUT);
        assert_eq!(flows.replies.len(), 2048);
        flows.expire(now + FLOW_TIMEOUT);
        assert!(flows.replies.is_empty() && flows.outgoing.is_empty());
    }

    #[test]
    fn collisions_survive_partial_expiry_and_slot_reuse() {
        let mut flows = Flows::default();
        let base = Flow {
            origin: Origin::Customer,
            protocol: 17,
            local: "192.0.2.1:1000".parse().unwrap(),
            remote: "198.51.100.1:443".parse().unwrap(),
        };
        for round in 0..4 {
            let start = Duration::from_secs(round * 64);
            // Odd strides permute the slots while deadlines remain address-based.
            for slot in 0..64 {
                let i = 1 + ((slot * (round * 20 + 1)) % 64) as u8;
                let flow = Flow {
                    local: SocketAddr::new([192, 0, 2, i].into(), 1000),
                    ..base
                };
                flows
                    .insert(flow, 1000, Some(start + Duration::from_secs(u64::from(i))))
                    .unwrap();
            }
            for cutoff in 0..=64 {
                flows.expire(start + Duration::from_secs(cutoff));
                assert_eq!(flows.replies.len(), 64 - cutoff as usize);
                for i in 1..=64u8 {
                    let flow = Flow {
                        local: SocketAddr::new([192, 0, 2, i].into(), 1000),
                        ..base
                    };
                    let found = flows.find(flow.reply(1000));
                    assert_eq!(found.is_some(), u64::from(i) > cutoff);
                    assert_eq!(found, flows.outgoing(&flow));
                }
            }
        }
    }

    #[test]
    fn only_draining_lease_can_be_replaced_and_never_aliases_old_replies() {
        let mut flows = Flows::default();
        let flow = Flow {
            origin: Origin::Control,
            protocol: 6,
            local: "192.0.2.1:3000".parse().unwrap(),
            remote: "198.51.100.1:443".parse().unwrap(),
        };
        flows.insert(flow, 4, None).unwrap();
        assert!(flows.insert(flow, 6, None).is_err());
        assert!(
            flows
                .insert(
                    Flow {
                        origin: Origin::Customer,
                        ..flow
                    },
                    4,
                    Some(FLOW_TIMEOUT)
                )
                .is_err()
        );
        flows.replies[0].expires = Some(FLOW_TIMEOUT);
        flows.insert(flow, 6, None).unwrap();
        assert!(flows.find(flow.reply(4)).is_none());
        assert_eq!(flows.replies[flows.outgoing(&flow).unwrap()].wire, 6);
        flows.expire(FLOW_TIMEOUT);
        assert_eq!(flows.replies[flows.find(flow.reply(6)).unwrap()].flow, flow);
    }

    struct ForwardWake(std::task::Waker);
    impl Wake for ForwardWake {
        fn wake(self: Arc<Self>) {
            self.0.wake_by_ref();
        }
    }
    #[test]
    fn only_syn_can_create_customer_tcp_mapping_but_established_ack_retains_it() {
        let (_, mut router) = InternalNetwork::new(
            Duration::ZERO,
            ForwardWake(std::task::Waker::noop().clone()),
        )
        .unwrap();
        let mut packet = [0; 40];
        packet[0] = 0x45;
        packet[2..4].copy_from_slice(&40u16.to_be_bytes());
        packet[9] = 6;
        packet[12..16].copy_from_slice(&[10, 2, 0, 2]);
        packet[16..20].copy_from_slice(&[192, 0, 2, 1]);
        packet[20..22].copy_from_slice(&1000u16.to_be_bytes());
        packet[22..24].copy_from_slice(&443u16.to_be_bytes());
        packet[32] = 0x50;
        packet[33] = 0x10;
        assert!(router.customer_outbound(&mut packet).is_err());
        packet[33] = 0x12;
        assert!(router.customer_outbound(&mut packet).is_err());
        packet[33] = 0x02;
        router.customer_outbound(&mut packet).unwrap();
        packet[33] = 0x10;
        router.customer_outbound(&mut packet).unwrap();
        let mut entries = router.flows.lock().unwrap();
        assert_eq!(entries.replies.len(), 1);
        entries.replies[0].expires = Some(Duration::ZERO);
        drop(entries);
        assert!(router.customer_outbound(&mut packet).is_err());
    }
}
