import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys


ROOT = Path(__file__).resolve().parents[1]
OUTPUT = ROOT / "target" / "coverage"
LAYERS = ("unit", "integration-local", "integration-container", "integration-live")


def run(*args):
    return subprocess.check_output(args, text=True).strip()


def revision():
    return os.environ.get("TESTED_SHA") or run("git", "-C", str(ROOT), "rev-parse", "HEAD")


def sdk_path(filename):
    for prefix in (str(ROOT) + "/", "/src/"):
        if filename.startswith(prefix):
            filename = filename[len(prefix):]
            break
    filename = filename.removeprefix("./")
    path = Path(filename)
    if not filename.startswith("src/") or ".." in path.parts:
        return None
    if path.name == "tests.rs" or "tests" in path.parts:
        return None
    if not (ROOT / path).is_file():
        raise ValueError(f"Coverage source does not exist: {filename}")
    return filename


def normalize(text):
    records = []
    for record in re.split(r"(?m)^end_of_record\r?$", text):
        lines = record.strip().splitlines()
        sources = [line[3:] for line in lines if line.startswith("SF:")]
        if not sources:
            if any(line.startswith("DA:") for line in lines):
                raise ValueError("Coverage lines have no source file")
            continue
        if len(sources) != 1:
            raise ValueError("Coverage record has multiple source files")
        source = sdk_path(sources[0])
        if source is not None:
            lines = [f"SF:{source}" if line.startswith("SF:") else line for line in lines]
            records.append("\n".join(lines) + "\nend_of_record\n")
    result = "".join(records)
    if not line_hits(result):
        raise ValueError("The report contains no SDK line coverage")
    return result


def line_hits(text):
    hits = {}
    source = None
    for line in text.splitlines():
        if line.startswith("SF:"):
            source = line[3:]
        elif line.startswith("DA:"):
            if source is None:
                raise ValueError("Coverage lines have no source file")
            number, count, *_ = line[3:].split(",")
            number, count = int(number), int(count)
            if number < 1 or count < 0:
                raise ValueError("Invalid coverage line or count")
            key = (source, number)
            hits[key] = max(hits.get(key, 0), count)
        elif line == "end_of_record":
            source = None
    return hits


def extract(image):
    OUTPUT.mkdir(parents=True, exist_ok=True)
    container = run("docker", "create", image)
    try:
        subprocess.run(["docker", "cp", f"{container}:/agent", str(OUTPUT / "agent")], check=True)
        subprocess.run(["docker", "cp", f"{container}:/rustc-version", str(OUTPUT / "rustc-version")], check=True)
    finally:
        subprocess.run(["docker", "rm", container], check=True, stdout=subprocess.DEVNULL)
    metadata = {
        "revision": revision(),
        "image": run("docker", "image", "inspect", "--format", "{{.Id}}", image),
        "rustc": (OUTPUT / "rustc-version").read_text(),
        "binary_sha256": hashlib.sha256((OUTPUT / "agent").read_bytes()).hexdigest(),
    }
    (OUTPUT / "agent-build.json").write_text(json.dumps(metadata, indent=2) + "\n")


def agent(layer):
    if layer not in ("integration-container", "integration-live"):
        raise ValueError(f"Not an agent coverage layer: {layer}")
    binary = OUTPUT / "agent"
    metadata = json.loads((OUTPUT / "agent-build.json").read_text())
    if metadata["revision"] != revision():
        raise ValueError("The agent coverage binary belongs to a different commit")
    if hashlib.sha256(binary.read_bytes()).hexdigest() != metadata["binary_sha256"]:
        raise ValueError("The agent coverage binary does not match its recorded hash")
    compiler = run("rustc", "-vV")
    for field in ("release:", "LLVM version:"):
        expected = next(line for line in metadata["rustc"].splitlines() if line.startswith(field))
        if expected not in compiler.splitlines():
            raise ValueError(f"The report compiler must match the agent compiler: {expected}")
    host = next(line.removeprefix("host: ") for line in compiler.splitlines() if line.startswith("host: "))
    tools = Path(run("rustc", "--print", "sysroot")) / "lib" / "rustlib" / host / "bin"
    profiles = sorted((OUTPUT / "profiles" / layer).glob("*.profraw"))
    if not profiles or any(path.stat().st_size == 0 for path in profiles):
        raise ValueError(f"Missing or empty agent profiles for {layer}")
    merged = OUTPUT / f"{layer}.profdata"
    subprocess.run(
        [str(tools / "llvm-profdata"), "merge", "-sparse", *map(str, profiles), "-o", str(merged)],
        check=True,
    )
    report = run(
        str(tools / "llvm-cov"), "export", str(binary), "-format=lcov", f"-instr-profile={merged}",
    )
    (OUTPUT / f"{layer}.info").write_text(normalize(report))
    print(f"Generated {layer}.info from {len(profiles)} agent profiles")


def normalize_file(layer):
    path = OUTPUT / f"{layer}.info"
    path.write_text(normalize(path.read_text()))


def summary():
    rows = ["## SDK line coverage", "", f"Tested commit: `{revision()}`", "",
            "| Suite | Covered lines | Measured lines | Coverage |",
            "| --- | ---: | ---: | ---: |"]
    combined = {}
    missing = []
    for layer in LAYERS:
        path = OUTPUT / f"{layer}.info"
        if not path.is_file():
            missing.append(layer)
            rows.append(f"| {layer} | missing | missing | missing |")
            continue
        text = normalize(path.read_text())
        path.write_text(text)
        hits = line_hits(text)
        covered = sum(value > 0 for value in hits.values())
        rows.append(f"| {layer} | {covered} | {len(hits)} | {covered / len(hits):.2%} |")
        for key, count in hits.items():
            combined[key] = max(combined.get(key, 0), count)
    if combined:
        covered = sum(value > 0 for value in combined.values())
        rows.append(f"| Combined available reports | {covered} | {len(combined)} | {covered / len(combined):.2%} |")
    rows.extend(["", "Coverage counts each SDK source line once per report. Missing reports are not zero coverage.",
                 "Container and live reports measure the agent binary, not the test driver.", ""])
    OUTPUT.mkdir(parents=True, exist_ok=True)
    markdown = "\n".join(rows)
    (OUTPUT / "summary.md").write_text(markdown)
    if os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as destination:
            destination.write(markdown)
    print(markdown)
    if missing:
        raise ValueError("Missing coverage reports: " + ", ".join(missing))


def main():
    parser = argparse.ArgumentParser()
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("extract").add_argument("image")
    commands.add_parser("agent").add_argument("layer", choices=LAYERS)
    commands.add_parser("normalize").add_argument("layer", choices=LAYERS)
    commands.add_parser("summary")
    args = parser.parse_args()
    if args.command == "extract":
        extract(args.image)
    elif args.command == "agent":
        agent(args.layer)
    elif args.command == "normalize":
        normalize_file(args.layer)
    else:
        summary()


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        print(f"Coverage error: {error}", file=sys.stderr)
        sys.exit(1)
