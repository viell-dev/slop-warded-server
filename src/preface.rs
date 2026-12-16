//! Keeping the HTTP/2 preface in one piece for Hyper.

use axum_server::accept::Accept;
use futures_util::{TryFutureExt, future::MapOk};
use std::{
    io,
    pin::Pin,
    task::{Context, Poll, ready},
};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

/// How every HTTP/2 connection begins (RFC 9113 section 3.4).
const PREFACE: &[u8; 24] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";

/// Gives Hyper the beginning of a connection once it is a whole HTTP/2 preface or cannot become
/// one.
///
/// hyper-util 0.1.22 reads a connection as HTTP/1 until Hyper finds the preface, which it does only
/// in one piece. A part of it that ends inside the version gets a 400, and a shutdown that comes
/// between two parts is forgotten. This can go when hyper-util waits for the whole preface again, as
/// it did before.
#[derive(Clone)]
pub(crate) struct WholePreface<A>(pub(crate) A);

type Wrap<I, S> = fn((I, S)) -> (Beginning<I>, S);

impl<A, I, S> Accept<I, S> for WholePreface<A>
where
    A: Accept<I, S>,
{
    type Stream = Beginning<A::Stream>;
    type Service = A::Service;
    type Future = MapOk<A::Future, Wrap<A::Stream, A::Service>>;

    fn accept(&self, stream: I, service: S) -> Self::Future {
        let wrap: Wrap<_, _> = |(stream, service)| (Beginning::new(stream), service);
        self.0.accept(stream, service).map_ok(wrap)
    }
}

/// A connection that keeps its first bytes back while more are needed to tell the protocol.
pub(crate) struct Beginning<I> {
    stream: I,
    undecided: bool,
    bytes: [u8; PREFACE.len()],
    /// How many of the bytes have been read.
    read: usize,
    /// How many of those have been passed on.
    passed: usize,
}

impl<I> Beginning<I> {
    fn new(stream: I) -> Self {
        Self {
            stream,
            undecided: true,
            bytes: [0; PREFACE.len()],
            read: 0,
            passed: 0,
        }
    }
}

impl<I: AsyncRead + Unpin> AsyncRead for Beginning<I> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = &mut *self;
        while this.undecided {
            let mut rest = ReadBuf::new(&mut this.bytes[this.read..]);
            ready!(Pin::new(&mut this.stream).poll_read(cx, &mut rest))?;
            let ended = rest.filled().is_empty();
            this.read += rest.filled().len();
            let read = &this.bytes[..this.read];
            this.undecided = !ended && read.len() < PREFACE.len() && PREFACE.starts_with(read);
        }
        let kept = &this.bytes[this.passed..this.read];
        if kept.is_empty() {
            return Pin::new(&mut this.stream).poll_read(cx, buffer);
        }
        let fitting = kept.len().min(buffer.remaining());
        buffer.put_slice(&kept[..fitting]);
        this.passed += fitting;
        Poll::Ready(Ok(()))
    }
}

impl<I: AsyncWrite + Unpin> AsyncWrite for Beginning<I> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(cx, bytes)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        slices: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write_vectored(cx, slices)
    }

    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::FutureExt;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn a_preface_is_given_whole() {
        for length in 1..PREFACE.len() {
            let (start, rest) = PREFACE.split_at(length);
            let (mut client, server) = tokio::io::duplex(64);
            let mut server = Beginning::new(server);
            let mut bytes = [0; 64];
            client.write_all(start).await.unwrap();
            assert!(server.read(&mut bytes).now_or_never().is_none());
            client.write_all(rest).await.unwrap();
            client.write_all(b"more").await.unwrap();
            let read = server.read(&mut bytes).await.unwrap();
            assert_eq!(&bytes[..read], PREFACE);
            let read = server.read(&mut bytes).await.unwrap();
            assert_eq!(&bytes[..read], b"more");
        }
    }

    #[tokio::test]
    async fn anything_else_is_given_as_it_comes() {
        let (mut client, server) = tokio::io::duplex(64);
        let mut server = Beginning::new(server);
        let mut bytes = [0; 3];
        client.write_all(b"P").await.unwrap();
        assert!(server.read(&mut bytes).now_or_never().is_none());
        client.write_all(b"OST /").await.unwrap();
        // Also into a buffer that is smaller than what was kept.
        for expected in [&b"POS"[..], b"T /"] {
            let read = server.read(&mut bytes).await.unwrap();
            assert_eq!(&bytes[..read], expected);
        }

        // A client that closes in the middle of what could be the preface.
        let (mut client, server) = tokio::io::duplex(64);
        client.write_all(&PREFACE[..9]).await.unwrap();
        drop(client);
        let mut all = Vec::new();
        Beginning::new(server).read_to_end(&mut all).await.unwrap();
        assert_eq!(all, PREFACE[..9]);
    }
}
