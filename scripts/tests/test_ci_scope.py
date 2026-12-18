#!/usr/bin/env python3
"""Tests for CI test-impact scope classification and ci-success acceptance (mini-agent-m7wn5)."""

from __future__ import annotations

import json
import re
import subprocess
import tempfile
import unittest
from pathlib import Path

from scripts import ci_scope, ci_success

REPOSITORY_ROOT = Path(__file__).resolve().parents[2]
WORKFLOW = (REPOSITORY_ROOT / ".github" / "workflows" / "ci.yml").read_text(encoding="utf-8")
BASE, HEAD = "1" * 40, "2" * 40


class ClassifyTests(unittest.TestCase):
    def scope(self, *paths: str, sources: dict[str, str] | None = None) -> ci_scope.Scope:
        return ci_scope.classify(paths, lambda path: (sources or {}).get(path))

    def test_docs(self) -> None:
        self.assertEqual("docs", self.scope("README.md", "docs/plans/idea.md").scope)
        self.assertEqual("docs", self.scope().scope)

    def test_consumed_docs_are_code(self) -> None:
        for path in ("docs/specs/x.md", "docs/agent/CONFIG.md", "docs/acp-registry.json", "LICENSE"):
            self.assertEqual("code", self.scope(path).scope, path)

    def test_test_only_paths(self) -> None:
        for path in (
            "src/tests/harness_eval_tests.rs",
            "src/ui/feed_tests.rs",
            "src/extras/js/tests/worker.rs",
            "tests/cli.rs",
            "tests/fixtures/a.json",
        ):
            self.assertEqual(ci_scope.Scope("tests", False, False), self.scope(path), path)

    def test_docs_do_not_turn_a_test_diff_into_code(self) -> None:
        self.assertEqual("tests", self.scope("src/tests/a.rs", "docs/plans/idea.md").scope)
        self.assertEqual(
            ci_scope.Scope("tests", False, True),
            self.scope("src/tests/windows_tests.rs", "docs/reviews/acceptance.json", ".github/ISSUE_TEMPLATE/config.yml"),
        )

    def test_production_file_with_inline_tests_is_code(self) -> None:
        self.assertEqual("code", self.scope("src/permission.rs").scope)
        self.assertEqual("code", self.scope("src/extras/js/tests.rs").scope)

    def test_mixed_diff_is_code(self) -> None:
        self.assertEqual("code", self.scope("src/tests/a.rs", "src/main.rs").scope)
        self.assertEqual("code", self.scope("src/tests/a.rs", "Cargo.lock").scope)

    def test_platform_specific_test_paths_keep_their_platform(self) -> None:
        cases = {
            "src/sandbox/windows/tests/appcontainer_tests.rs": (False, True),
            "src/tests/lpac_tests.rs": (False, True),
            "src/tests/seatbelt_tests.rs": (True, False),
            "src/tests/macos_gym_tests.rs": (True, False),
            "src/tests/bwrap_tests.rs": (False, False),
            "src/tests/linux_tests.rs": (False, False),
        }
        for path, (macos, windows) in cases.items():
            with self.subTest(path=path):
                self.assertEqual(ci_scope.Scope("tests", macos, windows), self.scope(path))

    def test_whole_file_cfg_gate_keeps_its_platform(self) -> None:
        gated = {
            "src/tests/a_tests.rs": '#![cfg(target_os = "windows")]\nfn x() {}',
            "src/tests/b_tests.rs": '#![cfg(target_os = "macos")]\n',
            "src/tests/c_tests.rs": "#![cfg(unix)]\n",
            "src/tests/d_tests.rs": '#![cfg(target_os = "linux")]\n',
        }
        self.assertEqual((False, True), self.scope("src/tests/a_tests.rs", sources=gated)[1:])
        self.assertEqual((True, False), self.scope("src/tests/b_tests.rs", sources=gated)[1:])
        self.assertEqual((True, False), self.scope("src/tests/c_tests.rs", sources=gated)[1:])
        self.assertEqual((False, False), self.scope("src/tests/d_tests.rs", sources=gated)[1:])

    def test_multiline_item_and_late_platform_attributes_keep_native_rows(self) -> None:
        cases = (
            ('#![cfg(\n all(feature = "mcp", target_os = "windows")\n)]', (False, True)),
            ('#[cfg(\n target_os = "macos"\n)]\nfn native_test() {}', (True, False)),
            ('#![cfg_attr(feature = "native", cfg(unix))]', (True, False)),
            ('// license\n' * 600 + '#[cfg(windows)]\nfn native_test() {}', (False, True)),
            ('#[cfg(any(windows, target_os = "macos"))]', (True, True)),
            ('#[cfg(target_os = "linux")]', (False, False)),
            ('#[cfg(not(unix))]', (True, True)),
            ('#[cfg(not(target_os = "linux"))]', (True, True)),
            ('#[cfg(not(feature = "sandbox"))]', (False, False)),
        )
        for source, expected in cases:
            with self.subTest(source=source[-100:]):
                self.assertEqual(expected, self.scope("tests/native_contract.rs", sources={"tests/native_contract.rs": source})[1:])

    def test_outputs(self) -> None:
        tests = ci_scope.Scope("tests", False, False)
        self.assertIn("full=false\nmacos=false\nwindows=false\n", ci_scope.render(tests))
        self.assertIn('test_os=["ubuntu-latest"]', ci_scope.render(tests))
        mac = ci_scope.Scope("tests", True, False)
        self.assertIn('test_os=["ubuntu-latest","macos-latest"]', ci_scope.render(mac))
        self.assertIn("macos=true\nwindows=false", ci_scope.render(mac))
        out = ci_scope.render(ci_scope.FULL)
        self.assertIn("scope=code\nfull=true\nmacos=true\nwindows=true\n", out)


class ResolveTests(unittest.TestCase):
    def resolve(self, paths, report=None, merge_bases=(BASE,), **env):
        def run(cmd, **kwargs):
            if isinstance(paths, Exception):
                raise paths
            if cmd[1] == "diff":
                output = "".join(f"{p}\0" for p in paths)
            elif cmd[1] == "merge-base":
                if isinstance(merge_bases, Exception):
                    raise merge_bases
                output = "\n".join(merge_bases)
            elif cmd[1] == "--literal-pathspecs":
                output = f"100644 blob {'0' * 40}\t{cmd[-1]}\0"
            else:
                output = ""
            return subprocess.CompletedProcess(cmd, 0, stdout=output)

        base = {"EVENT": "pull_request", "GITHUB_REF": "refs/pull/1/merge", "BASE_SHA": BASE, "HEAD_SHA": HEAD}
        base.update(env)
        return ci_scope.resolve(base, run=run, report=report)

    def test_test_only_pull_request_and_push(self) -> None:
        self.assertEqual("tests", self.resolve(["src/tests/a_tests.rs"]).scope)
        self.assertEqual("tests", self.resolve(["tests/a.rs"], EVENT="push", GITHUB_REF="refs/heads/main").scope)

    def test_tags_schedule_and_dispatch_never_narrow(self) -> None:
        self.assertEqual("code", self.resolve(["tests/a.rs"], EVENT="push", GITHUB_REF="refs/tags/v1").scope)
        for event in ("schedule", "workflow_dispatch", ""):
            self.assertEqual("code", self.resolve(["tests/a.rs"], EVENT=event).scope, event)

    def test_every_doubt_fails_open(self) -> None:
        for env in ({"BASE_SHA": ""}, {"BASE_SHA": "0" * 40}, {"HEAD_SHA": ""}):
            self.assertEqual(ci_scope.FULL, self.resolve(["tests/a.rs"], **env), env)
        self.assertEqual(ci_scope.FULL, self.resolve(subprocess.CalledProcessError(1, "git")))
        self.assertEqual(ci_scope.FULL, self.resolve(OSError("no git")))

    def test_docs_verdict_is_shared_with_the_workflow_filter(self) -> None:
        self.assertEqual("docs", self.resolve(["README.md", "docs/reviews/final.json"]).scope)

    def test_pr_ancestry_requires_one_valid_common_revision(self) -> None:
        for merge_bases in ((), (BASE, HEAD), ("not-a-revision",), subprocess.CalledProcessError(1, "git")):
            with self.subTest(merge_bases=merge_bases):
                self.assertEqual(ci_scope.FULL, self.resolve(["README.md"], merge_bases=merge_bases))
        self.assertEqual("docs", self.resolve(["README.md"], merge_bases=(), EVENT="push").scope)

    def test_diagnostics_explain_scope_fallback_and_bound_escaped_paths(self) -> None:
        messages = []
        paths = ['docs/reviews/a\n::error::.json'] + [f"docs/reviews/{n}.json" for n in range(24)]
        self.assertEqual("docs", self.resolve(paths, report=messages.append).scope)
        self.assertIn("Changed paths (25):", messages[0])
        self.assertIn("5 more omitted", messages[0])
        self.assertNotIn("\n", messages[0])
        self.assertIn("skipping the expensive matrix", messages[-1])
        messages.clear()
        self.assertEqual(ci_scope.FULL, self.resolve([], BASE_SHA="", report=messages.append))
        self.assertIn("missing base/head revision", messages[-1])
        messages.clear()
        self.assertEqual(ci_scope.FULL, self.resolve(["src/main.rs"], report=messages.append))
        self.assertIn("build or unknown inputs", messages[-1])

    def test_unreadable_or_nonregular_revision_test_fails_open(self) -> None:
        for mode in ("100644", "120000"):
            def run(cmd, **kwargs):
                if cmd[1] == "diff":
                    output = "tests/native_contract.rs\0"
                elif cmd[1] == "--literal-pathspecs":
                    output = f"{mode} blob {'0' * 40}\ttests/native_contract.rs\0"
                elif cmd[1] == "show":
                    raise subprocess.CalledProcessError(128, cmd)
                else:
                    output = ""
                return subprocess.CompletedProcess(cmd, 0, stdout=output)
            with self.subTest(mode=mode):
                self.assertEqual(ci_scope.FULL, ci_scope.resolve(
                    {"EVENT": "push", "BASE_SHA": BASE, "HEAD_SHA": HEAD}, run=run,
                ))


class DocsFilterEquivalenceTests(unittest.TestCase):
    def test_workflow_uses_the_shared_classifier(self) -> None:
        self.assertIn('python3 scripts/ci_scope.py --filter || {', WORKFLOW)
        self.assertIn('CI impact classifier unavailable; running the full matrix', WORKFLOW)
        self.assertNotIn("docs_only=", WORKFLOW)
        self.assertNotIn("consumed_docs=", WORKFLOW)


class GitDiffTests(unittest.TestCase):
    def test_pr_excludes_target_only_changes_but_keeps_target_platform_markers(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            def git(*args):
                return subprocess.run(["git", *args], cwd=root, check=True, text=True, capture_output=True).stdout.strip()
            def commit():
                git("add", "-A")
                git("-c", "user.name=CI Test", "-c", "user.email=ci@example.invalid", "commit", "-qm", "fixture")
                return git("rev-parse", "HEAD")
            def scope(base, head, event="pull_request"):
                def run(cmd, **kwargs):
                    return subprocess.run(cmd, cwd=root, **kwargs)
                return ci_scope.resolve({"EVENT": event, "BASE_SHA": base, "HEAD_SHA": head}, run=run)

            git("init", "-q")
            (root / "README.md").write_text("baseline\n")
            native = root / "tests/native_contract.rs"
            native.parent.mkdir()
            native.write_text("fn checks() {}\n")
            fork = commit()
            (root / "README.md").write_text("PR documentation\n")
            docs_head = commit()
            git("switch", "--detach", fork)
            (root / "src").mkdir()
            (root / "src/main.rs").write_text("fn main() {}\n")
            native.write_text("#[cfg(windows)]\nfn checks() {}\n")
            target = commit()
            self.assertEqual("docs", scope(target, docs_head).scope)
            # The exact same endpoints on a force-push remove target code;
            # push classification must not use PR ancestry semantics.
            self.assertEqual("code", scope(target, docs_head, "push").scope)
            git("switch", "--detach", docs_head)
            native.write_text("fn checks() { assert_eq!(1, 1); }\n")
            tests_head = commit()
            self.assertEqual(ci_scope.Scope("tests", False, True), scope(target, tests_head))
            (root / "src").mkdir(exist_ok=True)
            (root / "src/main.rs").write_text("fn main() { println!(\"changed\"); }\n")
            code_head = commit()
            self.assertEqual("code", scope(target, code_head).scope)

    def test_real_git_changes_preserve_both_sides_of_moves_and_unusual_names(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)

            def git(*args):
                return subprocess.run(["git", *args], cwd=root, check=True, text=True, capture_output=True).stdout.strip()

            def commit():
                git("add", "-A")
                git("-c", "user.name=CI Test", "-c", "user.email=ci@example.invalid", "commit", "-qm", "fixture")
                return git("rev-parse", "HEAD")

            def scope(base, head):
                def run(cmd, **kwargs):
                    return subprocess.run(cmd, cwd=root, **kwargs)
                return ci_scope.resolve({"EVENT": "push", "GITHUB_REF": "refs/heads/main", "BASE_SHA": base, "HEAD_SHA": head}, run=run)

            git("init", "-q")
            (root / "src").mkdir()
            source = root / "src/main.rs"
            source.write_text("fn main() {}\n")
            baseline = commit()
            review = root / 'docs/reviews/a\nquoted"file.json'
            review.parent.mkdir(parents=True)
            review.write_text("{}\n")
            addition = commit()
            self.assertEqual("docs", scope(baseline, addition).scope)
            review.write_text('{"result":"pass"}\n')
            edit = commit()
            self.assertEqual("docs", scope(addition, edit).scope)
            review.unlink()
            deletion = commit()
            self.assertEqual("docs", scope(edit, deletion).scope)
            # Git detects this as a 100% rename. It must still count the removed
            # production path, even though the destination is exempt evidence.
            source.rename(review)
            moved_out = commit()
            self.assertEqual("code", scope(deletion, moved_out).scope)
            review.rename(source)
            moved_in = commit()
            self.assertEqual("code", scope(moved_out, moved_in).scope)

            native = root / "tests/[native]_contract.rs"
            native.parent.mkdir()
            native.write_text('// license\n' * 600 + '#[cfg(\n target_os = "windows"\n)]\nfn native_test() {}\n')
            native_added = commit()
            expected = ci_scope.Scope("tests", False, True)
            self.assertEqual(expected, scope(moved_in, native_added))
            # Checkout state is not either diff revision and must not control
            # coverage; removing the gate must retain its former native proof.
            native.write_text("fn native_test() {}\n")
            self.assertEqual(expected, scope(moved_in, native_added))
            gate_removed = commit()
            self.assertEqual(expected, scope(native_added, gate_removed))
            native.unlink()
            native_deleted = commit()
            self.assertEqual(expected, scope(native_added, native_deleted))


class VsCodeDevDependencyScopeTests(unittest.TestCase):
    @staticmethod
    def package_files(patch):
        version = f"6.4.{patch}"
        manifest = {"version": "1.2.3", "contributes": {"commands": []},
                    "devDependencies": {"vite": version}}
        lock = {"version": "1.2.3", "lockfileVersion": 3, "packages": {
            "": {"version": "1.2.3", "devDependencies": {"vite": version}},
            "node_modules/vite": {
                "version": version, "dev": True, "license": "MIT",
                "resolved": f"https://registry.npmjs.org/vite/-/vite-{version}.tgz",
                "integrity": "sha512-" + str(patch) * 86 + "==",
            },
            "node_modules/runtime": {"version": "1.0.0"},
        }}
        return {ci_scope.VSCODE_MANIFEST: json.dumps(manifest), ci_scope.VSCODE_LOCK: json.dumps(lock)}

    def test_only_pinned_dev_patch_with_the_same_dependency_graph_qualifies(self):
        baseline = self.package_files(5)
        candidate = self.package_files(6)
        self.assertTrue(ci_scope.vscode_dev_patch(baseline, candidate))
        for path, keys, value in (
            (ci_scope.VSCODE_MANIFEST, ("version",), "1.2.4"),
            (ci_scope.VSCODE_MANIFEST, ("scripts",), {"install": "other-command"}),
            (ci_scope.VSCODE_MANIFEST, ("devDependencies", "vite"), "^6.4.6"),
            (ci_scope.VSCODE_MANIFEST, ("devDependencies", "new"), "1.2.3"),
            (ci_scope.VSCODE_LOCK, ("version",), "1.2.4"),
            (ci_scope.VSCODE_LOCK, ("lockfileVersion",), 2),
            (ci_scope.VSCODE_LOCK, ("packages", "", "devDependencies", "vite"), "6.4.5"),
            (ci_scope.VSCODE_LOCK, ("packages", "node_modules/vite", "dev"), 1),
            (ci_scope.VSCODE_LOCK, ("packages", "node_modules/vite", "dependencies"), {"other": "*"}),
            (ci_scope.VSCODE_LOCK, ("packages", "node_modules/vite", "resolved"), "https://other.invalid/vite"),
            (ci_scope.VSCODE_LOCK, ("packages", "node_modules/vite", "integrity"), "sha512-invalid"),
            (ci_scope.VSCODE_LOCK, ("packages", "node_modules/runtime", "version"), "1.1.0"),
            (ci_scope.VSCODE_LOCK, ("packages", "node_modules/new"), {"dev": True}),
        ):
            with self.subTest(keys=keys, value=value):
                tree = json.loads(candidate[path])
                obj = tree
                for key in keys[:-1]:
                    obj = obj[key]
                obj[keys[-1]] = value
                self.assertFalse(ci_scope.vscode_dev_patch(baseline, {**candidate, path: json.dumps(tree)}))
        self.assertFalse(ci_scope.vscode_dev_patch(candidate, baseline))
        self.assertFalse(ci_scope.patch_increase("6.4.5", "6.5.0"))
        self.assertFalse(ci_scope.patch_increase("6.4.5", "6.4.9007199254740992"))

    def test_git_push_and_actual_pr_merge_are_required(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)

            def run(cmd, **kwargs):
                return subprocess.run(cmd, cwd=root, **kwargs)

            def git(*args):
                return run(["git", *args], capture_output=True, text=True, check=True).stdout.strip()

            def write(patch):
                for name, body in self.package_files(patch).items():
                    path = root / name
                    path.parent.mkdir(parents=True, exist_ok=True)
                    path.write_text(body)

            def commit():
                git("add", "-A")
                git("commit", "-qm", "fixture")
                return git("rev-parse", "HEAD")

            def scope(event, base, head, tested, ref=None):
                if ref is None:
                    ref = "refs/pull/1/merge" if event == "pull_request" else "refs/heads/main"
                return ci_scope.resolve({"EVENT": event, "BASE_SHA": base, "HEAD_SHA": head,
                                         "GITHUB_REF": ref, "GITHUB_SHA": tested}, run=run).scope

            git("init", "-q")
            git("config", "user.name", "CI Test")
            git("config", "user.email", "ci@example.invalid")
            write(5)
            (root / ".beads").mkdir()
            (root / ".beads/issues.jsonl").write_text("{}")
            fork = commit()
            write(6)
            (root / ".beads/issues.jsonl").write_text('{"status":"closed"}')
            proposed = commit()
            narrow = ci_scope.VSCODE_SCOPE
            self.assertEqual(narrow, scope("push", fork, proposed, proposed))
            self.assertEqual("code", scope("push", fork, proposed, proposed, "refs/tags/v1"))
            self.assertEqual("code", scope("push", fork, proposed, proposed, ""))
            self.assertEqual("code", scope("workflow_dispatch", fork, proposed, proposed))
            git("switch", "--detach", fork)
            (root / "native.rs").write_text("fn main() {}")
            target = commit()
            git("merge", "--no-ff", "--no-commit", proposed)
            merged = commit()
            self.assertEqual(narrow, scope("pull_request", target, proposed, merged))
            self.assertEqual("code", scope("pull_request", target, proposed, proposed))
            self.assertEqual("code", scope("pull_request", target, proposed, merged, "refs/heads/main"))
            (root / "native.rs").write_text("fn main() { panic!(); }")
            git("commit", "-qam", "bad merge", "--amend")
            self.assertEqual("code", scope("pull_request", target, proposed, git("rev-parse", "HEAD")))
            git("switch", "--detach", proposed)
            path = root / ci_scope.VSCODE_LOCK
            path.write_text(path.read_text().replace('"lockfileVersion": 3', '"lockfileVersion": 2, "lockfileVersion": 3'))
            invalid = commit()
            self.assertEqual("code", scope("push", fork, invalid, invalid))
            write(6)
            path.unlink()
            path.symlink_to("package.json")
            symlink = commit()
            self.assertEqual("code", scope("push", fork, symlink, symlink))

    def test_aggregate_requires_narrow_gates_and_still_rejects_job_failures(self):
        jobs = {job: {"result": "success"} for job in
                (*ci_success.ALWAYS_REQUIRED, *ci_success.VSCODE_REQUIRED)}
        jobs["changes"]["outputs"] = {"scope": ci_scope.VSCODE_SCOPE, "code": "true"}
        jobs.update({job: {"result": "skipped"} for job in
                     ci_success.VSCODE_SCOPE_SKIPPABLE | set(ci_success.HEAVY_GATES)})
        def evaluate(needs, event="push", ref="refs/heads/main"):
            return ci_success.evaluate(needs, event, ref)
        self.assertEqual([], evaluate(jobs))
        self.assertEqual([], evaluate(jobs, "pull_request", "refs/pull/1/merge"))
        for job in (*ci_success.ALWAYS_REQUIRED, *ci_success.VSCODE_REQUIRED):
            without_job = {name: entry for name, entry in jobs.items() if name != job}
            self.assertTrue(any(job in error for error in evaluate(without_job)))
            for result in ("skipped", "failure", "cancelled"):
                self.assertTrue(any(job in error for error in evaluate({**jobs, job: {"result": result}})))
        self.assertTrue(evaluate({**jobs, "clippy": {"result": "failure"}}))
        self.assertTrue(evaluate({**jobs, "unexpected-new-gate": {"result": "skipped"}}))
        for event, ref in (("push", "refs/tags/v1"), ("workflow_dispatch", "refs/heads/main"),
                           ("schedule", "refs/heads/main")):
            self.assertTrue(evaluate(jobs, event, ref))


class WorkflowWiringTests(unittest.TestCase):
    def job(self, name: str) -> str:
        match = re.search(rf"(?ms)^  {re.escape(name)}:\n(?P<body>.*?)(?=^  [a-zA-Z0-9_-]+:\n|\Z)", WORKFLOW)
        self.assertIsNotNone(match, name)
        return match.group("body")

    def test_changes_job_fails_open_by_default(self) -> None:
        header = self.job("changes").split("    steps:\n", 1)[0]
        for default in (
            "code: ${{ steps.filter.outputs.code || 'true' }}",
            "scope: ${{ steps.scope.outputs.scope || 'code' }}",
            "full: ${{ steps.scope.outputs.full || 'true' }}",
            "macos: ${{ steps.scope.outputs.macos || 'true' }}",
            "windows: ${{ steps.scope.outputs.windows || 'true' }}",
        ):
            self.assertIn(default, header)
        self.assertIn('|| \'["ubuntu-latest","macos-latest"]\'', header)

    def test_skippable_jobs_are_gated_by_the_matching_scope_output(self) -> None:
        for job, platform in ci_success.TESTS_SCOPE_SKIPPABLE.items():
            condition = self.job(job).splitlines()[0]
            key = platform or "full"
            with self.subTest(job=job):
                self.assertIn(f"needs.changes.outputs.{key} == 'true'", condition)

    def test_jobs_that_run_for_test_only_diffs_are_not_scope_gated(self) -> None:
        for job in ("fmt", "clippy", "test", "all-features", "parallel-test-smoke", "linux-sandbox-policy", "ci-success"):
            condition = self.job(job).splitlines()[0]
            with self.subTest(job=job):
                for key in ("full", "macos", "windows"):
                    self.assertNotIn(f"outputs.{key}", condition)

    def test_vscode_dev_scope_workflow_matches_aggregate_policy(self):
        aggregate = self.job("ci-success").split("    runs-on:", 1)[0]
        for job in ci_success.VSCODE_SCOPE_SKIPPABLE:
            with self.subTest(job=job):
                condition = self.job(job).splitlines()[0]
                self.assertRegex(condition, r"outputs\.(full|macos) == 'true'|outputs\.scope != 'vscode-dev-deps'")
                self.assertIn(f"      - {job}\n", aggregate)
        for job in ("vscode", "corresponding-source"):
            self.assertIn("outputs.full == 'true' || needs.changes.outputs.scope == 'vscode-dev-deps'",
                          self.job(job).splitlines()[0])
        self.assertIn("outputs.windows == 'true'", self.job("windows-default-compile").splitlines()[0])
        for job in (*ci_success.ALWAYS_REQUIRED, *ci_success.VSCODE_REQUIRED):
            self.assertIn(f"      - {job}\n", aggregate)
        output = ci_scope.render(ci_scope.Scope(ci_scope.VSCODE_SCOPE, False, True))
        self.assertIn("full=false\nmacos=false\nwindows=true\n", output)

    def test_macos_rows_follow_the_scope(self) -> None:
        for job in ("test", "parallel-test-smoke"):
            self.assertIn("os: ${{ fromJSON(needs.changes.outputs.test_os) }}", self.job(job))


class CiSuccessScopeTests(unittest.TestCase):
    SKIPPABLE = tuple(ci_success.TESTS_SCOPE_SKIPPABLE)

    def needs(self, scope="tests", macos="false", windows="false", **results):
        jobs = {
            "changes": {"result": "success", "outputs": {"code": "true", "scope": scope, "macos": macos, "windows": windows}},
            "fmt": {"result": "success", "outputs": {}},
            "test": {"result": "success", "outputs": {}},
        }
        for job in self.SKIPPABLE:
            jobs[job] = {"result": "skipped", "outputs": {}}
        for job, result in results.items():
            jobs[job.replace("_", "-")] = {"result": result, "outputs": {}}
        return jobs

    def test_tests_scope_accepts_skips_on_push_and_pull_request(self) -> None:
        for event, ref in (("push", "refs/heads/main"), ("pull_request", "refs/pull/1/merge")):
            with self.subTest(event=event):
                self.assertEqual([], ci_success.evaluate(self.needs(), event, ref))

    def test_tags_schedule_and_dispatch_require_every_job(self) -> None:
        for event, ref in (("push", "refs/tags/v1"), ("schedule", "refs/heads/main"), ("workflow_dispatch", "refs/heads/main")):
            with self.subTest(event=event):
                errors = ci_success.evaluate(self.needs(), event, ref)
                self.assertEqual(len(self.SKIPPABLE), len(errors), errors)

    def test_code_scope_still_rejects_skips(self) -> None:
        self.assertTrue(ci_success.evaluate(self.needs(scope="code"), "push", "refs/heads/main"))

    def test_platform_flag_requires_that_platform(self) -> None:
        windows = ci_success.evaluate(self.needs(windows="true"), "push", "refs/heads/main")
        self.assertEqual(
            {"windows-default-compile", "windows-hooks-compile", "windows-arm64-compile", "windows-worker-launcher-unit"},
            {e.split(" ")[0] for e in windows},
        )
        macos = ci_success.evaluate(self.needs(macos="true"), "pull_request", "refs/pull/1/merge")
        self.assertEqual(["macos-gym-ownership finished with 'skipped'"], macos)
        ran = self.needs(windows="true", macos="true")
        for job in ("windows-default-compile", "windows-hooks-compile", "windows-arm64-compile", "windows-worker-launcher-unit", "macos-gym-ownership"):
            ran[job]["result"] = "success"
        self.assertEqual([], ci_success.evaluate(ran, "push", "refs/heads/main"))

    def test_failures_and_unknown_scopes_are_never_accepted(self) -> None:
        self.assertTrue(ci_success.evaluate(self.needs(vscode="failure"), "push", "refs/heads/main"))
        self.assertTrue(ci_success.evaluate(self.needs(test="skipped"), "push", "refs/heads/main"))
        self.assertTrue(ci_success.evaluate(self.needs(scope="bogus"), "push", "refs/heads/main"))

    def test_containment_gates_are_not_skippable_via_scope(self) -> None:
        for gate in ci_success.HEAVY_GATES:
            self.assertNotIn(gate, ci_success.TESTS_SCOPE_SKIPPABLE)
        self.assertNotIn("linux-sandbox-policy", ci_success.TESTS_SCOPE_SKIPPABLE)
        needs = self.needs(linux_sandbox_policy="skipped")
        self.assertTrue(ci_success.evaluate(needs, "push", "refs/heads/main"))


if __name__ == "__main__":
    unittest.main()
