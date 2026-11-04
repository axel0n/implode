//! Bounded, reusable RAM buffer pool.
//!
//! The pool is the heart of SEC's no-intermediate-file design.  A producer
//! thread checks out buffers, fills them with decompressed bytes, and hands
//! them to the compressor.  The compressor writes them out and returns them.
//! When every buffer is checked out, `acquire` blocks: that is the backpressure
//! that keeps peak memory independent of archive size.

use std::io;
use std::sync::{Arc, Condvar, Mutex};

#[derive(Debug)]
struct State {
    free: Vec<Vec<u8>>,
    allocated: usize,
    in_use: usize,
    closed: bool,
    peak_in_use: usize,
    peak_allocated: usize,
    acquisitions: u64,
}

/// A fixed-capacity pool of equal-sized byte buffers.
#[derive(Debug)]
pub struct BufferPool {
    buffer_size: usize,
    max_buffers: usize,
    capacity_bytes: u64,
    state: Mutex<State>,
    cond: Condvar,
}

impl BufferPool {
    /// Create a pool.  At least two buffers are allowed even if
    /// `capacity_bytes` is smaller than two chunks, so the pipeline can always
    /// make progress.
    pub fn new(buffer_size: usize, capacity_bytes: u64) -> Arc<Self> {
        assert!(buffer_size > 0, "buffer_size must be positive");
        assert!(capacity_bytes > 0, "capacity_bytes must be positive");
        let max_buffers = ((capacity_bytes / buffer_size as u64) as usize).max(2);
        Arc::new(Self {
            buffer_size,
            max_buffers,
            capacity_bytes: max_buffers as u64 * buffer_size as u64,
            state: Mutex::new(State {
                free: Vec::new(),
                allocated: 0,
                in_use: 0,
                closed: false,
                peak_in_use: 0,
                peak_allocated: 0,
                acquisitions: 0,
            }),
            cond: Condvar::new(),
        })
    }

    /// Check out a buffer, blocking while the pool is exhausted.
    pub fn acquire(&self) -> io::Result<Vec<u8>> {
        let mut state = self.state.lock().unwrap();
        loop {
            if state.closed {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "buffer pool is closed",
                ));
            }
            if let Some(buf) = state.free.pop() {
                state.in_use += 1;
                state.acquisitions += 1;
                state.peak_in_use = state.peak_in_use.max(state.in_use);
                return Ok(buf);
            }
            if state.allocated < self.max_buffers {
                state.allocated += 1;
                state.in_use += 1;
                state.acquisitions += 1;
                state.peak_in_use = state.peak_in_use.max(state.in_use);
                state.peak_allocated = state.peak_allocated.max(state.allocated);
                return Ok(vec![0u8; self.buffer_size]);
            }
            state = self.cond.wait(state).unwrap();
        }
    }

    /// Return a buffer.  After `close` the buffer is discarded.
    pub fn release(&self, buf: Vec<u8>) {
        debug_assert_eq!(buf.len(), self.buffer_size);
        let mut state = self.state.lock().unwrap();
        state.in_use = state.in_use.saturating_sub(1);
        if !state.closed {
            state.free.push(buf);
            self.cond.notify_one();
        }
    }

    /// Wake every waiter and refuse future checkouts.  Used on the error path
    /// so a producer blocked in `acquire` cannot deadlock teardown.
    pub fn close(&self) {
        let mut state = self.state.lock().unwrap();
        state.closed = true;
        self.cond.notify_all();
    }

    pub fn buffer_size(&self) -> usize {
        self.buffer_size
    }

    pub fn max_buffers(&self) -> usize {
        self.max_buffers
    }

    pub fn capacity_bytes(&self) -> u64 {
        self.capacity_bytes
    }

    pub fn peak_bytes(&self) -> u64 {
        let state = self.state.lock().unwrap();
        state.peak_allocated as u64 * self.buffer_size as u64
    }

    pub fn peak_in_use_buffers(&self) -> usize {
        self.state.lock().unwrap().peak_in_use
    }

    pub fn acquisitions(&self) -> u64 {
        self.state.lock().unwrap().acquisitions
    }
}
