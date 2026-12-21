use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

enum Control<T> {
    Elem(T),
    Unblock,
}

struct QueueState<T> {
    queue: VecDeque<Control<T>>,
    waiting_producers: usize,
    waiting_consumers: usize,
}

pub struct MessagesQueue<T>
where
    T: Send,
{
    state: Mutex<QueueState<T>>,
    condvar: Condvar,
    not_full: Condvar,
    capacity: usize,
}

impl<T> MessagesQueue<T>
where
    T: Send,
{
    pub fn with_capacity(capacity: usize) -> Arc<Self> {
        let capacity = capacity.max(1);
        Arc::new(Self {
            state: Mutex::new(QueueState {
                queue: VecDeque::with_capacity(capacity),
                waiting_producers: 0,
                waiting_consumers: 0,
            }),
            condvar: Condvar::new(),
            not_full: Condvar::new(),
            capacity,
        })
    }

    /// Pushes an element to the queue.
    pub fn push(&self, value: T) {
        let mut state = self.state.lock().unwrap();
        while state.queue.len() >= self.capacity {
            state.waiting_producers += 1;
            state = self.not_full.wait(state).unwrap();
            state.waiting_producers -= 1;
        }
        state.queue.push_back(Control::Elem(value));
        if state.waiting_consumers > 0 {
            self.condvar.notify_one();
        }
    }

    /// Unblock one thread stuck in pop loop.
    pub fn unblock(&self) {
        let mut state = self.state.lock().unwrap();
        state.queue.push_back(Control::Unblock);
        if state.waiting_consumers > 0 {
            self.condvar.notify_one();
        }
    }

    /// Pops an element. Blocks until one is available.
    /// Returns None in case unblock() was issued.
    pub fn pop(&self) -> Option<T> {
        let mut state = self.state.lock().unwrap();

        loop {
            match state.queue.pop_front() {
                Some(Control::Elem(value)) => {
                    if state.waiting_producers > 0 {
                        self.not_full.notify_one();
                    }
                    return Some(value);
                }
                Some(Control::Unblock) => {
                    if state.waiting_producers > 0 {
                        self.not_full.notify_one();
                    }
                    return None;
                }
                None => (),
            }

            state.waiting_consumers += 1;
            state = self.condvar.wait(state).unwrap();
            state.waiting_consumers -= 1;
        }
    }

    /// Tries to pop an element without blocking.
    pub fn try_pop(&self) -> Option<T> {
        let mut state = self.state.lock().unwrap();
        match state.queue.pop_front() {
            Some(Control::Elem(value)) => {
                if state.waiting_producers > 0 {
                    self.not_full.notify_one();
                }
                Some(value)
            }
            Some(Control::Unblock) => {
                if state.waiting_producers > 0 {
                    self.not_full.notify_one();
                }
                None
            }
            None => None,
        }
    }

    /// Tries to pop an element without blocking
    /// more than the specified timeout duration
    /// or unblock() was issued
    pub fn pop_timeout(&self, timeout: Duration) -> Option<T> {
        let mut state = self.state.lock().unwrap();
        let mut duration = timeout;
        loop {
            match state.queue.pop_front() {
                Some(Control::Elem(value)) => {
                    if state.waiting_producers > 0 {
                        self.not_full.notify_one();
                    }
                    return Some(value);
                }
                Some(Control::Unblock) => {
                    if state.waiting_producers > 0 {
                        self.not_full.notify_one();
                    }
                    return None;
                }
                None => (),
            }
            let now = Instant::now();
            state.waiting_consumers += 1;
            let (next_state, result) = self.condvar.wait_timeout(state, duration).unwrap();
            state = next_state;
            state.waiting_consumers -= 1;
            let sleep_time = now.elapsed();
            duration = duration.saturating_sub(sleep_time);
            if result.timed_out()
                || (duration.as_secs() == 0 && duration.subsec_nanos() < 1_000_000)
            {
                // Avoid dropping a notification delivered right as the timeout expired.
                if !state.queue.is_empty() && state.waiting_consumers > 0 {
                    self.condvar.notify_one();
                }
                return None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::mpsc, thread};

    #[test]
    fn configured_capacity_blocks_producers_until_an_item_is_removed() {
        let queue = MessagesQueue::with_capacity(1);
        queue.push(1);
        let producer_queue = queue.clone();
        let (finished_tx, finished_rx) = mpsc::sync_channel(1);
        let producer = thread::spawn(move || {
            producer_queue.push(2);
            finished_tx.send(()).unwrap();
        });

        assert!(finished_rx.recv_timeout(Duration::from_millis(50)).is_err());
        assert_eq!(queue.pop(), Some(1));
        finished_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(queue.pop(), Some(2));
        producer.join().unwrap();
    }
}
