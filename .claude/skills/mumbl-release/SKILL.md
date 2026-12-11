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

## 1. What changed since the last release

```bash
git fetch -q --tags origin
LAST=$(git describe --tags --abbrev=0 --match 'v[0-9]*' origin/main 2>/dev/null)  # empty = first release
git log ${LAST:+$LAST..}origin/main --merges --format='%s%n%b' | grep -v '^$'
```

Group the merged PRs as **Features** (new user-visible abilities), **Fixes**, and
**Other** (perf, docs, tooling). Read a PR's body when its title is unclear.

## 2. Pick the version (pre-1.0 semver)

- Any feature or user-visible behaviour change → bump **minor**: 0.6.0 → 0.7.0
- Only fixes, perf or docs → bump **patch**: 0.6.0 → 0.6.1
- Nothing merged since the last tag → say so and stop.
- 1.0.0 only when the user asks.

Tell the user the proposed version and the grouped list, and wait for their OK.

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

```bash
git fetch -q origin
MERGE=$(git log origin/main --merges --format=%H --grep='release/vX.Y.Z' -1)
git tag -a vX.Y.Z "$MERGE" -m "mumbl vX.Y.Z"
git push origin vX.Y.Z
gh release create vX.Y.Z -R rachitd-nv/mumbl --title "mumbl vX.Y.Z" --notes-file <changelog.md>
```

Optionally build the `.deb` (`./scripts/package-deb.sh` from a checkout of the tag) and
attach it with `gh release upload vX.Y.Z <file>`.

## 6. Install the release

From a worktree checked out at the tag, run `./scripts/install-user.sh`. Settings then
shows exactly `vX.Y.Z`, with no commit suffix.
