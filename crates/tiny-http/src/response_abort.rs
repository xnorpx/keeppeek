use crate::connection::Connection;
use std::{
    fmt,
    io::{self, IoSlice, Write},
    net::Shutdown,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU8, Ordering},
    },
    time::Duration,
};

const BOUNDED_WRITE_TIMEOUT: Duration = Duration::from_millis(250);
const FAST_STATE_UNSTARTED: u8 = 0;
const FAST_STATE_OPEN: u8 = 1;
const FAST_STATE_SLOW: u8 = 2;

type WriteGuard = dyn Fn() -> io::Result<()> + Send + Sync;

struct State {
    connection: Option<Connection>,
    original_timeout: Duration,
    bounded: bool,
    guard: Option<Arc<WriteGuard>>,
    started: bool,
    timeout_armed: bool,
    aborted: bool,
    #[cfg(test)]
    restore_error: bool,
}

impl State {
    fn restore_original_timeout(&self) -> io::Result<()> {
        #[cfg(test)]
        if self.restore_error {
            return Err(io::Error::other("injected timeout restoration failure"));
        }
        self.connection.as_ref().map_or(Ok(()), |connection| {
            connection.set_write_timeout(Some(self.original_timeout))
        })
    }
}

struct ResponseAbortInner {
    fast_state: AtomicU8,
    state: Mutex<State>,
}

/// Stops an unfinished response. Bounded writes require explicit opt-in before writing.
/// A completed response disarms every clone, including on keep-alive connections.
#[derive(Clone)]
pub struct ResponseAbortHandle {
    inner: Arc<ResponseAbortInner>,
}

impl fmt::Debug for ResponseAbortHandle {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("ResponseAbortHandle")
    }
}

impl ResponseAbortHandle {
    pub(crate) fn new(connection: Connection, original_timeout: Duration) -> Self {
        Self {
            inner: Arc::new(ResponseAbortInner {
                fast_state: AtomicU8::new(FAST_STATE_UNSTARTED),
                state: Mutex::new(State {
                    connection: Some(connection),
                    original_timeout,
                    bounded: false,
                    guard: None,
                    started: false,
                    timeout_armed: false,
                    aborted: false,
                    #[cfg(test)]
                    restore_error: false,
                }),
            }),
        }
    }

    /// Enables a short send timeout after this response owns the writer turn.
    /// Call this before returning the response. Acquiring a handle is passive.
    ///
    /// # Errors
    /// Returns an error after writing starts or when the response is finished or aborted.
    pub fn enable_bounded_writes(&self) -> io::Result<()> {
        let mut state = self.inner.state.lock().map_err(|_| poisoned())?;
        if state.started || state.aborted || state.connection.is_none() {
            return Err(io::Error::other(
                "response can no longer enable bounded writes",
            ));
        }
        state.bounded = true;
        self.inner
            .fast_state
            .store(FAST_STATE_SLOW, Ordering::Release);
        Ok(())
    }

    /// Checks authorization at each bounded write and flush. A revoker must abort
    /// this handle before publishing the changed authorization so an in-flight write is interrupted.
    ///
    /// # Errors
    /// Returns an error if the writer already started or has already been guarded or closed.
    pub fn guard_writes(
        &self,
        guard: impl Fn() -> io::Result<()> + Send + Sync + 'static,
    ) -> io::Result<()> {
        let mut state = self.inner.state.lock().map_err(|_| poisoned())?;
        if state.started || state.aborted || state.connection.is_none() || state.guard.is_some() {
            return Err(io::Error::other(
                "response can no longer install a write guard",
            ));
        }
        state.bounded = true;
        state.guard = Some(Arc::new(guard));
        self.inner
            .fast_state
            .store(FAST_STATE_SLOW, Ordering::Release);
        Ok(())
    }

    fn authorize_write(&self) -> io::Result<()> {
        if self.inner.fast_state.load(Ordering::Acquire) == FAST_STATE_OPEN {
            return Ok(());
        }
        // A guard may synchronously abort this very response. Never call it under the state lock.
        let guard = {
            let state = self.inner.state.lock().map_err(|_| poisoned())?;
            if state.aborted || state.connection.is_none() {
                return Err(io::ErrorKind::ConnectionAborted.into());
            }
            state.guard.clone()
        };
        guard.map_or(Ok(()), |authorize| authorize())
    }

    /// Shuts down the connection. Other requests sharing this connection also stop.
    /// Returns false after this response completes.
    ///
    /// # Errors
    /// Returns socket shutdown errors or a poisoned response-state error.
    pub fn abort(&self) -> io::Result<bool> {
        let mut state = self.inner.state.lock().map_err(|_| poisoned())?;
        state.aborted = true;
        self.inner
            .fast_state
            .store(FAST_STATE_SLOW, Ordering::Release);
        state.connection.as_ref().map_or(Ok(false), |connection| {
            shutdown_connection(connection)?;
            Ok(true)
        })
    }

    /// Returns true after this response writer closes and all handles disarm.
    ///
    /// # Errors
    /// Returns an error when the response-state lock is poisoned.
    pub fn is_finished(&self) -> io::Result<bool> {
        self.inner
            .state
            .lock()
            .map(|state| state.connection.is_none())
            .map_err(|_| poisoned())
    }

    fn begin_write(&self) -> io::Result<bool> {
        if self.inner.fast_state.load(Ordering::Acquire) == FAST_STATE_OPEN {
            return Ok(false);
        }
        let mut state = self.inner.state.lock().map_err(|_| poisoned())?;
        if state.aborted || state.connection.is_none() {
            return Err(io::ErrorKind::ConnectionAborted.into());
        }
        let first = !state.started;
        state.started = true;
        if !state.bounded && state.guard.is_none() {
            self.inner
                .fast_state
                .store(FAST_STATE_OPEN, Ordering::Release);
        }
        Ok(first && state.bounded)
    }

    fn arm_timeout(&self) -> io::Result<()> {
        let mut state = self.inner.state.lock().map_err(|_| poisoned())?;
        if state.aborted {
            return Err(io::ErrorKind::ConnectionAborted.into());
        }
        let connection = state
            .connection
            .as_ref()
            .ok_or(io::ErrorKind::ConnectionAborted)?;
        connection.set_write_timeout(Some(BOUNDED_WRITE_TIMEOUT))?;
        state.timeout_armed = true;
        Ok(())
    }

    fn finish(&self) -> io::Result<()> {
        let mut state = self.inner.state.lock().map_err(|_| poisoned())?;
        let restore = if state.timeout_armed && !state.aborted {
            state.restore_original_timeout()
        } else {
            Ok(())
        };
        if restore.is_err() {
            if let Some(connection) = &state.connection {
                let _ = shutdown_connection(connection);
            }
        }
        state.connection = None;
        state.guard = None;
        self.inner
            .fast_state
            .store(FAST_STATE_SLOW, Ordering::Release);
        restore
    }

    #[cfg(test)]
    pub fn wrap<W: Write + Send + 'static>(&self, writer: W) -> Box<dyn Write + Send> {
        Box::new(ResponseWriter::new(writer, self.clone()))
    }
}

fn poisoned() -> io::Error {
    io::Error::other("response cancellation state is poisoned")
}

fn shutdown_connection(connection: &Connection) -> io::Result<()> {
    // Darwin can stop a combined shutdown at the already-closed read half.
    let write = ignore_disconnected_shutdown(connection.shutdown(Shutdown::Write));
    let read = ignore_disconnected_shutdown(connection.shutdown(Shutdown::Read));
    write.and(read)
}

fn ignore_disconnected_shutdown(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(error) if error.kind() == io::ErrorKind::NotConnected => Ok(()),
        result => result,
    }
}

pub struct ResponseWriter<W: Write + Send> {
    writer: W,
    handle: ResponseAbortHandle,
    dirty: bool,
}

impl<W: Write + Send> std::fmt::Debug for ResponseWriter<W> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ResponseWriter")
            .field("dirty", &self.dirty)
            .finish_non_exhaustive()
    }
}

impl<W: Write + Send> ResponseWriter<W> {
    pub const fn new(writer: W, handle: ResponseAbortHandle) -> Self {
        Self {
            writer,
            handle,
            dirty: false,
        }
    }
    fn prepare(&mut self) -> io::Result<()> {
        let result = (|| {
            if self.handle.begin_write()? {
                // This flush acquires the sequential writer turn before changing its socket option.
                self.writer.flush()?;
                self.handle.arm_timeout()?;
            }
            Ok(())
        })();
        self.abort_on_error(result)
    }

    fn abort_on_error<T>(&self, result: io::Result<T>) -> io::Result<T> {
        if result.is_err() {
            let _ = self.handle.abort();
        }
        result
    }
}

impl<W: Write + Send> Write for ResponseWriter<W> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.prepare()?;
        let result = self
            .handle
            .authorize_write()
            .and_then(|()| self.writer.write(buffer));
        if result.is_ok() {
            self.dirty = true;
        }
        self.abort_on_error(result)
    }

    fn write_vectored(&mut self, bufs: &[IoSlice<'_>]) -> io::Result<usize> {
        self.prepare()?;
        let result = self
            .handle
            .authorize_write()
            .and_then(|()| self.writer.write_vectored(bufs));
        if result.is_ok() {
            self.dirty = true;
        }
        self.abort_on_error(result)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.prepare()?;
        let result = self
            .handle
            .authorize_write()
            .and_then(|()| self.writer.flush());
        if result.is_ok() {
            self.dirty = false;
        }
        self.abort_on_error(result)
    }
}

impl<W: Write + Send> Drop for ResponseWriter<W> {
    fn drop(&mut self) {
        // Skip redundant flush when explicit flush already succeeded; SequentialWriter::drop preserves turn order.
        if self.dirty {
            let _ = self.flush();
        }
        // Restore before the inner SequentialWriter drops and signals its successor.
        if self.handle.finish().is_err() {
            log::debug!("response write-timeout restoration failed; connection closed");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::SequentialWriterBuilder;
    use std::{
        io::BufWriter,
        net::{TcpListener, TcpStream},
        sync::mpsc,
        time::Instant,
    };

    fn pair() -> (TcpStream, Connection) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let peer = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let socket = listener.accept().unwrap().0;
        socket
            .set_write_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        (peer, Connection::from(socket))
    }

    fn handle(socket: &Connection) -> ResponseAbortHandle {
        ResponseAbortHandle::new(socket.try_clone().unwrap(), Duration::from_secs(30))
    }

    fn timeout(connection: &Connection) -> Option<Duration> {
        match connection {
            Connection::Tcp(stream) => stream.write_timeout().unwrap(),
            #[cfg(unix)]
            Connection::Unix(stream) => stream.write_timeout().unwrap(),
        }
    }

    fn wait_started(handle: &ResponseAbortHandle) {
        let deadline = Instant::now() + Duration::from_secs(1);
        while !handle.inner.state.lock().unwrap().started && Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert!(handle.inner.state.lock().unwrap().started);
    }

    #[test]
    fn queued_opt_in_preserves_prior_timeout_and_restores_next_normal_response() {
        let (_peer, socket) = pair();
        let observer = socket.try_clone().unwrap();
        let mut writers = SequentialWriterBuilder::new(BufWriter::new(socket));
        let first_handle = handle(&observer);
        let mut first = first_handle.wrap(Box::new(writers.next().unwrap()));
        let guest_handle = handle(&observer);
        guest_handle.enable_bounded_writes().unwrap();
        let mut guest = guest_handle.wrap(Box::new(writers.next().unwrap()));
        let last_handle = handle(&observer);
        let mut last = last_handle.wrap(Box::new(writers.next().unwrap()));
        let (written_tx, written_rx) = mpsc::sync_channel(1);
        let (release_tx, release_rx) = mpsc::sync_channel(1);
        let thread = std::thread::spawn(move || {
            guest.write_all(b"guest").unwrap();
            guest.flush().unwrap();
            written_tx.send(()).unwrap();
            release_rx.recv_timeout(Duration::from_secs(1)).unwrap();
            drop(guest);
        });
        wait_started(&guest_handle);
        let queued_timeout = timeout(&observer);
        first.write_all(b"first").unwrap();
        first.flush().unwrap();
        let normal_timeout = timeout(&observer);
        drop(first);
        written_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        let active_timeout = timeout(&observer);
        release_tx.send(()).unwrap();
        thread.join().unwrap();
        let restored_timeout = timeout(&observer);
        last.write_all(b"last").unwrap();
        last.flush().unwrap();
        drop(last);
        assert_eq!(queued_timeout, Some(Duration::from_secs(30)));
        assert_eq!(normal_timeout, Some(Duration::from_secs(30)));
        assert_eq!(active_timeout, Some(BOUNDED_WRITE_TIMEOUT));
        assert_eq!(restored_timeout, Some(Duration::from_secs(30)));
        assert!(first_handle.is_finished().unwrap());
        assert!(guest_handle.is_finished().unwrap());
        assert!(!guest_handle.abort().unwrap());
        assert!(last_handle.is_finished().unwrap());
    }

    #[test]
    fn buffered_output_checks_permission_again_on_flush_and_drop() {
        use std::io::Read as _;
        use std::sync::atomic::{AtomicBool, Ordering};
        for explicit_flush in [false, true] {
            let (mut peer, socket) = pair();
            peer.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
            let handle = handle(&socket);
            let allowed = Arc::new(AtomicBool::new(true));
            let access = allowed.clone();
            handle
                .guard_writes(move || {
                    if access.load(Ordering::Acquire) {
                        Ok(())
                    } else {
                        Err(io::ErrorKind::PermissionDenied.into())
                    }
                })
                .unwrap();
            let mut writer = handle.wrap(Box::new(BufWriter::new(socket)));
            writer.write_all(b"buffered").unwrap();
            allowed.store(false, Ordering::Release);
            if explicit_flush {
                assert_eq!(
                    writer.flush().unwrap_err().kind(),
                    io::ErrorKind::PermissionDenied
                );
            }
            drop(writer);
            assert!(handle.is_finished().unwrap());
            match peer.read(&mut [0; 16]) {
                Ok(0) => {}
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted
                    ) => {}
                other => panic!("buffered bytes must not reach the peer: {other:?}"),
            }
        }
    }

    #[test]
    fn revocation_can_close_the_socket_while_an_admitted_write_is_waiting() {
        use std::io::Read as _;

        struct WaitingWriter {
            socket: Connection,
            started: mpsc::SyncSender<()>,
            resume: mpsc::Receiver<()>,
        }
        impl Write for WaitingWriter {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                self.started.send(()).unwrap();
                self.resume.recv_timeout(Duration::from_secs(3)).unwrap();
                self.socket.write(bytes)
            }
            fn flush(&mut self) -> io::Result<()> {
                self.socket.flush()
            }
        }

        let (mut peer, socket) = pair();
        peer.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let handle = handle(&socket);
        let revoked = Arc::new(Mutex::new(false));
        let authority = revoked.clone();
        handle
            .guard_writes(move || {
                if *authority.lock().unwrap() {
                    return Err(io::ErrorKind::PermissionDenied.into());
                }
                Ok(())
            })
            .unwrap();
        let (started, waiting) = mpsc::sync_channel(1);
        let (release, resume) = mpsc::sync_channel(1);
        let mut writer = handle.wrap(Box::new(WaitingWriter {
            socket,
            started,
            resume,
        }));
        let thread = std::thread::spawn(move || writer.write_all(b"media"));
        waiting.recv_timeout(Duration::from_secs(2)).unwrap();
        {
            let mut privacy = revoked
                .try_lock()
                .expect("socket waits must release the privacy gate");
            assert!(handle.abort().unwrap());
            *privacy = true;
        }
        release.send(()).unwrap();
        assert!(thread.join().unwrap().is_err());
        match peer.read(&mut [0; 16]) {
            Ok(0) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted
                ) => {}
            other => panic!("revoked response wrote to the peer: {other:?}"),
        }
    }

    #[test]
    fn restoration_failure_closes_the_connection_before_disarming() {
        use std::io::Read as _;
        let (mut peer, socket) = pair();
        peer.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let observer = socket.try_clone().unwrap();
        let mut writers = SequentialWriterBuilder::new(BufWriter::new(socket));
        let handle = handle(&observer);
        handle.enable_bounded_writes().unwrap();
        let mut writer = handle.wrap(Box::new(writers.next().unwrap()));
        writer.write_all(b"x").unwrap();
        writer.flush().unwrap();
        assert_eq!(timeout(&observer), Some(BOUNDED_WRITE_TIMEOUT));
        handle.inner.state.lock().unwrap().restore_error = true;
        drop(writer);
        assert!(handle.is_finished().unwrap());
        assert!(!handle.abort().unwrap());
        assert_eq!(timeout(&observer), Some(BOUNDED_WRITE_TIMEOUT));
        let mut sent = [0];
        peer.read_exact(&mut sent).unwrap();
        assert_eq!(sent, *b"x");
        let terminated = match peer.read(&mut [0]) {
            Ok(0) => true,
            Err(error) => matches!(
                error.kind(),
                io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted
            ),
            _ => false,
        };
        assert!(
            terminated,
            "failed restoration must not leave a reusable connection"
        );
    }

    #[test]
    fn failed_guarded_flush_skips_inner_flush_and_preserves_turn_order() {
        use std::sync::atomic::{AtomicBool, Ordering};

        #[derive(Clone, Default)]
        struct Capture(Arc<Mutex<(Vec<u8>, usize)>>);
        impl Write for Capture {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.0.lock().unwrap().0.extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                self.0.lock().unwrap().1 += 1;
                Ok(())
            }
        }

        // Production wraps SequentialWriter<BufWriter<...>>: revoked buffered bytes must not flush on drop.
        let capture = Capture::default();
        let (_peer, socket) = pair();
        let mut buffered_writers = SequentialWriterBuilder::new(BufWriter::new(capture.clone()));
        let handle_buffered = handle(&socket);
        let allowed = Arc::new(AtomicBool::new(true));
        let access = allowed.clone();
        handle_buffered
            .guard_writes(move || {
                if access.load(Ordering::Acquire) {
                    Ok(())
                } else {
                    Err(io::ErrorKind::PermissionDenied.into())
                }
            })
            .unwrap();
        let mut seq = buffered_writers.next().unwrap();
        seq.disable_flush_on_drop();
        let mut buffered = handle_buffered.wrap(Box::new(seq));
        buffered.write_all(b"secret").unwrap();
        allowed.store(false, Ordering::Release);
        assert_eq!(
            buffered.flush().unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        drop(buffered);
        assert_eq!(*capture.0.lock().unwrap(), (Vec::new(), 1));

        // Queued aborted writers must wait for their turn before waking a successor.
        let ordered = Capture::default();
        let (_peer2, socket2) = pair();
        let mut writers = SequentialWriterBuilder::new(BufWriter::new(ordered.clone()));
        let first_handle = handle(&socket2);
        let mut first = first_handle.wrap(Box::new(writers.next().unwrap()));
        let second_handle = handle(&socket2);
        second_handle.abort().unwrap();
        let second = second_handle.wrap(Box::new(writers.next().unwrap()));
        let third_handle = handle(&socket2);
        let mut third = third_handle.wrap(Box::new(writers.next().unwrap()));

        let (second_dropped_tx, second_dropped_rx) = mpsc::sync_channel(1);
        let (third_done_tx, third_done_rx) = mpsc::sync_channel(1);
        let t2 = std::thread::spawn(move || {
            drop(second);
            second_dropped_tx.send(()).unwrap();
        });
        let t3 = std::thread::spawn(move || {
            third.write_all(b"third").unwrap();
            third.flush().unwrap();
            drop(third);
            third_done_tx.send(()).unwrap();
        });
        assert!(
            second_dropped_rx
                .recv_timeout(Duration::from_millis(80))
                .is_err()
        );
        assert!(
            third_done_rx
                .recv_timeout(Duration::from_millis(80))
                .is_err()
        );
        first.write_all(b"first").unwrap();
        drop(first);
        second_dropped_rx
            .recv_timeout(Duration::from_secs(2))
            .unwrap();
        third_done_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        t2.join().unwrap();
        t3.join().unwrap();
        assert_eq!(ordered.0.lock().unwrap().0, b"firstthird");
    }

    #[test]
    fn abort_accepts_an_already_disconnected_connection() {
        assert!(ignore_disconnected_shutdown(Err(io::ErrorKind::NotConnected.into())).is_ok());
        assert_eq!(
            ignore_disconnected_shutdown(Err(io::Error::other("shutdown failed")))
                .unwrap_err()
                .to_string(),
            "shutdown failed"
        );
    }
}
