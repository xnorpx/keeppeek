# Before / After Examples

## Part 1 — Rule Illustrations

These examples paraphrase core ASD-STE100 rules from public secondary sources (see
[`references/writing-rules.md`](../references/writing-rules.md)). They illustrate the rules and do
not quote the official standard verbatim.

| Rule                        | Before                                                               | After                                                                              | Why                                                                            |
| --------------------------- | -------------------------------------------------------------------- | ---------------------------------------------------------------------------------- | ------------------------------------------------------------------------------ |
| One meaning per word        | "Verify the system." / "Check the connections." / "Confirm receipt." | "Check the system." / "Check the connections." / "Check that the receipt arrived." | Three near-synonyms make the reader guess whether they mean different actions. |
| One part of speech per word | "Oil the valve."                                                     | "Apply oil to the valve."                                                          | Using one word as both noun and verb breaks the one-word-one-role rule.        |
| Precise verb meaning        | "Follow the safety instructions."                                    | "Obey the safety instructions."                                                    | "Follow" can mean "come after" or "obey".                                      |
| Simple tense only           | "We have received the technical reports from HQ."                    | "We received the technical reports from HQ."                                       | Simple past avoids compound tense overhead when past completion is the point.  |
| Verb, not noun              | "Perform an inspection of the filter."                               | "Inspect the filter."                                                              | The noun form hides the action behind a filler verb.                           |
| No phrasal verbs            | "Take off the access panel."                                         | "Remove the access panel."                                                         | "Take off" has unrelated meanings that the two words do not predict.           |

## Part 2 — Agent Output and Operational Text

Word counts below count whitespace-separated tokens.

### Example A — Tool Description

**Before:**

> This tool will attempt to synchronize state across the various backends that have been configured,
> and if a conflict is detected it may resolve it automatically depending on the strategy that has
> been set, or otherwise it will surface the conflict for manual review.

**Violations:** Two instructions in one sentence, present perfect in relative clauses ("have been
configured", "has been set"), 44 words (over 25). Hedges ("will attempt to", "may resolve") are
valid content and must stay.

**After:**

> The tool tries to synchronize state across the configured backends. If it finds a conflict, it
> reads the configured strategy. If the strategy allows automatic resolution, the tool may resolve
> the conflict without a user. If the tool does not resolve the conflict, it reports the conflict
> for manual review.

### Example B — Error Message

**Before:**

> An error may have occurred while processing your request due to a possible mismatch in the
> expected data format, which could be caused by an outdated client version.

**Violations:** Three separate claims packed into one 28-word sentence. Both hedges ("may have
occurred", "could be caused by") reflect uncertainty and must stay.

**After:**

> Your request may have failed. The cause may be a data format that does not match what the server
> expects. An outdated client can cause this mismatch. Check your client version.

Note: "may have failed" keeps a compound verb form because modality overrides the simple-tense
rule. Changing it to "The request failed" would alter the claim.

### Example C — Inter-Agent Instruction

**Before:**

> Once the upstream job has completed and assuming no errors were raised, the downstream agent
> should proceed to consume the output artifact, though it is worth noting that partial artifacts
> are sometimes produced under timeout conditions.

**Violations:** Present perfect ("has completed"), stacked subordinate clauses, 36 words (over 20
for instructions), buried warning.

**After:**

> Wait for the upstream job to finish with no errors. Then read the output artifact. Warning: a
> timeout can produce a partial artifact.

### Example D — README Prose (STE-Flavored Mode)

**Before:**

> Our caching layer is designed to slot seamlessly into your existing stack with minimal friction
> and no vendor lock-in; it leverages semantic similarity to dramatically reduce the cache misses
> that traditionally plague LLM workloads.

**Violations:** Marketing adjectives ("seamlessly", "minimal friction", "dramatically"), semicolon,
nominalization and soft phrasing ("slot into", "leverages"), 34 words.

**After:**

> We designed our cache layer to fit into your current stack without vendor lock-in. It uses
> semantic similarity to reduce cache misses, a long-standing problem for LLM workloads.

## Part 3 — KeepPeek Documentation and Code Comments

### Example E — Book Procedure (Strict Mode)

**Before:**

> In order to spin up a new camera profile, you should first verify the RTSP URL in `config.toml`
> and confirm that credentials are stored in `secrets.toml`; afterwards, restart KeepPeek and check
> the health panel to ensure frames are being ingested properly.

**Violations:** Filler intro ("In order to"), phrasal verb ("spin up"), synonym rotation
("verify"/"confirm"/"check"/"ensure"), semicolon, passive voice ("are stored", "are being
ingested"), 44 words across multiple steps.

**After:**

> 1. Check the camera RTSP URL in `config.toml`.
> 2. Store the camera credentials in `secrets.toml`.
> 3. Restart KeepPeek.
> 4. Open the Health page and check that frames arrive.

### Example F — Restating Code Comment (Delete)

**Before:**

```rust
// --- Retention cleanup ---
// Check if the segment list is empty and return early if there is nothing to delete.
if segments.is_empty() {
    return Ok(0);
}
```

**After:**

```rust
if segments.is_empty() {
    return Ok(0);
}
```

Why: Decorative separators and restating comments add noise without adding information.

### Example G — Overexplained Rationale Comment (Tighten)

**Before:**

```rust
// It is important to note that Tapo C225 firmware will sometimes serve an X.509 v1 certificate
// over TLS 1.2 without including an Authority Key Identifier extension; therefore, we have to
// perform custom certificate verification here in order to prevent handshake failures.
```

**After:**

```rust
// Tapo C225 firmware serves X.509 v1 certificates over TLS 1.2 without an Authority Key
// Identifier, so standard verification rejects the handshake.
```

Why: Active voice, simple present, no semicolon, no filler intro ("It is important to note", "in
order to"), and the exact hardware constraint stays intact.

### Example H — Public Doc Comment

**Before:**

```rust
/// This function is responsible for performing validation on the requested playback window
/// and will return an error if the timestamps have been inverted or exceed the configured limit.
pub fn validate_window(start_ms: i64, end_ms: i64) -> Result<(), WindowError>
```

**After:**

```rust
/// Rejects playback windows where `end_ms < start_ms` or duration exceeds `MAX_WINDOW_MS`.
pub fn validate_window(start_ms: i64, end_ms: i64) -> Result<(), WindowError>
```

Why: Simple present, active voice, no nominalization ("performing validation"), exact invariants in
one line.
