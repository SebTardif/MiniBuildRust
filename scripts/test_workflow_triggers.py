#!/usr/bin/env python3
"""Lock Recipe A (no push-to-master compile) and notes-branch apply."""

from __future__ import annotations

import json
import os
import re
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
WORKFLOWS = ROOT / ".github" / "workflows"


def _sha_pin_script() -> str:
    text = (WORKFLOWS / "dependabot-auto-merge.yml").read_text(encoding="utf-8")
    chunk = text.split("id: sha-pin", 1)[1]
    body = chunk.split("run: |", 1)[1].split("\n      - name:", 1)[0]
    lines = body.splitlines()
    while lines and not lines[0].strip():
        lines.pop(0)
    while lines and not lines[-1].strip():
        lines.pop()
    indent = len(lines[0]) - len(lines[0].lstrip())
    script = "\n".join(line[indent:] if line.strip() else "" for line in lines)
    return script + "\n"


def _bash_path(path: Path) -> str:
    if os.name != "nt":
        return str(path)
    resolved = path.resolve()
    drive = resolved.drive[0].lower()
    tail = str(resolved)[2:].replace("\\", "/")
    return f"/mnt/{drive}{tail}"


def _sha_pin_result(prev: str, deps: str) -> str:
    script = _sha_pin_script()
    with tempfile.TemporaryDirectory() as tmp:
        directory = Path(tmp)
        script_path = directory / "pin.sh"
        output_path = directory / "github_output"
        prev_path = directory / "prev"
        deps_path = directory / "deps"
        wrapper_path = directory / "run.sh"
        script_path.write_text(script, encoding="utf-8", newline="\n")
        prev_path.write_text(prev, encoding="utf-8", newline="\n")
        deps_path.write_text(deps, encoding="utf-8", newline="\n")
        output_path.write_bytes(b"")
        # Read inputs from files. WSL drops empty environment variables and
        # ignores arguments after bash -c.
        wrapper = (
            "if ! command -v jq >/dev/null 2>&1; then\n"
            "  jq() { command jq.exe \"$@\"; }\n"
            "fi\n"
            "PREV=$(cat "
            + _bash_path(prev_path)
            + ")\nDEPS=$(cat "
            + _bash_path(deps_path)
            + ")\nexport PREV DEPS\nGITHUB_OUTPUT="
            + _bash_path(output_path)
            + "\nexport GITHUB_OUTPUT\n. "
            + _bash_path(script_path)
            + "\n"
        )
        wrapper_path.write_text(wrapper, encoding="utf-8", newline="\n")
        proc = subprocess.run(
            ["bash", _bash_path(wrapper_path)],
            check=False,
            capture_output=True,
            text=True,
        )
        if proc.returncode != 0:
            raise AssertionError(
                f"sha pin script failed ({proc.returncode}): {proc.stderr}"
            )
        written = output_path.read_text(encoding="utf-8").strip()
        if not written.startswith("sha="):
            raise AssertionError(f"unexpected output: {written!r}")
        return written.split("=", 1)[1]


def _on_block(text: str) -> str:
    start = text.index("\non:")
    rest = text[start + 1 :]
    end = rest.index("\njobs:")
    block = rest[:end]
    lines = []
    for line in block.splitlines():
        stripped = line.split("#", 1)[0].rstrip()
        if stripped:
            lines.append(stripped)
    return "\n".join(lines)


class WorkflowTriggerTests(unittest.TestCase):
    def test_ci_has_no_push_compile(self) -> None:
        on_block = _on_block((WORKFLOWS / "ci.yml").read_text(encoding="utf-8"))
        self.assertIn("pull_request:", on_block)
        self.assertIn("workflow_dispatch:", on_block)
        self.assertIn("merge_group:", on_block)
        self.assertNotIn("push:", on_block)
        self.assertNotIn("tags:", on_block)

    def test_apply_release_notes_is_dispatch_only(self) -> None:
        text = (WORKFLOWS / "apply-release-notes.yml").read_text(encoding="utf-8")
        on_block = _on_block(text)
        self.assertIn("workflow_dispatch:", on_block)
        self.assertNotIn("pull_request:", on_block)
        self.assertNotIn("push:", on_block)

    def test_release_uses_apply_script(self) -> None:
        rel = (WORKFLOWS / "release.yml").read_text(encoding="utf-8")
        self.assertIn("bash scripts/apply-release-notes.sh", rel)

    def test_release_publishes_the_crate_after_the_tag(self) -> None:
        rel = (WORKFLOWS / "release.yml").read_text(encoding="utf-8")
        publish = rel.split("publish-crate:", 1)[1].split("build-binaries:", 1)[0]
        self.assertIn("needs: release-please", publish)
        self.assertIn("needs.release-please.outputs.release_created", publish)
        self.assertIn("id-token: write", publish)
        self.assertIn("persist-credentials: false", publish)
        self.assertIn(
            "rust-lang/crates-io-auth-action@3268eb413133e2960fa4ae0e963ca76380c54cd9 # v1.0.6",
            publish,
        )
        self.assertIn("cargo publish --dry-run --locked", publish)
        self.assertIn("bash scripts/publish-crate.sh", publish)
        self.assertNotIn("cargo publish || true", publish)
        self.assertTrue((ROOT / "scripts" / "publish-crate.sh").is_file())

    def test_release_please_heads_have_light_path(self) -> None:
        ci = (WORKFLOWS / "ci.yml").read_text(encoding="utf-8")
        self.assertIn("startsWith(github.head_ref, 'release-please')", ci)
        self.assertIn("cargo check --locked --all-targets", ci)
        self.assertIn("os: [ubuntu-latest, macos-latest, windows-latest]", ci)
        self.assertIn("release-please keeps this check without a full test run", ci)

    def test_actions_are_pinned_by_sha(self) -> None:
        for path in sorted(WORKFLOWS.glob("*.yml")):
            for lineno, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
                if "uses:" not in line or line.lstrip().startswith("#"):
                    continue
                self.assertIsNotNone(
                    re.search(r"uses:\s+\S+@[0-9a-f]{40}\b", line),
                    f"{path.name}:{lineno} is not pinned: {line.strip()}",
                )
                self.assertIsNone(
                    re.search(r"uses:\s+\S+@v\d", line),
                    f"{path.name}:{lineno} uses a floating tag: {line.strip()}",
                )

    def test_security_has_no_path_filter(self) -> None:
        text = (WORKFLOWS / "security.yml").read_text(encoding="utf-8")
        on_block = _on_block(text)
        self.assertIn("push:", on_block)
        self.assertIn("branches: [master]", on_block)
        self.assertIn("pull_request:", on_block)
        self.assertIn("merge_group:", on_block)
        self.assertNotIn("paths:", on_block)
        self.assertIn("name: Gitleaks", text)
        self.assertIn("name: CodeQL (${{ matrix.language }})", text)
        self.assertNotIn("build-mode: manual", text)
        self.assertIn("language: rust", text)
        self.assertIn("build-mode: none", text)
        self.assertIn("queries: security-and-quality", text)
        self.assertIn("scripts/report-scheduled-failure.py", text)

    def test_required_check_workflows_exist(self) -> None:
        dco = (WORKFLOWS / "dco.yml").read_text(encoding="utf-8")
        self.assertIn("name: DCO Sign-off", dco)
        self.assertIn("bash scripts/check-dco.sh", dco)
        self.assertIn("cancel-in-progress: false", dco)
        title = (WORKFLOWS / "pr-title.yml").read_text(encoding="utf-8")
        self.assertIn("name: Semantic PR Title", title)
        self.assertIn("cancel-in-progress: false", title)
        self.assertIn("dependabot[bot]", title)
        links = (WORKFLOWS / "links.yml").read_text(encoding="utf-8")
        self.assertIn("name: Check Links", links)
        self.assertNotIn("!RELEASE_NOTES.md", links)
        scorecard = (WORKFLOWS / "scorecard.yml").read_text(encoding="utf-8")
        self.assertIn("branches: [master]", scorecard)
        self.assertIn("results.sarif", scorecard)
        approve = (WORKFLOWS / "auto-approve.yml").read_text(encoding="utf-8")
        self.assertIn("github.actor == 'SebTardif'", approve)
        self.assertIn("minibuild-release[bot]", approve)
        self.assertIn("github-actions[bot]", approve)
        self.assertIn("autorelease: pending", approve)
        self.assertNotIn("dependabot[bot]", approve)
        self.assertIn("actions/create-github-app-token@f418cff399f7aef4c2f0ad47e25ca7a6abbdd6fc # v3.4.0", approve)
        self.assertIn("secrets.GITHUB_TOKEN", approve)
        self.assertIn("steps.app-token.outputs.token", approve)
        self.assertIn("permission-workflows: write", approve)
        self.assertNotIn("github.actor == 'minibuild-release[bot]'", approve)
        dependabot = (WORKFLOWS / "dependabot-auto-merge.yml").read_text(encoding="utf-8")
        self.assertIn("pull_request_target:", dependabot)
        self.assertIn("github.event.pull_request.user.login == 'dependabot[bot]'", dependabot)
        self.assertNotIn("github.actor == 'dependabot[bot]'", dependabot)
        self.assertNotIn("actions/checkout", dependabot)
        self.assertIn("version-update:semver-major", dependabot)
        self.assertIn("actions/create-github-app-token@f418cff399f7aef4c2f0ad47e25ca7a6abbdd6fc # v3.4.0", dependabot)
        self.assertIn('GH_TOKEN="$APP_TOKEN" gh pr merge --auto --squash', dependabot)
        self.assertIn("permission-workflows: write", dependabot)
        ci = (WORKFLOWS / "ci.yml").read_text(encoding="utf-8")
        self.assertIn("name: Workflow sanity", ci)
        self.assertIn("scripts/report-scheduled-failure.py", ci)
        self.assertIn("test_check_dco.py", ci)
        self.assertIn("test_publish_homebrew_formula.py", ci)

    def test_workflow_sanity_pins_shellcheck_and_actionlint(self) -> None:
        ci = (WORKFLOWS / "ci.yml").read_text(encoding="utf-8")
        job = ci.split("name: Workflow sanity", 1)[1].split("\n  report-failure:", 1)[0]
        self.assertNotIn("rhysd/actionlint@", job)
        self.assertNotIn("shellcheck-alpine", job)
        self.assertNotIn("golang:latest", job)
        self.assertIn('SHELLCHECK_VERSION: "0.12.0"', job)
        self.assertIn(
            "shellcheck-v${SHELLCHECK_VERSION}.linux.x86_64.tar.xz",
            job,
        )
        self.assertIn(
            "28827970d4166f58329182a0593f506ea54b40e34f18414ff43392baff9dc754",
            job,
        )
        self.assertIn('ACTIONLINT_VERSION: "1.7.12"', job)
        self.assertIn(
            "actionlint_${ACTIONLINT_VERSION}_linux_amd64.tar.gz",
            job,
        )
        self.assertIn(
            "8aca8db96f1b94770f1b0d72b6dddcb1ebb8123cb3712530b08cc387b349a3d8",
            job,
        )
        self.assertEqual(job.count("sha256sum -c -"), 2)
        self.assertIn('actionlint -shellcheck "${SHELLCHECK_BIN}"', job)

    def test_sha_pin_check_does_not_pipe_into_grep(self) -> None:
        script = _sha_pin_script()
        self.assertNotIn(
            "| grep",
            script,
            "piping into grep -q under pipefail trips shellcheck SC2337",
        )
        self.assertIn("grep -Eq '^[0-9a-f]{40}$' <<< \"$PREV\"", script)

    def test_sha_pin_script_classifies_versions(self) -> None:
        sha = "a" * 40
        self.assertEqual(_sha_pin_result("1.2.3", ""), "false")
        self.assertEqual(_sha_pin_result(sha, ""), "true")
        self.assertEqual(_sha_pin_result("", ""), "false")
        self.assertEqual(_sha_pin_result("1.2.3", "null"), "false")
        self.assertEqual(
            _sha_pin_result("1.2.3", json.dumps([{"prevVersion": sha}])),
            "true",
        )
        self.assertEqual(
            _sha_pin_result(
                sha,
                json.dumps([{"prevVersion": sha}, {"prevVersion": "1.2.3"}]),
            ),
            "false",
        )
        self.assertEqual(
            _sha_pin_result(sha, json.dumps([{"prevVersion": "2.0.0"}])),
            "false",
        )

    def test_homebrew_formula_publishes_only_after_a_release(self) -> None:
        release = (WORKFLOWS / "release.yml").read_text(encoding="utf-8")
        homebrew = release.split("homebrew:", 1)[1]
        self.assertIn("needs: [release-please, build-binaries]", homebrew)
        self.assertIn("needs.release-please.outputs.release_created", homebrew)
        self.assertIn("bash scripts/publish-homebrew-formula.sh", homebrew)
        self.assertIn("secrets.HOMEBREW_TAP_KEY", homebrew)
        release_please = release.split("publish-crate:", 1)[0]
        self.assertIn("actions/create-github-app-token@f418cff399f7aef4c2f0ad47e25ca7a6abbdd6fc # v3.4.0", release_please)
        self.assertIn("token: ${{ steps.app-token.outputs.token }}", release_please)
        self.assertIn("permission-workflows: write", release_please)
        self.assertNotIn("cargo-dist", release)
        self.assertNotIn("dist-workspace.toml", release)
        self.assertTrue((ROOT / "scripts" / "publish-homebrew-formula.sh").is_file())


if __name__ == "__main__":
    unittest.main()
