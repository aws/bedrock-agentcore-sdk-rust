"""Prepare the four files reviewed in a bedrock-agentcore release PR."""

import argparse
from pathlib import Path
import re
import tomllib


VERSION = re.compile(r"(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-(alpha|beta|rc)\.([1-9]\d*))?")
CHANNELS = ("alpha", "beta", "rc")


def current_version():
    return tomllib.loads(Path("Cargo.toml").read_text())["package"]["version"]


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


def prepare(version, notes):
    old = current_version()
    if not VERSION.fullmatch(version) or not notes.strip():
        raise ValueError("a valid release version and nonempty notes are required")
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
    if release_notes(version, body):
        raise ValueError(f"changelog already contains v{version}")
    edits[changelog] = f"{heading}\n\n## v{version}\n\n{notes.strip()}\n\n{body.lstrip()}".rstrip() + "\n"
    for path, text in edits.items():
        path.write_text(text)


def release_notes(version, text):
    headings = list(re.finditer(rf"^## v({VERSION.pattern})$", text, re.M))
    for index, heading in enumerate(headings):
        if heading[1] == version:
            end = headings[index + 1].start() if index + 1 < len(headings) else len(text)
            return text[heading.end():end].strip()
    return ""


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("current")
    bump = commands.add_parser("version")
    bump.add_argument("bump", choices=("patch", "minor", "major", "prerelease", "promote"))
    bump.add_argument("channel", choices=("stable", *CHANNELS))
    edit = commands.add_parser("prepare")
    edit.add_argument("version")
    edit.add_argument("notes", type=Path)
    commands.add_parser("notes")
    args = parser.parse_args()
    if args.command == "current":
        print(current_version())
    elif args.command == "version":
        print(next_version(current_version(), args.bump, args.channel))
    elif args.command == "prepare":
        prepare(args.version, args.notes.read_text())
    else:
        notes = release_notes(current_version(), Path("CHANGELOG.md").read_text())
        if not notes:
            raise ValueError("missing release notes for the version in Cargo.toml")
        print(notes)


if __name__ == "__main__":
    main()
