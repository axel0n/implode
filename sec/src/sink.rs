//! Output sinks: a real file, or a seekable counter used by `--dry-run`.

use std::fs::File;
use std::io::{self, BufWriter, Seek, SeekFrom, Write};

/// A write-only, seekable sink that discards bytes but tracks the final size.
/// ZIP writers need `Seek` to patch local headers, so a plain `io::sink()` is
/// not enough.
#[derive(Debug, Default)]
pub struct CountingSink {
    position: u64,
    length: u64,
}

impl CountingSink {
    pub fn length(&self) -> u64 {
        self.length
    }
}

impl Write for CountingSink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.position = self.position.saturating_add(buf.len() as u64);
        self.length = self.length.max(self.position);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for CountingSink {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let new = match pos {
            SeekFrom::Start(n) => n as i128,
            SeekFrom::Current(n) => self.position as i128 + n as i128,
            SeekFrom::End(n) => self.length as i128 + n as i128,
        };
        if new < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "seek before start",
            ));
        }
        self.position = new as u64;
        Ok(self.position)
    }
}

pub enum OutputSink {
    File(BufWriter<File>),
    Count(CountingSink),
}

impl OutputSink {
    pub fn file(file: File) -> Self {
        Self::File(BufWriter::with_capacity(1 << 20, file))
    }

    pub fn counting() -> Self {
        Self::Count(CountingSink::default())
    }

    pub fn counted(&self) -> u64 {
        match self {
            Self::File(_) => 0,
            Self::Count(sink) => sink.length(),
        }
    }

    /// Flush and report the number of bytes in the output.
    pub fn finish(self) -> io::Result<u64> {
        match self {
            Self::File(mut file) => {
                file.flush()?;
                let file = file.into_inner().map_err(|err| err.into_error())?;
                Ok(file.metadata()?.len())
            }
            Self::Count(sink) => Ok(sink.length()),
        }
    }
}

impl Write for OutputSink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::File(file) => file.write(buf),
            Self::Count(sink) => sink.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::File(file) => file.flush(),
            Self::Count(sink) => sink.flush(),
        }
    }
}

impl Seek for OutputSink {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        match self {
            Self::File(file) => file.seek(pos),
            Self::Count(sink) => sink.seek(pos),
        }
    }
}
