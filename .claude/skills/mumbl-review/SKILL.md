---
name: mumbl-review
description: Multi-reviewer gate for mumbl changes — runs Claude, Codex and CodeRabbit as independent fresh-context reviewers, verifies every finding, and judges whether the change is worth merging at all. Used by the daily auto-improvement run before it opens a PR, and on demand. TRIGGER when asked to "review this change/branch/PR", "mumbl review", "review with codex and coderabbit", or before opening an `auto/` PR.
---

# mumbl review

Goal: a change only reaches a PR if (1) it is correct, (2) it is worth having, and
(3) three independent reviewers could not find a real problem with it. Reviewers
never see the author's reasoning, only the code and the stated purpose.

Report-only by default: do not edit, commit or push. The caller (user or the daily
run) decides what to do with the verdict.

## 0. Scope

```bash
git fetch -q origin main
BASE=$(git merge-base origin/main HEAD)
git diff --stat $BASE...HEAD
```

- Target: `$BASE...HEAD` by default; a PR number → `gh pr diff <n>`; "uncommitted" →
  `git diff HEAD` plus untracked files (read those in full).
- Write a one-paragraph **brief**: the diff range, the change's stated purpose
  (commit message / PR body / research note), and the files touched. Every
  reviewer gets the same brief plus the checklist below — nothing else.

## 1. Mechanical checks (run, don't guess)

```bash
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
git diff --check $BASE...HEAD
```

Never run a formatter without `--check`. Any failure is a blocking finding.

## 2. Three reviewers in parallel (one message)

| Reviewer | How | Focus |
|---|---|---|
| **Claude** | `Agent` tool, `general-purpose`, fresh context | Correctness + failure scenarios + checklist below. Must read connected code (callers, consumers), not only the diff. |
| **Codex** | T3 `delegate_task` to the Codex provider (call `orchestrator_capabilities` first). If T3 tools are unavailable, `codex exec -s read-only -C <worktree> "<brief>"` in the background. | Same brief, independent read: correctness, reuse of existing helpers (`git grep` on `origin/main`), and whether a simpler change would do. |
| **CodeRabbit** | Bash, `run_in_background: true`: `coderabbit review --agent --committed --base main -c .claude/skills/mumbl-review/SKILL.md` (uncommitted target: `--uncommitted --include-untracked`; re-review after fixes: add `--fresh`) | Diff-local bugs and smells. Treats severities critical/major → candidate P1/P2, minor/trivial → Suggestion or drop. |

Each reviewer returns findings as: severity, `file:line`, condition → effect,
evidence. If one reviewer fails (auth, quota, outage), note it and continue with
the other two — never block on a single tool. If `coderabbit doctor` reports an
auth failure, tell the user to run `coderabbit auth login`; don't log in yourself.

### Checklist (give to every reviewer)

- **Config compatibility:** new/renamed fields in `mumbl-core` config keep
  `#[serde(default)]`; old config files still load; nothing a user set is silently reset.
- **Worker protocol:** `WorkerRequest`/responses in `mumbl-asr` stay compatible
  with older workers (`workers/whisper`); new fields default safely.
- **Dictation delivery:** no lost or duplicated text; clipboard restored after
  paste; filler-only / empty recordings insert nothing.
- **Linux desktops:** behavior on both X11 and Wayland; missing tools degrade to a
  clear message (see `mumbl-platform` `CapabilityReport`), not a panic.
- **Concurrency:** session phase transitions in `SessionMachine`; cancellation
  invalidates late results; no lock held across blocking I/O or UI frames.
- **Privacy / locality:** no new network calls beyond local Ollama at
  127.0.0.1; no audio or transcripts written to new places or logs.
- **Text cleanup:** `clean_text_with_options` changes keep existing tests'
  intent; spoken commands and literal escapes still work.
- **Tests:** a bug fix includes a test that fails without the fix; new logic
  has a test; `#[ignore]`d live tests are documented.
- **Docs:** user-visible behavior change updates `docs/user-guide.md`.
- **Version:** the change does not edit `[workspace.package] version` in
  `Cargo.toml`; only release PRs do (see the `mumbl-release` skill).

## 3. Verify every finding

For each candidate from any reviewer:
- Re-read the cited code on HEAD; trace the call path.
- Prefer proof: a failing test or a small repro in the scratchpad (never in the repo).
- Drop what you can't back with evidence; mark plausible-but-unproven as such.
- Deduplicate across reviewers; note which reviewers found each one (agreement
  across models raises confidence).

## 4. Value check (is this worth merging?)

Independent of bugs, answer in 2–3 lines each:
- **Real problem?** Points to a documented gap (`docs/build-plan.md`,
  `docs/linux-dictation-audit.md`, `docs/test-coverage.md`, a `shortcut:`
  comment, an issue) or a reproduced bug — not "seemed nice".
- **Proportionate?** Diff size fits the benefit; no speculative abstractions or options.
- **Not a repeat?** Not a duplicate of an open or previously closed `auto/` PR
  (`gh pr list --search "head:auto/" --state all --limit 20`).

## 5. Verdict

Most severe first:

```
**[P1|P2|Suggestion] <imperative title>** — path/file.rs:LINE  (found by: Claude, Codex)
Condition: <when>
Effect: <what goes wrong for the user>
Evidence: <test/repro/trace>
Fix: <smallest change>
```

P1 = data loss, lost/wrong dictated text, crash, privacy leak. P2 = wrong
behavior in a real edge case, compatibility break, regression. Suggestion =
simplification, reuse, docs.

List dropped reviewer findings one line each with the reason.

End with exactly one verdict line:
- `VERDICT: SHIP` — mechanical checks pass, no P1/P2, value check passes.
- `VERDICT: FIX` — fixable P1/P2 findings (list them).
- `VERDICT: DROP` — value check fails or the change is unsound; say why.

Also report which reviewers ran and how many of each one's findings survived.

## Use by the daily auto-improvement run

Run this skill on the branch before opening a PR. On `FIX`, fix the findings,
re-run (CodeRabbit with `--fresh`), at most two rounds. Open the draft PR only on
`SHIP`, and paste the verdict section into the PR body. On `DROP`, open no PR and
report the ideas list instead.
