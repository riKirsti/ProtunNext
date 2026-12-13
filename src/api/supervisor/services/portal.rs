//! Restricted sign-in service on the virtual interface. No host listener.
//! Only an approved connection may allocate an external socket or resolve a name.
use super::{Gate, PvpnClientLocalServiceKind, TIMEOUT};
use futures::{
    AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, StreamExt, stream::FuturesUnordered,
};
use hickory_proto::{
    op::{Message, MessageType, OpCode, Query, ResponseCode},
    rr::{Name, RData, RecordType},
};
use proton_vpn_netstack::TransportFactory;
use std::{
    io,
    net::{IpAddr, SocketAddr},
    time::Duration,
};
#[cfg(unix)]
use std::{os::fd::AsRawFd, sync::Arc};
use tokio::{
    net::{TcpSocket, TcpStream, UdpSocket},
    time::timeout,
};

#[derive(Clone)]
pub(crate) struct Portal {
    pub(in crate::api::supervisor) gate: Gate,
    #[cfg(unix)]
    pub(in crate::api::supervisor) protector: Option<Arc<dyn super::SocketProtector>>,
    #[cfg(windows)]
    pub(in crate::api::supervisor) excluded: u32,
}

impl Portal {
    pub(crate) async fn listen(self, factory: TransportFactory, ip: IpAddr) {
        let Ok(mut listener) = factory.tcp_bind(SocketAddr::new(ip, 1080)) else {
            log::warn!("cannot bind virtual sign-in service");
            return;
        };
        let mut active = FuturesUnordered::new();
        loop {
            tokio::select! {
                incoming=listener.accept()=>match incoming {
                    Ok((stream,peer)) if active.len()<32 => active.push(self.handle(stream,peer)),
                    Ok(_)=>(),
                    Err(_)=>break
                },
                _=active.next(),if !active.is_empty()=>()
            }
        }
    }

    async fn handle<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        mut stream: S,
        peer: SocketAddr,
    ) -> io::Result<()> {
        let (send, recv) = tokio::sync::oneshot::channel();
        let identity = (
            PvpnClientLocalServiceKind::OutOfTunnelProxy,
            peer.ip().into(),
            peer.port(),
        );
        let Some(ticket) = self.gate.ask(
            identity,
            Box::new(move |yes| {
                let _ = send.send(yes);
            }),
        ) else {
            return Ok(());
        };
        if !matches!(timeout(TIMEOUT, recv).await, Ok(Ok(true))) || !ticket.current() {
            return Ok(());
        }
        drop(ticket);
        let upstream = timeout(Duration::from_secs(15), self.negotiate(&mut stream)).await??;
        let (mut input, mut output) = stream.split();
        let (mut rx, mut tx) = upstream.into_split();
        let send = async {
            let mut data = [0; 8192];
            loop {
                let n = input.read(&mut data).await?;
                if n == 0 {
                    return tokio::io::AsyncWriteExt::shutdown(&mut tx).await;
                }
                tokio::io::AsyncWriteExt::write_all(&mut tx, &data[..n]).await?;
            }
        };
        let receive = async {
            let mut data = [0; 8192];
            loop {
                let n = tokio::io::AsyncReadExt::read(&mut rx, &mut data).await?;
                if n == 0 {
                    return output.close().await;
                }
                output.write_all(&data[..n]).await?;
                output.flush().await?;
            }
        };
        tokio::try_join!(send, receive)?;
        Ok(())
    }

    async fn negotiate<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        io: &mut S,
    ) -> io::Result<TcpStream> {
        let [v, n] = read(io).await?;
        if v != 5 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut bytes = [0u8; 255];
        let methods = &mut bytes[..usize::from(n)];
        io.read_exact(methods).await?;
        if !methods.contains(&0) {
            io.write_all(&[5, 255]).await?;
            io.flush().await?;
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        io.write_all(&[5, 0]).await?;
        io.flush().await?;
        let header = read::<4>(io).await?;
        let reply = match header {
            [5, 1, 0, kind @ 1..=4] if kind != 2 => self.dial(io, kind).await,
            [5, 1, 0, _] => Err(io::ErrorKind::InvalidData.into()),
            _ => Err(io::ErrorKind::Unsupported.into()),
        };
        let code = match &reply {
            Ok(_) => 0,
            Err(e) if e.kind() == io::ErrorKind::Unsupported => 7,
            Err(e) if e.kind() == io::ErrorKind::InvalidData => 8,
            Err(_) => 4,
        };
        io.write_all(&[5, code, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
        io.flush().await?;
        reply
    }

    async fn dial(&self, io: &mut (impl AsyncRead + Unpin), kind: u8) -> io::Result<TcpStream> {
        let ip = match kind {
            1 => IpAddr::from(read::<4>(io).await?),
            4 => IpAddr::from(read::<16>(io).await?),
            _ => {
                let [len] = read(io).await?;
                let mut bytes = [0u8; 255];
                let host = &mut bytes[..usize::from(len)];
                io.read_exact(host).await?;
                let host = std::str::from_utf8(host).map_err(|_| io::ErrorKind::InvalidData)?;
                self.resolve(host).await?
            }
        };
        let destination = SocketAddr::new(ip, u16::from_be_bytes(read(io).await?));
        let raw = self.socket(destination, socket2::Type::STREAM)?;
        TcpSocket::from_std_stream(raw.into())
            .connect(destination)
            .await
    }

    fn socket(&self, target: SocketAddr, kind: socket2::Type) -> io::Result<socket2::Socket> {
        let socket = socket2::Socket::new(socket2::Domain::for_address(target), kind, None)?;
        socket.set_nonblocking(true)?;
        #[cfg(unix)]
        if self
            .protector
            .as_ref()
            .is_some_and(|p| !p.protect_socket(socket.as_raw_fd()))
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        #[cfg(windows)]
        crate::windows::protect_service(&socket, target, self.excluded)?;
        Ok(socket)
    }

    async fn resolve(&self, host: &str) -> io::Result<IpAddr> {
        if let Ok(ip) = host.parse() {
            return Ok(ip);
        }
        let mut name = Name::from_ascii(host).map_err(|_| io::ErrorKind::InvalidInput)?;
        name.set_fqdn(true);
        let dns = self
            .gate
            .services
            .0
            .lock()
            .unwrap()
            .dns
            .ok_or(io::ErrorKind::NotConnected)?;
        let server = SocketAddr::new(dns.ip.0, dns.port);
        let raw = self.socket(server, socket2::Type::DGRAM)?;
        let local = if server.is_ipv4() {
            IpAddr::from([0; 4])
        } else {
            IpAddr::from([0; 16])
        };
        raw.bind(&SocketAddr::new(local, 0).into())?;
        let sock = UdpSocket::from_std(raw.into())?;
        sock.connect(server).await?;
        let mut data = [0u8; 4096];
        for kind in [RecordType::A, RecordType::AAAA] {
            let mut id = [0; 2];
            getrandom::fill(&mut id).map_err(|_| io::ErrorKind::Other)?;
            let id = u16::from_be_bytes(id);
            let mut q = Message::new(id, MessageType::Query, OpCode::Query);
            q.queries.push(Query::query(name.clone(), kind));
            q.metadata.recursion_desired = true;
            sock.send(&q.to_vec().map_err(|_| io::ErrorKind::InvalidInput)?)
                .await?;
            let n = timeout(Duration::from_secs(4), sock.recv(&mut data)).await??;
            let r = Message::from_vec(&data[..n]).map_err(|_| io::ErrorKind::InvalidData)?;
            if r.metadata.id != id
                || r.metadata.message_type != MessageType::Response
                || r.metadata.truncation
                || r.metadata.response_code != ResponseCode::NoError
                || r.queries != q.queries
            {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let mut owner = &name;
            for _ in 0..8 {
                let Some(answer) = r.answers.iter().find(|rr| {
                    rr.name == *owner
                        && matches!(rr.data, RData::CNAME(_) | RData::A(_) | RData::AAAA(_))
                }) else {
                    break;
                };
                match &answer.data {
                    RData::A(a) if kind == RecordType::A => return Ok(a.0.into()),
                    RData::AAAA(a) if kind == RecordType::AAAA => return Ok(a.0.into()),
                    RData::CNAME(other) => owner = &other.0,
                    _ => break,
                }
            }
        }
        Err(io::ErrorKind::NotFound.into())
    }
}

async fn read<const N: usize>(input: &mut (impl AsyncRead + Unpin)) -> io::Result<[u8; N]> {
    let mut value = [0; N];
    input.read_exact(&mut value).await?;
    Ok(value)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::api::supervisor::{Command, services::Services};
    use futures::io::Cursor;
    use std::sync::mpsc;
    struct Client {
        input: Cursor<Vec<u8>>,
        output: Vec<u8>,
    }
    impl AsyncRead for Client {
        fn poll_read(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
            buf: &mut [u8],
        ) -> std::task::Poll<io::Result<usize>> {
            std::pin::Pin::new(&mut self.input).poll_read(cx, buf)
        }
    }
    impl AsyncWrite for Client {
        fn poll_write(
            mut self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
            buf: &[u8],
        ) -> std::task::Poll<io::Result<usize>> {
            self.output.extend_from_slice(buf);
            std::task::Poll::Ready(Ok(buf.len()))
        }
        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }
        fn poll_close(
            self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<io::Result<()>> {
            self.poll_flush(cx)
        }
    }
    #[tokio::test(flavor = "current_thread")]
    async fn only_approved_virtual_clients_reach_a_protected_socket() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut wire = vec![5, 1, 0, 5, 1, 0, 1, 127, 0, 0, 1];
        wire.extend(listener.local_addr().unwrap().port().to_be_bytes());
        wire.extend(b"ping");
        let (sender, queue) = mpsc::channel();
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = hits.clone();
        let gate = Gate {
            sender,
            services: Arc::new(Services::default()),
        };
        let portal = Portal {
            gate,
            protector: Some(Arc::new(move |_| {
                counter.fetch_add(1, Ordering::Relaxed);
                true
            })),
        };
        for approved in [false, true] {
            let mut client = Client {
                input: Cursor::new(wire.clone()),
                output: vec![],
            };
            let auth = async {
                tokio::task::yield_now().await;
                let Command::Service(request) = queue.try_recv().unwrap() else {
                    panic!()
                };
                let (_, reply) = request
                    .services
                    .0
                    .lock()
                    .unwrap()
                    .pending
                    .remove(&request.id)
                    .unwrap();
                assert_eq!(hits.load(Ordering::Relaxed), 0);
                reply(approved);
                if approved {
                    let (mut stream, _) = listener.accept().await.unwrap();
                    let mut data = [0; 4];
                    tokio::io::AsyncReadExt::read_exact(&mut stream, &mut data)
                        .await
                        .unwrap();
                    assert_eq!(&data, b"ping");
                    tokio::io::AsyncWriteExt::write_all(&mut stream, b"pong")
                        .await
                        .unwrap();
                }
            };
            let exchange = async {
                tokio::join!(
                    portal.handle(&mut client, "10.2.0.2:4567".parse().unwrap()),
                    auth
                )
            };
            timeout(Duration::from_secs(3), exchange)
                .await
                .unwrap()
                .0
                .unwrap();
            assert_eq!(hits.load(Ordering::Relaxed), usize::from(approved));
            if approved {
                assert!(client.output.ends_with(b"pong"))
            } else {
                assert!(client.output.is_empty())
            }
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn configured_resolver_is_reused_and_rejects_unrelated_replies() {
        use hickory_proto::rr::{Record, rdata::A};
        let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = server.local_addr().unwrap();
        let portal = Portal {
            gate: Gate {
                sender: mpsc::channel().0,
                services: Arc::new(Services::default()),
            },
            protector: Some(Arc::new(|_| true)),
        };
        let host = "login.example.test";
        assert!(portal.resolve(host).await.is_err());
        portal.gate.services.0.lock().unwrap().dns = Some(super::super::LocalServiceDns {
            ip: addr.ip().into(),
            port: addr.port(),
        });
        for mismatch in [false, true, false] {
            let reply = async {
                let mut buf = [0; 512];
                let (n, peer) = server.recv_from(&mut buf).await.unwrap();
                let mut q = Message::from_vec(&buf[..n]).unwrap();
                assert_eq!(q.queries[0].name.to_string(), "login.example.test.");
                q.metadata.message_type = MessageType::Response;
                if mismatch {
                    q.metadata.id ^= 1
                }
                q.answers.push(Record::from_rdata(
                    q.queries[0].name.clone(),
                    1,
                    RData::A(A(std::net::Ipv4Addr::LOCALHOST)),
                ));
                server.send_to(&q.to_vec().unwrap(), peer).await.unwrap();
            };
            let (answer, _) = timeout(Duration::from_secs(3), async {
                tokio::join!(portal.resolve(host), reply)
            })
            .await
            .unwrap();
            if mismatch {
                assert!(answer.is_err())
            } else {
                assert_eq!(answer.unwrap(), addr.ip())
            }
        }
    }
}
