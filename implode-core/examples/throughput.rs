//! In-process throughput harness (Track C): warm compress/decompress loops, no spawns.
//!
//! Measures codec time only: single process, `threads = 1`, verify outside the loop,
//! median of N iters after warmup. Optional `--ref` column runs the pinned zstd/xz CLIs
//! (spawned, spawn-subtracted) for an honest same-machine comparison.
//!
//! Usage:
//!   cargo run --release --example throughput -- <file>... [--modes fast,balanced,neutron]
//!     [--iters 20] [--warmup 3] [--ref]

use implode_core::parallel::{self, CompressOptions, DecompressOptions};
use implode_core::{checksum, Mode};
use std::time::Instant;

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[v.len() / 2]
}

fn parse_modes(s: &str) -> Vec<Mode> {
    s.split(',')
        .filter_map(|m| match m.trim() {
            "fast" => Some(Mode::Fast),
            "balanced" => Some(Mode::Balanced),
            "neutron" => Some(Mode::Neutron),
            _ => None,
        })
        .collect()
}

fn main() {
    let mut files: Vec<String> = Vec::new();
    let mut modes = vec![Mode::Fast, Mode::Balanced, Mode::Neutron];
    let mut iters = 20usize;
    let mut warmup = 3usize;
    let mut with_ref = false;
    // Decode staging: repeat the input to this many MB for the DECODE loop only, so
    // per-byte decode throughput isn't spawn-noise (refs) or timer-grain limited.
    // Ratio always comes from the real file. 0 disables staging.
    let mut stage_mb = 8usize;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--modes" => modes = parse_modes(&args.next().expect("--modes needs a value")),
            "--iters" => {
                iters = args
                    .next()
                    .expect("--iters needs a value")
                    .parse()
                    .expect("iters")
            }
            "--warmup" => {
                warmup = args
                    .next()
                    .expect("--warmup needs a value")
                    .parse()
                    .expect("warmup")
            }
            "--ref" => with_ref = true,
            "--stage-mb" => {
                stage_mb = args
                    .next()
                    .expect("--stage-mb needs a value")
                    .parse()
                    .expect("stage-mb")
            }
            f => files.push(f.to_string()),
        }
    }
    assert!(
        !files.is_empty(),
        "usage: throughput <file>... [--modes ..] [--iters N] [--ref]"
    );

    println!("file,size,mode,ratio,comp_ms,comp_mbs,dec_ms,dec_mbs");
    for f in &files {
        let data = std::fs::read(f).expect("read input");
        let want = checksum::xxh64(&data);
        for &mode in &modes {
            let mut o = CompressOptions::new(mode, 0);
            o.threads = 1;
            o.verify = false;
            o.dict = Default::default();
            o.auto_dict = false;
            // Warmup outside timing; one verified round-trip proves the path.
            let mut file = Vec::new();
            for _ in 0..warmup {
                let (b, _) = parallel::compress(&data, &o).expect("compress");
                file = b;
            }
            let dopts = DecompressOptions {
                threads: 1,
                ..Default::default()
            };
            let (back, _) = parallel::decompress(&file, &dopts).expect("decompress");
            assert_eq!(
                checksum::xxh64(&back),
                want,
                "roundtrip mismatch for {f} {mode:?}"
            );
            let ratio = file.len() as f64 / data.len() as f64;

            let mut ct = Vec::with_capacity(iters);
            for _ in 0..iters {
                let t = Instant::now();
                let (b, _) = parallel::compress(&data, &o).expect("compress");
                std::hint::black_box(b.len());
                ct.push(t.elapsed().as_secs_f64() * 1e3);
            }
            let mut dt = Vec::with_capacity(iters);
            // Decode throughput on a fixed FRESH-text blob (distinct _dictsrc files to
            // >= stage_mb): repeats would push every decoder into memcpy-regime and flatter
            // real differences. Ratio always comes from the real file. Built once per run.
            let fresh = fresh_text_blob(stage_mb);
            let (fresh_file, _) = parallel::compress(&fresh, &o).expect("compress fresh");
            let (fback, _) = parallel::decompress(&fresh_file, &dopts).expect("decompress fresh");
            assert_eq!(fback, fresh, "fresh roundtrip mismatch for {f} {mode:?}");
            for _ in 0..iters {
                let t = Instant::now();
                let (b, _) = parallel::decompress(&fresh_file, &dopts).expect("decompress");
                std::hint::black_box(b.len());
                dt.push(t.elapsed().as_secs_f64() * 1e3);
            }
            let cm = median(ct);
            let dm = median(dt);
            let mb = data.len() as f64 / 1e6;
            let fmb = fresh.len() as f64 / 1e6;
            println!(
                "{},{},{:?},{:.4},{:.2},{:.1},{:.2},{:.1}",
                f,
                data.len(),
                mode,
                ratio,
                cm,
                mb / (cm / 1e3),
                dm,
                fmb / (dm / 1e3)
            );
        }
        if with_ref {
            ref_columns(f, &data, iters, warmup, stage_mb);
        }
    }
}

/// Fixed fresh-text blob for decode staging: distinct _dictsrc files concatenated to
/// >= `mb` megabytes (sorted paths = deterministic). Repeats would push decoders into
/// > memcpy-regime; distinct bytes keep it representative. Cached after first build.
fn fresh_text_blob(mb: usize) -> Vec<u8> {
    use std::sync::OnceLock;
    static BLOB: OnceLock<Vec<u8>> = OnceLock::new();
    BLOB.get_or_init(|| {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("implode-core has a parent")
            .to_path_buf();
        let mut paths = Vec::new();
        for sub in ["corpus/_dictsrc/text", "corpus/_dictsrc/prose"] {
            let rd = std::fs::read_dir(root.join(sub)).expect("dictsrc dir");
            let mut v: Vec<_> = rd.filter_map(|e| e.ok()).map(|e| e.path()).collect();
            v.sort();
            paths.extend(v.into_iter().filter(|p| p.is_file()));
        }
        let target = mb.max(1) * 1_000_000;
        let mut out = Vec::with_capacity(target);
        for p in paths.iter().cycle() {
            if out.len() >= target {
                break;
            }
            if let Ok(b) = std::fs::read(p) {
                let take = (target - out.len()).min(b.len());
                out.extend_from_slice(&b[..take]);
            }
        }
        assert!(
            out.len() >= target,
            "not enough distinct bytes for fresh blob"
        );
        out
    })
    .clone()
}

/// Spawned zstd/xz reference columns with spawn subtraction.
///
/// Medians over the same iters/warmup. Spawn constants are .NET-measured `--version`
/// medians (zstd 26 ms, xz 25 ms): pure process-startup cost, subtracted so the
/// comparison is codec-vs-codec. Floored at 0.5 ms; tiny files stay noisy — read the
/// 100 KB+ rows for conclusions. Labels every row `ref` so headlines never mix them in.
fn ref_columns(path: &str, data: &[u8], iters: usize, warmup: usize, stage_mb: usize) {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("implode-core has a parent")
        .to_path_buf();
    let zstd = root.join(".tools/zstd/zstd-v1.5.6-win64/zstd.exe");
    let xz = root.join(".tools/xz/bin_x86-64/xz.exe");
    if !zstd.is_file() || !xz.is_file() {
        eprintln!("--ref: pinned CLIs missing, skipping reference columns");
        return;
    }
    let dir = std::env::temp_dir().join(format!("throughput-ref-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("tmpdir");
    let src = dir.join("in.bin");
    std::fs::write(&src, data).expect("stage input");
    let want = checksum::xxh64(data);

    // (label, exe, comp args, dec args, spawn_ms). All I/O is file-in / memory-out;
    // nothing but the codec is timed. Spawn constants are .NET-measured `--version`
    // medians (zstd 26 ms, xz 25 ms).
    type Rival<'a> = (&'a str, std::path::PathBuf, Vec<&'a str>, Vec<&'a str>, f64);
    let cfgs: Vec<Rival> = vec![
        (
            "zstd/3",
            zstd.clone(),
            vec!["-q", "-T1", "-3", "-c"],
            vec!["-q", "-d", "-T1", "-c"],
            26.0,
        ),
        (
            "zstd/19",
            zstd.clone(),
            vec!["-q", "-T1", "-19", "-c"],
            vec!["-q", "-d", "-T1", "-c"],
            26.0,
        ),
        (
            "xz/6",
            xz.clone(),
            vec!["-q", "-6", "-c"],
            vec!["-q", "-d", "-c"],
            25.0,
        ),
        (
            "xz/9e",
            xz.clone(),
            vec!["-q", "-9e", "-c"],
            vec!["-q", "-d", "-c"],
            25.0,
        ),
    ];
    for (label, exe, cargs, dargs, spawn) in &cfgs {
        let mut ct = Vec::with_capacity(iters);
        let mut comp_bytes = Vec::new();
        for _ in 0..warmup.max(1) {
            let (_, b) = run_mem(exe, cargs, &src);
            comp_bytes = b;
        }
        for _ in 0..iters {
            let (ms, b) = run_mem(exe, cargs, &src);
            ct.push(ms);
            comp_bytes = b;
        }
        let cbytes = comp_bytes.len();
        // Verify once via a file-staged decode (outside timing).
        let cf = dir.join(format!("{}.c", label.replace('/', "_")));
        std::fs::write(&cf, &comp_bytes).expect("stage comp bytes");
        let (_, back) = run_mem(exe, dargs, &cf);
        assert_eq!(checksum::xxh64(&back), want, "ref roundtrip mismatch");
        // Decode throughput on the same fresh-text blob as the main loop (fair: the
        // repeat-staged variant measured memcpy-regime, not text decode).
        let stage_target = stage_mb * 1_000_000;
        let (dec_ms, dec_mb) = if stage_target > 0 {
            let staged = fresh_text_blob(stage_mb);
            let (_, scomp) = run_mem(exe, cargs, &{
                let ssrc = dir.join("stage.bin");
                std::fs::write(&ssrc, &staged).expect("stage staged input");
                ssrc
            });
            let scf = dir.join(format!("{}.sc", label.replace('/', "_")));
            std::fs::write(&scf, &scomp).expect("stage staged comp");
            let (_, sback) = run_mem(exe, dargs, &scf);
            assert_eq!(
                checksum::xxh64(&sback),
                checksum::xxh64(&staged),
                "staged ref roundtrip mismatch"
            );
            let mut sdt = Vec::with_capacity(iters);
            for _ in 0..iters {
                let (ms, _) = run_mem(exe, dargs, &scf);
                sdt.push(ms);
            }
            let sdm = (median(sdt) - spawn).max(0.5);
            let smb = staged.len() as f64 / 1e6;
            (sdm, smb / (sdm / 1e3))
        } else {
            let mut sdt = Vec::with_capacity(iters);
            for _ in 0..iters {
                let (ms, _) = run_mem(exe, dargs, &cf);
                sdt.push(ms);
            }
            let dm = (median(sdt) - spawn).max(0.5);
            let mb = data.len() as f64 / 1e6;
            (dm, mb / (dm / 1e3))
        };
        let cm = (median(ct) - spawn).max(0.5);
        let mb = data.len() as f64 / 1e6;
        println!(
            "{},ref-{},ref,{:.4},{:.2},{:.1},{:.2},{:.1}",
            path,
            label,
            cbytes as f64 / data.len() as f64,
            cm,
            mb / (cm / 1e3),
            dec_ms,
            dec_mb
        );
    }
}

/// Run a reference tool file-to-file; xz-style tools without `-o` use stdout capture.
/// Returns wall ms. Panics on nonzero exit.
/// Run a reference tool with file input and piped-stdout capture (no timed disk writes).
/// The input file is staged once outside timing (page-cache warm); stdout goes to memory.
/// Returns (wall ms, stdout bytes). Panics on nonzero exit.
fn run_mem(exe: &std::path::Path, args: &[&str], infile: &std::path::Path) -> (f64, Vec<u8>) {
    use std::io::Read;
    use std::process::Stdio;
    let mut cmd = std::process::Command::new(exe);
    cmd.args(args);
    cmd.arg(infile);
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::null());
    let t = Instant::now();
    let mut child = cmd.spawn().expect("spawn ref tool");
    let mut out = Vec::new();
    child
        .stdout
        .as_mut()
        .expect("piped stdout")
        .read_to_end(&mut out)
        .expect("read stdout");
    let st = child.wait().expect("wait ref tool");
    let ms = t.elapsed().as_secs_f64() * 1e3;
    assert!(st.success(), "ref tool failed");
    (ms, out)
}
