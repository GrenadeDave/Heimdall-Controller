//! Connection limits shared by the `ctl` port and the operator API.
//!
//! Both listeners are loopback-only and authenticate each request, but the
//! request has to be read before the token can be checked. So each
//! connection gets its own thread (an idle or slow client no longer stalls
//! the controls for everyone), at most [`MAX_CONNECTIONS`] at once, and a
//! whole-request deadline (a client can't keep a slot by trickling bytes).

use std::io::{self, Read};
use std::net::TcpStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

/// Connections served at once per listener; past this, new ones are closed.
pub(crate) const MAX_CONNECTIONS: usize = 16;

/// A counted set of connection slots.
#[derive(Default)]
pub(crate) struct Slots {
    busy: AtomicUsize,
}

/// Held while a connection is served; frees its slot when dropped.
pub(crate) struct Slot(Arc<Slots>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.busy.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Slots {
    pub(crate) fn take(self: &Arc<Self>) -> Option<Slot> {
        self.busy
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |busy| {
                (busy < MAX_CONNECTIONS).then_some(busy + 1)
            })
            .ok()
            .map(|_| Slot(self.clone()))
    }

    /// Serve `stream` on its own thread if a slot is free; otherwise close it.
    pub(crate) fn spawn(
        self: &Arc<Self>,
        name: &str,
        stream: TcpStream,
        serve: impl FnOnce(TcpStream) + Send + 'static,
    ) {
        let Some(slot) = self.take() else {
            eprintln!("warning: {name}: {MAX_CONNECTIONS} connections already open; closing one");
            return;
        };
        let spawned = thread::Builder::new()
            .name(name.to_string())
            .spawn(move || {
                let _slot = slot;
                serve(stream);
            });
        if let Err(error) = spawned {
            eprintln!("warning: {name}: cannot start a connection thread: {error}");
        }
    }
}

/// Reads from a stream until a fixed deadline, however the bytes arrive.
pub(crate) struct Deadline<'a> {
    stream: &'a TcpStream,
    until: Instant,
}

impl<'a> Deadline<'a> {
    pub(crate) fn new(stream: &'a TcpStream, limit: Duration) -> Self {
        Self {
            stream,
            until: Instant::now() + limit,
        }
    }
}

impl Read for Deadline<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let left = self.until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "the request took too long",
            ));
        }
        self.stream.set_read_timeout(Some(left))?;
        let mut stream = self.stream;
        stream.read(buffer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::{Ipv4Addr, TcpListener};

    #[test]
    fn slots_are_capped_and_freed() {
        let slots = Arc::new(Slots::default());
        let held: Vec<_> = (0..MAX_CONNECTIONS)
            .map(|_| slots.take().unwrap())
            .collect();
        assert!(slots.take().is_none());
        drop(held);
        assert!(slots.take().is_some());
    }

    #[test]
    fn a_trickling_client_hits_the_whole_request_deadline() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let client = thread::spawn(move || {
            let mut stream = TcpStream::connect(address).unwrap();
            for _ in 0..20 {
                if stream.write_all(b"x").is_err() {
                    break;
                }
                thread::sleep(Duration::from_millis(100));
            }
        });
        let (stream, _) = listener.accept().unwrap();
        let started = Instant::now();
        let mut sink = Vec::new();
        let result = Deadline::new(&stream, Duration::from_millis(500)).read_to_end(&mut sink);
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_millis(1500));
        assert!(!sink.is_empty());
        drop(stream);
        client.join().unwrap();
    }
}
