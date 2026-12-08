#!/usr/bin/env python3
"""Run Cargo's native tests and retry individual libtest failures."""

import argparse
import os
import re
import shlex
import subprocess
import sys


MAX_FAILURES = 10
MAX_RETRIES = 2
ANSI_COLOR = re.compile(r"\x1b\[[0-9;]*m")
FAILED_RESULT = re.compile(r"test result: FAILED\. \d+ passed; (\d+) failed;")
PASSED_RESULT = re.compile(r"test result: ok\. 1 passed; 0 failed;")
RERUN_HINT = re.compile(r"error: (?:test|doctest) failed, to rerun pass `([^`]+)`")
TARGET = re.compile(r"(?:-p \S+ )?--(?:lib|doc|(?:bin|test|example|bench) \S+)")
FAILED_TARGETS = re.compile(r"error: (\d+) targets? failed:")
GH_PREFIX = re.compile(
    r"([^\t]+)\t([^\t]+)\t(?:\ufeff?\d{4}-\d{2}-\d{2}T[\d:.]+Z[\t ])?(.*)"
)


def cargo_output(command):
    with subprocess.Popen(
        command,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        encoding="utf-8",
        errors="replace",
    ) as process:
        lines = []
        for line in process.stdout:
            print(line, end="", flush=True)
            lines.append(ANSI_COLOR.sub("", line).rstrip())
        status = process.wait()
    # An interrupted Cargo run can already have printed a valid failure block.
    if status not in (0, 1, 101):
        raise ValueError(f"unexpected Cargo exit status {status}")
    return status, lines


def failure_names(lines, result_index):
    index = result_index - 1
    while index >= 0 and not lines[index]:
        index -= 1
    names = []
    while index >= 0 and lines[index].startswith("    "):
        names.append(lines[index].strip())
        index -= 1
    if index < 0 or lines[index] != "failures:":
        raise ValueError("missing libtest failures list")
    return names[::-1]


def parse_failures(lines):
    failures = []
    pending = []
    target_count = 0
    for index, line in enumerate(lines):
        result = FAILED_RESULT.match(line)
        if result:
            names = failure_names(lines, index)
            if not names or len(names) != int(result[1]) or len(set(names)) != len(names):
                raise ValueError("libtest failures list does not match the failed test count")
            # A test may re-run its own binary; the nested libtest result then
            # appears before Cargo's single rerun hint. Identical names are the
            # same target, so keep waiting for that hint. Different names are
            # ambiguous and stay red.
            if pending and names != pending:
                raise ValueError("missing Cargo rerun hint for a failed test target")
            pending = names
            continue
        if pending and line.lstrip().startswith(("test result:", "Running ", "Doc-tests ")):
            raise ValueError("missing Cargo rerun hint for a failed test target")
        if line.startswith("test result: FAILED"):
            raise ValueError(f"unrecognized libtest result: {line}")
        if hint := RERUN_HINT.fullmatch(line):
            if not pending or not TARGET.fullmatch(hint[1]):
                raise ValueError(f"no retryable test list for {line}")
            failures.extend((hint[1], name) for name in pending)
            target_count += 1
            pending = []
        elif summary := FAILED_TARGETS.fullmatch(line):
            if pending or int(summary[1]) != target_count:
                raise ValueError("Cargo's failed target count does not match the parsed targets")
        elif line.startswith(("error:", "error[")):
            raise ValueError(line)
    if pending:
        raise ValueError("missing Cargo rerun hint for a failed test target")
    return failures


def replay_failures(path, gh_log):
    streams = {}
    with open(path, encoding="utf-8", errors="replace") as log:
        for raw in log:
            raw = ANSI_COLOR.sub("", raw)
            if gh_log:
                # Preserve the indentation in libtest's failure list and keep jobs separate.
                prefix = GH_PREFIX.match(raw)
                if not prefix:
                    raise ValueError("expected a GitHub job and step prefix")
                job, step, raw = prefix.groups()
            else:
                job, step = "", ""
            streams.setdefault((job, step), []).append(raw.rstrip())
    return [failure for lines in streams.values() for failure in parse_failures(lines)]


def retry_command(command, target, name):
    # Cargo's target selectors go before any forwarded libtest arguments.
    end = command.index("--") if "--" in command else len(command)
    return [*command[:end], *target.split(), "--", *command[end + 1 :], "--exact", name]


def print_command(command):
    print(subprocess.list2cmdline(command) if os.name == "nt" else shlex.join(command), flush=True)


def retry_test(command, name):
    for attempt in range(1, MAX_RETRIES + 1):
        print(f"\nRetry {attempt}/{MAX_RETRIES}: {name}", flush=True)
        print_command(command)
        status, lines = cargo_output(command)
        if status == 0:
            if f"test {name} ... ok" not in lines or not any(PASSED_RESULT.match(line) for line in lines):
                raise ValueError("Cargo exited successfully without reporting the exact test passed")
            annotation = name.replace("%", "%25").replace("\r", "%0D").replace("\n", "%0A")
            print(f"::warning::flaky (retried and passed): {annotation}", flush=True)
            return f"passed on retry {attempt}"
        if [failed_name for _, failed_name in parse_failures(lines)] != [name]:
            raise ValueError("Cargo failed without reporting the exact test failure")
    return f"failed after {MAX_RETRIES} retries"


def main(argv):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--replay-log", metavar="PATH", help="parse a saved log and print retry commands")
    parser.add_argument("--gh-log", action="store_true", help="strip GitHub Actions log prefixes during replay")
    parser.add_argument("--dry-run", action="store_true", help="print commands without executing them")
    end = argv.index("--") if "--" in argv else len(argv)
    options, cargo_args = parser.parse_known_args(argv[:end])
    if options.gh_log and not options.replay_log:
        parser.error("--gh-log requires --replay-log")
    command = ["cargo", "test", *cargo_args, *argv[end:]]
    try:
        if options.replay_log:
            failures = replay_failures(options.replay_log, options.gh_log)
        elif options.dry_run:
            print_command(command)
            return 0
        else:
            status, lines = cargo_output(command)
            if status == 0:
                return 0
            failures = parse_failures(lines)
        if not failures:
            raise ValueError("no failed test cases could be identified")
        if len(failures) > MAX_FAILURES:
            raise ValueError(f"{len(failures)} failed test cases exceed the retry limit of {MAX_FAILURES}")
    except (OSError, ValueError) as error:
        print(f"Native test retries skipped: {error}", file=sys.stderr, flush=True)
        return 1

    if options.replay_log:
        print(f"Replay: {len(failures)} failed test cases")
        for target, name in failures:
            print_command(retry_command(command, target, name))
        return 0

    outcomes = []
    for target, name in failures:
        try:
            outcomes.append(retry_test(retry_command(command, target, name), name))
        except (OSError, ValueError) as error:
            outcomes.append(f"retry stopped ({error})")
            break
    print("\nNative test retry summary (initial failures):")
    for index, (target, name) in enumerate(failures):
        outcome = outcomes[index] if index < len(outcomes) else "not retried"
        print(f"  {target}: {name}: {outcome}")
    all_passed = len(outcomes) == len(failures) and all(
        outcome.startswith("passed") for outcome in outcomes
    )
    return 0 if all_passed else 1


if __name__ == "__main__":
    # Keep the caller's console encoding and escape characters it cannot display.
    for stream in (sys.stdout, sys.stderr):
        stream.reconfigure(errors="backslashreplace")
    sys.exit(main(sys.argv[1:]))
