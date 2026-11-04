use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use sec::pool::BufferPool;

#[test]
fn pool_never_exceeds_its_capacity() {
    let pool = BufferPool::new(1024, 4 * 1024);
    assert_eq!(pool.max_buffers(), 4);
    let held: Vec<_> = (0..4).map(|_| pool.acquire().unwrap()).collect();
    assert_eq!(pool.peak_in_use_buffers(), 4);

    for buf in held {
        pool.release(buf);
    }
}

#[test]
fn acquire_blocks_until_a_buffer_returns() {
    let pool = BufferPool::new(64, 128);
    let first = pool.acquire().unwrap();
    let second = pool.acquire().unwrap();
    let acquired = Arc::new(AtomicBool::new(false));

    let waiter = {
        let pool = Arc::clone(&pool);
        let acquired = Arc::clone(&acquired);
        std::thread::spawn(move || {
            let buf = pool.acquire().unwrap();
            acquired.store(true, Ordering::SeqCst);
            pool.release(buf);
        })
    };

    std::thread::sleep(Duration::from_millis(50));
    assert!(!acquired.load(Ordering::SeqCst));
    pool.release(first);
    waiter.join().unwrap();
    assert!(acquired.load(Ordering::SeqCst));
    pool.release(second);
}

#[test]
fn close_wakes_a_waiting_acquire() {
    let pool = BufferPool::new(32, 64);
    let a = pool.acquire().unwrap();
    let b = pool.acquire().unwrap();

    let (tx, rx) = std::sync::mpsc::channel();
    let waiter = {
        let pool = Arc::clone(&pool);
        std::thread::spawn(move || {
            let _ = tx.send(pool.acquire().is_err());
        })
    };

    std::thread::sleep(Duration::from_millis(50));
    pool.close();
    assert!(rx.recv_timeout(Duration::from_secs(2)).unwrap());
    waiter.join().unwrap();
    pool.release(a);
    pool.release(b);
}
