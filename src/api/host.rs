use crate::api::account_os::Clock;
use futures::{
    AsyncRead, AsyncWrite,
    task::{LocalFutureObj, LocalSpawn, SpawnError},
};
use muon::rt;
use std::{
    io,
    net::SocketAddr,
    pin::Pin,
    task::{Context, Poll},
};

#[derive(Clone, Copy)]
pub(crate) struct Executor;
impl LocalSpawn for Executor {
    fn spawn_local_obj(&self, future: LocalFutureObj<'static, ()>) -> Result<(), SpawnError> {
        tokio::task::spawn_local(future);
        Ok(())
    }
}
#[derive(Debug, Default, Clone)]
pub(crate) struct Host {
    clock: Clock,
    network: HostNetwork,
}
impl rt::OperatingSystem for Host {
    type Time = Clock;
    type TcpConnector = HostNetwork;
    type Resolver = HostNetwork;
    fn get_time_capabilities(&self) -> &Clock {
        &self.clock
    }
    fn get_tcp_connector(&self) -> &HostNetwork {
        &self.network
    }
    fn get_resolver(&self) -> &HostNetwork {
        &self.network
    }
}
#[derive(Debug, Default, Clone)]
pub(crate) struct HostNetwork;
impl rt::Resolve for HostNetwork {
    type Err = io::Error;
    async fn resolve(&self, host: &str) -> io::Result<Vec<std::net::IpAddr>> {
        Ok(tokio::net::lookup_host((host, 443))
            .await?
            .map(|address| address.ip())
            .collect())
    }
}
impl rt::TcpConnect for HostNetwork {
    type Socket = Stream;
    type Err = io::Error;
    async fn tcp_connect(&self, address: SocketAddr) -> io::Result<Stream> {
        Ok(Stream(tokio::net::TcpStream::connect(address).await?))
    }
}
pub(crate) struct Stream(tokio::net::TcpStream);
impl AsyncRead for Stream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        let mut buffer = tokio::io::ReadBuf::new(bytes);
        match tokio::io::AsyncRead::poll_read(Pin::new(&mut self.0), cx, &mut buffer) {
            Poll::Ready(Ok(())) => Poll::Ready(Ok(buffer.filled().len())),
            Poll::Ready(Err(error)) => Poll::Ready(Err(error)),
            Poll::Pending => Poll::Pending,
        }
    }
}
impl AsyncWrite for Stream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        tokio::io::AsyncWrite::poll_write(Pin::new(&mut self.0), cx, bytes)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        tokio::io::AsyncWrite::poll_flush(Pin::new(&mut self.0), cx)
    }
    fn poll_close(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        tokio::io::AsyncWrite::poll_shutdown(Pin::new(&mut self.0), cx)
    }
}
