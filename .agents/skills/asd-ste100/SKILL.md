---
name: asd-ste100
description: >-
  Applies ASD-STE100 Simplified Technical English to KeepPeek documentation, book chapters, error
  messages, agent instructions, and code comments. Use when writing or editing docs, book prose,
  diagnostics, or code comments that read as wordy, passive, or ambiguous. Triggers: STE100,
  Simplified Technical English, disambiguate, tighten docs, simplify prose, tighten comments.
argument-hint: "[strict|flavored|comments|docs] [scope]"
license: MIT
metadata:
  upstream: https://github.com/danyuchn/asd-ste100-skill
  version: 0.4.1
---

# Simplified Technical English (ASD-STE100)

## KeepPeek Repository Integration

Before applying this skill:

- Treat [AGENTS.md](../../../AGENTS.md) as authoritative when it differs from this skill.
- Apply this skill alongside [TigerStyle](../tiger-style/SKILL.md) and
  [Ponytail](../ponytail/SKILL.md).
- Preserve technical identifiers, CLI flags, TOML keys, config schema names, log/error wire codes,
  and protected `api/` contracts verbatim. Put exact identifiers in backticks.
- Preserve `ponytail:` ceiling comments, `SAFETY:` blocks, RFC/issue references, numeric bounds,
  and uncertainty hedges verbatim.
- Finish repository edits by running `./scripts/check-fast.sh` (or `.\scripts\check-fast.bat` on
  Windows) from the repository root.

This skill adapts [danyuchn/asd-ste100-skill](https://github.com/danyuchn/asd-ste100-skill) (MIT,
see [LICENSE](LICENSE)) to KeepPeek. ASD-STE100 removes the two main causes of misreading in
technical English: words with multiple meanings and sentences with multiple structures.

## When to Use This Skill

- Writing, editing, or reviewing `book/src/` chapters, `docs/`, `README.md`, or runbooks.
- Writing, editing, or auditing code comments (`//`, `#`, `/* */`) and doc comments (`///`, `//!`,
  JSDoc, docstrings) across Rust, TypeScript, Svelte, and Python.
- Writing or tightening error messages, CLI help text, MCP tool descriptions, prompts, or
  inter-agent instructions.
- Tightening prose that reads as dense, passive, hedged, repetitive, or easy to misread.

Do not use this skill on creative or marketing copy, vendored third-party code, generated bindings,
or protected `api/` files unless explicitly approved.

## Modes

Pick a mode from the text type before editing.

### Strict

Use for procedures, setup steps, CLI and MCP tool descriptions, error messages, safety or security
warnings, and inter-agent instructions. Apply every structural rule below, including the 20-word
instruction cap, active voice, simple tenses, and consistent single-meaning terminology.

### STE-flavored

Use for `book/src/` chapters, `docs/`, `README.md`, architecture guides, and changelogs. Apply all
structural rules in full: sentence caps, active voice, simple tenses, one topic per paragraph, and
lists for 3+ items. Also remove semicolons, phrasal verbs, nominalizations, and marketing
adjectives. Keep consistent KeepPeek domain terms without enforcing a closed base dictionary.

### Code Comments and Doc Comments

Apply KeepPeek's comment rules first, then ASD-STE100 clarity:

- **Delete restating comments.** Never comment what the code already shows. If the code is clear on
  its own, remove the comment.
- **Explain rationale and constraints only.** Comment only non-obvious invariants, protocol or
  camera firmware quirks, ordering requirements, concurrency bounds, workarounds, or `ponytail:`
  ceilings.
- **Never use decorative separators or section banners.** Forbid lines such as `// ---`, `// ===`,
  `// -- Foo --`, or `// Types`.
- **Stop before overexplaining.** State the constraint or reason in one direct sentence when one
  sentence suffices. Cut filler intros such as "Note that", "It is important to note", "In order
  to", or "This is done because".
- **Use active voice, simple present tense, and plain verbs.** Keep each comment sentence short
  (25 words or fewer) and free of semicolons and stacked clauses.
- **Keep public doc comments (`///`, `//!`, JSDoc, docstrings) contract-focused.** Add them when
  they convey information beyond the signature: units, bounds, failure modes, blocking behavior, or
  caller invariants. Start with one short simple-present summary sentence ("Returns...",
  "Creates...", "Rejects...").

## Source and Scope

This skill encodes the rule categories of ASD-STE100 Issue 9 (January 2025). The standard defines
53 writing rules across 9 sections, about 900 approved words, and about 1,200 unapproved words. See
[`references/writing-rules.md`](references/writing-rules.md) for the rule summary and citations.

This skill does not reproduce ASD's ~900-word approved dictionary verbatim. ASD-STE100 is free to
request but not free to redistribute without written authority from ASD. This skill enforces the
self-contained structural rules and applies the dictionary's core principle: pick one plain,
precise word for each concept and reuse it consistently. Obtain the official standard from the
[ASD-STE100 downloads page](https://www.asd-ste100.org/STE_downloads.html) when certified
dictionary compliance is required.

## Core Rewrite Rules

Structural rules are self-contained and enforceable directly. Lexical rules guide word choice and
consistency within a document or module.

### Structural Rules — Apply These

| Rule                         | Do                                                                      | Don't                                                                                                  |
| ---------------------------- | ----------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------ |
| Active voice                 | "The recorder writes the segment."                                      | "The segment is written by the recorder." (allow passive only when the actor is unknown or irrelevant) |
| No phrasal verbs (Rule 9.3)  | "Start the worker." / "Remove the lock."                                | "Spin up the worker." / "Tear down the lock."                                                          |
| One instruction per sentence | "Open `config.toml`. Set `listen_addr`."                                | "Open `config.toml` and set `listen_addr`, then restart."                                              |
| Sentence length              | 20 words max for instructions/procedures, 25 words max for descriptions | Long compound sentences with stacked subordinate clauses                                               |
| No semicolons (Rule 8.1)     | Split into separate sentences                                           | Any semicolon in prose (keep `;` only inside code, URLs, or syntax literals)                           |
| Noun clusters                | 3 words max in a noun stack ("camera stream buffer")                    | 4+ word stacks ("live camera stream ingest buffer pool")                                               |
| No ellipsis                  | Keep subject, verb, and articles explicit                               | Drop words to save space ("Files not backed up lost")                                                  |
| Keep modality                | Keep "may fail" as "may fail"                                           | Upgrade a hedge to a certainty ("fails") or invent claims not in the source                            |
| Paragraph limits             | One topic per paragraph, 6 sentences max                                | Long multi-topic paragraphs                                                                            |
| Lists for sequences          | Use a numbered or bulleted list for 3+ steps or conditions              | Bury 3+ steps or conditions in one prose sentence                                                      |

### Lexical Rules — Direction of Travel

| Rule                        | Do                                                                                                                 | Don't                                                             | Why                                                                             |
| --------------------------- | ------------------------------------------------------------------------------------------------------------------ | ----------------------------------------------------------------- | ------------------------------------------------------------------------------- |
| One word, one meaning       | Pick one verb for one action and reuse it (for example, always "check", not "check"/"verify"/"confirm")            | Rotate synonyms across a page or module                           | Intra-document consistency is directly checkable even without ASD's dictionary. |
| One part of speech per word | "Apply the filter to the stream."                                                                                  | Switch a noun and verb form unpredictably                         | Reduces parsing ambiguity for humans and agents.                                |
| Verb, not noun (Rule 3.7)   | "Analyze the log." / "Validate the token."                                                                         | "Perform an analysis of the log." / "Do validation on the token." | Noun forms of actions add filler verbs and hide the actor.                      |
| Domain terms                | Keep KeepPeek technical terms (`Peek`, `Keep`, `RTSP`, `MSE`, `WebRTC`, `ONVIF`) and define non-obvious terms once | Introduce undefined jargon or invent ad-hoc aliases               | Matches STE's project-glossary allowance.                                       |

### Simple Tenses — Apply With One Exception

Use infinitive, imperative, simple present, simple past, simple future, and past participle as an
adjective. Replace unnecessary compound tenses ("We have received the frame" becomes "We received
the frame").

**Exception:** Keep a compound form when simple tense drops meaning. Examples include current
relevance ("The migration has finished") and hedges ("The probe may have timed out"). When tense
and modality conflict, modality wins.

## Scan Checklist

Scan every page or comment block for these seven habits before editing:

1. **Synonym rotation** — multiple names for one concept ("camera", "device", "unit", "endpoint")
   or one action ("check", "verify", "confirm"). Pick one term and reuse it.
2. **Hedge stacking** — piled qualifiers ("it is important to note that this may potentially help
   to improve"). State the real claim or delete it.
3. **Nominalization** — an action turned into a noun ("perform a check of", "provides support
   for"). Use the verb ("check", "supports").
4. **Marketing adjectives** — unmeasured claims such as "seamless", "robust", "powerful",
   "cutting-edge", "effortless", or "blazing-fast". Delete them or state the measured fact.
5. **Run-on sentences** — multiple ideas joined by semicolons, stacked commas, or chained em
   dashes. Split into one idea per sentence.
6. **Soft phrasal verbs** — "spin up", "reach out", "dive into", "kick off", "tear down". Use one
   plain verb ("start", "contact", "read", "begin", "stop").
7. **Overexplaining and restating** — commentary that repeats code structure, narrates obvious
   steps, or wraps one fact in three sentences of throat-clearing. Delete or cut to one crisp
   sentence.

## Process

1. Pick the mode: Strict, STE-flavored, or Code Comments.
2. Read the text and surrounding code or docs first so every technical fact, constraint, and hedge
   stays accurate.
3. For Markdown docs, run the deterministic structural linter as a fast first pass:

   ```bash
   python .agents/skills/asd-ste100/scripts/ste-lint.py book/src/example.md
   ```

   Useful flags:
   - `--json` for structured output.
   - `--baseline N` to tolerate `N` existing hard violations while incrementally tightening a file.
   - `--disable rule1,rule2` to silence named rules (for example `--disable synonym-rotation`).
   - `--selftest` to verify the linter itself.

   The linter checks semicolons, long sentences (>25 words), soft phrasal verbs, marketing
   adjectives, nominalizations, synonym rotation, and dangling list conjunctions. It also reports
   advisory findings for passive voice and present perfect. It never flags hedges or modality.

4. Edit each flagged sentence or comment without changing meaning, requirement strength, or scope.
   - Preserve exact code identifiers, config keys, CLI flags, URLs, and command snippets.
   - Preserve uncertainty hedges ("may", "might", "can", "sometimes"). Never invent causes,
     frequencies, or guarantees absent from the source.
   - If shortening would drop a safety condition, numeric limit, or required qualifier, keep the
     clearer longer phrasing.
5. Leave already-compliant prose and accurate terse comments untouched.

## Output Format

- **Repository file edits:** Edit the target files directly and summarize scope and verification
  concisely.
- **Standalone text rewrites:** Return the rewritten text alone by default. Add a one-line
  `Kept as-is:` note only when precision required leaving a phrase unsimplified.
- **On request ("show the diff", "which rules did it break", "before/after"):** Output a rule table
  with columns `Rule violated | Original | Simplified`, followed by the mode and violation count.

## Boundaries

**Will:**

- Turn dense, passive, or wordy docs and comments into short, direct, active-voice English.
- Delete redundant code comments, decorative separators, and comment section headers.
- Preserve every fact, constraint, safety condition, identifier, and uncertainty hedge.

**Will not:**

- Reproduce ASD's official ~900-word dictionary or claim aerospace-certified STE compliance.
- Turn hedges ("may have failed") into assertions ("failed") or invent unstated facts.
- Add comments to self-explanatory code.
- Shorten text past the point of clarity. Remove ambiguity first. Stop when the sentence is clear
  and exact.

## Additional Resources

- [`references/writing-rules.md`](references/writing-rules.md) — ASD-STE100 rule categories and
  source citations.
- [`examples/before-after.md`](examples/before-after.md) — worked before/after examples for STE
  rules, agent messages, KeepPeek book docs, and code comments.
- [`scripts/ste-lint.py`](scripts/ste-lint.py) — stdlib-only structural linter for Markdown prose.
- [`LICENSE`](LICENSE) — MIT license from upstream `danyuchn/asd-ste100-skill`.
