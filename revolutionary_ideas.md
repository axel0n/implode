# Revolutionary Ideas — Cycle 1

These are NOT for immediate implementation. They are research directions for AFTER we beat zstd.
Each is a "what if nobody has tried this" question with a rough sketch of how it might work.

---

## R1: Neural Network Entropy Coding

**Insight**: Traditional entropy coders (rANS, arithmetic) rely on a fixed context model: take the previous N bytes, hash them to a context ID, look up a histogram, code the symbol. The context model is hand-designed and rigid. A neural network can *learn* which features of the history are predictive, combining multiple contexts in a weighted, data-adaptive way — like context mixing, but with weights learned from the data itself rather than tuned by hand.

**Why it could be revolutionary**:
- Context mixing (E5) was tried and failed because per-symbol learned tables on both hot paths cost more than the gain. But a tiny NN (1-2 hidden layers, 16-32 units) amortizes its cost across ALL symbols — the network is the model, not a side table.
- The NN can capture non-linear dependencies that additive context mixing misses. For example, "the literal is 'e' if the previous 3 bytes are 'th' AND the flag before that was a match" — a conjunction that no single context captures.
- No mainstream production compressor uses NNs for entropy coding. zstd, xz, Brotli, LZ4 — all use hand-designed context models. Even the academic NN compresssors (CMIX, Dzip) are research-only. A production-ready NN entropy coder would be a first.
- The engine's 5 separate rANS streams (Flag, Literal, Length, Offset, Offset-Low) are ideal: each stream has a different alphabet size and different predictive structure. A single tiny NN architecture could serve all 5 with different output layer sizes.

**What would need to be true for it to work**:
1. **Speed**: A forward pass through a 2-layer NN (input ~64, hidden ~32, output ~256) is ~5K FLOPs. At 100M symbols/sec, that's 500 GFLOP/s — too slow for software. BUT: the NN only needs to run on the *encoder* side (the decoder uses the transmitted probabilities). With SIMD and quantization (int8 weights), a forward pass could hit ~1-5 ns/symbol, making ~200-1000M symbols/sec — viable for compression (not decompression).
2. **Weight transmission**: The decoder needs the same probabilities. Options: (a) ship weights in the chunk header (overhead ~2-10 KB per chunk, amortizes on large chunks), (b) two-pass: first pass trains the NN, second pass codes with it, (c) use a fixed pre-trained NN (no adaptation, but no transmission cost). Option (a) is most promising: 5 KB on a 200 KB chunk is 2.5% overhead, but if the NN saves 5-10% on entropy coding, it nets positive.
3. **Training**: The NN must be trained on the chunk being compressed (or a prefix). This adds a training pass (~10-50ms for a 1-8 MB chunk) but the estimate pass already exists — it could double as the training data collector.
4. **Numerical stability**: rANS needs exact integer frequency tables. NN outputs are floats — they must be quantized to integers with the `UNIFORM_PRIOR = 1` trick already in the engine. The quantization must be identical on both sides (deterministic given the weights).

**Rough approach**:
1. Define a tiny NN: input = concatenated one-hot or embedded features (prev 4 bytes, flag history, match length class, offset class), hidden = 32 units (ReLU), output = alphabet size (256 for literals, 224 for offsets, etc.)
2. During the estimate pass, collect (features, symbol) pairs and train the NN with SGD for a few epochs (or use closed-form ridge regression on the features — much faster, nearly as good)
3. Quantize the NN's output probabilities to integer frequencies (scale to `SCALE_BITS=12`, add `UNIFORM_PRIOR=1`)
4. Transmit the quantized weights in the chunk header (delta-coded varints, like the existing model tables)
5. The decoder reads the weights, rebuilds the NN, runs it per symbol to get the probability table, and decodes with the existing rANS machinery
6. Fallback: if the NN's compression is worse than the context model's (measure on a sample), transmit a 1-bit flag and use the traditional model instead

**Why this is different from E5 (context mixing)**: E5 tried to blend 2-3 weak contexts with learned weights, but the blending was per-symbol (expensive) and the weights were per-context-pair (didn't generalize). A NN learns a *function* from features to probabilities — it generalizes across contexts, amortizes the weight cost, and can learn non-linear feature interactions. The key insight is that the NN *is* the model, not an add-on to a model.

**What could make this fail**: The NN might not converge fast enough on a single chunk (overfitting to the training data, underfitting the actual symbols). The weight transmission overhead might exceed the gain on small chunks. The quantization might lose too much precision. But even a 2-3% gain on text (where we're already close to zstd/3) would be decisive, and a 10%+ gain on repetitive (where we're 1.5x behind) would be transformative.

---

## R2: Grammar-Based Compression with Re-Pair

**Insight**: LZ compression finds repeated *substrings* but codes them as (offset, length) pairs — it doesn't build an explicit model of the *structure* of the data. Grammar-based compression (Re-Pair, Sequitur, LZ78) builds an explicit context-free grammar: repeated patterns become non-terminal symbols, and the data becomes a sequence of terminal and non-terminal symbols. For highly structured data (source code, log files, repetitive text), the grammar captures the structure more efficiently than flat LZ matches.

**Why it could be revolutionary**:
- Re-Pair on the repetitive corpus ("line N: the quick brown fox..." x 50000) would build a grammar like: `S -> line_num ":" " the quick brown fox..."`, `line_num -> digit | digit line_num`. The grammar is tiny (~100 symbols) and the derivation is 50000 symbols — a massive compression ratio that LZ can't match because LZ doesn't abstract the repeating pattern into a rule.
- The engine's optimal DP parser already does something similar implicitly (it finds the best sequence of matches), but it doesn't *name* the repeated patterns. Grammar compression names them, and the names can be reused.
- No production general-purpose compressor uses grammar-based compression. It's been academic since 1999 (Larsson & Moffat) because the grammar construction is O(n) but the *coding* of the grammar + derivation has been hard to make competitive with LZ. But with rANS as the entropy coder (much better than the arithmetic coders used in 1999), the calculus might have changed.

**What would need to be true**:
1. The grammar construction (Re-Pair) must be fast enough — O(n) with a hash table of pair frequencies, but the constant matters. For a 1-8 MB chunk, it needs to run in <100ms.
2. The grammar must be coded compactly — the rules themselves need entropy coding, and the rule IDs need a frequency model.
3. The derivation (the sequence of terminal/non-terminal symbols) must be coded with rANS — this is where the engine's existing machinery shines.
4. The grammar must be *better* than LZ on the target corpora — this is the big unknown. On text, LZ already captures most of the structure; the grammar might not add much. On repetitive data, the grammar could be transformative.

**Rough approach**:
1. Run Re-Pair on the chunk: repeatedly find the most frequent pair of adjacent symbols, replace all occurrences with a new non-terminal, add a rule. Stop when no pair occurs more than once.
2. Code the grammar: for each rule, code the two symbols on the RHS (terminals as literal bytes, non-terminals as rule IDs). Use rANS with a rule-ID frequency model.
3. Code the derivation: the sequence of symbols after full Re-Pair reduction. Use rANS with a symbol frequency model.
4. The decoder reads the grammar, expands non-terminals recursively, and produces the original data.
5. Gate: only use grammar compression when the estimate pass detects high structure (e.g., the repetitive corpus). Fall back to LZ for unstructured data.

**Why this is different from everything in the engine**: The engine is fundamentally an LZ compressor — it finds repeated substrings and codes them as back-references. Grammar compression finds repeated *patterns* and codes them as *rules*. The difference is abstraction: LZ says "this 20-byte substring appeared 100 bytes ago," while grammar compression says "this 20-byte pattern is rule #7, and rule #7 appears 100 times." The rule abstraction is more powerful for data with nested or hierarchical structure (source code, JSON, XML).

---

## R3: Bit-Level LZ Matching

**Insight**: Standard LZ matches at byte boundaries — a match must start at a byte offset. But many real-world repetitions are *bit-shifted*: a pattern appears again but shifted by 1-7 bits (e.g., in compressed media, network packets with variable headers, or data with alignment padding). Bit-level LZ would find matches at any bit offset, not just byte-aligned ones.

**Why it could be revolutionary**:
- The engine's hash-chain matcher hashes 8-byte keys at byte-aligned positions. A bit-shifted match (e.g., the same 4-byte value appearing 3 bits later) is invisible to the current matcher. For data with bit-level structure (media, some binary formats), this is a large class of missed matches.
- No production compressor does bit-level LZ matching. It's been explored academically (e.g., "bit-oriented LZ77") but never shipped because the hash function and comparison logic become much more complex — you're hashing a sliding bit window, not a byte window.
- The engine's rANS coder already works at the byte level, but the *match finder* could work at the bit level and then round matches to byte boundaries for coding (the format only supports byte-aligned offsets). The gain is in *finding* matches that would otherwise be missed.

**What would need to be true**:
1. The hash function must handle bit-shifted keys — hash a 12-byte window (96 bits) and use the top bits as the hash. A match at any bit offset within the window can be found by checking all 8 bit rotations of the hash.
2. The comparison must handle bit-shifted alignment — comparing two bit streams that start at different bit offsets requires shifting one stream. This is expensive but can be done with `u64` shifts and XOR.
3. The match must be coded as byte-aligned (offset in bytes, length in bytes) — so a bit-shifted match of length L bits becomes a match of length ceil(L/8) bytes, with the first and last bytes partially literal. This adds some overhead but the match is still much cheaper than literals.
4. The speed cost must be acceptable — bit-level comparison is ~8x more expensive than byte-level (8 rotations to check). This might be gated to Neutron mode only.

**Rough approach**:
1. In the match finder, after the byte-aligned hash chain walk fails to find a match above `min_match`, try a bit-level walk: for each of the 7 non-zero bit shifts, hash the shifted window and walk that chain.
2. For each candidate, compare the bit streams with shifting. If a match of >= `min_match * 8` bits is found, round to byte boundaries and emit.
3. The format doesn't change — the match is coded as (byte_offset, byte_length), with the understanding that the first and last bytes may be partial (the decoder copies the bytes and the partial bits are handled by the literal stream).
4. Gate: only for Neutron mode, only when the byte-aligned walk found nothing.

**Why this is different**: Every LZ compressor (zstd, xz, LZ4, Implode) matches at byte boundaries. Bit-level matching opens up a class of matches that are currently invisible. For most text and code, the gain is small (text is byte-aligned). For media, network data, and some binary formats, the gain could be large.

---

## R4: Recursive Compression (Compress the Compressed Output)

**Insight**: The compressed output of an LZ+rANS compressor is not random — it has structure. The rANS streams have skewed distributions (some symbols are much more common), the model tables have patterns (similar contexts have similar histograms), and the chunk headers repeat across chunks. A second compression pass on the compressed output could find and exploit this structure.

**Why it could be revolutionary**:
- This is related to "recursive compression" or "second-order compression" but applied at the chunk level, not the file level. The idea is: after compressing a chunk, run the compressor again on the compressed bytes. If the compressed bytes have structure (e.g., the offset stream is dominated by a few symbols), the second pass compresses them further.
- No production compressor does this. It's been explored in the context of "compression boosting" but never shipped because the second pass usually doesn't find much structure (the first pass already removed most of it). But the engine's 5 separate rANS streams are *already* partially compressed — the second pass would be compressing the *model tables* and *headers*, which are small but highly structured.
- The key insight is that the model tables (literal, length, offset histograms) are the most structured part of the compressed output. They're frequency distributions with many zeros and a few large values. A dedicated model-table compressor (delta coding + RLE + rANS) could shrink them by 30-50%, and they're a significant fraction of the compressed size on small chunks.

**What would need to be true**:
1. The second pass must be fast — it runs on the compressed output, which is ~10-30% of the input size. So the second pass is ~10-30% of the first pass's work. If the first pass takes 60ms, the second takes ~6-18ms. Acceptable if it saves >5%.
2. The second pass must not expand the data — if the compressed output is already close to random, the second pass will expand it. A 1-bit gate flag handles this.
3. The format must support recursive chunks — a chunk that contains another compressed chunk. This is a format change but can be done with a version bump.

**Rough approach**:
1. After compressing a chunk, concatenate the 5 rANS streams + model tables + headers into a single buffer.
2. Run a second compression pass on this buffer with a dedicated model (the buffer is mostly small integers — frequency table entries, rANS state bytes).
3. If the second pass shrinks the buffer, replace the chunk with the recursive version and set a flag bit.
4. The decoder checks the flag bit: if set, decompress the inner chunk first, then use the result as the chunk data.
5. Limit recursion to 1 level (no compressing the compressed compressed output).

**Why this is different**: This is "compression all the way down" — applying the compressor to its own output. It's related to the idea that the model tables are the most compressible part of the output, and a dedicated second pass can shrink them significantly. On small chunks (where model tables are a large fraction of the output), this could be a 5-10% win.

---

## R5: Per-Symbol Entropy Coder Selection

**Insight**: The engine uses rANS for all 5 streams. But rANS is not always the best coder. For streams with very skewed distributions (e.g., the flag stream, which is mostly "match"), a Golomb-Rice coder might be better. For streams with uniform distributions (e.g., literal bytes in incompressible data), a raw bitstream might be better. For streams with small alphabets (e.g., the length stream, which has ~50 symbols), a Huffman coder might be better. What if we used *multiple* entropy coders and picked the best one per stream (or even per symbol)?

**Why it could be revolutionary**:
- rANS is a good general-purpose coder, but it's not optimal for every distribution. Golomb-Rice is optimal for geometric distributions (which the flag stream approximates). Huffman is optimal for small alphabets with skewed distributions. Arithmetic coding is optimal for large alphabets with any distribution. A per-stream (or per-symbol) coder selection could squeeze out the last 1-3% of ratio.
- No production compressor does per-symbol coder selection. zstd uses Huffman for literals and FSE/tANS for other streams. xz uses range coding. But none *dynamically* select the coder per symbol based on the local distribution.
- The engine's 5 streams have very different characteristics: Flag (2 symbols, highly skewed), Literal (256 symbols, text-skewed), Length (~50 symbols, bimodal), Offset (224 symbols, concentrated), Offset-Low (16 symbols, near-uniform). Each stream could use a different coder.

**What would need to be true**:
1. The coder selection must be transmitted — a few bits per stream (or per symbol) indicating which coder was used. This overhead must be less than the gain.
2. The decoder must implement all coders — rANS, Huffman, Golomb-Rice, arithmetic. This is a lot of code but all are well-understood.
3. The selection must be fast — if selecting per symbol, the selection logic must be cheaper than the coding itself. Per-stream selection (one choice per stream, transmitted in the header) is simpler and nearly as good.
4. The gain must exceed the overhead — for the flag stream (2 symbols), Golomb-Rice could save ~0.5 bits/symbol vs rANS. For 100K flag symbols, that's ~6 KB — significant.

**Rough approach**:
1. Implement 3 coders: rANS (existing), Huffman (for small alphabets), Golomb-Rice (for geometric distributions).
2. For each stream, try all 3 coders on the encoded data and pick the smallest. Transmit the coder ID in the stream header (2 bits).
3. The decoder reads the coder ID and uses the corresponding decoder.
4. Optionally, for the literal stream, use per-context coder selection: each literal context picks its best coder. This is more complex but could capture local distribution differences.

**Why this is different**: The engine currently uses rANS for everything. Per-stream coder selection acknowledges that different streams have different optimal coders. This is a "right tool for the job" approach that no production compressor takes.

---

## Summary — Revolutionary Ideas

| # | Idea | Potential | Risk | Research Effort |
|---|------|-----------|------|-----------------|
| R1 | Neural network entropy coding | Very high (5-15% ratio) | High (speed, training, wire format) | Months |
| R2 | Grammar-based compression | High on structured data | High (grammar construction, coding) | Months |
| R3 | Bit-level LZ matching | Medium (data-dependent) | Medium (speed, complexity) | Weeks |
| R4 | Recursive compression | Medium (5-10% on small chunks) | Low (format change) | Days |
| R5 | Per-symbol coder selection | Low-Medium (1-3% ratio) | Low (multiple coders) | Weeks |

**Most promising**: R1 (NN entropy coding) has the highest upside and is the most revolutionary. Even a 3% gain on text would be decisive, and a 10% gain on repetitive would be transformative. The key risk is speed, but with int8 quantization and SIMD, a tiny NN could be fast enough for the encoder side.

**Most practical**: R4 (recursive compression) is the easiest to implement and has a guaranteed floor (model tables are always compressible). It's not as revolutionary as R1 but is more likely to land successfully.
