"""Prepare the four files reviewed in a bedrock-agentcore release PR."""

import argparse
from pathlib import Path
import re
import subprocess
import tomllib


VERSION = re.compile(r"(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-(alpha|beta|rc)\.([1-9]\d*))?")
CHANNELS = ("alpha", "beta", "rc")
HEADING = re.compile(rf"^## v({VERSION.pattern})$", re.M)
COMPARE = "https://github.com/aws/bedrock-agentcore-sdk-rust/compare"


def current_version(ref=None):
    manifest = Path("Cargo.toml").read_text() if ref is None else subprocess.check_output(
        ["git", "show", f"{ref}:Cargo.toml"], text=True
    )
    return tomllib.loads(manifest)["package"]["version"]


def next_version(current, bump, channel):
    match = VERSION.fullmatch(current)
    if not match:
        raise ValueError(f"unsupported SDK version {current!r}")
    major, minor, patch = map(int, match.group(1, 2, 3))
    old_channel, number = match.group(4, 5)
    if bump == "promote":
        if not old_channel or channel != "stable":
            raise ValueError("promote requires a prerelease version and the stable channel")
        return f"{major}.{minor}.{patch}"
    if old_channel and bump != "prerelease":
        raise ValueError("use prerelease to continue this series or promote to make it stable")
    if bump == "prerelease":
        channel = (old_channel or "beta") if channel == "stable" else channel
        if old_channel and CHANNELS.index(channel) < CHANNELS.index(old_channel):
            raise ValueError("the new channel must follow the current channel")
        if old_channel is None:
            patch += 1
    elif bump == "major":
        major, minor, patch = major + 1, 0, 0
    elif bump == "minor":
        minor, patch = minor + 1, 0
    elif bump == "patch":
        patch += 1
    else:
        raise ValueError(f"unknown bump {bump!r}")
    version = f"{major}.{minor}.{patch}"
    if channel == "stable":
        return version
    counter = int(number) + 1 if bump == "prerelease" and old_channel == channel else 1
    return f"{version}-{channel}.{counter}"


def prepare(version, notes, base):
    old = current_version()
    if not VERSION.fullmatch(version) or not notes.strip():
        raise ValueError("a valid release version and nonempty notes are required")
    if HEADING.search(notes):
        raise ValueError("release notes contain a reserved changelog heading")
    if not re.fullmatch(r"[0-9a-f]{40}", base):
        raise ValueError("release notes need the full commit SHA used for preparation")
    # Cargo writes both lock entries in this form. Limit the edit to the local
    # SDK package so a version bump cannot re-resolve any other dependency.
    edits = {}
    for filename in ("Cargo.toml", "Cargo.lock", "integration/Cargo.lock"):
        path = Path(filename)
        header = "[package]" if filename == "Cargo.toml" else "[[package]]"
        entry = f'{header}\nname = "bedrock-agentcore"\nversion = "{old}"\n'
        text = path.read_text()
        if text.count(entry) != 1:
            raise ValueError(f"expected one bedrock-agentcore {old} entry in {path}")
        edits[path] = text.replace(entry, entry.replace(f'"{old}"', f'"{version}"'))
    changelog = Path("CHANGELOG.md")
    heading, body = changelog.read_text().split("\n", 1)
    if any(match[1] == version for match in HEADING.finditer(body)):
        raise ValueError(f"changelog already contains v{version}")
    link = f"[Changes merged after preparation]({COMPARE}/{base}...v{version})"
    section = f"## v{version}\n\n{notes.strip()}\n\n{link}"
    edits[changelog] = f"{heading}\n\n{section}\n\n{body.lstrip()}".rstrip() + "\n"
    for path, text in edits.items():
        path.write_text(text)


def release_notes(version, text):
    headings = list(HEADING.finditer(text))
    if sum(heading[1] == version for heading in headings) > 1:
        raise ValueError(f"duplicate changelog heading for v{version}")
    for index, heading in enumerate(headings):
        if heading[1] == version:
            end = headings[index + 1].start() if index + 1 < len(headings) else len(text)
            return text[heading.end():end].strip()
    return ""


def reviewed_notes(branch, before=None):
    version = current_version()
    if branch != f"release/v{version}":
        raise ValueError(f"release branch must be release/v{version}")
    text = Path("CHANGELOG.md").read_text()
    section = release_notes(version, text)
    notes, _, link = section.rpartition("\n")
    link_pattern = rf"\[Changes merged after preparation\]\({re.escape(COMPARE)}/([0-9a-f]{{40}})\.\.\.v{re.escape(version)}\)"
    match = re.fullmatch(link_pattern, link)
    if not match or not notes.strip():
        raise ValueError(f"expected ## v{version}, its preparation commit and nonempty release notes")
    base = match[1]
    subprocess.run(["git", "merge-base", "--is-ancestor", base, before or "HEAD"], check=True)
    if version == current_version(before or base):
        raise ValueError("the release must change the SDK version on main")
    old_text = subprocess.check_output(["git", "show", f"{base}:CHANGELOG.md"], text=True)
    old_versions = [h[1] for h in HEADING.finditer(old_text)]
    if [h[1] for h in HEADING.finditer(text)] != [version, *old_versions]:
        raise ValueError("the release must add exactly one version heading at the top of the changelog")
    if before:
        changes = subprocess.check_output(
            ["git", "log", "--first-parent", "--reverse", "--format=* %s (%h)", f"{base}..{before}"], text=True
        ).strip()
        if changes:
            return f"{notes.strip()}\n\n### Merged during release review\n\n{changes}"
    return notes.strip()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("current").add_argument("ref", nargs="?")
    bump = commands.add_parser("version")
    bump.add_argument("bump", choices=("patch", "minor", "major", "prerelease", "promote"))
    bump.add_argument("channel", choices=("stable", *CHANNELS))
    edit = commands.add_parser("prepare")
    edit.add_argument("version")
    edit.add_argument("notes", type=Path)
    edit.add_argument("base")
    notes = commands.add_parser("notes")
    notes.add_argument("branch")
    notes.add_argument("--before", help="main SHA immediately before the release push")
    args = parser.parse_args()
    if args.command == "current":
        print(current_version(args.ref))
    elif args.command == "version":
        print(next_version(current_version(), args.bump, args.channel))
    elif args.command == "prepare":
        prepare(args.version, args.notes.read_text(), args.base)
    else:
        print(reviewed_notes(args.branch, args.before))


if __name__ == "__main__":
    main()
