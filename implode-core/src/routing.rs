//! Content routing: what is this data, and which pipeline should touch it?
//!
//! Routing is deliberately cheap and deliberately *conservative*. It runs once per file on
//! the first few kilobytes, and getting it wrong must never cost correctness — at worst it
//! costs ratio, because every route ends in the same LZ + rANS + container path.
//!
//! Two signals, in this order:
//!
//! 1. **Magic bytes.** Authoritative when present, because a content type is a property of
//!    the *bytes*, not of the filename. This is what catches a `.png` that is actually a
//!    JPEG, or a file with no extension at all.
//! 2. **Extension.** Only consulted when the magic is inconclusive. Also what decides
//!    `Text` vs `Generic`, which no magic can decide.
//!
//! The `already compressed` check is a third thing, orthogonal to the above: some formats
//! have a well known magic *and* a well known extension, and we want to avoid spending
//! minutes of CPU to make a JPEG 1% smaller. That decision is recorded in the container
//! ([`crate::format::flag::PASSTHROUGH`]) and reported by `implode compress -v`, because
//! silently doing nothing to a user's `.zip` and then claiming a ratio is the kind of
//! behaviour that erodes trust in a compression tool.

use crate::format::{flag, ContentType};
use crate::Result;

/// How many leading bytes [`sniff`] is allowed to look at.
///
/// Enough for every magic in [`MAGICS`] (the longest is 12), and small enough that
/// routing is free for a 1 KB file.
pub const SNIFF_LEN: usize = 16;

/// A recognised file signature.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Magic {
    /// The signature itself.
    pub bytes: &'static [u8],
    /// Offset within the file at which it must appear.
    pub at: usize,
    /// What it means.
    pub content: ContentType,
    /// Is the format already entropy coded? (Then: wrap, do not re-compress.)
    pub precompressed: bool,
}

/// Every signature the router knows, longest-first within each offset class.
///
/// Ordered so the first match wins, which means more specific signatures must come
/// before more general ones. `WEBP` is the reason: `RIFF` alone covers wav, avi and webp,
/// and guessing "video" for a `.webp` would be worse than not knowing.
pub const MAGICS: &[Magic] = &[
    // --- RIFF family: the four byte tag at offset 8 decides ---
    Magic {
        bytes: b"RIFF",
        at: 0,
        content: ContentType::Archive,
        precompressed: true,
    },
    Magic {
        bytes: b"WEBP",
        at: 8,
        content: ContentType::Image,
        precompressed: true,
    },
    Magic {
        bytes: b"WAVE",
        at: 8,
        content: ContentType::Audio,
        precompressed: false,
    },
    Magic {
        bytes: b"AVI ",
        at: 8,
        content: ContentType::Video,
        precompressed: true,
    },
    // --- ISO base media (mp4, mov, m4a, heic, avif) ---
    Magic {
        bytes: b"ftyp",
        at: 4,
        content: ContentType::Video,
        precompressed: true,
    },
    // --- images ---
    Magic {
        bytes: &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A],
        at: 0,
        content: ContentType::Image,
        precompressed: true,
    },
    Magic {
        bytes: &[0xFF, 0xD8, 0xFF],
        at: 0,
        content: ContentType::Image,
        precompressed: true,
    },
    Magic {
        bytes: b"GIF8",
        at: 0,
        content: ContentType::Image,
        precompressed: true,
    },
    Magic {
        bytes: b"BM",
        at: 0,
        content: ContentType::Image,
        precompressed: false,
    },
    // --- audio ---
    Magic {
        bytes: b"OggS",
        at: 0,
        content: ContentType::Audio,
        precompressed: true,
    },
    Magic {
        bytes: b"fLaC",
        at: 0,
        content: ContentType::Audio,
        precompressed: true,
    },
    Magic {
        bytes: b"ID3",
        at: 0,
        content: ContentType::Audio,
        precompressed: true,
    },
    Magic {
        bytes: &[0xFF, 0xFB],
        at: 0,
        content: ContentType::Audio,
        precompressed: true,
    },
    Magic {
        bytes: &[0xFF, 0xF3],
        at: 0,
        content: ContentType::Audio,
        precompressed: true,
    },
    // --- video ---
    Magic {
        bytes: &[0x00, 0x00, 0x01, 0xBA],
        at: 0,
        content: ContentType::Video,
        precompressed: true,
    },
    Magic {
        bytes: &[0x00, 0x00, 0x01, 0xB3],
        at: 0,
        content: ContentType::Video,
        precompressed: true,
    },
    // --- archives / already compressed ---
    Magic {
        bytes: b"PK\x03\x04",
        at: 0,
        content: ContentType::Archive,
        precompressed: true,
    },
    Magic {
        bytes: b"PK\x05\x06",
        at: 0,
        content: ContentType::Archive,
        precompressed: true,
    },
    Magic {
        bytes: &[0x1F, 0x8B],
        at: 0,
        content: ContentType::Archive,
        precompressed: true,
    },
    Magic {
        bytes: b"BZh",
        at: 0,
        content: ContentType::Archive,
        precompressed: true,
    },
    Magic {
        bytes: &[0xFD, b'7', b'z', b'X', b'Z', 0x00],
        at: 0,
        content: ContentType::Archive,
        precompressed: true,
    },
    Magic {
        bytes: &[0x28, 0xB5, 0x2F, 0xFD],
        at: 0,
        content: ContentType::Archive,
        precompressed: true,
    },
    Magic {
        bytes: &[0x04, 0x22, 0x4D, 0x18],
        at: 0,
        content: ContentType::Archive,
        precompressed: true,
    },
    Magic {
        bytes: b"7z\xBC\xAF\x27\x1C",
        at: 0,
        content: ContentType::Archive,
        precompressed: true,
    },
    Magic {
        bytes: b"Rar!\x1A\x07",
        at: 0,
        content: ContentType::Archive,
        precompressed: true,
    },
    Magic {
        bytes: b"wOFF",
        at: 0,
        content: ContentType::Archive,
        precompressed: true,
    },
    Magic {
        bytes: &[0x25, 0x50, 0x44, 0x46],
        at: 0,
        content: ContentType::Text,
        precompressed: false,
    },
];

/// Extension to content class, for when the magic is inconclusive.
///
/// `Archive` here means "pre-compressed container", and is checked *after* the extension
/// table so that e.g. `.tar.gz` lands on the gzip magic rather than the `gz` entry.
pub const EXTENSIONS: &[(&str, ContentType)] = &[
    // text / source
    ("txt", ContentType::Text),
    ("md", ContentType::Text),
    ("markdown", ContentType::Text),
    ("rs", ContentType::Text),
    ("c", ContentType::Text),
    ("h", ContentType::Text),
    ("cpp", ContentType::Text),
    ("hpp", ContentType::Text),
    ("py", ContentType::Text),
    ("js", ContentType::Text),
    ("ts", ContentType::Text),
    ("go", ContentType::Text),
    ("java", ContentType::Text),
    ("rb", ContentType::Text),
    ("sh", ContentType::Text),
    ("json", ContentType::Text),
    ("toml", ContentType::Text),
    ("yaml", ContentType::Text),
    ("yml", ContentType::Text),
    ("xml", ContentType::Text),
    ("html", ContentType::Text),
    ("css", ContentType::Text),
    ("csv", ContentType::Text),
    ("log", ContentType::Text),
    ("ini", ContentType::Text),
    ("cfg", ContentType::Text),
    ("sql", ContentType::Text),
    // 3d/text asset formats that are really text, not models
    ("gltf", ContentType::Text),
    ("obj", ContentType::Text),
    // media (containers of these are usually already coded)
    ("png", ContentType::Image),
    ("jpg", ContentType::Image),
    ("jpeg", ContentType::Image),
    ("gif", ContentType::Image),
    ("bmp", ContentType::Image),
    ("tga", ContentType::Image),
    ("tif", ContentType::Image),
    ("tiff", ContentType::Image),
    ("webp", ContentType::Image),
    ("svg", ContentType::Text),
    ("wav", ContentType::Audio),
    ("flac", ContentType::Audio),
    ("ogg", ContentType::Audio),
    ("mp3", ContentType::Audio),
    ("opus", ContentType::Audio),
    ("aiff", ContentType::Audio),
    ("aif", ContentType::Audio),
    ("mid", ContentType::Audio),
    ("mp4", ContentType::Video),
    ("m4v", ContentType::Video),
    ("mkv", ContentType::Video),
    ("webm", ContentType::Video),
    ("avi", ContentType::Video),
    ("mov", ContentType::Video),
    ("ts", ContentType::Video),
    ("m3u8", ContentType::Video),
    // models
    //
    // `.bin` is deliberately *absent*, and its absence is a decision. Every other entry
    // here is an extension that is strong evidence: a `.safetensors` is a model, a `.glb`
    // is a model. `.bin` is not — it is what a firmware image, a memory dump, a database
    // page file and a dozen other unrelated things get called, and routing all of them to
    // the model pipeline would report a confident, wrong answer for the single most
    // content-free extension in common use. Unrecognised data belongs in `Generic`, which
    // runs the same real codec anyway; the honest answer is just a cheaper one.
    ("glb", ContentType::Model),
    ("fbx", ContentType::Model),
    ("ply", ContentType::Model),
    ("stl", ContentType::Model),
    ("safetensors", ContentType::Model),
    ("onnx", ContentType::Model),
    ("gguf", ContentType::Model),
    ("pt", ContentType::Model),
    ("pth", ContentType::Model),
    // archives
    ("zip", ContentType::Archive),
    ("gz", ContentType::Archive),
    ("tgz", ContentType::Archive),
    ("bz2", ContentType::Archive),
    ("xz", ContentType::Archive),
    ("7z", ContentType::Archive),
    ("zst", ContentType::Archive),
    ("br", ContentType::Archive),
    ("rar", ContentType::Archive),
    ("jar", ContentType::Archive),
    ("apk", ContentType::Archive),
];

/// A routing decision, and the reasoning behind it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    /// Content class the router settled on.
    pub content: ContentType,
    /// Should the payload be wrapped without re-compressing it?
    pub passthrough: bool,
    /// Which pipeline name will be written into the `PIPELINE` TLV.
    pub pipeline: &'static str,
    /// Human readable justification, for `-v`.
    pub reason: String,
}

impl Route {
    /// Extra container flag bits this decision implies.
    pub fn flag_bits(&self) -> u8 {
        if self.passthrough {
            flag::PASSTHROUGH
        } else {
            0
        }
    }
}

/// Decide what `data` is, given its filename hint.
///
/// `name` is the file's path or extension; it may be empty. The returned [`Route`] is
/// always usable — a file the router knows nothing about is [`ContentType::Generic`],
/// which is the real pipeline and the right default.
pub fn route(name: &str, data: &[u8]) -> Route {
    let probe = &data[..data.len().min(SNIFF_LEN)];

    if let Some(m) = detect_magic(probe) {
        return Route {
            content: m.content,
            passthrough: m.precompressed,
            pipeline: pipeline_name(m.content, m.precompressed),
            reason: if m.precompressed {
                format!(
                    "magic {:?} at offset {}: already entropy coded, wrapping as-is",
                    String::from_utf8_lossy(m.bytes),
                    m.at
                )
            } else {
                format!(
                    "magic {:?} at offset {}",
                    String::from_utf8_lossy(m.bytes),
                    m.at
                )
            },
        };
    }

    let ext = extension(name);
    match EXTENSIONS.iter().find(|(e, _)| *e == ext) {
        Some((e, c)) => {
            // The extension table maps pre-compressed containers to `Archive`; a
            // `.wav` and a `.zip` are both "not worth re-compressing", but only the
            // latter is worth *saying* so about.
            let passthrough = is_precompressed_ext(e);
            Route {
                content: *c,
                passthrough,
                pipeline: pipeline_name(*c, passthrough),
                reason: format!("extension .{e} (no magic match)"),
            }
        }
        None => Route {
            content: ContentType::Generic,
            passthrough: false,
            pipeline: pipeline_name(ContentType::Generic, false),
            reason: "no magic or extension match; using the generic pipeline".into(),
        },
    }
}

/// First matching entry in [`MAGICS`], or `None`.
///
/// Two passes, and the order matters. A bare `RIFF` at offset 0 matches every wav, avi and
/// webp alike, so the *offset-8* subtype signatures (`WEBP`, `WAVE`, `AVI `) are tried
/// first: they are strictly more specific, and one "first match wins" scan over a single
/// table cannot express "prefer the more specific one" when the more specific one is at a
/// different offset. A `RIFF` with an unrecognised subtype then falls through to the
/// `Archive` entry, which is the right answer: we know it is a container and we know it is
/// already entropy coded, we just do not know what is inside.
fn detect_magic(probe: &[u8]) -> Option<&'static Magic> {
    for m in MAGICS {
        if m.at != 0 {
            if let Some(s) = probe.get(m.at..m.at + m.bytes.len()) {
                if s == m.bytes {
                    return Some(m);
                }
            }
        }
    }
    MAGICS
        .iter()
        .find(|m| m.at == 0 && probe.starts_with(m.bytes))
}

/// Does this extension name an already-compressed container?
fn is_precompressed_ext(ext: &str) -> bool {
    matches!(
        ext,
        "zip"
            | "gz"
            | "tgz"
            | "bz2"
            | "xz"
            | "7z"
            | "zst"
            | "br"
            | "rar"
            | "jar"
            | "apk"
            | "png"
            | "jpg"
            | "jpeg"
            | "gif"
            | "webp"
            | "mp4"
            | "m4v"
            | "mkv"
            | "webm"
            | "avi"
            | "mov"
            | "flac"
            | "ogg"
            | "mp3"
            | "opus"
            | "aiff"
            | "aif"
            | "safetensors"
            | "onnx"
            | "gguf"
            | "pt"
            | "pth"
    )
}

/// The `PIPELINE` TLV value for a routing decision.
///
/// A passthrough is not a pipeline: it names the fact that the body is the original bytes.
fn pipeline_name(content: ContentType, passthrough: bool) -> &'static str {
    if passthrough {
        return "passthrough";
    }
    match content {
        ContentType::Text | ContentType::Generic => "generic",
        ContentType::Image => "image/v0-identity",
        ContentType::Audio => "audio/v0-delta",
        ContentType::Video => "video/v0-identity",
        ContentType::Model => "model/v0-identity",
        ContentType::Archive => "generic",
    }
}

/// Lower-cased extension of `name`, without the dot.
///
/// Handles both `foo.tar.gz` (returns `gz`, which is what the magic table would also say)
/// and a bare `gz`. Deliberately *not* smart about compound extensions: a route decided
/// by a two-part extension is a route that can be wrong in ways the magic is not.
pub fn extension(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    match base.rfind('.') {
        Some(i) if i + 1 < base.len() => base[i + 1..].to_ascii_lowercase(),
        _ => String::new(),
    }
}

/// Route a path on disk: read the first [`SNIFF_LEN`] bytes and decide.
pub fn route_file(path: &std::path::Path) -> Result<Route> {
    use std::io::Read;
    let mut f =
        std::fs::File::open(path).map_err(|e| crate::io_err(path.display().to_string(), e))?;
    let mut probe = [0u8; SNIFF_LEN];
    let mut filled = 0usize;
    while filled < SNIFF_LEN {
        match f.read(&mut probe[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(crate::io_err(path.display().to_string(), e)),
        }
    }
    let name = path.to_string_lossy().into_owned();
    Ok(route(&name, &probe[..filled]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(name: &str, data: &[u8]) -> Route {
        route(name, data)
    }

    #[test]
    fn unknown_everything_is_generic_and_not_passthrough() {
        let x = r("mystery.bin", &[0x01, 0x02, 0x03, 0x04, 0x05]);
        assert_eq!(x.content, ContentType::Generic);
        assert!(!x.passthrough);
        assert!(x.reason.contains("generic"));
    }

    #[test]
    fn png_magic_wins_over_a_misleading_extension() {
        let png = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0];
        // A PNG named `.txt` is still a PNG, and must not be re-compressed.
        let x = r("screenshot.txt", &png);
        assert_eq!(x.content, ContentType::Image);
        assert!(x.passthrough);
    }

    #[test]
    fn gzip_magic_marks_it_passthrough_even_with_a_bare_name() {
        let gz = [0x1F, 0x8B, 0x08, 0x00];
        let x = r("blob", &gz);
        assert_eq!(x.content, ContentType::Archive);
        assert!(x.passthrough);
    }

    #[test]
    fn riff_subtypes_are_disambiguated() {
        let mut webp = [0u8; 12];
        webp[0..4].copy_from_slice(b"RIFF");
        webp[8..12].copy_from_slice(b"WEBP");
        assert_eq!(r("x", &webp).content, ContentType::Image);

        let mut wave = [0u8; 12];
        wave[0..4].copy_from_slice(b"RIFF");
        wave[8..12].copy_from_slice(b"WAVE");
        let w = r("x", &wave);
        assert_eq!(w.content, ContentType::Audio);
        // Raw PCM in a wav is *not* precompressed: it is exactly what the delta filter
        // is for.
        assert!(!w.passthrough, "a wav must still go through the real codec");
    }

    #[test]
    fn bare_riff_falls_back_to_archive() {
        let mut riff = [0u8; 12];
        riff[0..4].copy_from_slice(b"RIFF");
        assert_eq!(r("x", &riff).content, ContentType::Archive);
    }

    #[test]
    fn mp4_is_recognised_from_its_ftyp_box() {
        let mut mp4 = [0u8; 12];
        mp4[4..8].copy_from_slice(b"ftyp");
        let x = r("clip", &mp4);
        assert_eq!(x.content, ContentType::Video);
        assert!(x.passthrough);
    }

    #[test]
    fn text_extensions_pick_the_text_class() {
        for e in ["rs", "md", "json", "csv", "py", "toml"] {
            assert_eq!(
                r(&format!("a.{e}"), b"hello").content,
                ContentType::Text,
                "ext {e}"
            );
        }
    }

    #[test]
    fn extension_matching_is_case_insensitive_and_path_aware() {
        assert_eq!(r("SRC/MAIN.RS", b"hello").content, ContentType::Text);
        assert_eq!(r("C:\\a\\b\\Main.Py", b"hello").content, ContentType::Text);
        assert_eq!(extension("a/b/c.tar.gz"), "gz");
        assert_eq!(extension("noext"), "");
        assert_eq!(extension("trailing."), "");
    }
    #[test]
    fn short_files_do_not_panic() {
        for n in 0..20usize {
            let data = vec![0xAB; n];
            let _ = r("x", &data);
        }
    }

    #[test]
    fn every_content_type_has_a_pipeline_name() {
        for c in ContentType::ALL {
            assert!(
                !pipeline_name(c, false).is_empty(),
                "{c:?} has no pipeline name"
            );
            assert_eq!(pipeline_name(c, true), "passthrough");
        }
    }
}
