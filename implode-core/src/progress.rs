#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChunkProgress {
    pub index: u64,
    pub chunks_total: u64,
    pub input_bytes: u64,
    pub output_bytes: u64,
}
