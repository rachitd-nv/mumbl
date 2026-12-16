"""Plan one Mumbl release PR, or draft a verified, user-selected release."""

import json
import os
import re
import subprocess
import sys
from pathlib import Path


def run(*args):
    return subprocess.check_output(args, text=True).strip()


def api(path):
    return json.loads(run("gh", "api", f"repos/{os.environ['GITHUB_REPOSITORY']}/{path}"))


def version(manifest):
    match = re.search(r'(?m)^\[workspace\.package\]\nversion = "(\d+\.\d+\.\d+)"$', manifest)
    if not match:
        raise ValueError("Expected a three-part workspace version in Cargo.toml")
    return match[1]


def classify(title, branch="", labels=()):
    if "enhancement" in labels:
        return "Features"
    for kind, group in [("feat(?:ure)?", "Features"), ("fix", "Fixes")]:
        if re.match(rf"{kind}/", branch) or re.match(rf"{kind}(\([^)]*\))?!?:", title):
            return group
    return "Fixes" if "bug" in labels else "Other"


def changes(tag):
    groups = {"Features": [], "Fixes": [], "Other": []}
    seen = set()
    for sha in run("git", "rev-list", "--first-parent", f"{tag}..HEAD").splitlines():
        # GitHub associates rebased commits with the same PR. Include it once.
        pulls = api(f"commits/{sha}/pulls")
        pr = next((p for p in pulls if p["merged_at"] and p["base"]["ref"] == "main"), None)
        if pr:
            if pr["number"] in seen:
                continue
            seen.add(pr["number"])
            title = " ".join(pr["title"].splitlines())
            group = classify(title, pr["head"]["ref"], {label["name"] for label in pr["labels"]})
            groups[group].append(f"- {title} (#{pr['number']})")
        else:
            title = run("git", "show", "-s", "--format=%s", sha)
            groups[classify(title)].append(f"- {title} ({sha[:7]})")
    return groups


def check_bump(current, new, *revisions):
    # Restrict both the proposal and the eventual tagged commit to version edits.
    diff = run("git", "diff", "-U0", *revisions, "--", "Cargo.toml", "Cargo.lock")
    changes = [
        line
        for line in diff.splitlines()
        if line.startswith(("+", "-")) and not line.startswith(("+++", "---"))
    ]
    old_line, new_line = f'-version = "{current}"', f'+version = "{new}"'
    if (
        current == new
        or set(changes) != {old_line, new_line}
        or changes.count(old_line) != changes.count(new_line)
        or changes.count(new_line) < 2
    ):
        raise ValueError("Expected only workspace version changes in Cargo.toml and Cargo.lock")


def prepare(bump):
    manifest = Path("Cargo.toml")
    source = manifest.read_text()
    current = version(source)
    tag = f"v{current}"
    if not run("git", "tag", "--list", tag):
        print(f"Waiting for {tag}. Run Release with the merged release PR number to draft it.")
        return
    run("git", "merge-base", "--is-ancestor", f"refs/tags/{tag}", "HEAD")
    groups = changes(f"refs/tags/{tag}")
    if not any(groups.values()):
        print(f"No changes since {tag}.")
        return

    major, minor, patch = map(int, current.split("."))
    if bump == "auto":
        bump = "minor" if groups["Features"] else "patch"
    if bump not in ("minor", "patch"):
        raise ValueError("Choose auto, minor or patch")
    new = f"{major}.{minor + 1}.0" if bump == "minor" else f"{major}.{minor}.{patch + 1}"
    before = f'version = "{current}"'
    after = f'version = "{new}"'
    if run("git", "tag", "--list", f"v{new}"):
        raise ValueError(f"v{new} already exists, check the release history")
    section = "[workspace.package]\n"
    manifest.write_text(source.replace(section + before, section + after, 1))
    run("cargo", "update", "--workspace")
    check_bump(current, new)

    notes = "\n\n".join(
        f"## {name}\n\n" + "\n".join(items) for name, items in groups.items() if items
    )
    Path(os.environ["RUNNER_TEMP"], "release-notes.md").write_text(notes + "\n")
    with open(os.environ["GITHUB_OUTPUT"], "a") as output:
        print(f"version={new}", file=output)
    print(f"Proposing v{new} from {tag}.")


def create_draft(repo, tag, notes):
    subprocess.run(
        [
            "gh",
            "release",
            "create",
            tag,
            "--repo",
            repo,
            "--verify-tag",
            "--draft",
            "--title",
            f"mumbl {tag}",
            "--notes-file",
            "-",
        ],
        input=notes,
        text=True,
        check=True,
    )


def draft(number):
    if not re.fullmatch(r"[1-9][0-9]*", number):
        raise ValueError("Enter the merged release PR number")
    pr = api(f"pulls/{number}")
    repo = os.environ["GITHUB_REPOSITORY"]
    if not (
        pr["merged"] and pr["base"]["ref"] == "main" and pr["head"]["repo"]["full_name"] == repo
    ):
        raise ValueError("Expected a release PR from this repository merged into main")
    sha = pr["merge_commit_sha"]
    run("git", "merge-base", "--is-ancestor", sha, "HEAD")
    new = version(run("git", "show", f"{sha}:Cargo.toml"))
    tag = "v" + new
    paths = run("git", "diff", "--name-only", f"{sha}^", sha).splitlines()
    if (
        pr["head"]["ref"] not in ("release/next", f"release/{tag}")
        or pr["title"] != f"Release {tag}"
        or not pr["body"]
        or set(paths) != {"Cargo.toml", "Cargo.lock"}
    ):
        raise ValueError("Expected a version-only release PR with release notes")
    check_bump(version(run("git", "show", f"{sha}^:Cargo.toml")), new, f"{sha}^", sha)

    runs = api(f"actions/workflows/ci.yml/runs?branch=main&event=push&head_sha={sha}&per_page=1")
    latest = runs["workflow_runs"]
    if not latest or latest[0]["head_sha"] != sha or latest[0]["conclusion"] != "success":
        raise ValueError(f"Wait for successful main CI on {sha} before tagging")

    ref = f"refs/tags/{tag}"
    if run("git", "tag", "--list", tag):
        if run("git", "rev-parse", f"{ref}^{{commit}}") != sha:
            raise ValueError(f"{tag} already points to another commit")
        if any(item["tag_name"] == tag for item in api("releases?per_page=100")):
            print(f"A release already exists for {tag}.")
            return
    else:
        run(
            "git",
            "-c",
            "user.name=github-actions[bot]",
            "-c",
            "user.email=41898282+github-actions[bot]@users.noreply.github.com",
            "tag",
            "-a",
            tag,
            sha,
            "-m",
            f"mumbl {tag}",
        )
        run("git", "push", "origin", ref)
    create_draft(repo, tag, pr["body"])


if __name__ == "__main__":
    {"prepare": prepare, "draft": draft}[sys.argv[1]](sys.argv[2])
