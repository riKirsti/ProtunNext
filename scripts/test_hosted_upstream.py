from contextlib import chdir
import os
import importlib.util
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import subprocess
import unittest
from unittest.mock import patch

SPEC = importlib.util.spec_from_file_location("hosted", Path(__file__).with_name("hosted-upstream.py"))
hosted = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(hosted)


class HostedUpstream(unittest.TestCase):
    def test_accumulated_draft_round_trip_retains_scope_and_size_checks(self):
        with TemporaryDirectory() as folder, chdir(folder):
            hosted.git("init", "--quiet")
            hosted.git("config", "core.autocrlf", "false")
            Path("src").mkdir()
            content = "pub const PLACEHOLDER: usize = 1;\n" * 18000
            Path("src/example.rs").write_text(content, encoding="utf-8", newline="\n")
            hosted.git("add", "src/example.rs")
            payload = hosted.git("diff", "--cached", "--binary")
            self.assertGreater(len(payload), hosted.MAX_PATCH)
            with self.assertRaisesRegex(ValueError, "size limit"):
                hosted.apply_patch(payload)
            with TemporaryDirectory() as target, chdir(target):
                hosted.git("init", "--quiet")
                hosted.git("config", "core.autocrlf", "false")
                hosted.apply_patch(payload, limit=hosted.MAX_DRAFT)
                self.assertEqual(hosted.git("show", ":src/example.rs"), content.encode())
                with self.assertRaisesRegex(ValueError, "size limit"):
                    hosted.apply_patch(b"x" * (hosted.MAX_DRAFT + 1), limit=hosted.MAX_DRAFT)
                with self.assertRaisesRegex(ValueError, "outside"):
                    hosted.validate_staged(lambda path: False)

    def test_missing_credentials_do_not_silently_complete_pending_work(self):
        with patch.dict(os.environ, {"OPENCODE_API_KEY": ""}), self.assertRaisesRegex(RuntimeError, "credentials"):
            hosted.propose()

    def test_agent_uses_file_tools_without_shell_or_network_plugins(self):
        config = hosted.opencode_ci.configuration()
        self.assertEqual(config["model"], "opencode/deepseek-v4.1-flash")
        grants = {row["action"] for row in config["permissions"] if row["effect"] == "allow"}
        self.assertEqual(grants, {"read", "glob", "grep", "edit"})
        self.assertIn({"action": "tool.use", "resource": "shell:*", "effect": "deny"}, config["policies"])
        self.assertIn({"action": "mcp.use", "resource": "*", "effect": "deny"}, config["policies"])

    def test_generated_patch_excludes_workflow_and_publication_paths(self):
        for path in (".github/workflows/release.yml", "scripts/hosted-upstream.py",
                     "src/../.github/config", "tests/fixtures/private-PUBLIC-TEST-ONLY.der"):
            self.assertFalse(hosted.allowed(path), path)
        for path in ("src/packet.rs", "tests/transport_test.rs", "Cargo.lock"):
            self.assertTrue(hosted.allowed(path), path)

    def test_agent_verifies_model_and_removes_configuration_after_exit(self):
        def complete(argv, **options):
            self.assertIn("--standalone", argv)
            self.assertNotIn("GH_TOKEN", options["env"])
            if argv[1] == "run":
                self.assertEqual(argv[argv.index("--title") + 1], "Repository checks")
                prompt = Path(argv[argv.index("--file") + 1]).read_text(encoding="utf-8")
                self.assertIn("noninteractive GitHub Actions", prompt)
                self.assertTrue(prompt.endswith("Synthetic task"))
                self.assertEqual(options["env"]["OPENCODE_API_KEY"], "synthetic")
                output = {"type": "step_finish", "sessionID": "fixture"}
            else:
                self.assertNotIn("OPENCODE_API_KEY", options["env"])
                output = {"info": {"id": "fixture"}, "messages": [{
                    "type": "assistant",
                    "model": {"providerID": "opencode", "id": model[0], "variant": "default"},
                }]}
            return subprocess.CompletedProcess(argv, 0, json.dumps(output))

        model = ["deepseek-v4.1-flash"]
        with TemporaryDirectory() as folder, chdir(folder):
            with (patch.object(hosted.opencode_ci.model_policy, "preflight"),
                  patch.dict(os.environ, {"GITHUB_ACTIONS": "true"}),
                  patch.object(hosted.subprocess, "run", side_effect=complete)):
                self.assertTrue(hosted.run_agent("synthetic", "Synthetic task"))
                model[0] = "wrong-model"
                self.assertFalse(hosted.run_agent("synthetic", "Synthetic task"))
            self.assertFalse(Path("opencode.json").exists())

    def test_draft_adopts_only_the_release_selected_by_the_monitor(self):
        baseline = {"tag": "v99.1.1", "commit": "a" * 40}
        target = {"tag": "v99.1.2", "commit": "b" * 40}
        with (patch.object(hosted, "adopted_release", return_value=baseline) as release,
              patch.object(hosted, "check_versions"),
              patch.object(hosted, "validate_checkout") as coverage):
            self.assertFalse(hosted.check_proposal_version(target, baseline))
            release.return_value = target
            self.assertTrue(hosted.check_proposal_version(target, baseline))
            coverage.assert_called_once()
            release.return_value = {**target, "commit": "c" * 40}
            with self.assertRaisesRegex(ValueError, "exact upstream release"):
                hosted.check_proposal_version(target, baseline)
