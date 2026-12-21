use std::io::Result as IoResult;
use std::io::{BufRead, Error as IoError, ErrorKind, IoSlice, Read, Write};
use std::mem;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, PoisonError};

pub struct SequentialReaderBuilder<R>
where
    R: Read + Send,
{
    inner: SequentialReaderBuilderInner<R>,
}

enum SequentialReaderBuilderInner<R>
where
    R: Read + Send,
{
    First(R),
    NotFirst(Receiver<R>),
}

pub struct SequentialReader<R>
where
    R: Read + Send,
{
    inner: SequentialReaderInner<R>,
    next: Sender<R>,
}

enum SequentialReaderInner<R>
where
    R: Read + Send,
{
    MyTurn(R),
    Waiting(Receiver<R>),
    Empty,
}

struct SharedWriter<W> {
    writer: Mutex<W>,
    current_turn: AtomicU64,
    waiters: AtomicUsize,
    poisoned: AtomicBool,
    wait_lock: Mutex<()>,
    turn_ready: Condvar,
}

struct WaiterGuard<'a>(&'a AtomicUsize);

impl Drop for WaiterGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

pub struct SequentialWriterBuilder<W>
where
    W: Write + Send,
{
    shared: Arc<SharedWriter<W>>,
    next_turn: u64,
}

pub struct SequentialWriter<W>
where
    W: Write + Send,
{
    shared: Arc<SharedWriter<W>>,
    my_turn: u64,
    acquired: bool,
    dirty: bool,
    flush_on_drop: bool,
}

impl<R: Read + Send> SequentialReaderBuilder<R> {
    pub const fn new(reader: R) -> Self {
        Self {
            inner: SequentialReaderBuilderInner::First(reader),
        }
    }
}

impl<W: Write + Send> SequentialWriterBuilder<W> {
    pub fn new(writer: W) -> Self {
        Self {
            shared: Arc::new(SharedWriter {
                writer: Mutex::new(writer),
                current_turn: AtomicU64::new(0),
                waiters: AtomicUsize::new(0),
                poisoned: AtomicBool::new(false),
                wait_lock: Mutex::new(()),
                turn_ready: Condvar::new(),
            }),
            next_turn: 0,
        }
    }
}

impl<R: Read + Send> Iterator for SequentialReaderBuilder<R> {
    type Item = SequentialReader<R>;

    fn next(&mut self) -> Option<SequentialReader<R>> {
        let (tx, rx) = channel();

        let inner = mem::replace(&mut self.inner, SequentialReaderBuilderInner::NotFirst(rx));

        match inner {
            SequentialReaderBuilderInner::First(reader) => Some(SequentialReader {
                inner: SequentialReaderInner::MyTurn(reader),
                next: tx,
            }),

            SequentialReaderBuilderInner::NotFirst(previous) => Some(SequentialReader {
                inner: SequentialReaderInner::Waiting(previous),
                next: tx,
            }),
        }
    }
}

impl<W: Write + Send> Iterator for SequentialWriterBuilder<W> {
    type Item = SequentialWriter<W>;

    fn next(&mut self) -> Option<SequentialWriter<W>> {
        let my_turn = self.next_turn;
        self.next_turn = self
            .next_turn
            .checked_add(1)
            .expect("sequential writer turn counter overflowed");

        Some(SequentialWriter {
            shared: Arc::clone(&self.shared),
            my_turn,
            acquired: false,
            dirty: false,
            flush_on_drop: true,
        })
    }
}

impl<W: Write + Send> SequentialWriter<W> {
    /// Marks the shared writer as broken so later pipelined turns do not append onto partial output.
    pub fn poison(&self) {
        self.shared.poisoned.store(true, Ordering::Release);
    }

    /// Disables automatic flushing on drop when an outer guard controls flush authorization.
    pub const fn disable_flush_on_drop(&mut self) {
        self.flush_on_drop = false;
    }

    #[inline]
    fn acquire_turn(&mut self) {
        if self.acquired {
            return;
        }
        if self.shared.current_turn.load(Ordering::Acquire) == self.my_turn {
            self.acquired = true;
            return;
        }
        self.wait_for_turn();
    }

    #[cold]
    fn wait_for_turn(&mut self) {
        // Increment waiters before checking current_turn under SeqCst so drop never misses a wakeup.
        self.shared.waiters.fetch_add(1, Ordering::SeqCst);
        let _guard = WaiterGuard(&self.shared.waiters);
        let mut lock = self
            .shared
            .wait_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        while self.shared.current_turn.load(Ordering::SeqCst) != self.my_turn {
            lock = self
                .shared
                .turn_ready
                .wait(lock)
                .unwrap_or_else(PoisonError::into_inner);
        }
        self.acquired = true;
    }
}

impl<R: Read + Send> Read for SequentialReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> IoResult<usize> {
        let mut reader = match self.inner {
            SequentialReaderInner::MyTurn(ref mut reader) => return reader.read(buf),
            SequentialReaderInner::Waiting(ref mut recv) => recv.recv().unwrap(),
            SequentialReaderInner::Empty => unreachable!(),
        };

        let result = reader.read(buf);
        self.inner = SequentialReaderInner::MyTurn(reader);
        result
    }
}

impl<R: BufRead + Send> BufRead for SequentialReader<R> {
    fn fill_buf(&mut self) -> IoResult<&[u8]> {
        if let SequentialReaderInner::Waiting(ref mut recv) = self.inner {
            let reader = recv.recv().unwrap();
            self.inner = SequentialReaderInner::MyTurn(reader);
        }
        match self.inner {
            SequentialReaderInner::MyTurn(ref mut reader) => reader.fill_buf(),
            SequentialReaderInner::Waiting(_) | SequentialReaderInner::Empty => unreachable!(),
        }
    }

    fn consume(&mut self, amt: usize) {
        match self.inner {
            SequentialReaderInner::MyTurn(ref mut reader) => reader.consume(amt),
            SequentialReaderInner::Waiting(_) | SequentialReaderInner::Empty => unreachable!(),
        }
    }
}

impl<W: Write + Send> Write for SequentialWriter<W> {
    fn write(&mut self, buf: &[u8]) -> IoResult<usize> {
        self.acquire_turn();
        if self.shared.poisoned.load(Ordering::Acquire) {
            return Err(IoError::new(
                ErrorKind::BrokenPipe,
                "connection writer poisoned by earlier response error",
            ));
        }
        let result = self.shared.writer.lock().unwrap().write(buf);
        match &result {
            Ok(0) => {}
            Ok(_) => self.dirty = true,
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(_) => self.shared.poisoned.store(true, Ordering::Release),
        }
        result
    }

    fn write_vectored(&mut self, bufs: &[IoSlice<'_>]) -> IoResult<usize> {
        self.acquire_turn();
        if self.shared.poisoned.load(Ordering::Acquire) {
            return Err(IoError::new(
                ErrorKind::BrokenPipe,
                "connection writer poisoned by earlier response error",
            ));
        }
        let result = self.shared.writer.lock().unwrap().write_vectored(bufs);
        match &result {
            Ok(0) => {}
            Ok(_) => self.dirty = true,
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(_) => self.shared.poisoned.store(true, Ordering::Release),
        }
        result
    }

    fn flush(&mut self) -> IoResult<()> {
        self.acquire_turn();
        if self.shared.poisoned.load(Ordering::Acquire) {
            return Err(IoError::new(
                ErrorKind::BrokenPipe,
                "connection writer poisoned by earlier response error",
            ));
        }
        let result = self.shared.writer.lock().unwrap().flush();
        match &result {
            Ok(()) => self.dirty = false,
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(_) => self.shared.poisoned.store(true, Ordering::Release),
        }
        result
    }
}

impl<R> Drop for SequentialReader<R>
where
    R: Read + Send,
{
    fn drop(&mut self) {
        let inner = mem::replace(&mut self.inner, SequentialReaderInner::Empty);

        match inner {
            SequentialReaderInner::MyTurn(reader) => {
                self.next.send(reader).ok();
            }
            SequentialReaderInner::Waiting(recv) => {
                let reader = recv.recv().unwrap();
                self.next.send(reader).ok();
            }
            SequentialReaderInner::Empty => (),
        }
    }
}

impl<W> Drop for SequentialWriter<W>
where
    W: Write + Send,
{
    fn drop(&mut self) {
        self.acquire_turn();
        if self.flush_on_drop && self.dirty && !self.shared.poisoned.load(Ordering::Acquire) {
            if self.shared.writer.lock().unwrap().flush().is_err() {
                self.shared.poisoned.store(true, Ordering::Release);
            }
            self.dirty = false;
        }
        let next_turn = self
            .my_turn
            .checked_add(1)
            .expect("sequential writer turn counter overflowed");
        self.shared.current_turn.store(next_turn, Ordering::SeqCst);
        if self.shared.waiters.load(Ordering::SeqCst) > 0 {
            let _lock = self
                .shared
                .wait_lock
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            self.shared.turn_ready.notify_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::SequentialWriterBuilder;
    use std::io::{self, IoSlice, Write};
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::Duration;

    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<u8>>>);

    impl Write for Capture {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn write_vectored(&mut self, bufs: &[IoSlice<'_>]) -> io::Result<usize> {
            let mut out = self.0.lock().unwrap();
            let mut total = 0;
            for slice in bufs {
                out.extend_from_slice(slice);
                total += slice.len();
            }
            Ok(total)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn sequential_writer_preserves_pipelined_turn_order_and_vectored_writes() {
        let capture = Capture::default();
        let mut builder = SequentialWriterBuilder::new(capture.clone());
        let mut first = builder.next().unwrap();
        let second = builder.next().unwrap();
        let mut third = builder.next().unwrap();

        let (done_tx, done_rx) = mpsc::sync_channel(1);
        let t2 = std::thread::spawn(move || drop(second));
        let t3 = std::thread::spawn(move || {
            let slices = [IoSlice::new(b"th"), IoSlice::new(b"ird")];
            assert_eq!(third.write_vectored(&slices).unwrap(), 5);
            drop(third);
            done_tx.send(()).unwrap();
        });

        assert!(done_rx.recv_timeout(Duration::from_millis(50)).is_err());
        first.write_all(b"first-").unwrap();
        drop(first);

        done_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        t2.join().unwrap();
        t3.join().unwrap();
        assert_eq!(*capture.0.lock().unwrap(), b"first-third");
    }
}
