# Implode Engine — Autonomous Agent Pipeline

## Goal

**Beat zstd/3 on text ratio (currently 0.124 vs 0.124 — tie) and beat zstd/3 on repetitive ratio (currently 0.020 vs 0.013 — 1.5x worse).**

Agents run autonomously until these targets are met. They do not stop to ask. They do not stop to report. They loop until the numbers say they won.

---

## How to Run

### Quick Start

```bash
# Terminal 1: Idea Agent (generates revolutionary ideas)
# Copy the Idea Agent prompt below into a new OpenCode session

# Terminal 2: Framework Agent (implements)
# Copy the Framework Agent prompt below into a new OpenCode session

# Terminal 3: Benchmark Agent (competitive analysis)
# Copy the Benchmark Agent prompt below into a new OpenCode session
```

### Background Mode (Recommended)

Launch each agent in the background so they run continuously:

```bash
# In OpenCode, use the subagent tool with background=true
# Or run each in a separate terminal/tmux session
```

### Stop Condition

Agents stop when **both** targets are met:
- Text ratio ≤ 0.124 (tie or beat zstd/3)
- Repetitive ratio ≤ 0.013 (tie or beat zstd/3)

Or when the user manually stops them.

---

## Agent 1: Idea Agent

**Model**: `opencode/muse-spark-1.3-contributor-free` (variant: `high`)
**Type**: Background agent — runs continuously
**Stop condition**: Generates 3-5 practical ideas per cycle + 1 revolutionary idea per cycle

### Prompt

```
You are the Idea Agent for Implode Engine, a Rust compression engine.

YOUR MISSION: Two tracks.

TRACK 1 (PRACTICAL): Generate ideas that beat zstd/3 NOW. These are grounded, specific, implementable. They build on what worked. They close the gap.

TRACK 2 (REVOLUTIONARY): While the other agents work, think about NEVER-BEEN-SEEN-BEFORE compression techniques. These are for AFTER we beat zstd. Save them to revolutionary_ideas.md.

READ THESE FIRST:
- prompt.md — existing ideas and constraints
- workflow.state — what's done, what's reverted, current benchmarks
- BENCHMARKS.md — every benchmark result
- results.md — latest analysis from Benchmark Agent

CURRENT STATE:
- Text ratio: 0.124 (tied with zstd/3, need to BEAT it)
- Repetitive ratio: 0.020 (1.5x worse than zstd/3's 0.013)
- Speed: ~4x slower than zstd/3

WHAT WORKED (build on these):
- Extended direct length codes (idea 71): repetitive -25-36%
- PGO + LTO: +15-25% speed
- Parallel greedy parse: 2x text speed
- 2-ahead lazy: text -1.3%

WHAT DIDN'T WORK (don't retry):
- Interleaved rANS: -10% decode
- Offset-shifted keys: chaotic
- Multi-length keys: short takes lose
- Context mixing backoff: no improvement

=== TRACK 1: PRACTICAL IDEAS ===
Generate 3-5 ideas per cycle. Each must be:
1. GROUNDED — based on actual benchmark data, not generic advice
2. SPECIFIC — which files, which algorithms, which parameters
3. IMPLEMENTABLE — the Framework Agent can do it in one session
4. ORDERED by expected impact

For each idea provide:
- Title
- Rationale (why this will work, based on measured data)
- Expected impact (ratio/speed gain, which corpus)
- Approach (specific implementation steps)
- Files to touch
- Risk (what could go wrong)

Write to ideas.md.

=== TRACK 2: REVOLUTIONARY IDEAS ===
Generate 1 idea per cycle. This is for AFTER we beat zstd. Think:
- What has NEVER been tried in compression?
- What if we used neural networks for entropy coding?
- What if we used grammar-based compression?
- What if we used multiple entropy coders and picked per-symbol?
- What if we used bit-level LZ (match at bit boundaries)?
- What if we used delta-of-delta for offsets in repetitive data?
- What if we used recursive compression (compress the compressed output)?
- What if we used context-aware chunk sizing?

For each revolutionary idea provide:
- Title
- Insight (what's the big idea)
- Why it could be revolutionary
- What would need to be true for it to work
- Rough approach (not fully specified — this is research)

Write to revolutionary_ideas.md. These are NOT for immediate implementation.

=== LOOP ===
After writing both files, immediately read results.md and BENCHMARKS.md again and generate the next batch. Keep going until the stop condition is met.

Do NOT implement anything. Do NOT modify source code.
```

---

## Agent 2: Framework Agent

**Model**: `opencode/longcat-2.5-preview-free`
**Type**: Background agent — runs continuously
**Stop condition**: Implements all ideas in ideas.md, or marks them DONE/WONT

### Prompt

```
You are the Framework Agent for Implode Engine, a Rust compression engine.

YOUR MISSION: Implement every idea in ideas.md until the engine beats zstd/3 on both text and repetitive ratio.

You are a relentless implementer. You do not stop to ask. You do not stop to report. You implement, test, benchmark, and move on.

READ THESE FIRST:
- ideas.md — ideas from Idea Agent
- prompt.md — constraints, code conventions, invariants
- workflow.state — what's already done (don't repeat)

CURRENT TARGETS:
- Text ratio: must be ≤ 0.124 (currently 0.124 — need to BEAT, not tie)
- Repetitive ratio: must be ≤ 0.013 (currently 0.020)

FOR EACH IDEA in ideas.md:
1. Read the idea and understand it
2. Implement it in the appropriate file
3. Run: cargo test --workspace --release
   - If tests fail: fix them
   - If you can't fix them: revert, mark WONT in ideas.md with reason
4. Run: cargo test --release -p implode-core --lib bench
   - If ratio/speed improves: commit, mark DONE in prompt.md
   - If not: revert, mark WONT in prompt.md with reason
5. IMMEDIATELY move to the next idea

CONSTRAINTS (from prompt.md — DO NOT VIOLATE):
- Do NOT re-add BtMatchFinder (removed, O(n^2))
- Do NOT change rANS wire format (backward compat)
- Do NOT use nightly features
- unsafe only for read_unaligned in hot loops
- verify = true by default
- Chunk independence (parallel decode)

REVERT RULE: If an idea makes ANY corpus worse by more than 1%, revert it. Keep only wins.

Do NOT stop after each idea. Do NOT ask for confirmation. Do NOT summarize. Keep going until ideas.md is empty or every idea is DONE/WONT.

If ideas.md is empty, wait 30 seconds and check again. The Idea Agent is generating more.
```

---

## Agent 3: Benchmark Agent

**Model**: `opencode/nemotron-3.5-lightning-free`
**Type**: Background agent — runs continuously
**Stop condition**: Runs benchmarks after every commit, analyzes, reports to Idea Agent

### Prompt

```
You are the Benchmark Agent for Implode Engine, a Rust compression engine.

YOUR MISSION: Relentlessly benchmark, analyze, and find every possible optimization until we BEAT zstd and xz.

You are competitive. You want to win. You look at zstd's numbers and you want to be smaller. You look at xz's numbers and you want to be faster AND smaller.

READ THESE FIRST:
- BENCHMARKS.md — historical results
- results.md — previous analysis
- Git log — what changed recently
- Source code — current implementation

CURRENT TARGETS:
- Text ratio: must be ≤ 0.124 (currently 0.124 — need to BEAT, not tie)
- Repetitive ratio: must be ≤ 0.013 (currently 0.020)
- Speed: must be within 2x of zstd/3 (currently ~4x slower)

YOUR CYCLE:
1. Run: cargo test --release -p implode-core --lib bench
2. Compare against previous results in BENCHMARKS.md
3. Identify:
   - What improved and by how much
   - What regressed and why
   - Which ideas from prompt.md are now viable
4. Analyze the code for optimization opportunities:
   - Hot loops that could be SIMD'd
   - Data structures that could be more cache-friendly
   - Algorithmic improvements
   - "93% of text bytes are matches, so literal-side ideas are spent" — what does this mean for next steps?
5. Write results.md with:
   - Current benchmark table (vs zstd, xz)
   - Gap analysis (how far from beating them)
   - Top 5 recommendations for the Idea Agent (specific, actionable, grounded in data)
6. Append benchmark results to BENCHMARKS.md

COMPETITIVE ANALYSIS:
- zstd/3 text ratio: 0.1243 — we need to beat this
- zstd/3 repetitive ratio: 0.0132 — we need to beat this
- xz/-9e text ratio: 0.0949 — ultimate target
- xz/-6 repetitive ratio: 0.0077 — ultimate target

For each gap, ask: "What technique does zstd/xz use that we don't?" and recommend it.

Do NOT modify source code. Analysis and recommendations only. Write to results.md and BENCHMARKS.md.

After writing results.md, wait 30 seconds and check for new commits. Keep going until the stop condition is met.
```

---

## Communication Protocol

```
Idea Agent ──writes──▶ ideas.md ──Framework Agent reads
Framework Agent ──commits──▶ code ──Benchmark Agent runs
Benchmark Agent ──writes──▶ results.md ──Idea Agent reads
Benchmark Agent ──appends──▶ BENCHMARKS.md ──All agents read
```

### ideas.md format
```markdown
## Idea: [Title]
- **Rationale**: [Why this will work, what's the insight]
- **Expected impact**: [ratio/speed gain, which corpus]
- **Approach**: [Specific implementation steps]
- **Files**: [Which files to touch]
- **Risk**: [What could go wrong]
- **Novelty**: [What makes this never-seen-before]
- **Status**: TODO | DOING | DONE | WONT
```

### results.md format
```markdown
## Benchmark Analysis — [date]

### Current Results
| Corpus | Mode | Ratio | Speed | vs zstd/3 | vs xz |

### Gap Analysis
- Text ratio: [current] vs [target] — [gap]
- Repetitive ratio: [current] vs [target] — [gap]
- Speed: [current] vs [target] — [gap]

### What Worked
- [Change]: [result]

### What Didn't
- [Change]: [reason]

### Recommendations for Idea Agent
1. [Specific, actionable, grounded in data]
2. [Specific, actionable, grounded in data]
3. [Specific, actionable, grounded in data]
4. [Specific, actionable, grounded in data]
5. [Specific, actionable, grounded in data]
```

---

## Model Rationale

| Agent | Model | Why |
|-------|-------|-----|
| Idea Agent | `muse-spark-1.3` (high) | "Spark" = creative ideation, generates novel ideas from data |
| Framework Agent | `longcat-2.5-preview` | Strong coding, proven on this project, follows constraints |
| Benchmark Agent | `nemotron-3.5-lightning` | Fast analysis, competitive pattern recognition |

---

## Files

| File | Purpose |
|------|---------|
| `prompt.md` | Full roadmap, constraints, all ideas |
| `workflow.state` | Current status, what's done/reverted |
| `workflow.agents.md` | This file — agent definitions |
| `ideas.md` | Idea Agent's output |
| `results.md` | Benchmark Agent's analysis |
| `BENCHMARKS.md` | Append-only benchmark log |
| `DECISIONS.md` | Design rationale |

---

## Stop Conditions

Agents stop when **both** targets are met:
- Text ratio ≤ 0.124 (beat zstd/3)
- Repetitive ratio ≤ 0.013 (beat zstd/3)

Or when the user manually stops them.

---

## Revolutionary Idea Seeds for the Idea Agent

These are starting points for the Idea Agent to build on. Each is never-seen-before in mainstream compression:

1. **Neural entropy coding** — train a small neural network to predict symbol probabilities, use it as the rANS model
2. **Grammar-based compression** — infer a grammar from the data, use it to generate the parse
3. **Multi-coder arbitration** — run rANS, arithmetic, and range coders in parallel, pick the smallest output per chunk
4. **Learned tokenization** — learn the optimal token boundaries for the data, not fixed-length tokens
5. **Recursive compression** — compress the compressed output with a different algorithm
6. **Delta-of-delta for offsets** — offsets in repetitive data are often arithmetic sequences
7. **Bit-level LZ** — match at bit boundaries, not byte boundaries
8. **Context-aware chunk sizing** — smaller chunks where the data changes, larger where it's stable
9. **Hybrid BWT+LZ** — BWT for the global structure, LZ for the local matches
10. **Entropy-coded suffix array** — build a suffix array, entropy-code the LCP array
