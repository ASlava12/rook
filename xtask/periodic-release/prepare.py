"""Select a stable release from main and prepare a patch version if needed."""

import argparse
from datetime import datetime, timedelta, timezone
import json
import os
from pathlib import Path
import re
import subprocess
import tomllib


RELEASE_BOT = "41898282+github-actions[bot]@users.noreply.github.com"


def run(*args):
    return subprocess.check_output(args, text=True, encoding="utf-8").strip()


def version(value):
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", value):
        raise ValueError(f"Expected a stable version, received {value!r}")
    return tuple(map(int, value.split(".")))


def bump(old, new, notes):
    manifest = Path("Cargo.toml")
    text = manifest.read_text(encoding="utf-8")
    text = re.sub(rf'(?m)^version = "{re.escape(old)}"$', f'version = "{new}"', text, count=1)
    text = re.sub(
        rf'(?m)^(\w[\w-]*\s*=\s*\{{\s*path = "crates/[^"\n]+"\s*,\s*version = )"{re.escape(old)}"',
        rf'\g<1>"{new}"',
        text,
    )
    if tomllib.loads(text)["workspace"]["package"]["version"] != new:
        raise ValueError("The workspace version did not change")
    manifest.write_text(text, encoding="utf-8")
    subprocess.run(["cargo", "update", "--workspace"], check=True)

    for path, intro in (
        ("README.md", f"[Rook {new}]({notes.as_posix()}): periodic patch release"),
        ("README.ru.md", f"[Изменения {new}]({notes.as_posix()}): очередной выпуск исправлений"),
    ):
        readme = Path(path)
        content = readme.read_text(encoding="utf-8")
        content, count = re.subn(r"\A(# Rook\n\n).*?\n\n", rf"\g<1>{intro}\n\n", content, count=1, flags=re.S)
        if count != 1:
            raise ValueError(f"Missing release introduction in {path}")
        readme.write_text(content, encoding="utf-8")


def generated_notes_commit(author, subject, version_number):
    return author == RELEASE_BOT and subject in {
        f"release: prepare {version_number}",
        f"release: refresh {version_number}",
    }


def prepare_candidate(current, candidate, previous_tag):
    notes = Path(f"docs/releases/{candidate}.md")
    initial = current != candidate
    if initial:
        bump(current, candidate, notes)
    else:
        # A manual edit takes ownership of the notes, including on a later retry.
        owner = run("git", "log", "-1", "--first-parent", "--format=%ae%x00%s", "HEAD", "--", str(notes))
        author, _, subject = owner.partition("\0")
        if not generated_notes_commit(author, subject, candidate):
            return

    entries = run("git", "log", "--no-merges", "--format=%ae%x00%s", f"{previous_tag}..HEAD")
    commits = (entry.split("\0", 1) for entry in entries.splitlines())
    changes = "\n".join(
        f"- {subject}" for author, subject in commits if not generated_notes_commit(author, subject, candidate)
    )
    content = f"# Rook {candidate}\n\n## Changes since {previous_tag}\n\n{changes}\n"
    if not initial and notes.read_text(encoding="utf-8") == content:
        return

    notes.write_text(content, encoding="utf-8")
    files = ["Cargo.toml", "Cargo.lock", "README.md", "README.ru.md"] if initial else []
    run("git", "add", "--", *files, str(notes))
    action = "prepare" if initial else "refresh"
    run("git", "commit", "-m", f"release: {action} {candidate}")
    subprocess.run(["git", "push", "origin", "HEAD:refs/heads/main"], check=True)


def check_draft(tag):
    result = subprocess.run(
        ["gh", "release", "view", tag, "--json", "isDraft", "--jq", ".isDraft"],
        text=True, encoding="utf-8", capture_output=True,
    )
    if result.returncode:
        if "release not found" in result.stderr.lower():
            return False
        raise RuntimeError(result.stderr.strip())
    if result.stdout.strip() != "true":
        raise RuntimeError(f"{tag} is already public")
    return True


def fallback_due(source, head, published_at):
    if source != head:
        print("The successful CI revision is no longer the head of main")
        return False
    published = datetime.fromisoformat(published_at)
    if datetime.now(timezone.utc) < published + timedelta(hours=3):
        print("Less than three hours have passed since the previous release")
        return False
    return True


def dispatch_fallback(source):
    runs = json.loads(
        run("gh", "run", "list", "--workflow", "periodic-release.yml", "--limit", "50", "--json", "status")
    )
    if any(entry["status"] != "completed" for entry in runs):
        print("A periodic release is already running or queued")
        return
    url = run("gh", "workflow", "run", "periodic-release.yml", "--ref", "main",
              "-f", "dry_run=false", "-f", f"ci_source={source}")
    print(url)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--dry-run", action="store_true")
    mode.add_argument("--dispatch-if-due", action="store_true")
    parser.add_argument("--ci-source", default="")
    args = parser.parse_args()
    if args.dispatch_if_due and not args.ci_source:
        parser.error("--dispatch-if-due requires --ci-source")

    recent_release = json.loads(run("gh", "release", "view", "--json", "tagName,publishedAt"))
    latest = recent_release["tagName"]
    sha = run("git", "rev-parse", "HEAD")
    if args.ci_source and not fallback_due(args.ci_source, sha, recent_release["publishedAt"]):
        return
    if args.dispatch_if_due:
        dispatch_fallback(sha)
        return

    published = version(latest.removeprefix("v"))
    run("git", "merge-base", "--is-ancestor", f"{latest}^{{commit}}", "HEAD")
    if sha == run("git", "rev-parse", f"{latest}^{{commit}}"):
        print(f"main already has {latest}")
        return

    current = tomllib.loads(Path("Cargo.toml").read_text(encoding="utf-8"))["workspace"]["package"]["version"]
    if version(current) < published:
        raise ValueError(f"Workspace version {current} precedes published {latest}")
    needs_bump = version(current) == published
    major, minor, patch = published
    candidate = f"{major}.{minor}.{patch+1}" if needs_bump else current
    tag = f"v{candidate}"
    existing_tag = run("git", "tag", "--list", tag)
    has_draft = False
    if existing_tag:
        subject = run("git", "for-each-ref", "--format=%(contents:subject)", f"refs/tags/{tag}")
        if subject != f"Rook scheduled release {tag}":
            print(f"The existing tag {tag} belongs to the manual release process")
            return
        sha = run("git", "rev-parse", f"{tag}^{{commit}}")
        run("git", "merge-base", "--is-ancestor", sha, "HEAD")
        has_draft = check_draft(tag)
    elif not args.dry_run:
        prepare_candidate(current, candidate, latest)
        sha = run("git", "rev-parse", "HEAD")

    print(f"Candidate {tag} at {sha}; existing draft: {has_draft}")
    if not args.dry_run:
        with Path(os.environ["GITHUB_OUTPUT"]).open("a", encoding="utf-8") as outputs:
            print(f"tag={tag}\nsource={sha}\nhas_draft={str(has_draft).lower()}", file=outputs)


if __name__ == "__main__":
    main()
