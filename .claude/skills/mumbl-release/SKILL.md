---
name: mumbl-release
description: Cut a mumbl release — pick the next version from what merged since the last tag, bump it in one PR, then tag and publish a GitHub release after the user merges. TRIGGER when asked to "cut a release", "release mumbl", "bump the version", "tag a version", or what version should ship next.
---

# mumbl release

How versions work in mumbl:

- **Every build stamps itself.** `apps/desktop/build.rs` runs `git describe --tags` and
  Settings (sidebar and Copy diagnostics) shows the result:
  - `v0.6.0`: built exactly on the release tag
  - `v0.6.0-3-g6376b65`: 3 commits after v0.6.0, at commit 6376b65 (a PR or test build)
  - `v0.5.3 (6376b65)`: no tag exists yet; Cargo version plus commit
- **Only releases change the version.** Feature and fix PRs never edit
  `[workspace.package] version` in `Cargo.toml`. Parallel PRs would conflict on it, and
  the build stamp already tells builds apart. The `.deb` file name uses this version.
- **Tags are `vMAJOR.MINOR.PATCH`** on the commit on `main` that bumped the version.

Pushing a tag or creating a GitHub release is outward-facing: confirm with the user
before step 5, every time.

## Automated release PRs

Check for an open `release/next` PR first. The [Release workflow](../../../.github/workflows/release.yml)
updates it on pushes to `main` once the current Cargo version has a matching tag.
Review the grouped notes and proposed bump with the user. Avoid opening a second
release PR. Use the manual steps below for the first release or if Actions is unavailable.

- Add the `enhancement` label to a feature PR before merging it. Branches starting
  with `feat/` or `feature/` and titles such as `feat: …` or `feat(ui): …` also
  request a minor bump. Other changes default to a patch. Direct commits use their subjects.
- To override a proposal, run **Actions → Release → Run workflow** on `main` and
  choose `minor` or `patch`. Leave the PR number blank. The next push recalculates
  the proposal, so correct the underlying label when appropriate.
- Check the PR diff and notes. GitHub may ask a writer to approve CI runs for
  bot-created PRs. The user merges the PR when ready.
- Once the merge passes CI and the user confirms tagging, run **Release** on
  `main` with the merged release PR number. This creates a public tag on the
  verified merge and a **draft** using the PR body. It also picks up changes that
  landed while the release was waiting. Share the draft and wait for publication approval.
  Rerunning with the same PR can recover a missing draft without moving the tag.

The workflow uses GitHub's built-in token. In **Settings → Actions → General →
Workflow permissions**, enable **Allow GitHub Actions to create and approve pull
requests**. Default permissions can stay read-only. The workflow never approves or merges.

## 1. What changed since the last release

```bash
git fetch -q --tags origin
LAST=$(git describe --tags --abbrev=0 --match 'v[0-9]*' origin/main 2>/dev/null)  # empty = first release
git log ${LAST:+$LAST..}origin/main --first-parent --format='%h %s'   # merge, squash and rebase alike
```

Map each line to its PR (the `#N` in a merge or squash subject; for a rebased commit,
`gh pr list -R rachitd-nv/mumbl --state merged --search <sha>`). Group the merged PRs as **Features** (new user-visible abilities), **Fixes**, and
**Other** (perf, docs, tooling). Read a PR's body when its title is unclear.

## 2. Pick the version (pre-1.0 semver)

- Any feature or user-visible behaviour change → bump **minor**: 0.6.0 → 0.7.0
- Only fixes, perf or docs → bump **patch**: 0.6.0 → 0.6.1
- Nothing merged since the last tag → say so and stop.
- 1.0.0 only when the user asks.

Tell the user the proposed version and the grouped list, and wait for their OK.
Save the grouped list as Markdown in the scratchpad; it is `$changelog` in step 5.

## 3. Bump in a release PR

Work in a fresh worktree from `origin/main`, on branch `release/vX.Y.Z`:

```bash
sed -i 's/^version = ".*"/version = "X.Y.Z"/' Cargo.toml   # only the [workspace.package] line matches
cargo update -w                                             # refresh Cargo.lock
cargo fmt --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace
```

Commit `Release vX.Y.Z`, push, and open a PR. The body holds the grouped changelog
from step 1. The release PR needs no `mumbl-review`: it only changes the version.

## 4. Wait for the merge

The user merges the release PR. Never merge it yourself.

## 5. Tag and publish (after the user confirms)

Find the release commit from the merged PR itself, not by searching commit messages.
A squash or rebase merge has no "Merge pull request" commit. Stop at the first error,
because `gh release create` would otherwise make the missing tag at the tip of `main`.

```bash
set -euo pipefail
PR=<release PR number>; VERSION=vX.Y.Z; changelog=/path/to/changelog.md
git fetch -q origin
COMMIT=$(gh pr view "$PR" -R rachitd-nv/mumbl --json mergeCommit -q .mergeCommit.oid)
test -n "$COMMIT"
git merge-base --is-ancestor "$COMMIT" origin/main
git show "$COMMIT:Cargo.toml" | grep -q "^version = \"${VERSION#v}\""
# CI must have finished green on exactly this commit; pending or failed checks stop here.
gh api "repos/rachitd-nv/mumbl/commits/$COMMIT/check-runs" \
  --jq '.check_runs | length > 0 and (map(.conclusion == "success" or .conclusion == "skipped") | all)' \
  | grep -qx true
git tag -a "$VERSION" "$COMMIT" -m "mumbl $VERSION"
git push origin "$VERSION"
git ls-remote --exit-code --tags origin "refs/tags/$VERSION"   # stands in for --verify-tag (needs gh ≥ 2.21)
gh release create "$VERSION" -R rachitd-nv/mumbl --draft --title "mumbl $VERSION" --notes-file "$changelog"
```

The release starts as a **draft**. Give the user its URL. After they've read the notes and
say publish, run `gh release edit "$VERSION" -R rachitd-nv/mumbl --draft=false`.

If CI isn't green, don't tag. If something is wrong after tagging but before publishing,
delete the draft and the tag (`gh release delete`, `git push origin :refs/tags/$VERSION`,
`git tag -d "$VERSION"`), fix it in a new PR, and start step 5 again.

Optionally build the `.deb` (`./scripts/package-deb.sh` from a checkout of exactly the tag, because the
package version comes from `Cargo.toml` and would hide a `-3-g…` build) and
attach it with `gh release upload "$VERSION" "$deb" -R rachitd-nv/mumbl`.

## 6. Install the release

From a worktree checked out at the tag, run `./scripts/install-user.sh`. Settings then
shows exactly `vX.Y.Z`, with no commit suffix.
