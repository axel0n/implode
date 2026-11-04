//! Criterion benchmark: naive two-step recompression vs SEC's in-RAM pump.
//!
//! Run with:
//!     cargo bench --bench recompress
//!
//! Two groups are measured:
//! * `warm-cache` - typical desktop/server page-cache behaviour
//! * `fsync` - the intermediate temp file is flushed to stable storage before
//!   being read back (the naive path's real cost)
//!
//! The payload is generated once per benchmark group.  Both paths write the
//! same final `.tar.zst`; only the naive path materialises the decompressed
//! tar in between.

use std::fs::{self, File, OpenOptions};
use std::hint::black_box;
use std::io::{self, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use criterion::{criterion_group, criterion_main, Criterion, Throughput};
use tempfile::TempDir;

use sec::codec::{Encoder, StreamCodec};
use sec::recompress;
use sec::sink::OutputSink;
use sec::RecompressOptions;

const PAYLOAD_MIB: usize = 32;
const ZSTD_LEVEL: i32 = 6;

fn make_payload(mib: usize) -> Vec<u8> {
    let block: Vec<u8> = (0..1024).map(|i| ((i * 131) % 251) as u8).collect();
    let text = b"short echo compression: skip the intermediate file\n";
    let mut data = Vec::with_capacity(mib * 1024 * 1024 + 256 * 1024);
    while data.len() < mib * 1024 * 1024 {
        data.extend_from_slice(text);
        data.extend_from_slice(&block);
    }
    // A little incompressible noise keeps the benchmark honest.
    data.extend((0..256 * 1024u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8));
    data
}

struct Fixture {
    _dir: TempDir,
    src: PathBuf,
    dst: PathBuf,
    temp: PathBuf,
    payload_len: u64,
}

impl Fixture {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let payload = make_payload(PAYLOAD_MIB);
        let src = dir.path().join("source.tar.gz");
        let file = File::create(&src).unwrap();
        let sink = OutputSink::file(file);
        let mut encoder = Encoder::new(StreamCodec::Gzip, sink, 1).unwrap();
        encoder.write_all(&payload).unwrap();
        encoder.finish().unwrap().finish().unwrap();

        Self {
            dst: dir.path().join("out.tar.zst"),
            temp: dir.path().join("intermediate.tar"),
            src,
            payload_len: payload.len() as u64,
            _dir: dir,
        }
    }
}

fn sync_file(path: &Path) {
    let file = OpenOptions::new().write(true).open(path).unwrap();
    file.sync_all().unwrap();
}

fn naive(fixture: &Fixture, fsync_intermediate: bool) -> u64 {
    // 1. decompress to a real temporary file
    {
        let input = BufReader::with_capacity(1 << 20, File::open(&fixture.src).unwrap());
        let mut decoder = sec::codec::Decoder::new(StreamCodec::Gzip, input).unwrap();
        let mut output = BufWriter::with_capacity(1 << 20, File::create(&fixture.temp).unwrap());
        io::copy(&mut decoder, &mut output).unwrap();
        output.flush().unwrap();
        if fsync_intermediate {
            output.get_ref().sync_all().unwrap();
        }
    }
    let intermediate = fs::metadata(&fixture.temp).unwrap().len();

    // 2. compress the temp file to the final archive
    {
        let mut input = BufReader::with_capacity(1 << 20, File::open(&fixture.temp).unwrap());
        let sink = OutputSink::file(File::create(&fixture.dst).unwrap());
        let mut encoder = Encoder::new(StreamCodec::Zstd, sink, ZSTD_LEVEL).unwrap();
        io::copy(&mut input, &mut encoder).unwrap();
        encoder.finish().unwrap().finish().unwrap();
    }

    intermediate + fs::metadata(&fixture.dst).unwrap().len()
}

fn sec_path(fixture: &Fixture) -> u64 {
    let stats = recompress(
        &fixture.src,
        &fixture.dst,
        &RecompressOptions {
            codec: "zstd".into(),
            level: Some(ZSTD_LEVEL),
            pool_mb: 64.0,
            chunk_kb: 1024,
            force: true,
            ..Default::default()
        },
    )
    .unwrap();
    stats.output_bytes
}

fn bench_group(c: &mut Criterion, name: &str, fsync_intermediate: bool, sync_final: bool) {
    let fixture = Fixture::new();
    let mut group = c.benchmark_group(name);
    group.throughput(Throughput::Bytes(fixture.payload_len));
    group.sample_size(20);
    group.measurement_time(Duration::from_secs(8));
    group.warm_up_time(Duration::from_secs(2));

    group.bench_function("naive_temp_file", |b| {
        b.iter(|| {
            let written = naive(&fixture, fsync_intermediate);
            if sync_final {
                sync_file(&fixture.dst);
            }
            black_box(written)
        })
    });

    group.bench_function("sec_ram_pipeline", |b| {
        b.iter(|| {
            let written = sec_path(&fixture);
            if sync_final {
                sync_file(&fixture.dst);
            }
            black_box(written)
        })
    });

    group.finish();
}

fn benchmark(c: &mut Criterion) {
    bench_group(c, "warm-cache", false, false);
    bench_group(c, "fsync-intermediate", true, true);
}

criterion_group!(benches, benchmark);
criterion_main!(benches);
