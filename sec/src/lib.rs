//! Short Echo Compression (SEC).
//!
//! SEC recompresses an already-compressed archive without materialising the
//! decompressed payload on disk:
//!
//! ```text
//! archive -> decompressor -> bounded RAM pool -> compressor -> new archive
//! ```
//!
//! Only the final archive is written.  The bounded pool keeps peak memory
//! independent of archive size and supplies backpressure between the two
//! codecs.

pub mod archive;
pub mod codec;
pub mod error;
pub mod pipeline;
pub mod pool;
pub mod progress;
pub mod sink;
pub mod stats;
pub mod streams;
pub mod zipx;

pub use archive::{inspect_archive, recompress, recompress_default, RecompressOptions};
pub use error::{SecError, SecResult};
pub use stats::RunStats;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
