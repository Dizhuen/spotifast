#!/usr/bin/env python3
"""Regression & structural validator for .github/workflows/webos-build.yml and upstream ci.yml."""

from __future__ import annotations

import re
import subprocess
import sys
from pathlib import Path

try:
    import yaml
except ImportError as exc:
    print(f"FAIL: PyYAML is required to run this check: {exc}", file=sys.stderr)
    sys.exit(2)


ROOT = Path(__file__).resolve().parents[2]
WEBOS_WORKFLOW = ROOT / ".github" / "workflows" / "webos-build.yml"
UPSTREAM_CI = ROOT / ".github" / "workflows" / "ci.yml"

SECRET_PATTERNS = [
    re.compile(r"ghp_[A-Za-z0-9]{20,}"),
    re.compile(r"github_pat_[A-Za-z0-9_]{20,}"),
    re.compile(r"AKIA[0-9A-Z]{16}"),
    re.compile(r"-----BEGIN [A-Z ]*PRIVATE KEY-----"),
    re.compile(r"(?i)(api_key|secret_key|password|token)\s*[:=]\s*['\"][A-Za-z0-9_\-]{12,}['\"]"),
]


def assert_true(cond: bool, msg: str) -> None:
    if not cond:
        raise AssertionError(msg)


def check_webos_workflow() -> None:
    assert_true(WEBOS_WORKFLOW.is_file(), f"Missing workflow file: {WEBOS_WORKFLOW}")
    raw_text = WEBOS_WORKFLOW.read_text(encoding="utf-8")

    # 1. Secret scan
    for pattern in SECRET_PATTERNS:
        match = pattern.search(raw_text)
        assert_true(match is None, f"Potential hardcoded secret found: {pattern.pattern}")

    # 1b. Never produce invalid _armv7.ipk (rejected by webOS 3.5 opkg)
    assert_true("_armv7.ipk" not in raw_text, "Workflow must not produce _armv7.ipk (rejected by webOS 3.5 opkg)")

    # 2. Valid YAML
    data = yaml.safe_load(raw_text)
    assert_true(isinstance(data, dict), "Workflow YAML root must be a mapping")

    # Note: PyYAML parses unquoted `on:` as boolean True unless YAML 1.2; handle both.
    on_cfg = data.get("on") if "on" in data else data.get(True)
    assert_true(isinstance(on_cfg, dict), "Missing `on:` triggers block")

    # 3. Triggers
    push_cfg = on_cfg.get("push", {})
    assert_true("webos-3.5-port" in push_cfg.get("branches", []), "push.branches must include webos-3.5-port")
    assert_true("main" in push_cfg.get("branches", []), "push.branches must include main")
    assert_true("webos-*" in push_cfg.get("tags", []), "push.tags must include webos-*")
    assert_true("v*" in push_cfg.get("tags", []), "push.tags must include v*")

    pr_cfg = on_cfg.get("pull_request", {})
    assert_true("webos-3.5-port" in pr_cfg.get("branches", []), "pull_request.branches must include webos-3.5-port")
    assert_true("main" in pr_cfg.get("branches", []), "pull_request.branches must include main")

    assert_true("workflow_dispatch" in on_cfg, "Missing workflow_dispatch trigger")
    wd_inputs = on_cfg["workflow_dispatch"].get("inputs", {})
    assert_true("release_tag" in wd_inputs and "profile" in wd_inputs, "workflow_dispatch must define release_tag and profile")

    # 4. Concurrency
    conc = data.get("concurrency", {})
    assert_true(isinstance(conc, dict) and "group" in conc, "Missing concurrency.group")
    cancel_expr = str(conc.get("cancel-in-progress", ""))
    assert_true("refs/tags/" in cancel_expr, "concurrency.cancel-in-progress must exclude tags")

    # 5. Permissions
    wf_perms = data.get("permissions", {})
    assert_true(wf_perms == {"contents": "read"}, f"Workflow-level permissions must be {{contents: read}}, got {wf_perms}")

    # 6. Jobs
    jobs = data.get("jobs", {})
    expected_jobs = ["desktop-regression", "webos-build-and-verify", "webos-release"]
    assert_true(list(jobs.keys()) == expected_jobs, f"Expected jobs {expected_jobs}, got {list(jobs.keys())}")

    # Job 1: desktop-regression
    j1 = jobs["desktop-regression"]
    assert_true(j1.get("runs-on") == "ubuntu-latest", "desktop-regression must run on ubuntu-latest")
    assert_true("permissions" not in j1, "desktop-regression should inherit minimal workflow permissions")
    j1_runs = "\n".join(str(s.get("run", "")) for s in j1.get("steps", []))
    for expected_cmd in [
        "python3 .github/scripts/check-dependency-sources.py",
        "cargo fmt --all --check",
        "cargo clippy --locked --all-targets -- -D warnings",
        "cargo clippy --locked --all-targets --all-features -- -D warnings",
        "cargo test --locked --all-targets",
        "cargo test --locked --all-targets --all-features",
    ]:
        assert_true(expected_cmd in j1_runs, f"desktop-regression missing command: {expected_cmd}")

    # Job 2: webos-build-and-verify
    j2 = jobs["webos-build-and-verify"]
    assert_true(j2.get("runs-on") == "ubuntu-latest", "webos-build-and-verify must run on ubuntu-latest")
    assert_true("permissions" not in j2, "webos-build-and-verify should inherit minimal workflow permissions")
    j2_runs = "\n".join(str(s.get("run", "")) for s in j2.get("steps", []))
    j2_uses = [str(s.get("uses", "")) for s in j2.get("steps", []) if "uses" in s]

    for expected_snippet in [
        "armv7-unknown-linux-gnueabi",
        "@webos-tools/cli@3.2.6",
        "ares-package --version",
        "packaging/webos/setup-sdk.sh",
        "packaging/webos/webos-env.sh",
        "cargo tree --locked --target armv7-unknown-linux-gnueabi --no-default-features --features",
        "cargo clippy --locked --target armv7-unknown-linux-gnueabi --no-default-features --features",
        "cargo build --locked --target armv7-unknown-linux-gnueabi --no-default-features --features webos --release",
        "packaging/webos/verify-binary.py",
        "dist/webos-binary-metrics.json",
        "packaging/webos/package-ipk.sh",
        "packaging/webos/verify-ipk.py",
        "sha256sum",
    ]:
        assert_true(expected_snippet in j2_runs, f"webos-build-and-verify missing snippet: {expected_snippet}")

    for crate in ["x11rb", "zbus", "pipewire", "fastframe-tray", "keyring-core", "eframe", "rfd", "open"]:
        assert_true(crate in j2_runs, f"Forbidden desktop crate check missing crate: {crate}")

    assert_true(any(u.startswith("actions/setup-node@v4") for u in j2_uses), "Must use actions/setup-node@v4 for ares-package")
    assert_true(any(u.startswith("actions/upload-artifact@v4") for u in j2_uses), "Must use actions/upload-artifact@v4")

    # Job 3: webos-release
    j3 = jobs["webos-release"]
    assert_true(j3.get("needs") == ["desktop-regression", "webos-build-and-verify"], "webos-release needs mismatch")
    j3_if = str(j3.get("if", ""))
    assert_true("refs/tags/webos-" in j3_if and "refs/tags/v" in j3_if, "webos-release condition must match webos-* and v* tags")
    assert_true(
        "workflow_dispatch" in j3_if and "inputs.release_tag" in j3_if,
        "webos-release condition must also support workflow_dispatch with non-empty inputs.release_tag",
    )
    assert_true(j3.get("permissions") == {"contents": "write"}, "webos-release must have permissions: {contents: write}")
    j3_steps = j3.get("steps", [])
    j3_uses = [str(s.get("uses", "")) for s in j3_steps if "uses" in s]
    assert_true(any(u.startswith("actions/download-artifact@v4") for u in j3_uses), "Must use actions/download-artifact@v4")

    # Ensure inputs.release_tag is validated via env: (no direct ${{ inputs.release_tag }} inside run:)
    j3_runs = "\n".join(str(s.get("run", "")) for s in j3_steps)
    assert_true("${{ inputs.release_tag" not in j3_runs, "Do not interpolate inputs.release_tag directly in run: (shell injection risk)")
    resolve_steps = [
        s for s in j3_steps
        if isinstance(s.get("env"), dict) and "inputs.release_tag" in str(s["env"].get("INPUT_RELEASE_TAG", ""))
    ]
    assert_true(len(resolve_steps) == 1, "webos-release must pass inputs.release_tag via env: INPUT_RELEASE_TAG for validation")

    release_steps = [s for s in j3_steps if str(s.get("uses", "")).startswith("softprops/action-gh-release@")]
    assert_true(len(release_steps) == 1, "webos-release must publish via softprops/action-gh-release")
    release_with = release_steps[0].get("with", {})
    tag_name_expr = str(release_with.get("tag_name", ""))
    assert_true(
        "steps.resolve-tag.outputs.tag_name" in tag_name_expr or "inputs.release_tag" in tag_name_expr,
        "softprops/action-gh-release must set tag_name from validated release_tag/ref_name",
    )


def check_upstream_ci_intact() -> None:
    assert_true(UPSTREAM_CI.is_file(), f"Missing upstream ci.yml: {UPSTREAM_CI}")
    ci_data = yaml.safe_load(UPSTREAM_CI.read_text(encoding="utf-8"))
    assert_true(isinstance(ci_data, dict), "Upstream ci.yml must be valid YAML")
    ci_jobs = set(ci_data.get("jobs", {}).keys())
    for required_job in ("policy", "scope", "quality", "test", "nix", "docs"):
        assert_true(required_job in ci_jobs, f"Upstream ci.yml missing expected job: {required_job}")

    diff = subprocess.run(
        ["git", "diff", "--name-only", "HEAD", "--", ".github/workflows/ci.yml"],
        cwd=ROOT,
        capture_output=True,
        text=True,
        check=True,
    ).stdout.strip()
    assert_true(diff == "", f"Upstream .github/workflows/ci.yml must not be modified, diff: {diff}")


def main() -> int:
    check_webos_workflow()
    check_upstream_ci_intact()
    print("PASS: .github/workflows/webos-build.yml is valid, secure, and complete; .github/workflows/ci.yml is intact.")
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except AssertionError as exc:
        print(f"FAIL: {exc}", file=sys.stderr)
        sys.exit(1)
