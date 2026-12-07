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
