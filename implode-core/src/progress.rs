//! Real per-chunk progress events shared by the streaming and parallel APIs.

/// Per-chunk event emitted as soon as a worker finishes encoding a chunk.
///
/// `input_bytes` and `output_bytes` are the exact uncompressed and compressed
/// payload sizes for that chunk, so a UI can show real per-chunk savings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChunkProgress {
    /// Zero-based chunk index in the plan.
    pub index: u64,
    /// Total chunks in the plan, or `0` when unknown.
    pub chunks_total: u64,
    /// Uncompressed bytes in this chunk.
    pub input_bytes: u64,
    /// Compressed payload bytes produced for this chunk, header excluded.
    pub output_bytes: u64,
}
