# ASD-STE100 Writing Rules — Summary and Sources

This file summarizes the public description of ASD-STE100 (Simplified Technical English). It
paraphrases rule categories. It does not reproduce the standard's text or its ~900-word dictionary
verbatim. Request the authoritative document free from the official ASD-STE100 site.

## What ASD-STE100 Is

ASD-STE100 is a controlled natural language released in 1986 as AECMA Document PSC-85-16598. ASD
(the AeroSpace and Defense Industries Association of Europe) now publishes it. European airlines
requested it because non-native English maintenance teams needed aircraft instructions that no one
could misread. The Simplified Technical English Maintenance Group (STEMG) maintains the standard.
It became free to download in Issue 6 (2013). The current edition is Issue 9 (January 2025).

## Structure

- **53 writing rules across 9 sections** covering word choice, grammar, sentence structure, and
  style.
- **A dictionary** of about 900 approved words and about 1,200 words to avoid. Each approved word
  has one meaning and one part of speech.
- **A terminology allowance** letting organizations define approved domain nouns and verbs beyond
  the base dictionary.

## Rule Categories (Paraphrased)

### Word Choice

- Use approved words only in their approved meaning and part of speech.
- Map each word to one meaning. Do not rely on context to disambiguate a multi-sense word.
- Prefer the plain, short, common word over a formal or rare synonym.
- Use a verb for an action, not a noun derived from that verb (Rule 3.7).
- Do not build phrasal verbs by joining a verb and a preposition (Rule 9.3). Their meaning does not
  follow from the parts.

### Verb Forms

- Permitted forms: infinitive, imperative, simple present, simple past, simple future, and past
  participle used only as an adjective.
- Avoid present perfect, past perfect, and other compound constructions unless current relevance or
  modality requires them. Write "We received" instead of "We have received".
- Restrict `-ing` forms to technical nouns or parts of technical nouns rather than progressive verb
  constructions.

### Voice

- Require active voice for procedures and instructions.
- Allow passive voice only in descriptive text when the actor is genuinely unknown or irrelevant.

### Sentence Structure

- Put one instruction in each sentence.
- Cap procedures and instructions at 20 words per sentence.
- Cap descriptive sentences at 25 words per sentence.
- Do not omit subjects, verbs, or articles to save space. Missing words create ambiguity.
- Cap noun clusters (stacked noun modifiers) at 3 words.
- Do not use semicolons anywhere in prose (Rule 8.1). Write separate sentences instead. Every other
  standard punctuation mark remains allowed.

### Paragraph and Document Structure

- Cover one topic per paragraph.
- Cap paragraphs at 6 sentences.
- Use numbered or bulleted lists for 3+ steps, conditions, or enumerations instead of burying them
  in prose.

### Safety Instructions

- Start safety-critical instructions with a clear command or condition. Never bury a warning inside
  a subordinate clause.

## Why KeepPeek Applies STE to Documentation, Comments, and Agent Output

STE removes ambiguity for a reader who cannot ask the author a follow-up question. Operators
reading `book/`, engineers reading invariant comments, and AI agents reading MCP tool descriptions
share that constraint. Active voice, simple tenses, short sentences, and consistent terminology cut
reading time and prevent misinterpretation.

## Sources

- [ASD-STE100 official site](https://www.asd-ste100.org/)
- [ASD-STE100 — About STE](https://www.asd-ste100.org/about_STE.html)
- [ASD Europe — Simplified Technical English](https://www.asd-europe.org/standards-specifications/simplified-technical-english/)
- [Simplified Technical English — Wikipedia](https://en.wikipedia.org/wiki/Simplified_Technical_English)
- [TechScribe — ASD-STE100 Simplified Technical English](https://www.techscribe.co.uk/techw/asd-simplified-technical-english.htm)
- [SKYbrary — Simplified Technical English (STE)](https://skybrary.aero/articles/simplified-technical-english-ste)
