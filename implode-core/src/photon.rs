//! Photon: the streaming/browsing profile of the existing Implode container.
//!
//! Photon does not change the codec. It exposes two ways to use the chunk table:
//! `PhotonStreaming` writes short independent chunks for bounded-memory sequential
//! decode, and `PhotonBrowsing` keeps the same container seekable so a browser can
//! decode only the chunks that overlap a requested byte range.

use std::io::{Read, Seek, SeekFrom};

use crate::dict::Dictionary;
use crate::format::Header;
use crate::pipeline::generic::decode_chunk_with;
use crate::{Error, Result};

/// A seekable `.vdx` reader backed by its chunk table.
///
/// Only the header is read up front. A range request seeks directly to the relevant
/// chunk payloads, so browsing does not expand the whole file.
pub struct PhotonFile<R> {
    reader: R,
    header: Header,
    body_offset: u64,
    chunk_offsets: Vec<u64>,
    dict: Dictionary,
}

impl<R: Read + Seek> PhotonFile<R> {
    /// Open a seekable container. Full (`VDX1`) headers are streamed; compact (`vx`)
    /// headers are small and are read in one block for compatibility.
    pub fn open(mut reader: R) -> Result<Self> {
        let mut first = [0u8; 12];
        reader.read_exact(&mut first).map_err(io_error)?;
        let (header, header_len) = if first.starts_with(&crate::format::MAGIC) {
            let header_len = u16::from_le_bytes([first[10], first[11]]) as usize;
            let mut buf = vec![0u8; header_len.max(first.len())];
            buf[..first.len()].copy_from_slice(&first);
            if header_len > first.len() {
                reader
                    .read_exact(&mut buf[first.len()..])
                    .map_err(io_error)?;
            }
            Header::from_bytes(&buf)?
        } else {
            // Compact headers are a handful of varints plus an 8-byte checksum (well
            // under 64 bytes). Read a bounded prefix: `Header::from_bytes` derives the
            // header length from the prefix, so there is no need to load the body.
            let mut buf = first.to_vec();
            reader
                .by_ref()
                .take(52)
                .read_to_end(&mut buf)
                .map_err(io_error)?;
            Header::from_bytes(&buf)?
        };
        let mut chunk_offsets = Vec::with_capacity(header.chunks.len());
        let mut off = 0u64;
        for c in &header.chunks {
            chunk_offsets.push(off);
            off = off
                .checked_add(c.compressed_size as u64)
                .ok_or_else(|| Error::TooLarge("chunk body overflows".into()))?;
        }
        let dict = crate::parallel::resolve_dictionary(&header, &[])?;
        Ok(Self {
            reader,
            header,
            body_offset: header_len as u64,
            chunk_offsets,
            dict,
        })
    }

    /// Parsed container header.
    pub fn header(&self) -> &Header {
        &self.header
    }

    /// Number of independently decodable chunks.
    pub fn chunk_count(&self) -> usize {
        self.header.chunks.len()
    }

    /// Decode one chunk by index.
    pub fn chunk(&mut self, index: usize) -> Result<Vec<u8>> {
        let entry = *self
            .header
            .chunks
            .get(index)
            .ok_or_else(|| Error::CorruptStream(format!("chunk {index} out of range")))?;
        let pos = self.body_offset + self.chunk_offsets[index];
        self.reader.seek(SeekFrom::Start(pos)).map_err(io_error)?;
        let mut payload = vec![0u8; entry.compressed_size as usize];
        self.reader.read_exact(&mut payload).map_err(io_error)?;
        let (data, _) = decode_chunk_with(&payload, &self.dict, false)?;
        if data.len() != entry.original_size as usize {
            return Err(Error::CorruptStream(format!(
                "chunk {index} decoded to {} bytes, table says {}",
                data.len(),
                entry.original_size
            )));
        }
        Ok(data)
    }

    /// Decode the bytes in `[offset, offset + len)`, touching only overlapping chunks.
    pub fn range(&mut self, offset: u64, len: usize) -> Result<Vec<u8>> {
        let end = offset
            .checked_add(len as u64)
            .ok_or_else(|| Error::TooLarge("range overflows".into()))?;
        if end > self.header.original_size {
            return Err(Error::CorruptStream("range exceeds original size".into()));
        }
        let mut out = Vec::with_capacity(len);
        let chunks = self.header.chunks.clone();
        for (i, c) in chunks.iter().enumerate() {
            let cstart = c.original_offset;
            let cend = cstart + c.original_size as u64;
            if cend <= offset || cstart >= end {
                continue;
            }
            let data = self.chunk(i)?;
            let a = offset.max(cstart) - cstart;
            let b = end.min(cend) - cstart;
            out.extend_from_slice(&data[a as usize..b as usize]);
        }
        if out.len() != len {
            return Err(Error::CorruptStream(format!(
                "range decoded {} bytes, expected {len}",
                out.len()
            )));
        }
        Ok(out)
    }

    /// Decode the whole original input sequentially through the chunk table.
    pub fn read_all(&mut self) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(self.header.original_size as usize);
        for i in 0..self.chunk_count() {
            out.extend_from_slice(&self.chunk(i)?);
        }
        Ok(out)
    }

    /// Decode the whole input with all available cores. Chunks are independent, so
    /// this is the throughput path; range requests stay single-chunk.
    pub fn read_all_parallel(&mut self) -> Result<Vec<u8>> {
        use rayon::prelude::*;
        let mut payloads = Vec::with_capacity(self.header.chunks.len());
        for (i, c) in self.header.chunks.iter().enumerate() {
            let pos = self.body_offset + self.chunk_offsets[i];
            self.reader.seek(SeekFrom::Start(pos)).map_err(io_error)?;
            let mut payload = vec![0u8; c.compressed_size as usize];
            self.reader.read_exact(&mut payload).map_err(io_error)?;
            payloads.push(payload);
        }
        let decoded: Vec<Result<Vec<u8>>> = payloads
            .par_iter()
            .map(|p| decode_chunk_with(p, &self.dict, true).map(|(d, _)| d))
            .collect();
        let mut out = Vec::with_capacity(self.header.original_size as usize);
        for (i, r) in decoded.into_iter().enumerate() {
            let d = r?;
            if d.len() != self.header.chunks[i].original_size as usize {
                return Err(Error::CorruptStream(format!(
                    "chunk {i} decoded to {} bytes, table says {}",
                    d.len(),
                    self.header.chunks[i].original_size
                )));
            }
            out.extend_from_slice(&d);
        }
        Ok(out)
    }
}

fn io_error(source: std::io::Error) -> Error {
    Error::Io {
        path: "<photon reader>".into(),
        source,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parallel::CompressOptions;
    use crate::stream::{compress_stream_to_vec, Control};
    use crate::Mode;
    use std::io::Cursor;

    #[test]
    fn browsing_profile_decodes_arbitrary_ranges() {
        let data = b"photon browsing range test\n".repeat(300_000);
        let opts = CompressOptions::new(Mode::PhotonBrowsing, 2);
        let (encoded, _) = compress_stream_to_vec(&data, &opts, &mut Control::new()).unwrap();
        let mut f = PhotonFile::open(Cursor::new(encoded)).unwrap();
        assert!(f.chunk_count() > 1, "Photon must be chunked");
        assert_eq!(f.read_all().unwrap(), data);
        for (off, len) in [(0, 19), (1024, 777), (data.len() - 123, 123)] {
            assert_eq!(f.range(off as u64, len).unwrap(), &data[off..off + len]);
        }
    }

    #[test]
    fn streaming_profile_round_trips_sequentially() {
        let data = b"photon streaming profile\n".repeat(50_000);
        let opts = CompressOptions::new(Mode::PhotonStreaming, 2);
        let (encoded, _) = compress_stream_to_vec(&data, &opts, &mut Control::new()).unwrap();
        let mut f = PhotonFile::open(Cursor::new(encoded)).unwrap();
        assert_eq!(f.header().mode, Mode::PhotonStreaming);
        assert_eq!(f.read_all().unwrap(), data);
    }
}
