// Copyright AGNTCY Contributors (https://github.com/agntcy)
// SPDX-License-Identifier: Apache-2.0

//! Unix domain sockets on Windows (AF_UNIX, Windows 10 1803 and later).
//!
//! tokio has no AF_UNIX type on Windows, so the sockets come from
//! `uds_windows` and are polled by the `async-io` reactor.

use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::windows::io::{AsRawSocket, AsSocket, BorrowedSocket};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use async_io::Async;
use futures::Stream;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

/// The socket path of a `unix://` endpoint: `unix://C:\dir\slim.sock` and
/// `unix:///C:/dir/slim.sock` name the same file.
pub(crate) fn socket_path(endpoint: &str) -> PathBuf {
    let path = endpoint.strip_prefix("unix://").unwrap_or(endpoint);
    let path = match path.as_bytes() {
        [b'/', drive, b':', ..] if drive.is_ascii_alphabetic() => &path[1..],
        _ => path,
    };
    PathBuf::from(path.replace('/', "\\"))
}

pub(crate) struct UnixStream(Async<uds_windows::UnixStream>);

impl UnixStream {
    pub(crate) async fn connect(path: &Path) -> io::Result<Self> {
        let path = path.to_owned();
        let stream = tokio::task::spawn_blocking(move || uds_windows::UnixStream::connect(path))
            .await
            .map_err(io::Error::other)??;
        Ok(Self(Async::new(stream)?))
    }
}

impl tonic::transport::server::Connected for UnixStream {
    type ConnectInfo = ();

    fn connect_info(&self) -> Self::ConnectInfo {}
}

impl AsyncRead for UnixStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        loop {
            match self.0.get_ref().read(buf.initialize_unfilled()) {
                Ok(read) => {
                    buf.advance(read);
                    return Poll::Ready(Ok(()));
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                    ready!(self.0.poll_readable(cx))?
                }
                Err(err) => return Poll::Ready(Err(err)),
            }
        }
    }
}

impl AsyncWrite for UnixStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        loop {
            match self.0.get_ref().write(buf) {
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                    ready!(self.0.poll_writable(cx))?
                }
                result => return Poll::Ready(result),
            }
        }
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(self.0.get_ref().shutdown(Shutdown::Write))
    }
}

/// `uds_windows::UnixListener` implements `AsRawSocket` but not `AsSocket`,
/// which `async-io` requires.
struct Listener(uds_windows::UnixListener);

impl AsSocket for Listener {
    fn as_socket(&self) -> BorrowedSocket<'_> {
        // SAFETY: the socket is owned by `self.0` and lives as long as `self`.
        unsafe { BorrowedSocket::borrow_raw(self.0.as_raw_socket()) }
    }
}

/// Listen on `path`, yielding each accepted connection.
pub(crate) fn incoming(
    path: &Path,
) -> io::Result<impl Stream<Item = io::Result<UnixStream>> + Send + 'static> {
    let listener = Async::new(Listener(uds_windows::UnixListener::bind(path)?))?;
    Ok(futures::stream::unfold(listener, |listener| async move {
        let accepted = listener
            .read_with(|listener| listener.0.accept())
            .await
            .and_then(|(stream, _)| Ok(UnixStream(Async::new(stream)?)));
        Some((accepted, listener))
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn socket_path_accepts_both_separators() {
        let expected = PathBuf::from(r"C:\dir\slim.sock");
        assert_eq!(socket_path(r"unix://C:\dir\slim.sock"), expected);
        assert_eq!(socket_path("unix:///C:/dir/slim.sock"), expected);
        assert_eq!(socket_path("unix://C:/dir/slim.sock"), expected);
    }

    #[tokio::test]
    async fn a_client_reaches_the_listener() {
        use futures::StreamExt;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("slim.sock");
        let mut incoming = Box::pin(incoming(&path).unwrap());

        let server = tokio::spawn(async move {
            let mut stream = incoming.next().await.unwrap().unwrap();
            stream.write_all(b"hello").await.unwrap();
            stream.shutdown().await.unwrap();
        });

        let mut client = UnixStream::connect(&path).await.unwrap();
        let mut received = String::new();
        client.read_to_string(&mut received).await.unwrap();
        server.await.unwrap();
        assert_eq!(received, "hello");
    }
}
