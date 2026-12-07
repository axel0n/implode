use std::collections::HashMap;

use crate::{format_err, Error, Result};

pub const NO_DICT: u32 = 0;

pub const DICT_TEXT: u32 = 1;

pub const DICT_PROSE: u32 = 2;

pub const DICT_CODE: u32 = 3;

pub const DICT_RUST: u32 = 4;

pub const DICT_MAGIC: [u8; 4] = *b"VDXD";
pub const DICT_HEADER_LEN: usize = 34;
pub const DICT_VERSION: u16 = 1;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Dictionary {
    pub id: u32,
    pub payload: Vec<u8>,
    pub fingerprint: u64,
    pub corpus_bytes: u64,
}

impl Dictionary {
    pub fn builtin(id: u32) -> Dictionary {
        match id {
            DICT_TEXT => Dictionary {
                id,
                payload: BUILTIN_TEXT.to_vec(),
                fingerprint: crate::checksum::xxh64(BUILTIN_TEXT),
                corpus_bytes: 0,
            },
            DICT_PROSE => Dictionary {
                id,
                payload: BUILTIN_PROSE.to_vec(),
                fingerprint: crate::checksum::xxh64(BUILTIN_PROSE),
                corpus_bytes: 0,
            },
            DICT_CODE => Dictionary {
                id,
                payload: BUILTIN_CODE.to_vec(),
                fingerprint: crate::checksum::xxh64(BUILTIN_CODE),
                corpus_bytes: 0,
            },
            DICT_RUST => Dictionary {
                id,
                payload: BUILTIN_RUST.to_vec(),
                fingerprint: crate::checksum::xxh64(BUILTIN_RUST),
                corpus_bytes: 0,
            },
            other => Dictionary {
                id: other,
                payload: Vec::new(),
                fingerprint: 0,
                corpus_bytes: 0,
            },
        }
    }

    pub fn load(id: u32, extra: &[(u32, Vec<u8>)]) -> Result<Dictionary> {
        if id == NO_DICT {
            return Ok(Dictionary {
                id,
                payload: Vec::new(),
                fingerprint: 0,
                corpus_bytes: 0,
            });
        }
        if let Some((_, p)) = extra.iter().find(|(i, _)| *i == id) {
            return Ok(Dictionary {
                id,
                fingerprint: crate::checksum::xxh64(p),
                payload: p.clone(),
                corpus_bytes: 0,
            });
        }
        match id {
            DICT_TEXT | DICT_PROSE | DICT_CODE | DICT_RUST => Ok(Dictionary::builtin(id)),
            other => Err(Error::UnknownDictionary(other)),
        }
    }

    pub fn from_file_bytes(b: &[u8]) -> Result<Dictionary> {
        if b.len() < DICT_HEADER_LEN {
            return Err(format_err("dictionary file is truncated"));
        }
        if b[0..4] != DICT_MAGIC {
            return Err(format_err(format!(
                "not a dictionary file: bad magic {:?}",
                &b[0..4]
            )));
        }
        let version = u16::from_le_bytes([b[4], b[5]]);
        if version > DICT_VERSION {
            return Err(Error::UnsupportedVersion(version));
        }
        let id = u32::from_le_bytes(b[6..10].try_into().unwrap());
        let len = u32::from_le_bytes(b[14..18].try_into().unwrap()) as usize;
        let fingerprint = u64::from_le_bytes(b[18..26].try_into().unwrap());
        let corpus_bytes = u64::from_le_bytes(b[26..34].try_into().unwrap());
        if b.len() < DICT_HEADER_LEN + len {
            return Err(format_err(format!(
                "dictionary payload is {} bytes, header declares {len}",
                b.len() - DICT_HEADER_LEN
            )));
        }
        let payload = b[DICT_HEADER_LEN..DICT_HEADER_LEN + len].to_vec();
        if crate::checksum::xxh64(&payload) != fingerprint {
            return Err(format_err(
                "dictionary fingerprint mismatch: file is corrupt",
            ));
        }
        Ok(Dictionary {
            id,
            payload,
            fingerprint,
            corpus_bytes,
        })
    }

    pub fn to_file_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(DICT_HEADER_LEN + self.payload.len());
        out.extend_from_slice(&DICT_MAGIC);
        out.extend_from_slice(&DICT_VERSION.to_le_bytes());
        out.extend_from_slice(&self.id.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&(self.payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&self.fingerprint.to_le_bytes());
        out.extend_from_slice(&self.corpus_bytes.to_le_bytes());
        debug_assert_eq!(out.len(), DICT_HEADER_LEN);
        out.extend_from_slice(&self.payload);
        out
    }

    pub fn fingerprint_tlv(&self) -> Vec<u8> {
        self.fingerprint.to_le_bytes().to_vec()
    }

    pub fn is_builtin(&self) -> bool {
        self.id != NO_DICT && Dictionary::builtin(self.id).payload == self.payload
    }

    pub fn is_empty(&self) -> bool {
        self.payload.is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrainConfig {
    pub target_size: usize,
    pub min_ngram: usize,
    pub max_ngram: usize,
    pub min_docs: u32,
}

impl Default for TrainConfig {
    fn default() -> Self {
        TrainConfig {
            target_size: 64 * 1024,
            min_ngram: 4,
            max_ngram: 48,
            min_docs: 2,
        }
    }
}

#[derive(Debug, Clone)]
pub struct TrainReport {
    pub payload: Vec<u8>,
    pub candidates: usize,
    pub selected: usize,
    pub corpus_bytes: u64,
    pub relaxed: Option<&'static str>,
}

pub fn train(corpus: &[Vec<u8>], cfg: TrainConfig) -> TrainReport {
    let mut relaxed = None;
    let mut cfg = cfg;
    let corpus_bytes: u64 = corpus.iter().map(|d| d.len() as u64).sum();

    if corpus.len() < cfg.min_docs as usize {
        cfg.min_docs = corpus.len().max(1) as u32;
        relaxed = Some("corpus has fewer documents than min_docs; relaxed to 1");
    }
    if corpus_bytes < (cfg.target_size * 8) as u64 {
        relaxed = Some("corpus is small relative to target_size; results will be weak");
    }

    const KEEP_PER_LEN: usize = 32768;
    let mut picks: Vec<(Vec<u8>, u32)> = Vec::new();
    let mut candidates = 0usize;

    for n in cfg.min_ngram..=cfg.max_ngram {
        let mut df: HashMap<&[u8], u32> = HashMap::new();
        for doc in corpus {
            let mut seen: HashMap<&[u8], ()> = HashMap::new();
            if doc.len() < n {
                continue;
            }
            for w in doc.windows(n) {
                seen.insert(w, ());
            }
            for w in seen.keys() {
                *df.entry(w).or_insert(0) += 1;
            }
        }
        candidates += df.len();
        let mut items: Vec<(&[u8], u32)> =
            df.into_iter().filter(|&(_, c)| c >= cfg.min_docs).collect();
        items.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.len().cmp(&b.0.len())));
        items.truncate(KEEP_PER_LEN);
        for (w, c) in items {
            picks.push((w.to_vec(), c));
        }
    }

    const MATCH_COST: f64 = 2.5;
    let score = |df: u32, len: usize| -> f64 {
        let net = len as f64 - MATCH_COST;
        if net <= 0.0 {
            0.0
        } else {
            df as f64 * net
        }
    };
    picks.sort_by(|a, b| {
        let sa = score(a.1, a.0.len());
        let sb = score(b.1, b.0.len());
        sb.partial_cmp(&sa)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.0.len().cmp(&b.0.len()))
    });

    let mut payload: Vec<u8> = Vec::with_capacity(cfg.target_size);
    let mut selected = 0usize;
    const COVER_KEY: usize = 8;
    let mut covered: std::collections::HashSet<u64> = std::collections::HashSet::new();
    let hash8 = |k: &[u8]| -> u64 {
        let mut h: u64 = 0xcbf29ce484222325;
        for &b in k {
            h = (h ^ b as u64).wrapping_mul(0x100000001b3);
        }
        h
    };
    let fresh_windows = |w: &[u8], covered: &std::collections::HashSet<u64>| -> usize {
        w.windows(COVER_KEY)
            .filter(|k| !covered.contains(&hash8(k)))
            .count()
    };

    for (w, _) in picks {
        if payload.len() + w.len() > cfg.target_size {
            continue;
        }
        if w.is_empty() {
            continue;
        }
        if w.len() < COVER_KEY {
            if payload.windows(w.len()).any(|x| x == w) {
                continue;
            }
        } else {
            let total = w.len() - COVER_KEY + 1;
            if fresh_windows(&w, &covered) * 2 < total {
                continue;
            }
        }
        for k in w.windows(COVER_KEY.min(w.len())) {
            covered.insert(hash8(k));
        }
        payload.extend_from_slice(&w);
        selected += 1;
    }

    TrainReport {
        payload,
        candidates,
        selected,
        corpus_bytes,
        relaxed,
    }
}

pub const BUILTIN_TEXT: &[u8] = include_bytes!("../dict/implode_text.dict");

pub const BUILTIN_PROSE: &[u8] = include_bytes!("../dict/implode_prose.dict");

pub const BUILTIN_CODE: &[u8] = include_bytes!("../dict/implode_code.dict");

pub const BUILTIN_RUST: &[u8] = include_bytes!("../dict/implode_rust.dict");

pub fn builtins() -> Vec<(u32, &'static str, usize, &'static str)> {
    vec![
        (
            DICT_TEXT,
            "text",
            BUILTIN_TEXT.len(),
            "structured text + source code",
        ),
        (DICT_PROSE, "prose", BUILTIN_PROSE.len(), "English prose"),
        (
            DICT_CODE,
            "code",
            BUILTIN_CODE.len(),
            "documentation + embedded code (128 KiB)",
        ),
        (
            DICT_RUST,
            "rust",
            BUILTIN_RUST.len(),
            "Rust source + TOML (128 KiB, fresh-gate trained)",
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtins_are_present_and_sane() {
        assert!(
            BUILTIN_TEXT.len() >= 16 * 1024,
            "text dict too small: {}",
            BUILTIN_TEXT.len()
        );
        assert!(
            BUILTIN_PROSE.len() >= 16 * 1024,
            "prose dict too small: {}",
            BUILTIN_PROSE.len()
        );
        assert!(
            BUILTIN_CODE.len() >= 64 * 1024,
            "code dict too small: {}",
            BUILTIN_CODE.len()
        );
        assert!(
            BUILTIN_RUST.len() >= 64 * 1024,
            "rust dict too small: {}",
            BUILTIN_RUST.len()
        );
        for (id, name, len, _) in builtins() {
            let d = Dictionary::builtin(id);
            assert_eq!(d.payload.len(), len);
            assert_eq!(d.fingerprint, crate::checksum::xxh64(&d.payload));
            assert!(!name.is_empty());
        }
        assert!(Dictionary::load(DICT_RUST, &[]).is_ok());
    }

    #[test]
    fn dict_file_round_trip() {
        let d = Dictionary::builtin(DICT_PROSE);
        let bytes = d.to_file_bytes();
        let back = Dictionary::from_file_bytes(&bytes).unwrap();
        assert_eq!(back.payload, d.payload);
        assert_eq!(back.fingerprint, d.fingerprint);
        assert_eq!(back.id, DICT_PROSE);
    }

    #[test]
    fn corrupt_dict_file_is_rejected() {
        let mut bytes = Dictionary::builtin(DICT_TEXT).to_file_bytes();
        let n = bytes.len();
        bytes[n - 1] ^= 0xFF;
        assert!(Dictionary::from_file_bytes(&bytes).is_err());
    }

    #[test]
    fn load_reports_unknown_ids() {
        assert!(Dictionary::load(DICT_TEXT, &[]).is_ok());
        assert!(Dictionary::load(NO_DICT, &[]).is_ok());
        assert!(matches!(
            Dictionary::load(0xDEAD_BEEF, &[]),
            Err(Error::UnknownDictionary(0xDEAD_BEEF))
        ));
        let extra = vec![(0xDEAD_BEEF, b"custom dict payload".to_vec())];
        let d = Dictionary::load(0xDEAD_BEEF, &extra).unwrap();
        assert_eq!(d.payload, b"custom dict payload");
    }

    #[test]
    fn trainer_produces_a_usable_dictionary() {
        let mut corpus = Vec::new();
        for i in 0..200 {
            let doc = format!(
                r#"{{"id":{i},"name":"item_{i}","tags":["alpha","beta","gamma"],"active":true,"score":{}.5}}"#,
                i
            );
            corpus.push(doc.into_bytes());
        }
        let rep = train(
            &corpus,
            TrainConfig {
                target_size: 4096,
                min_docs: 5,
                ..Default::default()
            },
        );
        assert!(!rep.payload.is_empty());
        assert!(rep.payload.len() <= 4096);
        assert!(rep.candidates > 0);
        assert!(
            rep.payload.windows(8).any(|w| w == b"\"active\""),
            "trainer missed a frequent pattern: {:?}",
            String::from_utf8_lossy(&rep.payload[..rep.payload.len().min(200)])
        );
    }

    #[test]
    fn trainer_handles_degenerate_corpora() {
        let rep = train(&[], TrainConfig::default());
        assert!(rep.payload.is_empty());
        let rep = train(&[b"hello".to_vec()], TrainConfig::default());
        assert!(rep.relaxed.is_some());
        let corpus = vec![b"aaaa bbbb cccc dddd".to_vec(); 8];
        let rep = train(
            &corpus,
            TrainConfig {
                target_size: 1024,
                ..Default::default()
            },
        );
        assert!(!rep.payload.is_empty());
    }
}
