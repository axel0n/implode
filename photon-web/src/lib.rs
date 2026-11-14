use kzx::{Limits, Profile};

/// Compress one web pack with the kzx context-mixing codec.
pub fn compress(data: &[u8]) -> Vec<u8> {
    // Generic web/text profile, 16-bit model tables. This beats the codec's
    // PTX sniff on the site pack and keeps decode work bounded.
    kzx::compress_with(data, Profile::Generic, 16).expect("valid kzx memory parameter")
}

/// Decompress a kzx web pack. The pack is untrusted browser input, so both
/// output and model-memory limits are explicit.
pub fn decompress(data: &[u8]) -> Result<Vec<u8>, kzx::Error> {
    let limits = Limits {
        max_output: 1 << 32,
        max_memory: 1 << 30,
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
