"""Guard the release transaction across DFL gates and interrupted retries."""

import hashlib
import os
import re
import sys
from pathlib import Path

import release_prepare as files

REPO = "ivalkou/dfl"
DEV = "refs/heads/dev"
MASTER = "refs/heads/master"
PATHS = ["CHANGELOG.md", *files._FIELDS]


def require(condition, message):
    if not condition:
        raise ValueError(message)


def git(*args):
    return files._run("git", *args).strip()


def gh(*args):
    return files._run("gh", *args, "--repo", REPO).strip()


def remote(tag):
    urls = {f"git@github.com:{REPO}.git", f"https://github.com/{REPO}.git",
            f"https://github.com/{REPO}"}
    for options in [(), ("--push",)]:
        require(git("remote", "get-url", *options, "--all", "origin") in urls,
                f"Expected a single GitHub origin for {REPO}")
    lines = git("ls-remote", "--refs", "origin", DEV, MASTER, tag).splitlines()
    return {ref: oid for oid, ref in (line.split() for line in lines)}


def local_tag(tag):
    return git("tag", "--list", tag.removeprefix("refs/tags/"))


def checkout():
    require(not git("rev-parse", "--show-prefix") and git("symbolic-ref", "HEAD") == DEV,
            "Run from the repository root on dev")
    for marker in ("MERGE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD", "rebase-merge", "rebase-apply"):
        require(not Path(git("rev-parse", "--git-path", marker)).exists(), "Finish Git operations first")
    require(not git("diff", "--cached", "--name-only"), "Unexpected staged changes")
    require(not git("ls-files", "--others", "--exclude-standard"), "Unexpected untracked files")
    return git("rev-parse", "HEAD")


def preflight(version, tag, head):
    require(not git("status", "--porcelain"), "Expected a clean checkout")
    current = re.search(r'^version = "([0-9.]+)"$', files._read("Cargo.toml"), re.M)[1]
    major, minor, patch = map(int, current.split("."))
    require(version in {f"{major}.{minor}.{patch+1}", f"{major}.{minor+1}.0", f"{major+1}.0.0"},
            f"Expected a single version bump from {current}")
    refs = remote(tag)
    require(tag not in refs and not local_tag(tag), f"Tag {tag} already exists")
    require(git("rev-parse", MASTER) == refs[MASTER], "Synchronize local master first")
    for ref in (MASTER, DEV):
        git("merge-base", "--is-ancestor", refs[ref], head)
    require(files._run("gh", "repo", "view", REPO, "--json", "viewerPermission", "--jq", ".viewerPermission").strip()
            in {"ADMIN", "MAINTAIN", "WRITE"}, "GitHub write permission required")
    return f"{head} {refs[DEV]} {refs[MASTER]}"


def review(version, base):
    require(set(git("diff", "--name-only", base).splitlines()) == set(PATHS),
            "Expected exactly the five release files")
    diff = git("diff", "--no-ext-diff", "--no-textconv", "--binary", base)
    digest = hashlib.sha256(diff.encode()).hexdigest()
    return f"{git('diff', '--stat', base)}\nRelease diff SHA-256: {digest}"


def publish(version, tag, head, base, dev, master, approved, notes):
    path = Path(notes)
    require(path == Path(os.environ["DFL_ARTIFACTS_DIR"]) / "notes.md" and
            not path.is_symlink() and path.read_text().strip(), "Expected nonempty notes.md")
    title = f"Release DFL {version}"
    refs = remote(tag)
    initial = {DEV: dev, MASTER: master}
    require(git("rev-parse", MASTER) in {master, head}, "Local master changed")
    if git("rev-parse", MASTER) != head:
        require(f"branch {MASTER}" not in git("worktree", "list", "--porcelain").splitlines(),
                "master is checked out elsewhere")
    if head == base:
        require(refs == initial and not local_tag(tag), "Remote branches or tag changed since preflight")
        require(review(version, base) == approved, "Release files changed after verification")
        git("commit", "--only", "-m", title, "--", *PATHS)
        head = checkout()
    # Only resume a commit matching the exact approved diff and parent.
    require(git("show", "-s", "--format=%P%n%s", head) == f"{base}\n{title}" and
            not git("status", "--porcelain") and review(version, base) == approved,
            "HEAD does not match the reviewed release")
    if not local_tag(tag):
        require(refs == initial, "Remote changed before tagging")
        git("tag", "-a", f"v{version}", head, "-m", title)
    require(git("cat-file", "-t", tag) == "tag" and git("rev-parse", f"{tag}^{{}}") == head,
            "Unexpected local tag; never move it")
    oid = git("rev-parse", tag)
    if refs == initial:
        git("push", "--atomic", "--no-follow-tags", "origin",
            f"{head}:{DEV}", f"{head}:{MASTER}", f"{oid}:{tag}")
        refs = remote(tag)
    require(refs == {DEV: head, MASTER: head, tag: oid}, "Unexpected remote release state")
    if git("rev-parse", MASTER) != head:
        git("update-ref", MASTER, head, master)
    name = f"v{version}"
    existing = gh("release", "list", "--limit", "100", "--json", "tagName,isDraft",
                  "--jq", f'.[] | select(.tagName == "{name}") | .isDraft')
    if not existing:
        return gh("release", "create", name, "--verify-tag", "--title", f"DFL {version}",
                  "--notes-file", notes)
    require(existing == "false", "A draft already exists; inspect it on GitHub")
    return gh("release", "view", name, "--json", "url", "--jq", ".url")


def main(step, version, *args):
    require(re.fullmatch(files._VERSION, version), "Invalid release version")
    tag = f"refs/tags/v{version}"
    head = checkout()
    if step == "preflight":
        return preflight(version, tag, head)
    base, dev, master = args[0].split()
    for oid in (base, dev, master):
        require(re.fullmatch("[0-9a-f]{40}", oid), "Invalid release baseline")
    if step == "publish":
        return publish(version, tag, head, base, dev, master, *args[1:])
    require(head == base, "dev changed since preflight")
    if step == "prepare":
        files.prepare(version, base)
        return review(version, base)
    files.validate(version, base)
    require(step == "inspect" and review(version, base) == args[1], "Release changed during checks")
    return args[1]


if __name__ == "__main__":
    try:
        print(main(*sys.argv[1:]), end="")
    except (ValueError, KeyError, OSError) as error:
        sys.exit(f"Release stopped: {error}")
