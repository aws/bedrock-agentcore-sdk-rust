import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys


ROOT = Path(__file__).resolve().parents[2]
OUTPUT = ROOT / "target" / "coverage"
LAYERS = ("unit", "integration-local", "integration-container", "integration-live")


def run(*args):
    return subprocess.check_output(args, text=True).strip()


def revision():
    return os.environ.get("TESTED_SHA") or run("git", "-C", str(ROOT), "rev-parse", "HEAD")


def grcov(paths, output_type, *options):
    result = subprocess.run([
        "grcov", *map(str, paths), "--source-dir", str(ROOT), "--prefix-dir", "/src",
        "--keep-only", "src/*", "--ignore", "src/**/tests.rs", "--ignore-not-existing",
        "--output-types", output_type, *options,
    ], check=True, capture_output=True, text=True)
    # grcov can return exit code zero after LLVM reports an error.
    if result.stderr.strip():
        raise ValueError(result.stderr.strip())
    return result.stdout.strip()


def totals(paths):
    report = json.loads(grcov(paths, "covdir"))
    if report["linesTotal"] == 0:
        raise ValueError("The report contains no SDK line coverage")
    return report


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
    report = grcov(profiles, "lcov", "--binary-path", str(binary), "--llvm-path", str(tools), "--llvm")
    path = OUTPUT / f"{layer}.info"
    path.write_text(report)
    totals([path])
    print(f"Generated {layer}.info from {len(profiles)} agent profiles")


def normalize_file(layer):
    path = OUTPUT / f"{layer}.info"
    report = grcov([path], "lcov")
    path.write_text(report)
    totals([path])


def summary():
    rows = ["## SDK line coverage", "", f"Tested commit: `{revision()}`", "",
            "| Suite | Covered lines | Measured lines | Coverage |",
            "| --- | ---: | ---: | ---: |"]
    available = []
    missing = []
    for layer in LAYERS:
        path = OUTPUT / f"{layer}.info"
        if not path.is_file():
            missing.append(layer)
            rows.append(f"| {layer} | missing | missing | missing |")
            continue
        report = totals([path])
        rows.append(f"| {layer} | {report['linesCovered']} | {report['linesTotal']} | {report['coveragePercent']:.2f}% |")
        available.append(path)
    if available:
        report = totals(available)
        rows.append(f"| Combined available reports | {report['linesCovered']} | {report['linesTotal']} | {report['coveragePercent']:.2f}% |")
        (OUTPUT / "files.md").write_text(grcov(available, "markdown"))
    rows.extend(["", "Coverage counts each SDK source line once per report. Missing reports are not zero coverage.",
                 "Container and live reports measure the agent binary, not the test driver.", ""])
    if available:
        rows.extend(["<details><summary>Combined coverage by file</summary>", "",
                     (OUTPUT / "files.md").read_text(), "", "</details>", ""])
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
