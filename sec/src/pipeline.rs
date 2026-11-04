//! The decompress -> RAM pool -> compress pump.
//!
//! One producer thread decompresses into pooled buffers; the calling thread
//! compresses and writes them.  The pool bound is the only limit on memory in
//! flight, so a fast decompressor cannot outrun a slow disk.

use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::sync_channel;
use std::sync::Arc;

use crate::pool::BufferPool;
use crate::progress::Progress;

#[derive(Debug, Default)]
pub struct PumpStats {
    pub payload_bytes: u64,
    pub chunks: u64,
    pub crc32: u32,
}

enum Item {
    Data(Vec<u8>, usize),
    Done,
}

/// Stream every byte from `reader` to `writer` through `pool`.
pub fn pump<R, W>(
    reader: &mut R,
    writer: &mut W,
    pool: &Arc<BufferPool>,
    progress: Option<&Progress>,
    checksum: bool,
) -> io::Result<PumpStats>
where
    R: Read + Send,
    W: Write,
{
    let (tx, rx) = sync_channel::<Item>(pool.max_buffers().max(1));
    let stop = AtomicBool::new(false);
    let mut chunks = 0u64;
    let mut saw_done = false;
    let mut write_error: Option<io::Error> = None;

    let reader_ref = &mut *reader;
    let stop_ref = &stop;
    let pool_producer = Arc::clone(pool);

    let (payload_bytes, crc32) = std::thread::scope(|scope| -> io::Result<(u64, u32)> {
        let producer = scope.spawn(move || -> io::Result<(u64, u32)> {
            let mut payload = 0u64;
            let mut hasher = if checksum {
                Some(crc32fast::Hasher::new())
            } else {
                None
            };

            let outcome = (|| -> io::Result<()> {
                loop {
                    if stop_ref.load(Ordering::Relaxed) {
                        break;
                    }
                    let mut buf = pool_producer.acquire()?;
                    match reader_ref.read(&mut buf) {
                        Ok(0) => {
                            pool_producer.release(buf);
                            break;
                        }
                        Ok(n) => {
                            if let Some(h) = hasher.as_mut() {
                                h.update(&buf[..n]);
                            }
                            payload += n as u64;
                            if tx.send(Item::Data(buf, n)).is_err() {
                                break;
                            }
                            if let Some(p) = progress {
                                p.update(n as u64);
                            }
                        }
                        Err(err) => {
                            pool_producer.release(buf);
                            return Err(err);
                        }
                    }
                }
                Ok(())
            })();

            // Always signal completion; the consumer may need to drain.
            let _ = tx.send(Item::Done);
            outcome.map(|_| (payload, hasher.map(|h| h.finalize()).unwrap_or_default()))
        });

        loop {
            match rx.recv() {
                Ok(Item::Data(buf, n)) => {
                    let result = writer.write_all(&buf[..n]);
                    pool.release(buf);
                    if let Err(err) = result {
                        write_error = Some(err);
                        stop.store(true, Ordering::Relaxed);
                        // Wake a producer blocked in acquire().
                        pool.close();
                        break;
                    }
                    chunks += 1;
                }
                Ok(Item::Done) => {
                    saw_done = true;
                    break;
                }
                Err(_) => break,
            }
        }

        // If the consumer bailed out, drain until the producer's sentinel so
        // it can never stay blocked in send().  On the success path the
        // sentinel was already consumed above.
        if !saw_done {
            while let Ok(Item::Data(buf, _)) = rx.recv() {
                pool.release(buf);
            }
        }

        let joined = producer
            .join()
            .map_err(|_| io::Error::other("decompressor thread panicked"))?;
        if let Some(err) = write_error.take() {
            return Err(err);
        }
        joined
    })?;

    Ok(PumpStats {
        payload_bytes,
        chunks,
        crc32,
    })
}
