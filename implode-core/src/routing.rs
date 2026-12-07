use crate::format::{flag, ContentType};
use crate::Result;

pub const SNIFF_LEN: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Magic {
    pub bytes: &'static [u8],
    pub at: usize,
    pub content: ContentType,
    pub precompressed: bool,
}

pub const MAGICS: &[Magic] = &[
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
    Magic {
        bytes: b"ftyp",
        at: 4,
        content: ContentType::Video,
        precompressed: true,
    },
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

pub const EXTENSIONS: &[(&str, ContentType)] = &[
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
    ("gltf", ContentType::Text),
    ("obj", ContentType::Text),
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
    ("glb", ContentType::Model),
    ("fbx", ContentType::Model),
    ("ply", ContentType::Model),
    ("stl", ContentType::Model),
    ("safetensors", ContentType::Model),
    ("onnx", ContentType::Model),
    ("gguf", ContentType::Model),
    ("pt", ContentType::Model),
    ("pth", ContentType::Model),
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    pub content: ContentType,
    pub passthrough: bool,
    pub pipeline: &'static str,
    pub reason: String,
}

impl Route {
    pub fn flag_bits(&self) -> u8 {
        if self.passthrough {
            flag::PASSTHROUGH
        } else {
            0
        }
    }
}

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

pub fn extension(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    match base.rfind('.') {
        Some(i) if i + 1 < base.len() => base[i + 1..].to_ascii_lowercase(),
        _ => String::new(),
    }
}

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
