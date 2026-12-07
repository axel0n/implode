use crate::pipeline::generic::{get_varint, put_varint};
use crate::{format_err, Error, Result};

pub const MAGIC: [u8; 4] = *b"VDX1";

pub const COMPACT_MAGIC: [u8; 2] = *b"vy";

pub const COMPACT_MAGIC_V2: [u8; 2] = *b"vx";

pub const COMPACT_MAX_ORIGINAL: u64 = 1024 * 1024;

pub const FORMAT_VERSION: u16 = 3;

pub const FIXED_HEADER_LEN: usize = 56;

pub const CHUNK_ENTRY_LEN: usize = 16;

pub mod flag {
    pub const LOSSY: u8 = 1 << 0;
    pub const RAW_STORE: u8 = 1 << 1;
    pub const FILTER_DELTA: u8 = 1 << 2;
    pub const FILTER_DELTA_N: u8 = 1 << 3;
    pub const LDM_USED: u8 = 1 << 4;
    pub const OPTIMAL_PARSE: u8 = 1 << 5;
    pub const PASSTHROUGH: u8 = 1 << 6;
    pub const FILTER_NUMBERS: u8 = 1 << 7;

    pub const KNOWN_V1: u8 = 0b0111_1111;
}

pub mod tlv {
    pub const LOSSY_PARAMS: u16 = 0x0001;
    pub const PIPELINE: u16 = 0x0002;
    pub const SOURCE_FORMAT: u16 = 0x0003;
    pub const ENCODER: u16 = 0x0004;
    pub const DICT_FINGERPRINT: u16 = 0x0005;
    pub const BYTE_PLANE4: u16 = 0x0006;
    pub const SOURCE_MTIME: u16 = 0x0007;
    pub const SOURCE_MODE: u16 = 0x0008;
    pub const SOURCE_NAME: u16 = 0x0009;
    pub const DICT_PAYLOAD: u16 = 0x000A;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum ContentType {
    #[default]
    Generic = 0,
    Text = 1,
    Image = 2,
    Audio = 3,
    Video = 4,
    Model = 5,
    Archive = 6,
}

impl ContentType {
    pub const ALL: [ContentType; 7] = [
        ContentType::Generic,
        ContentType::Text,
        ContentType::Image,
        ContentType::Audio,
        ContentType::Video,
        ContentType::Model,
        ContentType::Archive,
    ];

    pub fn from_u8(v: u8) -> Result<ContentType> {
        Ok(match v {
            0 => ContentType::Generic,
            1 => ContentType::Text,
            2 => ContentType::Image,
            3 => ContentType::Audio,
            4 => ContentType::Video,
            5 => ContentType::Model,
            6 => ContentType::Archive,
            other => return Err(format_err(format!("unknown content type tag {other}"))),
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ContentType::Generic => "generic",
            ContentType::Text => "text",
            ContentType::Image => "image",
            ContentType::Audio => "audio",
            ContentType::Video => "video",
            ContentType::Model => "model",
            ContentType::Archive => "archive",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum Mode {
    Fast = 0,
    Balanced = 1,
    #[default]
    Neutron = 2,
    Hadron = 3,
    BytePlane4 = 6,
}

impl Mode {
    pub const ALL: [Mode; 5] = [
        Mode::Fast,
        Mode::Balanced,
        Mode::Neutron,
        Mode::Hadron,
        Mode::BytePlane4,
    ];

    pub fn from_u8(v: u8) -> Result<Mode> {
        Ok(match v {
            0 => Mode::Fast,
            1 => Mode::Balanced,
            2 => Mode::Neutron,
            3 => Mode::Hadron,
            4 | 5 => Mode::Neutron,
            6 => Mode::BytePlane4,
            other => return Err(format_err(format!("unknown mode tag {other}"))),
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Fast => "fast",
            Mode::Balanced => "balanced",
            Mode::Neutron => "neutron",
            Mode::Hadron => "hadron",
            Mode::BytePlane4 => "byteplane",
        }
    }

    pub fn from_name(s: &str) -> Result<Mode> {
        match s.to_ascii_lowercase().as_str() {
            "fast" | "0" => Ok(Mode::Fast),
            "balanced" | "default" | "1" => Ok(Mode::Balanced),
            "neutron" | "2" => Ok(Mode::Neutron),
            "hadron" | "max" | "extreme" | "3" => Ok(Mode::Hadron),
            "byteplane" | "byte-plane" | "plane4" | "6" => Ok(Mode::BytePlane4),
            other => Err(format_err(format!(
                "unknown mode {other:?} (want fast|balanced|neutron|hadron|byteplane)"
            ))),
        }
    }

    pub fn strategy(self) -> &'static str {
        match self {
            Mode::Fast => "greedy",
            Mode::Balanced => "lazy",
            Mode::Neutron => "optimal",
            Mode::Hadron => "max-ratio",
            Mode::BytePlane4 => "byte-plane",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum Precision {
    #[default]
    None = 0,
    Fp32 = 1,
    Fp16 = 2,
    Int8 = 3,
}

impl Precision {
    pub fn from_u8(v: u8) -> Result<Precision> {
        Ok(match v {
            0 => Precision::None,
            1 => Precision::Fp32,
            2 => Precision::Fp16,
            3 => Precision::Int8,
            other => return Err(format_err(format!("unknown precision tag {other}"))),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LossyParams {
    pub quality: u8,
    pub sample_rate_target: u32,
    pub bit_depth_target: u8,
    pub precision: Precision,
    pub chroma_subsampling: u8,
    pub reserved: u16,
}

impl LossyParams {
    pub const TLV_LEN: usize = 10;

    pub fn write_tlv(&self, out: &mut Vec<u8>) {
        out.push((Self::TLV_LEN >> 8) as u8);
        out.push(Self::TLV_LEN as u8);
        out.push(self.quality);
        out.push(self.bit_depth_target);
        out.push(self.chroma_subsampling);
        out.push(self.precision as u8);
        out.push((self.sample_rate_target >> 24) as u8);
        out.push((self.sample_rate_target >> 16) as u8);
        out.push((self.sample_rate_target >> 8) as u8);
        out.push(self.sample_rate_target as u8);
        out.push((self.reserved >> 8) as u8);
        out.push(self.reserved as u8);
    }

    pub fn read_tlv(b: &[u8]) -> Result<LossyParams> {
        if b.len() < Self::TLV_LEN {
            return Err(format_err("truncated lossy params TLV"));
        }
        Ok(LossyParams {
            quality: b[0],
            bit_depth_target: b[1],
            chroma_subsampling: b[2],
            precision: Precision::from_u8(b[3])?,
            sample_rate_target: u32::from_be_bytes([b[4], b[5], b[6], b[7]]),
            reserved: u16::from_be_bytes([b[8], b[9]]),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ChunkEntry {
    pub original_offset: u64,
    pub original_size: u32,
    pub compressed_size: u32,
}

impl ChunkEntry {
    pub fn write(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.original_offset.to_le_bytes());
        out.extend_from_slice(&self.original_size.to_le_bytes());
        out.extend_from_slice(&self.compressed_size.to_le_bytes());
    }

    pub fn read(b: &[u8]) -> Result<(ChunkEntry, &[u8])> {
        if b.len() < CHUNK_ENTRY_LEN {
            return Err(format_err("truncated chunk table"));
        }
        let e = ChunkEntry {
            original_offset: u64::from_le_bytes(b[0..8].try_into().unwrap()),
            original_size: u32::from_le_bytes(b[8..12].try_into().unwrap()),
            compressed_size: u32::from_le_bytes(b[12..16].try_into().unwrap()),
        };
        Ok((e, &b[CHUNK_ENTRY_LEN..]))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    pub version: u16,
    pub content_type: ContentType,
    pub mode: Mode,
    pub flags: u8,
    pub lossy: Option<LossyParams>,
    pub original_size: u64,
    pub compressed_size: u64,
    pub checksum: u64,
    pub dict_id: u32,
    pub chunks: Vec<ChunkEntry>,
    pub extra: Vec<(u16, Vec<u8>)>,
}

impl Header {
    pub const FIXED_LAYOUT: &'static [(&'static str, usize, usize)] = &[
        ("magic", 0, 4),
        ("version", 4, 2),
        ("content_type", 6, 1),
        ("mode", 7, 1),
        ("flags", 8, 1),
        ("lossy_quality", 9, 1),
        ("header_len", 10, 2),
        ("dict_id", 12, 4),
        ("original_size", 16, 8),
        ("compressed_size", 24, 8),
        ("checksum", 32, 8),
        ("chunk_count", 40, 4),
        ("tlv_len", 44, 4),
        ("reserved", 48, 8),
    ];

    pub fn is_lossless(&self) -> bool {
        self.flags & flag::LOSSY == 0
    }

    pub fn is_raw(&self) -> bool {
        self.flags & flag::RAW_STORE != 0
    }

    pub fn is_passthrough(&self) -> bool {
        self.flags & flag::PASSTHROUGH != 0
    }

    pub fn tlv(&self, tag: u16) -> Option<&[u8]> {
        self.extra
            .iter()
            .find(|(t, _)| *t == tag)
            .map(|(_, v)| v.as_slice())
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut tlv = Vec::new();
        if let Some(p) = self.lossy {
            tlv.extend_from_slice(&tlv::LOSSY_PARAMS.to_be_bytes());
            p.write_tlv(&mut tlv);
        }
        for (tag, value) in &self.extra {
            if *tag == tlv::LOSSY_PARAMS {
                continue;
            }
            let len = value.len();
            tlv.extend_from_slice(&tag.to_be_bytes());
            tlv.extend_from_slice(&(len as u16).to_be_bytes());
            tlv.extend_from_slice(value);
        }
        debug_assert!(tlv.len() <= u32::MAX as usize);

        let header_len = FIXED_HEADER_LEN + tlv.len() + self.chunks.len() * CHUNK_ENTRY_LEN;
        assert!(
            header_len <= u16::MAX as usize,
            "header of {header_len} bytes does not fit the u16 header_len field"
        );

        let mut out = Vec::with_capacity(header_len);
        out.extend_from_slice(&MAGIC);
        out.extend_from_slice(&self.version.to_le_bytes());
        out.push(self.content_type as u8);
        out.push(self.mode as u8);
        out.push(self.flags);
        out.push(self.lossy.map(|p| p.quality).unwrap_or(0));
        out.extend_from_slice(&(header_len as u16).to_le_bytes());
        out.extend_from_slice(&self.dict_id.to_le_bytes());
        out.extend_from_slice(&self.original_size.to_le_bytes());
        out.extend_from_slice(&self.compressed_size.to_le_bytes());
        out.extend_from_slice(&self.checksum.to_le_bytes());
        out.extend_from_slice(&(self.chunks.len() as u32).to_le_bytes());
        out.extend_from_slice(&(tlv.len() as u32).to_le_bytes());
        out.extend_from_slice(&[0u8; 8]);
        debug_assert_eq!(out.len(), FIXED_HEADER_LEN);
        out.extend_from_slice(&tlv);
        for c in &self.chunks {
            c.write(&mut out);
        }
        out
    }

    pub fn to_compact_bytes(&self) -> Option<Vec<u8>> {
        if self.chunks.len() != 1 {
            return None;
        }
        let c = self.chunks[0];
        if c.original_offset != 0
            || c.original_size as u64 != self.original_size
            || c.compressed_size as u64 != self.compressed_size
        {
            return None;
        }
        if self.original_size > COMPACT_MAX_ORIGINAL {
            return None;
        }
        if self.dict_id != 0 || self.lossy.is_some() || self.flags & flag::LOSSY != 0 {
            return None;
        }
        if self.extra.iter().any(|(t, _)| {
            matches!(
                *t,
                tlv::DICT_FINGERPRINT
                    | tlv::LOSSY_PARAMS
                    | tlv::SOURCE_MTIME
                    | tlv::SOURCE_MODE
                    | tlv::SOURCE_NAME
                    | tlv::DICT_PAYLOAD
            )
        }) {
            return None;
        }
        let cm = (self.content_type as u8) | ((self.mode as u8) << 3);
        if self.content_type as u8 > 0x07 || self.mode as u8 > 0x06 {
            return None;
        }
        let mut out = Vec::with_capacity(16);
        out.extend_from_slice(if self.version >= 3 {
            &COMPACT_MAGIC
        } else {
            &COMPACT_MAGIC_V2
        });
        out.push(self.flags);
        out.push(cm);
        put_varint(&mut out, self.original_size);
        put_varint(&mut out, self.compressed_size);
        put_varint(&mut out, self.dict_id as u64);
        out.extend_from_slice(&self.checksum.to_le_bytes());
        Some(out)
    }

    pub fn from_bytes(b: &[u8]) -> Result<(Header, usize)> {
        if b.len() >= MAGIC.len() && b[..MAGIC.len()] == MAGIC {
            return Self::from_full_bytes(b);
        }
        if b.len() >= 2 && (b[..2] == COMPACT_MAGIC || b[..2] == COMPACT_MAGIC_V2) {
            return Self::from_compact_bytes(b);
        }
        if b.len() < MAGIC.len() {
            return Err(format_err(format!(
                "input is {} bytes, too short to be a .vdx container (need >= {})",
                b.len(),
                MAGIC.len()
            )));
        }
        let magic: [u8; 4] = b[0..4].try_into().unwrap();
        Err(Error::BadMagic(magic))
    }

    fn from_full_bytes(b: &[u8]) -> Result<(Header, usize)> {
        if b.len() < FIXED_HEADER_LEN {
            return Err(Error::Truncated {
                have: b.len() as u64,
                need: FIXED_HEADER_LEN as u64,
            });
        }
        let magic: [u8; 4] = b[0..4].try_into().unwrap();
        if magic != MAGIC {
            return Err(Error::BadMagic(magic));
        }
        let version = u16::from_le_bytes(b[4..6].try_into().unwrap());
        if version > FORMAT_VERSION {
            return Err(Error::UnsupportedVersion(version));
        }
        let content_type = ContentType::from_u8(b[6])?;
        let mode = Mode::from_u8(b[7])?;
        let flags = b[8];
        let lossy_quality = b[9];
        let header_len = u16::from_le_bytes(b[10..12].try_into().unwrap()) as usize;
        let dict_id = u32::from_le_bytes(b[12..16].try_into().unwrap());
        let original_size = u64::from_le_bytes(b[16..24].try_into().unwrap());
        let compressed_size = u64::from_le_bytes(b[24..32].try_into().unwrap());
        let checksum = u64::from_le_bytes(b[32..40].try_into().unwrap());
        let chunk_count = u32::from_le_bytes(b[40..44].try_into().unwrap()) as usize;
        let tlv_len = u32::from_le_bytes(b[44..48].try_into().unwrap()) as usize;

        if chunk_count == 0 {
            return Err(format_err("chunk table is empty; v1 requires >= 1 chunk"));
        }
        let expect = FIXED_HEADER_LEN
            .checked_add(tlv_len)
            .and_then(|v| v.checked_add(chunk_count.checked_mul(CHUNK_ENTRY_LEN)?))
            .ok_or_else(|| Error::TooLarge("header length overflows".into()))?;
        if header_len != expect {
            return Err(format_err(format!(
                "header_len {header_len} disagrees with tlv_len {tlv_len} + {chunk_count} chunks (expected {expect})"
            )));
        }
        if b.len() < header_len {
            return Err(Error::Truncated {
                have: b.len() as u64,
                need: header_len as u64,
            });
        }

        let tlv_region = &b[FIXED_HEADER_LEN..FIXED_HEADER_LEN + tlv_len];
        let mut extra: Vec<(u16, Vec<u8>)> = Vec::new();
        let mut lossy = None;
        let mut p = 0usize;
        while p < tlv_region.len() {
            if p + 4 > tlv_region.len() {
                return Err(format_err("truncated TLV record header"));
            }
            let tag = u16::from_be_bytes([tlv_region[p], tlv_region[p + 1]]);
            let len = u16::from_be_bytes([tlv_region[p + 2], tlv_region[p + 3]]) as usize;
            p += 4;
            if p + len > tlv_region.len() {
                return Err(format_err(format!(
                    "TLV tag {tag:#06x} claims {len} bytes, region is short"
                )));
            }
            let value = &tlv_region[p..p + len];
            p += len;
            match tag {
                tlv::LOSSY_PARAMS => lossy = Some(LossyParams::read_tlv(value)?),
                _ => extra.push((tag, value.to_vec())),
            }
        }
        if flags & flag::LOSSY != 0 && lossy.is_none() {
            return Err(format_err("LOSSY flag set but no lossy params TLV present"));
        }
        if lossy.is_some() && lossy.map(|p| p.quality) != Some(lossy_quality) {
            return Err(format_err(
                "lossy_quality byte disagrees with lossy params TLV",
            ));
        }

        let mut chunks = Vec::with_capacity(chunk_count);
        let table = &b[FIXED_HEADER_LEN + tlv_len..header_len];
        let mut p = 0usize;
        for _ in 0..chunk_count {
            let (c, rest) = ChunkEntry::read(&table[p..])?;
            chunks.push(c);
            p = table.len() - rest.len();
        }
        debug_assert_eq!(p, table.len());

        let header = Header {
            version,
            content_type,
            mode,
            flags,
            lossy,
            original_size,
            compressed_size,
            checksum,
            dict_id,
            chunks,
            extra,
        };
        Ok((header, header_len))
    }

    fn from_compact_bytes(b: &[u8]) -> Result<(Header, usize)> {
        let mut p = b
            .get(COMPACT_MAGIC.len()..)
            .ok_or_else(|| format_err("truncated compact header"))?;
        if p.len() < 2 {
            return Err(format_err("truncated compact header"));
        }
        let flags = p[0];
        let cm = p[1];
        p = &p[2..];
        let content_type = ContentType::from_u8(cm & 0x07)?;
        let mode = Mode::from_u8(cm >> 3)?;
        let mut q = p;
        let original_size = get_varint(&mut q)?;
        if original_size > COMPACT_MAX_ORIGINAL {
            return Err(format_err(format!(
                "compact container declares {original_size} original bytes; the compact form is capped at {COMPACT_MAX_ORIGINAL}"
            )));
        }
        let compressed_size = get_varint(&mut q)?;
        let dict_id = get_varint(&mut q)?;
        if q.len() < 8 {
            return Err(format_err("truncated compact header"));
        }
        let checksum = u64::from_le_bytes(q[..8].try_into().unwrap());
        let header_len = b.len() - (q.len() - 8);
        if dict_id != 0 {
            return Err(format_err(
                "compact container carries a dictionary id; compact+dict is not implemented",
            ));
        }
        if flags & flag::LOSSY != 0 {
            return Err(format_err(
                "compact container sets LOSSY without lossy params",
            ));
        }
        let original_size_u32: u32 = original_size
            .try_into()
            .map_err(|_| format_err("compact container original size overflows u32"))?;
        let compressed_size_u32: u32 = compressed_size
            .try_into()
            .map_err(|_| format_err("compact container body size overflows u32"))?;
        let header = Header {
            version: if b[..2] == COMPACT_MAGIC_V2 { 2 } else { 3 },
            content_type,
            mode,
            flags,
            lossy: None,
            original_size,
            compressed_size,
            checksum,
            dict_id: 0,
            chunks: vec![ChunkEntry {
                original_offset: 0,
                original_size: original_size_u32,
                compressed_size: compressed_size_u32,
            }],
            extra: Vec::new(),
        };
        Ok((header, header_len))
    }

    pub fn raw(
        content_type: ContentType,
        mode: Mode,
        original_size: u64,
        checksum: u64,
        extra: Vec<(u16, Vec<u8>)>,
    ) -> Header {
        Header {
            version: FORMAT_VERSION,
            content_type,
            mode,
            flags: flag::RAW_STORE,
            lossy: None,
            original_size,
            compressed_size: original_size,
            checksum,
            dict_id: 0,
            chunks: vec![ChunkEntry {
                original_offset: 0,
                original_size: original_size.min(u32::MAX as u64) as u32,
                compressed_size: original_size.min(u32::MAX as u64) as u32,
            }],
            extra,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Header {
        Header {
            version: FORMAT_VERSION,
            content_type: ContentType::Text,
            mode: Mode::Neutron,
            flags: flag::LOSSY | flag::LDM_USED,
            lossy: Some(LossyParams {
                quality: 77,
                sample_rate_target: 48_000,
                bit_depth_target: 16,
                precision: Precision::Fp16,
                chroma_subsampling: 1,
                reserved: 9,
            }),
            original_size: 123_456_789,
            compressed_size: 42_000_000,
            checksum: 0xdead_beef_1234_5678,
            dict_id: 0xABCD_1234,
            chunks: (0..3)
                .map(|i| ChunkEntry {
                    original_offset: i * 1_000_000,
                    original_size: 1_000_000,
                    compressed_size: 400_000,
                })
                .collect(),
            extra: vec![
                (tlv::PIPELINE, b"generic".to_vec()),
                (tlv::ENCODER, b"implode-core/0.1.0".to_vec()),
                (0xBEEF, vec![1, 2, 3, 4, 5]),
            ],
        }
    }

    #[test]
    fn round_trip() {
        let h = sample();
        let bytes = h.to_bytes();
        let expect_len = FIXED_HEADER_LEN
            + LossyParams::TLV_LEN
            + 4
            + h.extra.iter().map(|(_, v)| v.len() + 4).sum::<usize>()
            + 3 * CHUNK_ENTRY_LEN;
        assert_eq!(bytes.len(), expect_len);
        let (back, body_off) = Header::from_bytes(&bytes).unwrap();
        assert_eq!(body_off, bytes.len());
        assert_eq!(back, h);
    }

    #[test]
    fn compact_rejects_a_declared_oversize_file() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&COMPACT_MAGIC);
        bytes.push(0);
        bytes.push(0);
        put_varint(&mut bytes, COMPACT_MAX_ORIGINAL + 1);
        put_varint(&mut bytes, 16);
        put_varint(&mut bytes, 0);
        bytes.extend_from_slice(&0u64.to_le_bytes());
        assert!(Header::from_bytes(&bytes).is_err());
    }

    #[test]
    fn bad_magic_is_rejected() {
        let mut b = sample().to_bytes();
        b[0] = b'X';
        assert!(matches!(Header::from_bytes(&b), Err(Error::BadMagic(_))));
    }

    #[test]
    fn future_version_is_rejected() {
        let mut b = sample().to_bytes();
        b[4..6].copy_from_slice(&99u16.to_le_bytes());
        assert!(matches!(
            Header::from_bytes(&b),
            Err(Error::UnsupportedVersion(99))
        ));
    }

    #[test]
    fn unknown_tlv_tags_are_preserved_and_skippable() {
        let h = sample();
        let bytes = h.to_bytes();
        let (back, _) = Header::from_bytes(&bytes).unwrap();
        assert_eq!(back.tlv(0xBEEF).unwrap(), &[1, 2, 3, 4, 5]);
    }

    #[test]
    fn truncated_input_is_rejected() {
        let bytes = sample().to_bytes();
        for cut in [0usize, 1, 10, FIXED_HEADER_LEN - 1] {
            assert!(
                Header::from_bytes(&bytes[..cut]).is_err(),
                "cut={cut} should fail"
            );
        }
        for cut in [FIXED_HEADER_LEN + 1, bytes.len() - 1] {
            assert!(
                Header::from_bytes(&bytes[..cut]).is_err(),
                "cut={cut} should fail"
            );
        }
    }

    #[test]
    fn lossy_flag_without_params_is_rejected() {
        let mut h = sample();
        h.lossy = None;
        let bytes = h.to_bytes();
        assert!(Header::from_bytes(&bytes).is_err());
    }

    #[test]
    fn mode_and_content_round_trip_through_bytes() {
        for m in Mode::ALL {
            assert_eq!(Mode::from_u8(m as u8).unwrap(), m);
            assert_eq!(Mode::from_name(m.as_str()).unwrap(), m);
        }
        for c in ContentType::ALL {
            assert_eq!(ContentType::from_u8(c as u8).unwrap(), c);
        }
    }

    fn tiny_sample() -> Header {
        Header {
            version: FORMAT_VERSION,
            content_type: ContentType::Text,
            mode: Mode::Fast,
            flags: 0,
            lossy: None,
            original_size: 100,
            compressed_size: 60,
            checksum: 0x1234_5678_9abc_def0,
            dict_id: 0,
            chunks: vec![ChunkEntry {
                original_offset: 0,
                original_size: 100,
                compressed_size: 60,
            }],
            extra: vec![(tlv::PIPELINE, b"generic".to_vec())],
        }
    }

    #[test]
    fn compact_round_trip_drops_nothing_decode_needs() {
        let h = tiny_sample();
        let bytes = h.to_compact_bytes().expect("tiny header is eligible");
        assert_eq!(bytes.len(), 15);
        assert_eq!(&bytes[..2], &COMPACT_MAGIC);
        let (back, off) = Header::from_bytes(&bytes).unwrap();
        assert_eq!(off, bytes.len());
        assert_eq!(back.version, FORMAT_VERSION);
        assert_eq!(back.content_type, ContentType::Text);
        assert_eq!(back.mode, Mode::Fast);
        assert_eq!(back.flags, 0);
        assert_eq!(back.original_size, 100);
        assert_eq!(back.compressed_size, 60);
        assert_eq!(back.checksum, 0x1234_5678_9abc_def0);
        assert_eq!(back.dict_id, 0);
        assert_eq!(back.chunks.len(), 1);
        assert_eq!(back.chunks[0].original_offset, 0);
        assert!(back.extra.is_empty());
    }

    #[test]
    fn retired_photon_mode_tags_still_parse() {
        assert_eq!(Mode::from_u8(4).unwrap(), Mode::Neutron);
        assert_eq!(Mode::from_u8(5).unwrap(), Mode::Neutron);
        assert!(Mode::from_u8(7).is_err());
        assert!(Mode::from_name("photon-browse").is_err());
    }

    #[test]
    fn compact_accepts_web_sized_single_chunks() {
        let mut h = tiny_sample();
        h.mode = Mode::Balanced;
        h.original_size = 512 * 1024;
        h.chunks[0].original_size = (512 * 1024) as u32;
        let bytes = h
            .to_compact_bytes()
            .expect("512 KiB single chunk fits compact");
        let (back, _) = Header::from_bytes(&bytes).unwrap();
        assert_eq!(back.mode, Mode::Balanced);
        assert_eq!(back.original_size, 512 * 1024);
    }

    #[test]
    fn compact_gate_rejects_everything_it_cannot_express() {
        let mut h = tiny_sample();
        h.chunks.push(h.chunks[0]);
        assert!(h.to_compact_bytes().is_none());
        let mut h = tiny_sample();
        h.original_size = COMPACT_MAX_ORIGINAL + 1;
        h.chunks[0].original_size = (COMPACT_MAX_ORIGINAL + 1) as u32;
        assert!(h.to_compact_bytes().is_none());
        let mut h = tiny_sample();
        h.dict_id = 1;
        assert!(h.to_compact_bytes().is_none());
        let mut h = tiny_sample();
        h.extra.push((tlv::DICT_FINGERPRINT, vec![0u8; 8]));
        assert!(h.to_compact_bytes().is_none());
        let mut h = tiny_sample();
        h.flags |= flag::LOSSY;
        assert!(h.to_compact_bytes().is_none());
        let mut h = tiny_sample();
        h.chunks[0].compressed_size = 61;
        assert!(h.to_compact_bytes().is_none());
    }

    #[test]
    fn compact_truncations_fail_not_panic() {
        let bytes = tiny_sample().to_compact_bytes().unwrap();
        for cut in 0..bytes.len() {
            assert!(
                Header::from_bytes(&bytes[..cut]).is_err(),
                "cut={cut} should fail"
            );
        }
        let mut bad = bytes.clone();
        bad[3] = 0xFF;
        assert!(Header::from_bytes(&bad).is_err());
    }
}
