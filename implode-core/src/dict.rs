//! Built-in trained dictionaries.
//!
//! A dictionary is a byte buffer of "patterns that are likely to appear" (JSON and XML
//! boilerplate, English prose stopwords and collocations, ...). The encoder conceptually
//! prepends it to the match finder's buffer, so the first bytes of a file can already
//! reference it; the decoder prepends the same buffer before expanding matches, so
//! offsets resolve identically. See [`crate::lz::matcher::MatchFinder`].
//!
//! The container stores a 32-bit id, so decompression knows exactly which dictionary to
//! load, and a fingerprint TLV so a decoder can detect a mismatched dictionary instead of
//! silently producing garbage.
//!
//! # v0.1 dictionaries
//!
//! Four are shipped, all trained by `implode dict-train` from open-licensed corpora:
//!
//! | id | name | trained on |
//! |----|------|-----------|
//! | 1 | `text` | structured text + source code: JSON, XML/HTML, Rust, Python, TOML, YAML |
//! | 2 | `prose`| English prose: documentation and narrative text |
//! | 3 | `code` | documentation with embedded code samples (128 KiB) |
//! | 4 | `rust` | Rust sources + TOML, fresh-majority gate (128 KiB) |
//!
//! Ids are append-only: built-in bytes are fingerprint-frozen (old containers
//! name them), so improved dictionaries ship as NEW ids, never refreshes.
//!
//! The trainer is a greedy frequent-ngram packer (see [`train`]) — a deliberate
//! simplification of COVER. `TODO(vNext)`: proper COVER with a suffix-array candidate set,
//! which typically finds 5–10% better dictionaries at the same size.

use std::collections::HashMap;

use crate::{format_err, Error, Result};

/// Reserved id meaning "no dictionary".
pub const NO_DICT: u32 = 0;

/// Id of the built-in structured-text dictionary.
pub const DICT_TEXT: u32 = 1;

/// Id of the built-in English-prose dictionary.
pub const DICT_PROSE: u32 = 2;

/// Id of the built-in large documentation/code dictionary (idea: C10 dict path).
///
/// Trained by `implode dict-train` on the held-out `_dictsrc/text` documents
/// (documentation with embedded code). 128 KiB — twice the older built-ins:
/// dictionary bytes are free on the wire (decoder holds its own copy) and only
/// cost finder memory, so coverage wins over compactness here.
pub const DICT_CODE: u32 = 3;

/// Id of the built-in Rust-source dictionary (idea 39 follow-up).
///
/// Trained by `implode dict-train` on `_dictsrc/text` (496 Rust sources + 17
/// TOML files) with the fresh-majority coverage gate. 128 KiB. Shipped as a
/// NEW id because built-ins 1–3 are fingerprint-frozen: changing their bytes
/// would break decoding of every `.vdx` that names them.
pub const DICT_RUST: u32 = 4;

/// Magic + version header of a dictionary file, as produced by `implode dict-train`.
///
/// Format (little-endian):
///
/// ```text
/// 0  4  magic "VDXD"
/// 4  2  version u16 (= 1)
/// 6  4  dict_id u32
/// 10 4  reserved u32
/// 14 4  payload_len u32
/// 18 8  fingerprint u64   (xxHash64 of payload)
/// 26 8  corpus_bytes u64  (how much text the trainer consumed)
/// 34 .. payload
/// ```
pub const DICT_MAGIC: [u8; 4] = *b"VDXD";
/// Serialised header length, see above.
pub const DICT_HEADER_LEN: usize = 34;
/// Dictionary file format version.
pub const DICT_VERSION: u16 = 1;

/// A loaded dictionary.
///
/// `Default` is the empty dictionary (id [`NO_DICT`]), which is the correct default for
/// "compress without a dictionary" and the only one that is always available.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Dictionary {
    /// Id recorded in the `.vdx` header.
    pub id: u32,
    /// Pattern bytes.
    pub payload: Vec<u8>,
    /// xxHash64 of `payload`; stored in the container so a decoder can sanity check it.
    pub fingerprint: u64,
    /// Bytes of training corpus, purely informational.
    pub corpus_bytes: u64,
}

impl Dictionary {
    /// Wrap a raw payload as the built-in dictionary with the given id.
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
            other => {
                // Unknown id: an empty dictionary still decodes correctly, it just does
                // not help. `load` reports the miss; here we stay total.
                Dictionary {
                    id: other,
                    payload: Vec::new(),
                    fingerprint: 0,
                    corpus_bytes: 0,
                }
            }
        }
    }

    /// Load a dictionary by id, falling back to the built-ins.
    ///
    /// `extra` lets the host application register dictionaries it built at runtime, keyed
    /// by id — that is how Voidex will ship per-content-type dictionaries.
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

    /// Read a dictionary file as written by `implode dict-train`.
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

    /// Serialise to the `VDXD` file format.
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

    /// Serialised size of this dictionary as a `.vdx` TLV body (just the fingerprint).
    pub fn fingerprint_tlv(&self) -> Vec<u8> {
        self.fingerprint.to_le_bytes().to_vec()
    }

    /// Is this dictionary exactly one of the built-ins compiled into the binary?
    pub fn is_builtin(&self) -> bool {
        self.id != NO_DICT && Dictionary::builtin(self.id).payload == self.payload
    }

    /// Does this dictionary actually contain anything?
    pub fn is_empty(&self) -> bool {
        self.payload.is_empty()
    }
}

// ---------------------------------------------------------------------------------------
// trainer
// ---------------------------------------------------------------------------------------

/// Tunables for [`train`].
///
/// Every field moves the trainer, none of them are secret: the defaults are what produced
/// the two shipped dictionaries, so a run with no flags is reproducible.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrainConfig {
    /// Target dictionary size in bytes.
    pub target_size: usize,
    /// Shortest n-gram considered, in bytes.
    pub min_ngram: usize,
    /// Longest n-gram considered, in bytes.
    pub max_ngram: usize,
    /// How many documents an n-gram must appear in to be considered.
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

/// Result of running the trainer.
#[derive(Debug, Clone)]
pub struct TrainReport {
    /// The trained dictionary payload.
    pub payload: Vec<u8>,
    /// Distinct n-grams examined.
    pub candidates: usize,
    /// N-grams selected.
    pub selected: usize,
    /// Total corpus bytes fed in.
    pub corpus_bytes: u64,
    /// Set if the corpus was too small for the requested settings and the trainer
    /// relaxed them.
    pub relaxed: Option<&'static str>,
}

/// Train a dictionary from a corpus.
///
/// This is a greedy frequent-n-gram packer, not COVER:
///
/// 1. Split the corpus into documents (the caller decides what a document is; the CLI
///    uses one file per document, which is what makes `min_docs` meaningful).
/// 2. Count, for every n-gram length in `min_ngram..=max_ngram`, how many *documents*
///    contain it, keeping a bounded top-K per length (K is generous, because the greedy
///    selection below is the real filter).
/// 3. Greedily pick n-grams by descending document frequency until the byte budget is
///    exhausted, skipping any n-gram already covered by an earlier pick — which is the
///    part that makes it COVER-like: overlapping picks waste budget.
/// 4. Emit the picks, one after another, and *also* keep the most frequent single byte at
///    the front, because the very first bytes of a file have no context to prime from.
///
/// # `TODO(vNext)`
/// Suffix-array candidate generation, a real COVER pass, and "suffix" dictionaries for
/// big files. All of it is a drop-in replacement for the body of this function.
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

    // Step 1: document frequency per n-gram length.
    //
    // `KEEP_PER_LEN` is the trainer's only real memory knob, and it is a *work-cap*, not
    // a quality setting. The binding constraint is the coverage filter in step 3: picking
    // ~1500 good n-grams marks most of the ~2048-per-length survivors as already-covered,
    // so at 2048 the greedy runs out of candidates with 60% of the byte budget unspent
    // (measured: 25 KB produced for a 64 KB target). 32768 per length is enough pool to
    // actually fill the budget, and costs ~90 MB of `Vec<u8>` for a 45-length sweep, which
    // is fine for an offline tool.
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

    // Step 2: rank by *expected bytes saved*, which is `df * (len - cost)`.
    //
    // The ranking function is the whole trainer. Everything after this is a budget filler.
    //
    // A dictionary slot that encodes as a match token costs about `MATCH_COST` bytes to
    // reference, so an n-gram of length `L` is worth `L - MATCH_COST` bytes every time it
    // is used, and a candidate's expected value is proportional to how often it occurs.
    // That makes the score `df * (L - cost)` — and it is worth being explicit about how
    // badly the obvious alternatives are:
    //
    // * `df` alone fills the dictionary with `    `, `());` and `}, `. Each saves ~1.5 bytes.
    // * `df * sqrt(len)` is barely better, and fails for a compounding reason rather than a
    //   scoring one: short picks land first, their 8-grams pollute the coverage index, and
    //   every later candidate containing four spaces is then rejected as "already covered".
    //   The bad head starves the good tail. (Measured: a 64 KB `df * sqrt(len)` dictionary
    //   came out as ~90% whitespace and Rust keywords.)
    // * `df * (L - cost)` puts a 40-byte boilerplate header with df 30 (1125) above a
    //   4-space run with df 500 (750), which is the correct order.
    //
    // The one thing this model does *not* capture is that a dictionary slot is reusable
    // across a whole file, not once per document, so a high-`df` short n-gram is worth
    // somewhat more than the linear score says. A suffix-array COVER pass with real
    // segment-growth accounting is the fix; see the `TODO(vNext)` above.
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
        // Ties break towards the *shorter* n-gram: it is more likely to fit the last few
        // bytes of the budget, and equal score means equal expected value either way.
        sb.partial_cmp(&sa)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.0.len().cmp(&b.0.len()))
    });

    // Step 3: greedy selection, skipping n-grams already covered by a selected one.
    //
    // There is no explicit "head reserve" pass, and that is deliberate. Candidates arrive
    // in descending score order, so the highest-value n-grams are the first ones offered
    // to the budget — a reserve for the head would reserve bytes that are about to be spent
    // on the head anyway. The knob that *would* matter (guaranteeing a minimum count rather
    // than a minimum byte share) belongs in a real COVER pass.
    let mut payload: Vec<u8> = Vec::with_capacity(cfg.target_size);
    let mut selected = 0usize;
    // Fresh-coverage gate (real-COVER-lite): an n-gram is admitted when at
    // least half of its 8-grams are new. The old binary rule (reject on ANY
    // shared 8-gram) dropped 40-byte candidates sharing a single window even
    // though ~32 fresh bytes remained — pure waste of high-value tail picks.
    // Two picks may now share context, but every admitted pick is still
    // majority-fresh, so no byte of the budget is spent twice *without* new
    // coverage riding along.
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
        // `continue`, not `break`: a later candidate can be shorter than this one, so
        // running out of room for *this* n-gram says nothing about the next.
        if payload.len() + w.len() > cfg.target_size {
            continue;
        }
        if w.is_empty() {
            continue;
        }
        if w.len() < COVER_KEY {
            // Too short to index by 8-gram: fall back to a direct substring search. Only
            // n-grams of length 4..=7 reach here, and the payload is bounded by
            // `target_size`, so this is cheap.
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

// ---------------------------------------------------------------------------------------
// built-in payloads
// ---------------------------------------------------------------------------------------

/// Structured text / source code dictionary, `dict_id = 1`.
///
/// Trained by `implode dict-train` on a corpus of open-licensed structured text and
/// source code (Rust and Python sources plus JSON/XML/TOML/YAML/HTML samples). 64 KiB.
pub const BUILTIN_TEXT: &[u8] = include_bytes!("../dict/implode_text.dict");

/// English prose dictionary, `dict_id = 2`.
///
/// Trained by `implode dict-train` on English prose (documentation and narrative text
/// from open-licensed corpora). 64 KiB.
pub const BUILTIN_PROSE: &[u8] = include_bytes!("../dict/implode_prose.dict");

/// Documentation/code dictionary, `dict_id = 3`.
///
/// Trained by `implode dict-train` on the held-out `_dictsrc/text` documents
/// (documentation with embedded code samples). 128 KiB: dictionary bytes cost
/// nothing on the wire, so this one trades finder memory for coverage. Carries
/// C10 (≥3% on text vs no-dict at equal mode).
pub const BUILTIN_CODE: &[u8] = include_bytes!("../dict/implode_code.dict");

/// Rust-source dictionary, `dict_id = 4`.
///
/// Trained by `implode dict-train` on `_dictsrc/text` (496 Rust sources + 17
/// TOML files) with the fresh-majority coverage gate (idea 39). 128 KiB. See
/// [`DICT_RUST`] for why this is a new id rather than a refreshed id 3.
pub const BUILTIN_RUST: &[u8] = include_bytes!("../dict/implode_rust.dict");

/// Every dictionary this build can resolve by id, for `implode dict list`.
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
        // New ids resolve; unknown ids stay errors (back-compat gate).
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
        bytes[n - 1] ^= 0xFF; // flip a payload byte: fingerprint must catch it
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
        // Corpus of many near-identical small documents: JSON-ish records.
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
        // The highly repetitive part of the template must be in there.
        assert!(
            rep.payload.windows(8).any(|w| w == b"\"active\""),
            "trainer missed a frequent pattern: {:?}",
            String::from_utf8_lossy(&rep.payload[..rep.payload.len().min(200)])
        );
    }

    #[test]
    fn trainer_handles_degenerate_corpora() {
        // Empty corpus must not panic.
        let rep = train(&[], TrainConfig::default());
        assert!(rep.payload.is_empty());
        // Single tiny document: min_docs relaxation kicks in.
        let rep = train(&[b"hello".to_vec()], TrainConfig::default());
        assert!(rep.relaxed.is_some());
        // Identical documents.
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
