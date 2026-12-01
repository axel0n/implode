use kzx::{Limits, Profile};

/// Compress one web pack with the kzx context-mixing codec.
pub fn compress(data: &[u8]) -> Vec<u8> {
    compress_with_mem(data, 16)
}

/// Compress with an explicit model-memory parameter. Smaller route packs use
/// a lower value to keep lazy CM decode cheap.
pub fn compress_with_mem(data: &[u8], mem_log2: u8) -> Vec<u8> {
    kzx::compress_with(data, Profile::Generic, mem_log2)
        .expect("valid kzx memory parameter")
}

/// Decompress a kzx web pack. The pack is untrusted browser input, so both
/// output and model-memory limits are explicit.
pub fn decompress(data: &[u8]) -> Result<Vec<u8>, kzx::Error> {
    let limits = Limits {
        max_output: 64 << 20,
        max_memory: 128 << 20,
    };
    kzx::decompress(data, &limits)
}
#[cfg(test)]
mod tests {
    #[test]
    fn cm_round_trip() {
        let data = b"<html><style>.x{color:red}</style><script>let x=1;</script></html>"
            .repeat(128);
        let packed = super::compress(&data);
        let back = super::decompress(&packed).unwrap();
        assert_eq!(back, data);
    }
}
