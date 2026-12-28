#!/usr/bin/env python3
"""Three-step drill for undostack.

The drill creates one sandbox directory directly under tests/ and writes only
inside that sandbox. It never touches files outside tests/.

Set UNDOSTACK_DRILL_KEEP=1 to keep the sandbox after the run for inspection.
"""

from __future__ import annotations

import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parent.parent
TESTS_DIR = Path(__file__).resolve().parent
FIXED_KEYS = ["id", "label", "time", "files_changed", "action"]
IGNORED_FILES = {
    ".git/config": b"[core]\n\trepositoryformatversion = 0\n",
    "node_modules/pkg/index.js": b"module.exports = 1;\n",
    "dist/app.js": b"console.log('built');\n",
    "build/out.txt": b"build output\n",
    "src/build/generated.txt": b"generated\n",
    "src/dist/bundle.js": b"bundle\n",
}


class DrillFailure(Exception):
    pass


def check(condition: bool, message: str) -> None:
    if not condition:
        raise DrillFailure(message)


def executable_name() -> str:
    return "undostack.exe" if os.name == "nt" else "undostack"


def find_binary() -> Path:
    override = os.environ.get("UNDOSTACK_BIN")
    if override:
        candidate = Path(override)
        check(candidate.is_file(), f"UNDOSTACK_BIN does not point to a file: {override}")
        return candidate.resolve()

    name = executable_name()
    candidates = [
        REPO_ROOT / "target" / "release" / name,
        REPO_ROOT / "target" / "debug" / name,
    ]
    for candidate in candidates:
        if candidate.is_file():
            return candidate

    cargo = shutil.which("cargo")
    if cargo is None:
        fallback = Path.home() / ".cargo" / "bin" / ("cargo.exe" if os.name == "nt" else "cargo")
        if fallback.is_file():
            cargo = str(fallback)
    if cargo is None:
        raise DrillFailure(
            "no binary found under target/ and cargo is not available; "
            "build with 'cargo build --release' or set UNDOSTACK_BIN"
        )

    command = [cargo, "build", "--release", "--offline"]
    print("$ " + " ".join(command))
    completed = subprocess.run(command, cwd=str(REPO_ROOT), check=False)
    check(completed.returncode == 0, "cargo build --release --offline failed")
    check(candidates[0].is_file(), "cargo build finished but the release binary is missing")
    return candidates[0]


def display_command(args: list[str]) -> str:
    rendered = []
    for arg in args:
        if any(character.isspace() for character in arg):
            rendered.append(json.dumps(arg))
        else:
            rendered.append(arg)
    return "undostack " + " ".join(rendered)


def run_cli(binary: Path, sandbox: Path, args: list[str], expected_code: int) -> subprocess.CompletedProcess[str]:
    completed = subprocess.run(
        [str(binary), *args],
        cwd=str(sandbox),
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        check=False,
    )
    print(f"$ {display_command(args)}")
    if completed.stdout:
        print(completed.stdout.rstrip("\n"))
    if completed.stderr:
        print(completed.stderr.rstrip("\n"))
    print(f"[exit {completed.returncode}]")
    check(
        completed.returncode == expected_code,
        f"{display_command(args)} exited {completed.returncode}, expected {expected_code}",
    )
    return completed


def validate_record(record: Any, source: str) -> dict[str, Any]:
    check(isinstance(record, dict), f"{source}: JSON value is not an object")
    check(list(record.keys()) == FIXED_KEYS, f"{source}: keys are not the fixed fields {FIXED_KEYS}")
    check(isinstance(record["id"], int) and record["id"] > 0, f"{source}: id must be a positive integer")
    check(isinstance(record["label"], str) and record["label"] != "", f"{source}: label must be a non-empty string")
    check(
        isinstance(record["time"], str) and len(record["time"]) == 20 and record["time"].endswith("Z"),
        f"{source}: time must be an RFC 3339 UTC timestamp",
    )
    check(isinstance(record["action"], str), f"{source}: action must be a string")
    check(isinstance(record["files_changed"], list), f"{source}: files_changed must be an array")
    for item in record["files_changed"]:
        check(isinstance(item, dict), f"{source}: files_changed entries must be objects")
        check(list(item.keys()) == ["path", "status"], f"{source}: files_changed entries must have path and status")
        check(isinstance(item["path"], str) and isinstance(item["status"], str), f"{source}: invalid files_changed entry")
    return record


def parse_record(completed: subprocess.CompletedProcess[str], source: str) -> dict[str, Any]:
    try:
        value = json.loads(completed.stdout)
    except json.JSONDecodeError as error:
        raise DrillFailure(f"{source}: stdout is not valid JSON: {error}") from error
    return validate_record(value, source)


def parse_list(completed: subprocess.CompletedProcess[str], source: str) -> list[dict[str, Any]]:
    try:
        value = json.loads(completed.stdout)
    except json.JSONDecodeError as error:
        raise DrillFailure(f"{source}: stdout is not valid JSON: {error}") from error
    check(isinstance(value, list), f"{source}: list output must be a JSON array")
    return [validate_record(item, f"{source}[{index}]") for index, item in enumerate(value)]


def status_map(record: dict[str, Any]) -> dict[str, str]:
    return {item["path"]: item["status"] for item in record["files_changed"]}


def write_file(sandbox: Path, relative: str, text: str) -> None:
    path = sandbox / relative
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8", newline="\n")


def read_file(sandbox: Path, relative: str) -> str:
    return (sandbox / relative).read_text(encoding="utf-8")


def ignored_state(sandbox: Path) -> dict[str, bytes]:
    return {relative: (sandbox / relative).read_bytes() for relative in IGNORED_FILES}


def blob_files(sandbox: Path) -> list[Path]:
    objects = sandbox / ".undostack" / "objects"
    return [path for path in objects.rglob("*") if path.is_file()]


def blob_path(sandbox: Path, data: bytes) -> Path:
    digest = hashlib.sha256(data).hexdigest()
    return sandbox / ".undostack" / "objects" / digest[:2] / digest


def check_ignored_present(sandbox: Path) -> None:
    for relative, expected in IGNORED_FILES.items():
        path = sandbox / relative
        check(path.is_file(), f"ignored file was touched or removed: {relative}")
        check(path.read_bytes() == expected, f"ignored file content changed: {relative}")


def check_snapshot_file(sandbox: Path, snapshot_id: int) -> str:
    path = sandbox / ".undostack" / "snapshots" / f"{snapshot_id:08d}.json"
    check(path.is_file(), f"snapshot metadata file is missing for #{snapshot_id}")
    return path.read_text(encoding="utf-8")


def display_binary(path: Path) -> str:
    try:
        return path.relative_to(REPO_ROOT).as_posix()
    except ValueError:
        # UNDOSTACK_BIN may point at an installed binary outside the repository.
        return f"{path.name} (UNDOSTACK_BIN outside the repository)"


def run_drill(binary: Path, sandbox: Path) -> None:
    print(f"Binary: {display_binary(binary)}")
    print(f"Sandbox: tests/{sandbox.name}")
    print("All project writes in this drill stay inside the sandbox above.")
    print()

    # ------------------------------------------------------------------
    # Step 1: baseline state and first snapshot
    # ------------------------------------------------------------------
    print("[step 1] Create baseline files and take snapshot #1 (step-1)")
    write_file(sandbox, "notes.txt", "version 1\n")
    write_file(sandbox, "keep.txt", "keep me\n")
    write_file(sandbox, "src/app.txt", "app\n")
    for relative, content in IGNORED_FILES.items():
        path = sandbox / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(content)

    result = run_cli(binary, sandbox, ["snap", "step-1", "--json"], 0)
    record = parse_record(result, "snap step-1")
    check(record["id"] == 1, "snapshot #1 should have id 1")
    check(record["label"] == "step-1", "snapshot #1 label mismatch")
    check(record["action"] == "snapshot", "snap action must be 'snapshot'")
    check(
        status_map(record) == {"keep.txt": "added", "notes.txt": "added", "src/app.txt": "added"},
        "snapshot #1 changes should contain only the three tracked files as added",
    )
    check(len(blob_files(sandbox)) == 3, "snapshot #1 should store exactly three unique blobs")
    for content in [b"version 1\n", b"keep me\n", b"app\n"]:
        check(blob_path(sandbox, content).is_file(), "content-addressed blob is missing after snapshot #1")
    metadata = check_snapshot_file(sandbox, 1)
    for relative in IGNORED_FILES:
        check(relative not in metadata, f"excluded path leaked into snapshot #1 metadata: {relative}")
    print("[check] snapshot #1 has 3 tracked files, 3 blobs, and no excluded paths")
    print()

    # ------------------------------------------------------------------
    # Step 2: first edit plus second snapshot
    # ------------------------------------------------------------------
    print("[step 2] Apply edit 1, add extra.txt, and take snapshot #2 (step-2)")
    write_file(sandbox, "notes.txt", "version 2\n")
    write_file(sandbox, "extra.txt", "added in step 2\n")
    result = run_cli(binary, sandbox, ["snap", "step-2", "--json"], 0)
    record = parse_record(result, "snap step-2")
    check(record["id"] == 2, "second snapshot should have id 2")
    check(record["label"] == "step-2", "second snapshot label mismatch")
    check(record["action"] == "snapshot", "snap action must be 'snapshot'")
    check(
        status_map(record) == {"extra.txt": "added", "notes.txt": "modified"},
        "snapshot #2 changes should be extra.txt added and notes.txt modified",
    )
    check(len(blob_files(sandbox)) == 5, "snapshot #2 should reuse old blobs and add only two new blobs")

    listing = run_cli(binary, sandbox, ["list"], 0)
    check("ID" in listing.stdout and "TIME" in listing.stdout and "CHANGED" in listing.stdout, "list header is incomplete")
    check("step-1" in listing.stdout and "step-2" in listing.stdout, "list does not show both labels")
    print("[check] human list shows both snapshots; 5 unique blobs after two snapshots")
    print()

    # ------------------------------------------------------------------
    # Step 3: second edit, inspect, dry-run, then real undo to snapshot #1
    # ------------------------------------------------------------------
    print("[step 3] Apply edit 2, add temp.txt, inspect, dry-run, then undo to snapshot #1")
    write_file(sandbox, "notes.txt", "version 3\n")
    write_file(sandbox, "temp.txt", "temporary after step 2\n")
    expected_plan = {"extra.txt": "delete", "notes.txt": "overwrite", "temp.txt": "delete"}

    result = run_cli(binary, sandbox, ["diff", "1", "--json"], 0)
    record = parse_record(result, "diff 1")
    check(record["id"] == 1 and record["label"] == "step-1", "diff should describe snapshot #1")
    check(record["action"] == "diff", "diff action must be 'diff'")
    check(status_map(record) == expected_plan, "diff plan does not match expected file changes")

    # Undo with neither --dry-run nor --yes: plan only, exit 0, no writes.
    result = run_cli(binary, sandbox, ["undo", "1", "--json"], 0)
    record = parse_record(result, "undo 1 (plan only)")
    check(record["action"] == "plan", "undo without flags must report action 'plan'")
    check(status_map(record) == expected_plan, "plan-only files_changed mismatch")
    check(read_file(sandbox, "notes.txt") == "version 3\n", "plan-only undo modified notes.txt")
    check((sandbox / "extra.txt").exists() and (sandbox / "temp.txt").exists(), "plan-only undo removed files")

    # Human dry-run output, still without touching files.
    result = run_cli(binary, sandbox, ["undo", "1", "--dry-run"], 0)
    check("Dry run: no files were modified." in result.stdout, "dry-run footer is missing")
    check("overwrite" in result.stdout and "notes.txt" in result.stdout, "dry-run plan does not list overwrite of notes.txt")
    check("delete" in result.stdout and "extra.txt" in result.stdout, "dry-run plan does not list deletion of extra.txt")
    check(read_file(sandbox, "notes.txt") == "version 3\n", "human dry-run modified notes.txt")
    check((sandbox / "extra.txt").exists() and (sandbox / "temp.txt").exists(), "human dry-run removed files")

    result = run_cli(binary, sandbox, ["undo", "1", "--dry-run", "--json"], 0)
    record = parse_record(result, "undo 1 --dry-run --json")
    check(record["action"] == "dry-run", "undo --dry-run --json must report action 'dry-run'")
    check(status_map(record) == expected_plan, "dry-run JSON files_changed mismatch")
    check(read_file(sandbox, "notes.txt") == "version 3\n", "JSON dry-run modified notes.txt")
    check((sandbox / "extra.txt").exists() and (sandbox / "temp.txt").exists(), "JSON dry-run removed files")
    check_ignored_present(sandbox)
    print("[check] plan-only and dry-run left all files untouched")
    print()

    print("[step 3 continued] Apply undo with --yes; a safety snapshot must be created first")
    result = run_cli(binary, sandbox, ["undo", "1", "--yes", "--json"], 0)
    record = parse_record(result, "undo 1 --yes --json")
    check(record["id"] == 1 and record["label"] == "step-1", "undo --yes JSON should describe snapshot #1")
    check(record["action"] == "undo", "undo --yes action must be 'undo'")
    check(status_map(record) == expected_plan, "undo --yes files_changed mismatch")
    check(read_file(sandbox, "notes.txt") == "version 1\n", "notes.txt was not restored to version 1")
    check(read_file(sandbox, "keep.txt") == "keep me\n", "keep.txt changed during undo")
    check(read_file(sandbox, "src/app.txt") == "app\n", "src/app.txt changed during undo")
    check(not (sandbox / "extra.txt").exists(), "extra.txt should be removed by undo")
    check(not (sandbox / "temp.txt").exists(), "temp.txt should be removed by undo")
    check_ignored_present(sandbox)
    check(len(blob_files(sandbox)) == 7, "safety snapshot should add only the two new blobs")
    for content in [b"version 1\n", b"keep me\n", b"app\n", b"version 2\n", b"added in step 2\n", b"version 3\n", b"temporary after step 2\n"]:
        check(blob_path(sandbox, content).is_file(), "expected content-addressed blob is missing")
    safety_metadata = check_snapshot_file(sandbox, 3)
    check('"label": "auto: before undo #1"' in safety_metadata, "safety snapshot #3 has the wrong label")
    print("[check] working tree matches snapshot #1; safety snapshot #3 exists; excluded files untouched")
    print()

    print("[step 3 verification] List snapshots and inspect the automatic safety snapshot")
    result = run_cli(binary, sandbox, ["list", "--json"], 0)
    records = parse_list(result, "list --json")
    check(len(records) == 3, "list should show three snapshots after the first undo")
    check(all(record["action"] == "list" for record in records), "list JSON items must use action 'list'")
    safety_record = records[2]
    check(safety_record["id"] == 3, "third snapshot should be the safety snapshot")
    check(safety_record["label"] == "auto: before undo #1", "safety snapshot label mismatch")
    check(
        status_map(safety_record) == {"notes.txt": "modified", "temp.txt": "added"},
        "safety snapshot #3 should capture version 3 of notes.txt and temp.txt",
    )

    # Reversibility check: undo the safety snapshot to get the pre-undo state back.
    print("[step 3 verification] Undo the safety snapshot itself to prove the rollback is reversible")
    result = run_cli(binary, sandbox, ["undo", "3", "--yes"], 0)
    check("Safety snapshot #4 created" in result.stdout, "second undo did not create safety snapshot #4")
    check("Undo complete" in result.stdout, "second undo did not report completion")
    check(read_file(sandbox, "notes.txt") == "version 3\n", "undoing safety snapshot #3 did not restore version 3")
    check(read_file(sandbox, "extra.txt") == "added in step 2\n", "undoing safety snapshot #3 did not restore extra.txt")
    check(read_file(sandbox, "temp.txt") == "temporary after step 2\n", "undoing safety snapshot #3 did not restore temp.txt")
    check_ignored_present(sandbox)
    check(len(blob_files(sandbox)) == 7, "safety snapshot #4 should reuse every existing blob")
    safety4 = check_snapshot_file(sandbox, 4)
    check('"label": "auto: before undo #3"' in safety4, "safety snapshot #4 has the wrong label")
    print("[check] safety snapshot #3 was restorable; pre-undo contents are back")
    print()

    # ------------------------------------------------------------------
    # Error-path checks: usage errors exit 2; corrupt snapshots exit 1 and write nothing.
    # ------------------------------------------------------------------
    print("[errors] Usage errors and corrupt snapshot handling")
    before_error = {
        "notes.txt": read_file(sandbox, "notes.txt"),
        "extra.txt": read_file(sandbox, "extra.txt"),
        "temp.txt": read_file(sandbox, "temp.txt"),
    }
    result = run_cli(binary, sandbox, ["undo", "999", "--dry-run"], 2)
    check("Usage:" in result.stderr, "unknown id should print usage")
    result = run_cli(binary, sandbox, ["undo", "1", "--dry-run", "--yes"], 2)
    check("Usage:" in result.stderr, "conflicting flags should print usage")
    result = run_cli(binary, sandbox, ["snap"], 2)
    check("Usage:" in result.stderr, "missing label should print usage")

    corrupt_path = sandbox / ".undostack" / "snapshots" / "00000099.json"
    corrupt_path.write_text("{ this is not valid json\n", encoding="utf-8", newline="\n")
    result = run_cli(binary, sandbox, ["undo", "99", "--yes", "--json"], 1)
    check("snapshot #99 is corrupt" in result.stderr, "corrupt snapshot error message is missing")
    check(not result.stdout.strip(), "corrupt snapshot must not print a success payload")
    check(
        before_error
        == {
            "notes.txt": read_file(sandbox, "notes.txt"),
            "extra.txt": read_file(sandbox, "extra.txt"),
            "temp.txt": read_file(sandbox, "temp.txt"),
        },
        "corrupt snapshot handling changed working tree files",
    )
    check(not (sandbox / ".undostack" / "snapshots" / "00000005.json").exists(), "corrupt snapshot run created a safety snapshot")
    check(len(blob_files(sandbox)) == 7, "corrupt snapshot run changed the object store")
    check_ignored_present(sandbox)
    print("[check] bad usage exited 2; corrupt snapshot exited 1 and wrote nothing")
    print()

    # ------------------------------------------------------------------
    # Isolation check: a corrupt snapshot must not block other snapshots.
    # ------------------------------------------------------------------
    print("[corruption isolation] Corrupt snapshot #99 must not block snap or undo of healthy snapshots")
    result = run_cli(binary, sandbox, ["snap", "after-corrupt", "--json"], 0)
    record = parse_record(result, "snap after-corrupt")
    check(record["id"] == 100, "new snapshot should take the next id after corrupt snapshot #99")
    check(record["action"] == "snapshot", "snap action must be 'snapshot'")
    check(
        status_map(record) == {"extra.txt": "added", "notes.txt": "modified", "temp.txt": "added"},
        "delta after a corrupt snapshot should be computed against the newest readable snapshot (#4)",
    )
    check(len(blob_files(sandbox)) == 7, "snap after corrupt snapshot should reuse existing blobs")

    result = run_cli(binary, sandbox, ["undo", "4", "--yes", "--json"], 0)
    record = parse_record(result, "undo 4 --yes --json with corrupt snapshot #99 present")
    check(record["id"] == 4 and record["action"] == "undo", "undo should target snapshot #4")
    check(
        status_map(record) == {"extra.txt": "delete", "notes.txt": "overwrite", "temp.txt": "delete"},
        "undo plan for snapshot #4 should ignore the corrupt snapshot",
    )
    check(read_file(sandbox, "notes.txt") == "version 1\n", "undo to snapshot #4 did not restore version 1")
    check(
        not (sandbox / "extra.txt").exists() and not (sandbox / "temp.txt").exists(),
        "undo to snapshot #4 left extra files behind",
    )
    safety_meta = check_snapshot_file(sandbox, 101)
    check('"label": "auto: before undo #4"' in safety_meta, "safety snapshot #101 has the wrong label")
    check_ignored_present(sandbox)

    result = run_cli(binary, sandbox, ["list"], 1)
    check("snapshot #99 is corrupt" in result.stderr, "list should name the corrupt snapshot and exit 1")
    check(not result.stdout.strip(), "list must not print partial output when a snapshot is corrupt")
    print("[check] corrupt #99 kept its id, snap #100 and undo of #4 worked, and list still reports #99")
    print()


def main() -> int:
    keep = os.environ.get("UNDOSTACK_DRILL_KEEP") == "1"
    try:
        binary = find_binary()
    except DrillFailure as error:
        print(f"DRILL FAILED: {error}")
        return 1

    sandbox = Path(tempfile.mkdtemp(prefix=".drill-", dir=str(TESTS_DIR)))
    failed = False
    try:
        run_drill(binary, sandbox)
    except DrillFailure as error:
        failed = True
        print(f"\nDRILL FAILED: {error}")
        print(f"Sandbox: tests/{sandbox.name}")
    finally:
        if not keep and sandbox.exists():
            shutil.rmtree(sandbox, ignore_errors=True)

    if failed:
        return 1
    print("DRILL PASSED: dry-run was read-only, undo restored snapshot #1, safety snapshots were present and reversible, and a corrupt snapshot did not block other snapshots.")
    if keep:
        print(f"Sandbox kept at tests/{sandbox.name} (ignored by git).")
    return 0


if __name__ == "__main__":
    sys.exit(main())
