# Tier 1: deterministic dictation cleanup

## Goal

Add local, deterministic text cleanup without another model, download, or network dependency. Ship punctuation, conservative filler removal, and spoken commands first; follow with optional number/date normalization. Measure runtime before promising microsecond performance.

## Current integration points

- `crates/mumbl-core/src/lib.rs`: `clean_text` normalizes whitespace, capitalizes the first alphabetic character of each paragraph, adds a terminal period, and applies ordered literal replacements. It preserves double newlines but collapses single newlines.
- `SessionMachine::finish` retains the joined raw transcript and produces the cleaned transcript.
- `apps/desktop/src/session.rs`: `pump_chunks` passes previously recognized text through `WorkerRequest.initial_prompt`; final cleanup runs after `join_pieces`.
- `workers/whisper/src/main.rs`: the worker forwards only the last 600 characters of the prompt. A prepended style hint can therefore disappear on longer recordings.
- `apps/desktop/src/settings/text.rs`: existing Text settings contain delivery options and phrase replacements.

## 1. Establish the pipeline and settings

Move cleanup into `crates/mumbl-core/src/text.rs`, retaining a public entry point through `lib.rs`. Add a serializable `TextCleanupOptions` under `UserConfig`, with defaults on both the nested object and individual fields so older config files continue loading.

Defaults (updated per user preference):

- Smart punctuation: on, preserving the existing behavior while improving spacing.
- Remove fillers: on, using conservative contextual rules.
- Spoken commands: on, with a toggle to disable command interpretation.
- Normalize numbers and dates: on, with a toggle to disable normalization.
- English-specific rules: explicitly labeled as English in settings. Multilingual models are supported today, so do not infer English from the selected model or silently force recognition to English. English cleanup is enabled by default and can be disabled independently.

Use one configuration snapshot from recording start for both prompt construction and final cleanup. Today the pump uses the starting config while finalization reads the config again.

Run the following stages once, on the complete joined transcript:

1. Scan Unicode-safe word, punctuation, whitespace, and line-break tokens, retaining source boundaries and protected literal spans such as URLs and email addresses.
2. Expand enabled spoken commands, matching longer phrases first.
3. Remove enabled fillers and repair punctuation left by those deletions.
4. Normalize enabled number/date expressions.
5. Normalize spacing and apply sentence formatting while preserving explicit line breaks.
6. Apply existing user replacements in their current order, last, preserving their literal semantics. Do not feed replacement output back through the rules.

Keep `Transcript.raw` unchanged. Preserve the current no-speech behavior when cleanup removes all substantive text: do not paste an empty transcript or overwrite the clipboard. Explicit command-only line breaks must remain deliverable when commands are enabled; distinguish them from empty/filler-only input rather than testing only `trim().is_empty()`.

## 2. Ship smart punctuation

- Collapse horizontal whitespace independently of line breaks.
- Preserve `\n` and `\n\n`; cap accidental longer paragraph runs while retaining intentional command output.
- Remove spaces before commas, periods, question marks, and exclamation marks; insert missing spaces in ordinary prose where unambiguous.
- Protect decimals, abbreviations, URLs, email addresses, apostrophes, and existing ellipses from blanket punctuation substitutions.
- Capitalize the first alphabetic character of a paragraph and after an unambiguous sentence boundary. Preserve the remaining capitalization, including acronyms.
- Add terminal punctuation only to substantive text without an existing ending. Handle trailing quotes/brackets using the existing `ends_sentence` helper as a starting point.
- A line break alone is not a sentence boundary: `hello new line world` should become `Hello\nworld.` when commands are enabled. A paragraph break retains the existing per-paragraph sentence formatting.

Acceptance examples: `hello ,world` → `Hello, world.`; existing `Really?` remains unchanged; `3.14` and `https://example.com` retain their internal punctuation.

## 3. Ship conservative filler removal

Use a small static rule list and whole-token, case-insensitive matching. Do not use unrestricted substring replacements.

- Remove standalone `um` and `uh`, including adjacent filler punctuation.
- Remove `like` only when explicitly surrounded by commas, as requested.
- Match `you know`, `basically`, and `sort of` only in clearly delimited parenthetical/discourse positions in the first release. Preserve ambiguous uses; deterministic text rules cannot reliably infer every filler from meaning.
- Avoid removing quoted literal mentions. Consume only punctuation belonging to a removed filler, then normalize the remaining separators.

Acceptance examples: `um, hello` → `Hello.`; `I, like, agree` → `I agree.`; preserve `I like it`, `Do you know the answer?`, `a sort of bird`, and words containing `um` or `uh` as substrings. Filler-only input produces no delivery.

## 4. Ship spoken commands

When the explicit toggle is enabled, map whole-token phrases:

- `new paragraph` → `\n\n`
- `new line` → `\n`
- `comma` → `,`
- `period` → `.`

Preserve structural tokens through all later stages, including leading/trailing command-created line breaks. Handle punctuation Whisper inserts next to a command without creating doubled marks. Test commands split across transcription chunks; expanding after joining is essential.

Document that enabled command mode reserves these phrases. Add a deterministic `literal <command>` escape, with longest-match parsing before command expansion: `literal period` emits the word `period`. Preserve quoted command mentions. Do not claim to distinguish arbitrary ordinary uses such as “the Jurassic period” automatically.

Acceptance example: `hello comma world period new paragraph next thought` → `Hello, world.\n\nNext thought.`

## 5. Add a bounded Whisper prompt bias

Treat this as a separately validated recognition experiment; deterministic cleanup remains responsible for the output guarantees.

- Create a shared prompt builder that combines a short clean-transcript style example with recent raw transcript context. Enable the style bias only for English filler cleanup.
- Preserve continuity context and reserve a bounded budget for the style example rather than prepending text that the worker will silently truncate away. Consolidate prompt budgeting in one place and verify the actual tokenizer budget before choosing the final limit.
- Provide a bias on the first chunk as well as subsequent chunks. Do not clean or rewrite the stored raw transcript to construct context.
- Compare recognition with and without the hint on recorded fixtures: fillers, proper nouns, silence, literal filler mentions, spoken commands, and long recordings. Check for hint leakage and lost words.
- Ship the hint only if these comparisons show improvement without meaningful content loss. Do not present a prompt as a guaranteed instruction to the recognizer.

## 6. Add optional number/date normalization

Implement a bounded English grammar, independent of machine locale or the current date. Start with explicit times and calendar expressions; broaden only with additional fixtures.

- Times: `three pm` → `3pm`; `three thirty pm` → `3:30pm`. Validate hour/minute ranges and accept existing digit forms without repeated rewrites.
- Numbers: initially support standalone cardinal phrases from zero through ninety-nine in clear numeric contexts, such as `twenty three items` → `23 items`. Preserve ambiguous `one`, `a`, identifiers, telephone strings, and unsupported larger constructions as complete spans.
- Dates: `September twenty second` → `September 22`; preserve an explicit year, but never invent one. Validate calendar dates, including leap years when a year is present.
- Leave relative dates (`next Friday`) and ambiguous numeric dates (`03/04`) unchanged. Defer currencies, fractions, ordinals outside dates, and broader locale handling.

Parse the full candidate expression before committing a rewrite so unsupported phrases cannot become partially normalized output.

## 7. Verification and delivery

Add table-driven core tests for each feature and their interactions. Include Unicode text, quoted words, contractions, punctuation cleanup, leading/trailing line commands, existing paragraph breaks, filler-only input, malformed dates, and the ordinary-language counterexamples above.

Add configuration migration tests, session tests for empty-result delivery handling, and streaming/non-streaming equivalence tests using identical recognized text split at different token boundaries. Verify ordinary prose cleanup is idempotent before user replacements. Literal command escapes and code-case commands are interpreted once; their plain-text output can be changed by a second cleanup pass.

Benchmark release builds on short phrases and transcripts near the 120-second recording limit. Record latency and allocations; aim for microseconds on ordinary dictation and establish a measured sub-millisecond budget on representative hardware. Use fixed passes over tokens and avoid per-call regex compilation or unbounded repeated substitution.

Deliver in reviewable increments:

1. Cleanup module, compatible config, settings controls, and punctuation/line preservation.
2. Conservative filler rules and empty-output handling.
3. Spoken commands, literal escape, and cross-chunk coverage.
4. Prompt-bias experiment and validated integration.
5. Opt-in number/date normalization.

For each increment, run focused tests plus formatting and relevant compilation checks. Before release, run the workspace tests/checks supported by the build environment and manually verify paste/copy behavior, settings persistence, multiline output, and both recording modes. Update `docs/user-guide.md` with defaults, command examples, literal escaping, and normalization limits.

## Implementation status

Implemented the deterministic pipeline, compatible settings, recording-start configuration snapshots, empty-output delivery guard, English filler rules, command escapes, and bounded number/date grammar. See `docs/user-guide.md` for supported expressions and defaults.

The prompt experiment is implemented behind an off-by-default setting. Prompt construction uses the installed Whisper tokenizer, retaining the style example and newest continuity tokens within the model context budget (including the reserved context marker). Enabling it by default remains contingent on recorded-speech evaluation; no such corpus was available for this change.

Automated coverage includes configuration migration, worker-request compatibility, punctuation and protected spans, ambiguous/invalid number expressions, command-only and filler-only output, raw transcript retention, every split point in a representative chunked transcript, and prompt budgeting. Literal escapes, code-case commands, and user replacements are intentionally applied once; their output cannot be generally idempotent if reinterpreted as fresh dictation. Existing line-break runs are preserved rather than capped.

Validation: workspace tests and strict Clippy checks passed. A release-mode benchmark on this machine measured approximately 16 microseconds for 120 bytes and 0.67 milliseconds for 9.6 KB, with all English rules enabled. These are local mean timings, not cross-hardware guarantees; allocations were not profiled. Live microphone recognition, desktop paste behavior, and the experimental prompt's recognition quality still need interactive validation.
