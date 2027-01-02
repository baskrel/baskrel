"""Run the contributor checks against a clean Core revision."""
import argparse
from contextlib import contextmanager
import fcntl
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
REQUIRED = set("""revision prepare verify-tests release-tests release picker-tests
    guide-tests guide-public guide-internal fmt lint arithmetic lint-all example mcp
    warm-workspace warm-all warm-orders workspace postgres-all postgres-orders
    budget coverage docs credit_partition grouped_catalogue grouped_pricing
    grouped_credit recheck""".split())


def complete(rows, picker):
    expected = REQUIRED | ({"picker"} if picker else set())
    return (all(row["passed"] for row in rows)
            and {row["name"] for row in rows} == expected)


@contextmanager
def step(report, name):
    row = dict(name=name, passed=False)
    report["steps"].append(row)
    start = time.monotonic()
    try:
        yield
        row["passed"] = True
    except Exception as error:
        report["failed_step"] = name
        row["error"] = str(error)
        row["returncode"] = getattr(error, "returncode", None)
        raise
    finally:
        row["seconds"] = time.monotonic() - start
        print(name, "PASS" if row["passed"] else "FAIL", f"{row['seconds']:.2f}s",
              file=sys.stderr, flush=True)


def budget(times):
    seconds = times["workspace"] + times["postgres-all"] + times["postgres-orders"]
    return dict(seconds=seconds, passed=seconds <= 180)


def coverage(lines):
    covered, total = lines.get("covered"), lines.get("count")
    if type(total) is not int or type(covered) is not int or not 0 <= covered <= total or not total:
        raise ValueError("invalid LLVM line counts")
    return dict(covered=covered, count=total, percent=100 * covered / total,
                passed=10 * covered >= 9 * total)


def git(*args):
    return subprocess.check_output(["git", "--no-optional-locks", *args], cwd=ROOT, text=True).strip()


def clean(revision):
    if git("rev-parse", "HEAD") != revision or git("status", "--porcelain", "--untracked-files=all"):
        raise ValueError("Core revision changed or checkout is dirty")


PROFILES = {
    "workspace": "--workspace",
    "all": "--workspace --all-features",
    "orders": "-p baskrel-orders-postgres --no-default-features",
}

# Like CI, but the instrumented target starts empty; never clean a shared target.
COVERAGE = """
set -euo pipefail
env_out="$(cargo +stable llvm-cov show-env --export-prefix)"
eval "$env_out"
cargo +stable nextest run --workspace --all-features --locked
scripts/check-postgres.sh --workspace --all-features
scripts/check-postgres.sh -p baskrel-orders-postgres --no-default-features
cargo +stable llvm-cov report --ignore-filename-regex '(^|/)tools/' \
    --summary-only --json --output-path coverage-summary.json
"""


def verify(report, work, picker):
    source = work / "source"
    env = {k: v for k, v in os.environ.items()
           if not k.startswith(("PG", "CARGO_LLVM_COV", "LLVM_PROFILE",
                                "CARGO_BUILD_", "CARGO_TARGET_", "NEXTEST_"))
           and k not in {"DATABASE_URL", "BASKREL_TEST_DATABASE_URL", "RUSTFLAGS",
                         "CARGO_ENCODED_RUSTFLAGS", "RUSTC_WRAPPER", "RUSTDOCFLAGS"}}
    env.update(CARGO_TARGET_DIR=str(work / "target"), TMPDIR=str(work),
               RUSTUP_TOOLCHAIN="stable", RUST_TEST_THREADS="1", NEXTEST_TEST_THREADS="1")

    def run(name, command, cwd=source, **extra):
        with step(report, name), (work / f"{name}.log").open("w") as log:
            subprocess.run(command.split() if isinstance(command, str) else command,
                           cwd=cwd, env={**env, **extra}, stdin=subprocess.DEVNULL,
                           stdout=log, stderr=subprocess.STDOUT, check=True)

    with step(report, "prepare"):
        clean(report["revision"])
        source.mkdir()
        archive = work / "source.tar"
        subprocess.run(["git", "archive", "-o", archive, report["revision"]],
                       cwd=ROOT, check=True)
        subprocess.run(["tar", "-xf", archive], cwd=source, check=True)
        archive.unlink()

    python = [sys.executable, "-I", "-B"]
    run("verify-tests", python + ["scripts/test_verify.py"])
    run("release-tests", python + ["scripts/test_check_release.py"])
    run("release", python + ["scripts/check-release.py", "--base", report["base"]], ROOT)
    run("picker-tests", python + ["scripts/test_check_picker.py"], ROOT)
    if picker:
        run("picker", python + ["scripts/check-picker.py", *picker], ROOT)
    run("guide-tests", python + ["tools/guide-mcp/test_guide.py"])
    for mode in ("public", "internal"):
        flag = "--export-public" if mode == "public" else "--internal"
        run("guide-" + mode, python + ["tools/guide-mcp/guide.py", flag])
    run("fmt", "cargo +stable fmt --all -- --check")
    lint = "cargo +stable clippy --workspace --all-targets --locked "
    run("lint", lint + "-- -D warnings")
    run("arithmetic", "cargo +stable clippy --locked --lib -p baskrel-values "
        "-p baskrel-pricing -p baskrel-tax -p baskrel-cart -p baskrel-coupons "
        "-p baskrel-orders -- -D clippy::float_arithmetic -D clippy::float_cmp")
    run("lint-all", lint + "--all-features -- -D warnings")
    test = "cargo +stable test --locked "
    run("example", test + "-p baskrel-catalog --example channel_availability")
    run("mcp", test + "-p baskrel-mcp --all-features")
    for name, flags in PROFILES.items():
        run("warm-" + name, test + "--no-run " + flags)
    run("workspace", test + PROFILES["workspace"])
    for name in ("all", "orders"):
        run("postgres-" + name, "scripts/check-postgres.sh " + PROFILES[name])
    with step(report, "budget"):
        report["suite"] = budget({r["name"]: r["seconds"] for r in report["steps"][:-1]})
        print("Suite:", report["suite"], file=sys.stderr)
        if not report["suite"]["passed"]:
            raise ValueError("suite exceeded 180 seconds")
    with step(report, "coverage"), (work / "coverage.log").open("w") as log:
        subprocess.run(["bash", "-c", COVERAGE], cwd=source, check=True,
                       stdout=log, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL,
                       env=dict(env, CARGO_TARGET_DIR=str(work / "instrumented")))
        summary = json.loads((source / "coverage-summary.json").read_text())
        report["coverage"] = coverage(summary["data"][0]["totals"]["lines"])
        print("Coverage:", report["coverage"], file=sys.stderr)
        if not report["coverage"]["passed"]:
            raise ValueError("line coverage below 90%")
    run("docs", "scripts/build-docs.sh")
    for name, seed, length in (("credit_partition", 42, 24), ("grouped_catalogue", 9159, 8),
                               ("grouped_pricing", 1642027, 8), ("grouped_credit", 1652027, 8)):
        run(name, f"cargo +nightly fuzz run -s none {name} -- -runs=10000 "
            f"-seed={seed} -max_len={length} -len_control=0")
    with step(report, "recheck"):
        clean(report["revision"])


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--full", action="store_true", required=True)
    parser.add_argument("--base", default="origin/main")
    inputs = ("core", "core-commit", "storefront", "storefront-commit")
    for key in inputs:
        parser.add_argument("--" + key, dest=key)
    args = parser.parse_args()
    for key in list(os.environ):
        if key.startswith("GIT_"):
            del os.environ[key]
    pins = {key: vars(args)[key] for key in inputs if vars(args)[key] is not None}
    report = dict(passed=False, steps=[], failed_step=None, picker=pins or None)
    work = None
    try:
        with step(report, "revision"):
            if Path(git("rev-parse", "--show-toplevel")).resolve() != ROOT:
                raise ValueError("runner must be in the Core checkout root")
            report["revision"] = git("rev-parse", "HEAD")
            report["base"] = git("rev-parse", "--verify", "--end-of-options", args.base + "^{commit}")
            if pins and (len(pins) != len(inputs) or pins["core-commit"] != report["revision"]
                         or Path(pins["core"]).resolve() != ROOT):
                raise ValueError("supply both checkout paths and full commits, including this Core HEAD")
            lock = Path(__file__).open()
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            # gettempdir() probes candidates by writing a file. Validate first.
            temp = Path(os.environ.get("TMPDIR") or "/tmp").resolve()
            roots = [ROOT]
            if pins:
                for key in ("core", "storefront"):
                    pins[key] = str(Path(pins[key]).resolve())
                roots.append(Path(pins["storefront"]))
            if any(temp.is_relative_to(root) for root in roots):
                raise ValueError("set TMPDIR outside both checkouts")
            work = Path(tempfile.mkdtemp(prefix="baskrel-verify-", dir=temp))
            report["directory"] = str(work)
            print(report["revision"], "against", report["base"], work, file=sys.stderr)
        verify(report, work, [part for k, v in pins.items() for part in ("--" + k, v)])
        if not complete(report["steps"], bool(pins)):
            raise ValueError("incomplete verification")
        for name in ("source", "target", "instrumented"):
            shutil.rmtree(work / name)
        report["passed"] = True
    except Exception as error:
        report["failed_step"] = report["failed_step"] or "finalize"
        report["error"] = str(error)
        print(error, file=sys.stderr)
    output = json.dumps(report, indent=2)
    print(output)
    if work:
        (work / "report.json").write_text(output + "\n")
    return int(not report["passed"])


if __name__ == "__main__":
    sys.exit(main())
