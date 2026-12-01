//! Black-box CLI regressions for the user-facing workflows.
//!
//! These run the real `implode` binary, so they catch argument parsing, output
//! naming, metadata, archive handling, and process-level errors that unit tests
//! cannot see.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const EXE: &str = env!("CARGO_BIN_EXE_implode");

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "implode-cli-test-{name}-{}-{stamp}",
            std::process::id()
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run(dir: &Path, args: &[&str]) -> Output {
    Command::new(EXE)
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap()
}

fn assert_ok(output: &Output, context: &str) {
    assert!(
        output.status.success(),
        "{context}\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn assert_fail(output: &Output, context: &str) {
    assert!(
        !output.status.success(),
        "{context}: command unexpectedly succeeded\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn write_file(path: &Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, bytes).unwrap();
}

fn set_mtime(path: &Path, unix_seconds: u64) {
    let file = fs::OpenOptions::new().write(true).open(path).unwrap();
    file.set_modified(UNIX_EPOCH + Duration::from_secs(unix_seconds))
        .unwrap();
}

fn modified_seconds(path: &Path) -> u64 {
    fs::metadata(path)
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

#[test]
fn custom_dictionary_is_embedded_and_self_contained() {
    let tmp = TempDir::new("dict");
    let dir = tmp.path();
    let text = b"the quick brown fox jumps over the lazy dog. json alpha beta gamma.\n";
    let mut corpus = Vec::new();
    for _ in 0..200 {
        corpus.extend_from_slice(text);
    }
    write_file(&dir.join("a.txt"), &corpus);
    write_file(&dir.join("b.txt"), &corpus);

    let trained = run(
        dir,
        &[
            "dict-train",
            "a.txt",
            "b.txt",
            "-o",
            "custom.dict",
            "--size",
            "2048",
            "--id",
            "5",
        ],
    );
    assert_ok(&trained, "dict-train");

    let compressed = run(
        dir,
        &[
            "compress",
            "a.txt",
            "-o",
            "a.vdx",
            "--dict",
            "custom.dict",
            "-f",
        ],
    );
    assert_ok(&compressed, "compress with custom dict");

    let verified = run(dir, &["verify", "a.vdx"]);
    assert_ok(&verified, "verify custom-dict archive");
    assert!(stdout(&verified).contains("OK"), "{}", stdout(&verified));

    let info = run(dir, &["info", "a.vdx"]);
    assert_ok(&info, "info custom-dict archive");
    assert!(
        stdout(&info).contains("dictionary    5 (embedded"),
        "{}",
        stdout(&info)
    );

    let decompressed = run(dir, &["decompress", "a.vdx", "-o", "back.txt", "-f"]);
    assert_ok(&decompressed, "decompress custom-dict archive");
    assert_eq!(fs::read(dir.join("back.txt")).unwrap(), corpus);
}

#[test]
fn external_dictionary_is_not_embedded_and_round_trips() {
    let tmp = TempDir::new("external-dict");
    let dir = tmp.path();
    let text = b"html css javascript shared dictionary external test\n";
    let mut corpus = Vec::new();
    for _ in 0..200 {
        corpus.extend_from_slice(text);
    }
    write_file(&dir.join("a.txt"), &corpus);
    write_file(&dir.join("b.txt"), &corpus);

    let trained = run(
        dir,
        &[
            "dict-train",
            "a.txt",
            "b.txt",
            "-o",
            "custom.dict",
            "--size",
            "2048",
            "--id",
            "5",
        ],
    );
    assert_ok(&trained, "dict-train for external dictionary");

    let compressed = run(
        dir,
        &[
            "compress",
            "a.txt",
            "-o",
            "a.vdx",
            "--dict",
            "custom.dict",
            "--external-dict",
            "-f",
        ],
    );
    assert_ok(&compressed, "compress with external dictionary");

    let verified = run(dir, &["verify", "a.vdx", "--dict", "custom.dict"]);
    assert_ok(&verified, "verify external-dict archive");

    let decompressed = run(
        dir,
        &[
            "decompress",
            "a.vdx",
            "--dict",
            "custom.dict",
            "-o",
            "back.txt",
            "-f",
        ],
    );
    assert_ok(&decompressed, "decompress external-dict archive");
    assert_eq!(fs::read(dir.join("back.txt")).unwrap(), corpus);
}

#[test]
fn source_name_and_timestamp_survive_round_trip() {
    let tmp = TempDir::new("metadata");
    let dir = tmp.path();
    let source = dir.join("notes.data.txt");
    let body = b"metadata matters\n".repeat(200);
    write_file(&source, &body);
    set_mtime(&source, 1_577_934_246);

    let compressed = run(dir, &["compress", "notes.data.txt", "-f"]);
    assert_ok(&compressed, "compress with metadata");
    assert!(dir.join("notes.data.vdx").exists());

    fs::remove_file(&source).unwrap();
    let decompressed = run(dir, &["decompress", "notes.data.vdx", "-f"]);
    assert_ok(&decompressed, "decompress with metadata");
    assert_eq!(fs::read(&source).unwrap(), body);
    assert_eq!(modified_seconds(&source), 1_577_934_246);
}

#[test]
fn no_metadata_web_assets_keep_the_compact_container() {
    let tmp = TempDir::new("compact-web");
    let dir = tmp.path();
    let body =
        b"<section><h1>Photon web asset</h1><p>compact container test</p></section>\n".repeat(400);
    write_file(&dir.join("web.html"), &body);

    let compressed = run(
        dir,
        &[
            "compress",
            "web.html",
            "-o",
            "web.vdx",
            "-f",
            "--mode",
            "photon-stream",
            "--no-metadata",
        ],
    );
    assert_ok(&compressed, "compress web asset without metadata");
    let bytes = fs::read(dir.join("web.vdx")).unwrap();
    assert_eq!(
        &bytes[..2],
        b"vx",
        "web asset should use the compact container"
    );
    assert!(bytes.len() < body.len(), "web asset should shrink");

    let decompressed = run(dir, &["decompress", "web.vdx", "-o", "back.html", "-f"]);
    assert_ok(&decompressed, "decompress compact web asset");
    assert_eq!(fs::read(dir.join("back.html")).unwrap(), body);
}

#[test]
fn list_extract_stdout_and_bundle_destination_errors() {
    let tmp = TempDir::new("bundle");
    let dir = tmp.path();
    write_file(&dir.join("tree/a.txt"), b"hello bundle\n");
    fs::create_dir_all(dir.join("tree/empty")).unwrap();

    let packed = run(dir, &["cmprs", "tree", "-o", "tree.vdx", "-f"]);
    assert_ok(&packed, "cmprs folder");

    let list = run(dir, &["list", "tree.vdx"]);
    assert_ok(&list, "list bundle");
    let listing = stdout(&list);
    assert!(listing.contains("tree/a.txt"), "{listing}");
    assert!(listing.contains("empty"), "{listing}");

    fs::remove_file(dir.join("tree/a.txt")).unwrap();
    let extracted = run(
        dir,
        &["extract", "tree.vdx", "tree/a.txt", "-o", "out", "-f"],
    );
    assert_ok(&extracted, "selective extract");
    assert_eq!(
        fs::read(dir.join("out/tree/a.txt")).unwrap(),
        b"hello bundle\n"
    );

    let to_stdout = run(dir, &["extract", "tree.vdx", "tree/a.txt", "-o", "-", "-f"]);
    assert_ok(&to_stdout, "extract to stdout");
    assert_eq!(to_stdout.stdout, b"hello bundle\n");

    write_file(&dir.join("not-a-directory"), b"x");
    let bad_destination = run(
        dir,
        &["decompress", "tree.vdx", "-o", "not-a-directory", "-f"],
    );
    assert_fail(&bad_destination, "bundle destination is a file");
    assert!(
        stderr(&bad_destination).contains("destination is a file"),
        "{}",
        stderr(&bad_destination)
    );
}

#[test]
fn preserved_zip_exports_bit_identically() {
    let tmp = TempDir::new("preserve");
    let dir = tmp.path();
    let zip_path = dir.join("source.zip");
    {
        let file = fs::File::create(&zip_path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        zip.start_file("inside.txt", options).unwrap();
        zip.write_all(b"zip payload\n").unwrap();
        zip.set_raw_comment(b"archive comment".to_vec().into_boxed_slice())
            .unwrap();
        zip.finish().unwrap();
    }
    let original = fs::read(&zip_path).unwrap();

    let preserved = run(
        dir,
        &[
            "sec",
            "source.zip",
            "-o",
            "source.vdx",
            "--preserve-container",
            "-f",
        ],
    );
    assert_ok(&preserved, "preserve container");

    let exported = run(
        dir,
        &["export-zip", "source.vdx", "-o", "restored.zip", "-f"],
    );
    assert_ok(&exported, "export preserved ZIP");
    assert_eq!(fs::read(dir.join("restored.zip")).unwrap(), original);
}

#[test]
fn user_facing_errors_and_help_are_stable() {
    let tmp = TempDir::new("errors");
    let dir = tmp.path();
    fs::create_dir_all(dir.join("folder")).unwrap();
    write_file(&dir.join("tiny.txt"), b"hello");

    let directory = run(dir, &["compress", "folder"]);
    assert_fail(&directory, "compress a directory");
    assert!(
        stderr(&directory).contains("use `implode cmprs folder`"),
        "{}",
        stderr(&directory)
    );

    let stdout_output = run(dir, &["compress", "tiny.txt", "-o", "-"]);
    assert_fail(&stdout_output, "compress to stdout");
    assert!(
        stderr(&stdout_output).contains("stdout is not supported"),
        "{}",
        stderr(&stdout_output)
    );

    let ratio_help = run(dir, &["decompress", "--help"]);
    assert_ok(&ratio_help, "decompress help");
    assert!(
        stdout(&ratio_help).contains("1000000"),
        "{}",
        stdout(&ratio_help)
    );

    let compressed = run(dir, &["compress", "tiny.txt", "-f"]);
    assert_ok(&compressed, "compress tiny");
    assert!(
        stdout(&compressed).contains("bytes larger"),
        "{}",
        stdout(&compressed)
    );

    let offset = run(
        dir,
        &[
            "decompress",
            "tiny.vdx",
            "-o",
            "range",
            "--offset",
            "1",
            "-f",
        ],
    );
    assert_fail(&offset, "offset on non-photon archive");
    assert!(
        stderr(&offset).contains("photon-browse"),
        "{}",
        stderr(&offset)
    );

    let open = Command::new(EXE)
        .current_dir(dir)
        .args(["open", "tiny.vdx"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert_fail(&open, "open without a terminal");
    assert!(
        stderr(&open).contains("needs a terminal"),
        "{}",
        stderr(&open)
    );
}

#[test]
fn stdout_decompression_matches_source() {
    let tmp = TempDir::new("stdout");
    let dir = tmp.path();
    let body = b"stdout round trip\n".repeat(100);
    write_file(&dir.join("source.bin"), &body);
    let compressed = run(dir, &["compress", "source.bin", "-f"]);
    assert_ok(&compressed, "compress source.bin");

    let out = run(dir, &["decompress", "source.vdx", "-o", "-", "-f"]);
    assert_ok(&out, "decompress to stdout");
    assert_eq!(out.stdout, body);
    assert!(stderr(&out).contains("stdout"), "{}", stderr(&out));
}

#[test]
fn bom_line_log_gets_the_transpose_filter() {
    let tmp = TempDir::new("bom");
    let dir = tmp.path();
    let mut data = vec![0xEF, 0xBB, 0xBF];
    for i in 0..100_000u64 {
        data.extend_from_slice(
            format!(
                "record {i} alpha beta gamma delta {} lorem ipsum dolor sit amet\r\n",
                (i * 7919) % 100_000
            )
            .as_bytes(),
        );
    }
    // Keep the fixture around 2.1 MB, enough for multiple chunks and a
    // meaningful one-chunk filter trial without making the test slow.
    data.truncate(2_100_000);
    write_file(&dir.join("bom.log"), &data);

    let compressed = run(
        dir,
        &[
            "compress",
            "bom.log",
            "-o",
            "bom.vdx",
            "--mode",
            "balanced",
            "--level",
            "0",
            "-j1",
            "--no-verify",
            "-f",
        ],
    );
    assert_ok(&compressed, "compress BOM line log");
    let size = fs::metadata(dir.join("bom.vdx")).unwrap().len();
    assert!(
        size < 10_000,
        "BOM line log should use the transpose filter; got {size} bytes"
    );

    let verified = run(dir, &["verify", "bom.vdx"]);
    assert_ok(&verified, "verify BOM line log");
}

#[cfg(windows)]
#[test]
fn rar_imports_as_a_bundle_when_winrar_is_installed() {
    let rar = Path::new(r"C:\Program Files\WinRAR\Rar.exe");
    if !rar.is_file() {
        return;
    }
    let tmp = TempDir::new("rar");
    let dir = tmp.path();
    write_file(&dir.join("a.txt"), b"hello rar\n");
    write_file(&dir.join("sub/b.txt"), b"nested\n");
    let status = Command::new(rar)
        .current_dir(dir)
        .args(["a", "-r", "-ep1", "test.rar", "a.txt", "sub"])
        .status()
        .unwrap();
    assert!(status.success(), "Rar.exe failed to create fixture");

    let imported = run(dir, &["sec", "test.rar", "-f"]);
    assert_ok(&imported, "import RAR");
    let list = run(dir, &["list", "test.vdx"]);
    assert_ok(&list, "list imported RAR");
    let listing = stdout(&list);
    assert!(listing.contains("a.txt"), "{listing}");
    assert!(listing.contains("sub/b.txt"), "{listing}");
}

#[test]
fn info_rejects_a_corrupt_header() {
    let tmp = TempDir::new("corrupt");
    let dir = tmp.path();
    write_file(&dir.join("source.bin"), &b"corrupt me\n".repeat(100));
    let compressed = run(dir, &["compress", "source.bin", "-f"]);
    assert_ok(&compressed, "compress source.bin");

    let mut bytes = fs::read(dir.join("source.vdx")).unwrap();
    assert!(bytes.len() > 24);
    bytes[16] ^= 0x40;
    write_file(&dir.join("corrupt.vdx"), &bytes);

    let info = run(dir, &["info", "corrupt.vdx"]);
    assert_fail(&info, "info on corrupt header");
    assert!(
        stderr(&info).contains("corrupt header"),
        "{}",
        stderr(&info)
    );
}

#[test]
fn bench_accepts_a_corpus_directory_without_all_bin() {
    let tmp = TempDir::new("bench");
    let dir = tmp.path();
    write_file(
        &dir.join("corpus/demo/sample.txt"),
        &b"bench data\n".repeat(500),
    );

    let bench = run(
        dir,
        &[
            "bench",
            "--corpus",
            "corpus",
            "--modes",
            "fast",
            "--no-decode",
            "--zstd-levels",
            "1",
            "--xz-presets=-6",
        ],
    );
    assert_ok(&bench, "bench corpus directory");
    let output = stdout(&bench);
    assert!(output.contains("corpora: demo"), "{output}");
    assert!(output.contains("=== demo"), "{output}");
}
