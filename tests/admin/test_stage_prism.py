"""Focused, filesystem-only tests for the Prism staging verifier."""
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
import unittest.mock

SCRIPT = Path(__file__).resolve().parents[2] / "scripts/stage_prism.py"
SPEC = importlib.util.spec_from_file_location("stage_prism", SCRIPT)
stager = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(stager)


def write_contract(deploy, entries):
    contract = {
        "schema_version": "1.0.0",
        "service": {"unit_name": "prism.service", "loopback_address": "127.0.0.1", "fixed_port": 49100, "cortex_binding": "cortex-api.service"},
        "profiles": {name: {"model_path": values[0], "model_sha256": values[1], "runtime_alias": values[2]} for name, values in stager.PROFILE_BINDINGS.items()},
        "runtime_server": {"path": "/opt/prism/current/llama-server", "sha256": next(item["sha256"] for item in entries if item["path"] == "llama-server")},
        "staged_files": [],
    }
    for name, (target, mode) in stager.DEPLOYMENTS.items():
        path = deploy / name
        contract["staged_files"].append({"path": f"deploy/prism/{name}", "target_path": target, "mode": f"{mode:04o}", "sha256": hashlib.sha256(path.read_bytes()).hexdigest()})
    (deploy / "manifest.json").write_text(json.dumps(contract))


class PrismStagingTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.runtime = self.root / "runtime"
        self.runtime.mkdir()
        (self.runtime / "llama-server").write_bytes(b"pinned server")
        (self.runtime / "llama-server").chmod(0o755)
        (self.runtime / "libllama.so.1").write_bytes(b"library")
        (self.runtime / "libllama.so.0").symlink_to("libllama.so.1")
        (self.runtime / "libllama.so").symlink_to("libllama.so.0")
        self.models = self.root / "models"
        self.models.mkdir()
        (self.models / "uncensored.gguf").write_bytes(b"model one")
        (self.models / "official.gguf").write_bytes(b"model two")
        self.deploy = self.root / "deploy"
        self.deploy.mkdir()
        stager.DEPLOYMENTS = {
            "prism.service": ("/etc/systemd/system/prism.service", 0o644),
            "prism-launch": ("/usr/local/bin/prism-launch", 0o755),
            "prism-tmpfiles.conf": ("/etc/tmpfiles.d/prism.conf", 0o644),
            "49-prism-systemd.rules": ("/etc/polkit-1/rules.d/49-prism-systemd.rules", 0o644),
        }
        (self.deploy / "prism.service").write_text("User=prism\nGroup=prism\nBindsTo=cortex-api.service\nAfter=cortex-api.service\nRestart=no\nKillMode=control-group\nTimeoutStopSec=30\nNoNewPrivileges=yes\n@CORTEX_USER@\n")
        (self.deploy / "prism-launch").write_text("unset LLAMA_API_KEY\nunset LLAMA_ARG_API_KEY_FILE\n--host 127.0.0.1\n")
        (self.deploy / "prism-tmpfiles.conf").write_text("d /run/prism 2750 @CORTEX_USER@ prism - -\n")
        (self.deploy / "49-prism-systemd.rules").write_text('unit === "prism.service"; verb === "start"; verb === "stop";\n')
        (self.deploy / "runtime-manifest.json").write_text("{}\n")
        stager.DEPLOY = self.deploy
        stager.MODELS = {
            "uncensored.gguf": (9, hashlib.sha256(b"model one").hexdigest()),
            "official.gguf": (9, hashlib.sha256(b"model two").hexdigest()),
        }
        entries = []
        for name, target in [("llama-server", None), ("libllama.so.1", None), ("libllama.so.0", "libllama.so.1"), ("libllama.so", "libllama.so.0")]:
            content = (self.runtime / (target or name)).read_bytes()
            entries.append({"path": name, "bytes": len(content), "sha256": hashlib.sha256(content).hexdigest(), "symlink": target is not None, "target": target})
        write_contract(self.deploy, entries)
        self.manifest = self.root / "runtime-manifest.json"
        self.manifest.write_text(json.dumps({"schema_version": "1.0.0", "release": stager.RUNTIME_RELEASE, "upstream_commit_prefix": stager.RUNTIME_UPSTREAM_COMMIT_PREFIX, "archive_sha256": stager.RUNTIME_ARCHIVE_SHA256, "entries": entries}))
        stager.MANIFEST = self.manifest
        stager.RUNTIME_INVENTORY_SHA256 = hashlib.sha256(self.manifest.read_bytes()).hexdigest()
        stager.RUNTIME_SERVER_SHA256 = next(item["sha256"] for item in entries if item["path"] == "llama-server")
        self.stage = self.root / "staged"

    def test_stage_and_check_pinned_inventory_and_fixed_templates(self):
        stager.stage(self.runtime, self.models, self.stage, "cortex")
        stager.verify_staged(self.stage)
        self.assertEqual(os.readlink(self.stage / "current"), f"releases/{stager.RUNTIME_RELEASE}")
        self.assertIn("User=prism\n", (self.stage / "system/prism.service").read_text())
        self.assertTrue((self.stage / "system/prism.service").read_text().endswith("cortex\n"))
        self.assertTrue((self.stage / "releases" / stager.RUNTIME_RELEASE / "libllama.so").is_symlink())
        self.assertEqual(os.readlink(self.stage / "releases" / stager.RUNTIME_RELEASE / "libllama.so"), "libllama.so.0")
        self.assertEqual(os.readlink(self.stage / "releases" / stager.RUNTIME_RELEASE / "libllama.so.0"), "libllama.so.1")

    def test_runtime_hash_mismatch_fails_closed(self):
        (self.runtime / "libllama.so.1").write_bytes(b"tampered")
        with self.assertRaisesRegex(ValueError, "runtime file hash"):
            stager.check_runtime(self.runtime, stager.load_manifest()["entries"])

    def test_runtime_symlink_escape_fails_closed(self):
        (self.runtime / "libllama.so").unlink()
        (self.runtime / "libllama.so").symlink_to("../outside")
        with self.assertRaisesRegex(ValueError, "symlink target mismatch"):
            stager.check_runtime(self.runtime, stager.load_manifest()["entries"])

    def test_missing_model_or_extra_profile_fails_closed(self):
        (self.models / "official.gguf").unlink()
        with self.assertRaisesRegex(ValueError, "model inventory"):
            stager.check_models(self.models)

    def test_asset_source_may_retain_non_profile_downloads(self):
        (self.models / "verified-runtime.tar.gz").write_bytes(b"archive retained separately")
        stager.check_models(self.models)
        with self.assertRaisesRegex(ValueError, "model inventory"):
            stager.check_models(self.models, exact=True)

    def test_staged_file_tampering_fails_check(self):
        stager.stage(self.runtime, self.models, self.stage, "cortex")
        (self.stage / "system/prism-launch").write_text("arbitrary command\n")
        with self.assertRaisesRegex(ValueError, "template mismatch"):
            stager.verify_staged(self.stage)

    def test_staged_release_directory_symlink_fails_closed(self):
        stager.stage(self.runtime, self.models, self.stage, "cortex")
        release = self.stage / "releases" / stager.RUNTIME_RELEASE
        outside = self.root / "outside-release"
        release.rename(outside)
        release.symlink_to(outside, target_is_directory=True)
        with self.assertRaisesRegex(ValueError, "release directory is invalid"):
            stager.verify_staged(self.stage)

    def test_unapproved_profile_binding_fails_closed(self):
        contract = json.loads((self.deploy / "manifest.json").read_text())
        contract["profiles"]["bonsai25-official"]["model_path"] = "/tmp/other.gguf"
        (self.deploy / "manifest.json").write_text(json.dumps(contract))
        with self.assertRaisesRegex(ValueError, "profile binding mismatch"):
            stager.load_manifest()

    def test_same_byte_regular_file_replacing_pinned_symlink_fails_closed(self):
        target_bytes = (self.runtime / "libllama.so.1").read_bytes()
        (self.runtime / "libllama.so").unlink()
        (self.runtime / "libllama.so").write_bytes(target_bytes)
        with self.assertRaisesRegex(ValueError, "file type mismatch"):
            stager.check_runtime(self.runtime, stager.load_manifest()["entries"])

    def test_coherent_alternate_cortex_user_in_staged_files_fails_check(self):
        stager.stage(self.runtime, self.models, self.stage, "cortex")
        (self.stage / "cortex-user.txt").write_text("otheruser\n")
        for name in stager.DEPLOYMENTS:
            path = self.stage / "system" / name
            path.write_text(path.read_text().replace("cortex", "otheruser"))
        with self.assertRaisesRegex(ValueError, "does not match verified Cortex unit"):
            stager.verify_staged(self.stage, cortex_user="cortex")

    def test_deployment_source_pin_mismatch_fails_closed(self):
        with (self.deploy / "prism-launch").open("a") as stream:
            stream.write("arbitrary shell command\n")
        with self.assertRaisesRegex(ValueError, "deployment source pin mismatch"):
            stager.load_manifest()


# The activation helper receives filesystem and command doubles in these tests;
# production CLI has no host-root override and always targets the real host.
ACTIVATE_SCRIPT = Path(__file__).resolve().parents[2] / "scripts/activate_prism.py"
ACTIVATE_SPEC = importlib.util.spec_from_file_location("activate_prism", ACTIVATE_SCRIPT)
activator = importlib.util.module_from_spec(ACTIVATE_SPEC)
ACTIVATE_SPEC.loader.exec_module(activator)
activator.stager = stager


class PrismActivationTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.runtime = self.root / "runtime"
        self.runtime.mkdir()
        (self.runtime / "llama-server").write_bytes(b"pinned server")
        (self.runtime / "llama-server").chmod(0o755)
        (self.runtime / "libllama.so.1").write_bytes(b"library")
        (self.runtime / "libllama.so.0").symlink_to("libllama.so.1")
        (self.runtime / "libllama.so").symlink_to("libllama.so.0")
        self.models = self.root / "models"
        self.models.mkdir()
        (self.models / "uncensored.gguf").write_bytes(b"model one")
        (self.models / "official.gguf").write_bytes(b"model two")
        self.deploy = self.root / "deploy"
        self.deploy.mkdir()
        stager.DEPLOYMENTS = {
            "prism.service": ("/etc/systemd/system/prism.service", 0o644),
            "prism-launch": ("/usr/local/bin/prism-launch", 0o755),
            "prism-tmpfiles.conf": ("/etc/tmpfiles.d/prism.conf", 0o644),
            "49-prism-systemd.rules": ("/etc/polkit-1/rules.d/49-prism-systemd.rules", 0o644),
        }
        (self.deploy / "prism.service").write_text("User=prism\nGroup=prism\nBindsTo=cortex-api.service\nAfter=cortex-api.service\nRestart=no\nKillMode=control-group\nTimeoutStopSec=30\nNoNewPrivileges=yes\n@CORTEX_USER@\n")
        (self.deploy / "prism-launch").write_text("unset LLAMA_API_KEY\nunset LLAMA_ARG_API_KEY_FILE\n--host 127.0.0.1\n")
        (self.deploy / "prism-tmpfiles.conf").write_text("d /run/prism 2750 @CORTEX_USER@ prism - -\n")
        (self.deploy / "49-prism-systemd.rules").write_text('unit === "prism.service"; verb === "start"; verb === "stop";\n')
        stager.DEPLOY = self.deploy
        stager.MODELS = {
            "uncensored.gguf": (9, hashlib.sha256(b"model one").hexdigest()),
            "official.gguf": (9, hashlib.sha256(b"model two").hexdigest()),
        }
        entries = []
        for name, target in [("llama-server", None), ("libllama.so.1", None), ("libllama.so.0", "libllama.so.1"), ("libllama.so", "libllama.so.0")]:
            content = (self.runtime / (target or name)).read_bytes()
            entries.append({"path": name, "bytes": len(content), "sha256": hashlib.sha256(content).hexdigest(), "symlink": target is not None, "target": target})
        write_contract(self.deploy, entries)
        self.manifest = self.root / "runtime-manifest.json"
        self.manifest.write_text(json.dumps({"schema_version": "1.0.0", "release": stager.RUNTIME_RELEASE, "upstream_commit_prefix": stager.RUNTIME_UPSTREAM_COMMIT_PREFIX, "archive_sha256": stager.RUNTIME_ARCHIVE_SHA256, "entries": entries}))
        stager.MANIFEST = self.manifest
        stager.RUNTIME_INVENTORY_SHA256 = hashlib.sha256(self.manifest.read_bytes()).hexdigest()
        stager.RUNTIME_SERVER_SHA256 = next(item["sha256"] for item in entries if item["path"] == "llama-server")
        activator.stager = stager
        self.stage = self.root / "staged"
        stager.stage(self.runtime, self.models, self.stage, "cortex")
        self.host = self.root / "host"
        self.commands = []

    def command_runner(self, fail_on=None, active_state="inactive", main_pid=0, load_state="loaded", query_status=0):
        def run(args, check=False, **kwargs):
            self.commands.append(list(args))
            if args[:2] == ["getent", "passwd"]:
                output = "prism:x:123:123:Prism:/nonexistent:/usr/sbin/nologin\n"
            elif args[:2] == ["getent", "group"]:
                output = "prism:x:123\n"
            elif args[:3] == ["systemctl", "--no-ask-password", "show"]:
                output = f"LoadState={load_state}\nActiveState={active_state}\nSubState=dead\nMainPID={main_pid}\n"
            else:
                output = ""
            rc = query_status if args[:3] == ["systemctl", "--no-ask-password", "show"] else (1 if fail_on == args[0] else 0)
            if args[0] == "systemd-tmpfiles" and fail_on == args[0]:
                runtime = self.host / "run/prism"
                runtime.mkdir(parents=True, exist_ok=True)
                os.chmod(runtime, 0o700)
                selector = runtime / "profile"
                if not selector.is_dir():
                    selector.write_text("partial profile\n")
                    os.chmod(selector, 0o600)
                rc = 1
            result = subprocess.CompletedProcess(args, rc,
                                                 stdout=output, stderr="")
            if check and result.returncode:
                raise subprocess.CalledProcessError(result.returncode, args)
            return result
        return run

    def group_output(self, args, text=False):
        return "prism:x:123\n" if text else b"prism:x:123\n"

    def test_activation_installs_fixed_files_without_starting_prism_and_is_repeatable(self):
        with unittest.mock.patch.object(activator.os, "chown"):
            activator.activate(self.stage, self.host, self.command_runner(), self.group_output)
            activator.activate(self.stage, self.host, self.command_runner(), self.group_output)
        self.assertEqual(os.readlink(self.host / "opt/prism/current"), f"releases/{stager.RUNTIME_RELEASE}")
        self.assertEqual((self.host / "var/lib/prism/models/bonsai/uncensored.gguf").read_bytes(), b"model one")
        self.assertTrue((self.host / "etc/systemd/system/prism.service").is_file())
        flat = [arg for command in self.commands for arg in command]
        self.assertNotIn("start", flat)
        self.assertNotIn("enable", flat)
        self.assertTrue(all(command[:3] == ["systemctl", "--no-ask-password", "show"] or "prism.service" not in command for command in self.commands))

    def test_group_readable_runtime_and_model_fixtures_support_supervisor_hash_reads(self):
        with unittest.mock.patch.object(activator.os, "chown"):
            activator.activate(self.stage, self.host, self.command_runner(), self.group_output)
        runtime = self.host / "opt/prism/releases" / stager.RUNTIME_RELEASE
        model_dir = self.host / "var/lib/prism/models/bonsai"
        self.assertEqual((runtime.stat().st_mode & 0o777), 0o755)
        self.assertEqual((runtime / "llama-server").stat().st_mode & 0o777, 0o750)
        self.assertEqual(model_dir.stat().st_mode & 0o777, 0o750)
        for path in [runtime / "llama-server", runtime / "libllama.so.1", *model_dir.iterdir()]:
            permissions = path.stat().st_mode & 0o777
            self.assertTrue(permissions & 0o040, f"group read is required: {path.name}")
            self.assertEqual(permissions & 0o007, 0, f"other users must have no access: {path.name}")
            self.assertEqual(stager.digest(path), stager.digest(self.stage / "releases" / stager.RUNTIME_RELEASE / path.name) if path.name in {"llama-server", "libllama.so.1"} else stager.digest(self.stage / "models/bonsai" / path.name))

    def test_failed_tmpfiles_activation_restores_previous_alias_and_files(self):
        (self.host / "opt/prism/releases").mkdir(parents=True)
        (self.host / "opt/prism/releases/previous").mkdir()
        (self.host / "opt/prism/current").symlink_to("releases/previous")
        target = self.host / "etc/systemd/system/prism.service"
        target.parent.mkdir(parents=True)
        target.write_text("previous unit\n")
        runtime = self.host / "run/prism"
        runtime.mkdir(parents=True)
        os.chmod(runtime, 0o710)
        selector = runtime / "profile"
        selector.write_text("bonsai25-official\n")
        os.chmod(selector, 0o640)
        with unittest.mock.patch.object(activator.os, "chown"):
            with self.assertRaises(subprocess.CalledProcessError):
                activator.activate(self.stage, self.host, self.command_runner("systemd-tmpfiles"), self.group_output)
        self.assertEqual(os.readlink(self.host / "opt/prism/current"), "releases/previous")
        self.assertEqual(target.read_text(), "previous unit\n")
        self.assertEqual(selector.read_text(), "bonsai25-official\n")
        self.assertEqual(selector.stat().st_mode & 0o777, 0o640)
        self.assertEqual(runtime.stat().st_mode & 0o777, 0o710)
        self.assertFalse((self.host / "opt/prism/releases" / stager.RUNTIME_RELEASE).exists())
        self.assertFalse((self.host / "var/lib/prism/models/bonsai/uncensored.gguf").exists())
        self.assertTrue(any(command[:2] == ["systemctl", "daemon-reload"] for command in self.commands))

    def test_symlinked_host_parent_fails_before_account_or_file_changes(self):
        self.host.mkdir()
        outside = self.root / "outside"
        outside.mkdir()
        (self.host / "opt").mkdir()
        (self.host / "opt/prism").symlink_to(outside, target_is_directory=True)
        with self.assertRaisesRegex(RuntimeError, "symlinked parent"):
            activator.activate(self.stage, self.host, self.command_runner(), self.group_output)
        self.assertEqual([command[1:3] for command in self.commands], [["--no-ask-password", "show"]])
        self.assertEqual(list(outside.iterdir()), [])

    def test_new_service_account_is_removed_when_activation_rolls_back(self):
        group_present = False
        user_present = False

        def missing_account_runner(args, check=False, **kwargs):
            nonlocal group_present, user_present
            self.commands.append(list(args))
            if args[:2] == ["getent", "group"]:
                if group_present:
                    result = subprocess.CompletedProcess(args, 0, stdout="prism:x:123:\n", stderr="")
                else:
                    result = subprocess.CompletedProcess(args, 2, stdout="", stderr="not found")
            elif args[:2] == ["getent", "passwd"]:
                if user_present:
                    result = subprocess.CompletedProcess(args, 0, stdout="prism:x:123:123:Prism:/nonexistent:/usr/sbin/nologin\n", stderr="")
                else:
                    result = subprocess.CompletedProcess(args, 2, stdout="", stderr="not found")
            elif args[:2] == ["groupadd", "--system"]:
                group_present = True
                result = subprocess.CompletedProcess(args, 0, stdout="", stderr="")
            elif args[0] == "useradd":
                user_present = True
                result = subprocess.CompletedProcess(args, 0, stdout="", stderr="")
            elif args[0] == "groupdel":
                group_present = False
                result = subprocess.CompletedProcess(args, 0, stdout="", stderr="")
            elif args[0] == "userdel":
                user_present = False
                result = subprocess.CompletedProcess(args, 0, stdout="", stderr="")
            elif args[:3] == ["systemctl", "--no-ask-password", "show"]:
                status = "LoadState=not-found\nActiveState=inactive\nSubState=dead\nMainPID=0\n"
                result = subprocess.CompletedProcess(args, 0, stdout=status, stderr="")
            elif args[0] == "systemd-tmpfiles":
                runtime = self.host / "run/prism"
                runtime.mkdir(parents=True, exist_ok=True)
                os.chmod(runtime, 0o700)
                selector = runtime / "profile"
                selector.write_text("partial profile\n")
                os.chmod(selector, 0o600)
                result = subprocess.CompletedProcess(args, 1, stdout="", stderr="simulated partial failure")
            else:
                result = subprocess.CompletedProcess(args, 0, stdout="", stderr="")
            if check and result.returncode:
                raise subprocess.CalledProcessError(result.returncode, args)
            return result

        with unittest.mock.patch.object(activator.os, "chown"):
            with self.assertRaises(subprocess.CalledProcessError):
                activator.activate(self.stage, self.host, missing_account_runner, self.group_output)
        self.assertIn(["userdel", "prism"], self.commands)
        self.assertIn(["groupdel", "prism"], self.commands)
        self.assertFalse((self.host / "opt/prism/current").exists())
        self.assertFalse((self.host / "run/prism").exists())

    def test_systemd_quiescence_predicate_accepts_only_inactive_failed_or_missing_pid_zero(self):
        def runner(output, status=0):
            return lambda args, **kwargs: subprocess.CompletedProcess(args, status, stdout=output, stderr="")

        accepted = [
            "LoadState=loaded\nActiveState=inactive\nSubState=dead\nMainPID=0\n",
            "LoadState=loaded\nActiveState=failed\nSubState=failed\nMainPID=0\n",
            "LoadState=not-found\nActiveState=inactive\nSubState=dead\nMainPID=0\n",
        ]
        for output in accepted:
            activator.assert_prism_quiescent(runner(output))
        rejected = [
            ("LoadState=loaded\nActiveState=activating\nSubState=start\nMainPID=0\n", 0),
            ("LoadState=loaded\nActiveState=deactivating\nSubState=stop\nMainPID=42\n", 0),
            ("LoadState=loaded\nActiveState=active\nSubState=running\nMainPID=42\n", 0),
            ("LoadState=loaded\nActiveState=inactive\nSubState=dead\nMainPID=0\n", 1),
        ]
        for output, status in rejected:
            with self.assertRaises(RuntimeError):
                activator.assert_prism_quiescent(runner(output, status))

    def test_transitional_or_failed_status_query_changes_no_host_paths_or_accounts(self):
        for state, pid, query_status in (("activating", 0, 0), ("deactivating", 41, 0), ("active", 7, 0), ("inactive", 0, 1)):
            self.commands.clear()
            runner = self.command_runner(active_state=state, main_pid=pid, query_status=query_status)
            with unittest.mock.patch.object(activator.os, "chown"):
                with self.assertRaises(RuntimeError):
                    activator.activate(self.stage, self.host, runner, self.group_output)
            self.assertEqual(len(self.commands), 1)
            self.assertFalse(self.host.exists())

    def test_partial_tmpfiles_failure_preserves_an_existing_selector_directory(self):
        runtime = self.host / "run/prism"
        selector = runtime / "profile"
        selector.mkdir(parents=True)
        os.chmod(runtime, 0o710)
        os.chmod(selector, 0o700)
        with unittest.mock.patch.object(activator.os, "chown"):
            with self.assertRaises(subprocess.CalledProcessError):
                activator.activate(self.stage, self.host, self.command_runner("systemd-tmpfiles"), self.group_output)
        self.assertTrue(selector.is_dir())
        self.assertEqual(selector.stat().st_mode & 0o777, 0o700)
        self.assertEqual(runtime.stat().st_mode & 0o777, 0o710)

    def test_parent_directories_enforce_prism_traversal_modes_under_restrictive_umask(self):
        old_umask = os.umask(0o077)
        try:
            with unittest.mock.patch.object(activator.os, "chown"):
                activator.activate(self.stage, self.host, self.command_runner(), self.group_output)
        finally:
            os.umask(old_umask)
        self.assertEqual((self.host / "opt/prism").stat().st_mode & 0o777, 0o755)
        self.assertEqual((self.host / "opt/prism/releases").stat().st_mode & 0o777, 0o755)
        self.assertEqual((self.host / "var/lib/prism").stat().st_mode & 0o777, 0o750)
        self.assertEqual((self.host / "var/lib/prism/models").stat().st_mode & 0o777, 0o750)
        self.assertEqual((self.host / "var/lib/prism/models/bonsai").stat().st_mode & 0o777, 0o750)
        self.assertEqual((self.host / "etc/prism").stat().st_mode & 0o777, 0o750)

    def test_existing_release_permissions_repair_and_rollback_metadata(self):
        with unittest.mock.patch.object(activator.os, "chown"):
            activator.activate(self.stage, self.host, self.command_runner(), self.group_output)
        release = self.host / "opt/prism/releases" / stager.RUNTIME_RELEASE
        os.chmod(release, 0o700)
        os.chmod(release / "llama-server", 0o700)
        with unittest.mock.patch.object(activator.os, "chown"):
            with self.assertRaises(subprocess.CalledProcessError):
                activator.activate(self.stage, self.host, self.command_runner("systemd-tmpfiles"), self.group_output)
        self.assertEqual(release.stat().st_mode & 0o777, 0o700)
        self.assertEqual((release / "llama-server").stat().st_mode & 0o777, 0o700)
        with unittest.mock.patch.object(activator.os, "chown"):
            activator.activate(self.stage, self.host, self.command_runner(), self.group_output)
        self.assertEqual(release.stat().st_mode & 0o777, 0o755)
        self.assertEqual((release / "llama-server").stat().st_mode & 0o777, 0o750)

    def test_ensure_prism_account_requeries_group_after_creation(self):
        group_created = False

        def runner(args, check=False, **kwargs):
            nonlocal group_created
            self.commands.append(list(args))
            if args[:2] == ["getent", "group"]:
                if group_created:
                    return subprocess.CompletedProcess(args, 0, stdout="prism:x:123:\n", stderr="")
                return subprocess.CompletedProcess(args, 2, stdout="", stderr="")
            if args[:2] == ["groupadd", "--system"]:
                group_created = True
                return subprocess.CompletedProcess(args, 0, stdout="", stderr="")
            if args[:2] == ["getent", "passwd"]:
                return subprocess.CompletedProcess(args, 0, stdout="prism:x:123:123:Prism:/nonexistent:/usr/sbin/nologin\n", stderr="")
            return subprocess.CompletedProcess(args, 0, stdout="", stderr="")

        created_group, created_user = activator.ensure_prism_account(runner)
        self.assertTrue(created_group)
        self.assertFalse(created_user)

    def test_held_activation_commits_and_rolls_back_across_phases(self):
        (self.host / "opt/prism/releases").mkdir(parents=True)
        (self.host / "opt/prism/releases/previous").mkdir()
        (self.host / "opt/prism/current").symlink_to("releases/previous")
        target = self.host / "etc/systemd/system/prism.service"
        target.parent.mkdir(parents=True)
        target.write_text("previous unit\n")
        hold_dir = self.root / "held-rollback"

        with unittest.mock.patch.object(activator.os, "chown"):
            activator.activate(
                self.stage,
                self.host,
                self.command_runner(),
                self.group_output,
                hold_dir=hold_dir,
            )
        self.assertTrue((hold_dir / "state.json").is_file())
        self.assertEqual(os.readlink(self.host / "opt/prism/current"), f"releases/{stager.RUNTIME_RELEASE}")

        activator.rollback_held(hold_dir, self.command_runner(), self.group_output)
        self.assertFalse(hold_dir.exists())
        self.assertEqual(os.readlink(self.host / "opt/prism/current"), "releases/previous")
        self.assertEqual(target.read_text(), "previous unit\n")
        self.assertFalse((self.host / "opt/prism/releases" / stager.RUNTIME_RELEASE).exists())

        with unittest.mock.patch.object(activator.os, "chown"):
            activator.activate(
                self.stage,
                self.host,
                self.command_runner(),
                self.group_output,
                hold_dir=hold_dir,
            )
        activator.commit_held(hold_dir, self.command_runner())
        self.assertFalse(hold_dir.exists())
        self.assertEqual(os.readlink(self.host / "opt/prism/current"), f"releases/{stager.RUNTIME_RELEASE}")

    def test_nonempty_prism_cgroup_with_main_pid_zero_refuses_before_mutation(self):
        cgroup_dir = self.host / "sys/fs/cgroup/system.slice/prism.service"
        cgroup_dir.mkdir(parents=True)
        (cgroup_dir / "cgroup.events").write_text("populated 0\n")
        (cgroup_dir / "cgroup.procs").write_text("4321\n")
        with self.assertRaisesRegex(RuntimeError, "not empty"):
            activator.activate(self.stage, self.host, self.command_runner(), self.group_output)
        self.assertEqual(len(self.commands), 1)
        self.assertFalse((self.host / "opt/prism").exists())
        self.assertFalse((self.host / "run/prism-activation.fence").exists())

    def test_nested_descendant_cgroup_with_empty_top_procs_refuses(self):
        cgroup_dir = self.host / "sys/fs/cgroup/system.slice/prism.service"
        child_dir = cgroup_dir / "worker"
        child_dir.mkdir(parents=True)
        (cgroup_dir / "cgroup.events").write_text("populated 1\n")
        (cgroup_dir / "cgroup.procs").write_text("")
        (child_dir / "cgroup.procs").write_text("999\n")
        with self.assertRaisesRegex(RuntimeError, "populated"):
            activator.activate(self.stage, self.host, self.command_runner(), self.group_output)
        self.assertEqual(len(self.commands), 1)

    def test_missing_cgroup_events_on_existing_cgroup_refuses(self):
        cgroup_dir = self.host / "sys/fs/cgroup/system.slice/prism.service"
        cgroup_dir.mkdir(parents=True)
        (cgroup_dir / "cgroup.procs").write_text("")
        with self.assertRaisesRegex(RuntimeError, "cgroup.events"):
            activator.activate(self.stage, self.host, self.command_runner(), self.group_output)

    def test_existing_fence_collision_refuses_and_disarm_refuses_foreign_token(self):
        fence_file = self.host / "run/prism-activation.fence"
        fence_file.parent.mkdir(parents=True)
        fence_file.write_text("token=foreign\n")
        with self.assertRaisesRegex(RuntimeError, "existing Prism activation fence"):
            activator.activate(self.stage, self.host, self.command_runner(), self.group_output)
        with self.assertRaisesRegex(RuntimeError, "foreign Prism activation fence"):
            activator.StartupFence(self.host, token="ours").disarm(self.command_runner())
        self.assertEqual(fence_file.read_text(), "token=foreign\n")

    def test_failed_rollback_held_preserves_hold_dir_and_fence(self):
        hold_dir = self.root / "held-preserve"
        with unittest.mock.patch.object(activator.os, "chown"):
            activator.activate(
                self.stage,
                self.host,
                self.command_runner(),
                self.group_output,
                hold_dir=hold_dir,
            )
        with unittest.mock.patch.object(activator.Transaction, "rollback", side_effect=OSError("disk err")):
            with self.assertRaisesRegex(RuntimeError, "incomplete"):
                activator.rollback_held(hold_dir, self.command_runner(), self.group_output)
        self.assertTrue((hold_dir / "state.json").is_file())
        self.assertTrue((self.host / "run/prism-activation.fence").is_file())

    def test_commit_held_failure_preserves_hold_dir(self):
        hold_dir = self.root / "held-commit-fail"
        with unittest.mock.patch.object(activator.os, "chown"):
            activator.activate(
                self.stage,
                self.host,
                self.command_runner(),
                self.group_output,
                hold_dir=hold_dir,
            )
        with self.assertRaises(subprocess.CalledProcessError):
            activator.commit_held(hold_dir, self.command_runner(fail_on="systemctl"))
        self.assertTrue((hold_dir / "state.json").is_file())

    def test_placement_only_sets_and_releases_gpu_hold(self):
        with unittest.mock.patch.object(activator.os, "chown"):
            activator.activate(
                self.stage,
                self.host,
                self.command_runner(),
                self.group_output,
                placement_only=True,
            )
        marker = self.host / "etc/prism/gpu-validation-hold"
        dropin = self.host / "etc/systemd/system/prism.service.d/80-gpu-validation-hold.conf"
        self.assertTrue(marker.is_file())
        self.assertIn(f"ConditionPathExists=!{marker}", dropin.read_text())
        activator.release_gpu_hold(self.host, self.command_runner())
        self.assertFalse(marker.exists())
        self.assertFalse(dropin.exists())

    def test_start_racing_placement_triggers_rollback_and_cleans_or_retains_fence(self):
        (self.host / "opt/prism/releases").mkdir(parents=True)
        (self.host / "opt/prism/releases/previous").mkdir()
        (self.host / "opt/prism/current").symlink_to("releases/previous")
        show_calls = 0

        def racing_runner(args, check=False, **kwargs):
            nonlocal show_calls
            self.commands.append(list(args))
            if args[:2] == ["getent", "passwd"]:
                return subprocess.CompletedProcess(args, 0, stdout="prism:x:123:123:Prism:/nonexistent:/usr/sbin/nologin\n", stderr="")
            if args[:2] == ["getent", "group"]:
                return subprocess.CompletedProcess(args, 0, stdout="prism:x:123\n", stderr="")
            if args[:4] == ["systemctl", "--no-ask-password", "show", "prism.service"]:
                show_calls += 1
                if show_calls >= 3:
                    return subprocess.CompletedProcess(args, 0, stdout="LoadState=loaded\nActiveState=active\nSubState=running\nMainPID=777\n", stderr="")
                return subprocess.CompletedProcess(args, 0, stdout="LoadState=loaded\nActiveState=inactive\nSubState=dead\nMainPID=0\n", stderr="")
            if args[:4] == ["systemctl", "--no-ask-password", "show", "cortex-api.service"]:
                return subprocess.CompletedProcess(args, 0, stdout="LoadState=loaded\nActiveState=inactive\nSubState=dead\nMainPID=0\n", stderr="")
            return subprocess.CompletedProcess(args, 0, stdout="", stderr="")

        with unittest.mock.patch.object(activator.os, "chown"):
            with self.assertRaisesRegex(RuntimeError, "not quiescent"):
                activator.activate(self.stage, self.host, racing_runner, self.group_output)
        self.assertEqual(os.readlink(self.host / "opt/prism/current"), "releases/previous")
        self.assertFalse((self.host / "opt/prism/releases" / stager.RUNTIME_RELEASE).exists())
        self.assertTrue((self.host / "run/prism-activation.fence").exists())

    def test_interrupt_before_normal_end_leaves_serialized_state_and_backups(self):
        (self.host / "opt/prism/releases").mkdir(parents=True)
        (self.host / "opt/prism/releases/previous").mkdir()
        (self.host / "opt/prism/current").symlink_to("releases/previous")
        hold_dir = self.root / "held-interrupt"
        original_replace_link = activator.Transaction.replace_link

        def interrupt_on_link(tx_self, target, destination):
            original_replace_link(tx_self, target, destination)
            raise KeyboardInterrupt("simulated SIGINT")

        with unittest.mock.patch.object(activator.os, "chown"):
            with unittest.mock.patch.object(activator.Transaction, "replace_link", interrupt_on_link):
                with unittest.mock.patch.object(activator.RuntimePathSnapshot, "restore", side_effect=OSError("restore failed")):
                    with self.assertRaisesRegex(RuntimeError, "incomplete"):
                        activator.activate(
                            self.stage,
                            self.host,
                            self.command_runner(),
                            self.group_output,
                            hold_dir=hold_dir,
                        )
        self.assertTrue((hold_dir / "state.json").is_file())
        self.assertTrue(any((hold_dir / "backups").iterdir()))
        self.assertTrue((self.host / "run/prism-activation.fence").is_file())

    def test_runtime_restore_failure_after_tx_rollback_preserves_backups_and_state(self):
        (self.host / "opt/prism/releases").mkdir(parents=True)
        (self.host / "opt/prism/releases/previous").mkdir()
        (self.host / "opt/prism/current").symlink_to("releases/previous")
        hold_dir = self.root / "held-runtime-fail"
        with unittest.mock.patch.object(activator.os, "chown"):
            activator.activate(
                self.stage,
                self.host,
                self.command_runner(),
                self.group_output,
                hold_dir=hold_dir,
            )
        with unittest.mock.patch.object(activator.RuntimePathSnapshot, "restore", side_effect=OSError("runtime err")):
            with self.assertRaisesRegex(RuntimeError, "incomplete"):
                activator.rollback_held(hold_dir, self.command_runner(), self.group_output)
        self.assertTrue((hold_dir / "state.json").is_file())
        self.assertTrue(any((hold_dir / "backups").iterdir()))
        self.assertTrue((self.host / "run/prism-activation.fence").is_file())

    def test_interrupt_between_group_creation_and_account_return_persists_created_group(self):
        hold_dir = self.root / "held-account-interrupt"
        group_created = False

        def runner(args, check=False, **kwargs):
            nonlocal group_created
            self.commands.append(list(args))
            if args[:3] == ["systemctl", "--no-ask-password", "show"]:
                return subprocess.CompletedProcess(args, 0, stdout="LoadState=loaded\nActiveState=inactive\nSubState=dead\nMainPID=0\n", stderr="")
            if args[:2] == ["getent", "group"]:
                if group_created:
                    return subprocess.CompletedProcess(args, 0, stdout="prism:x:123:\n", stderr="")
                return subprocess.CompletedProcess(args, 2, stdout="", stderr="")
            if args[:2] == ["groupadd", "--system"]:
                group_created = True
                return subprocess.CompletedProcess(args, 0, stdout="", stderr="")
            if args[:2] == ["getent", "passwd"]:
                return subprocess.CompletedProcess(args, 2, stdout="", stderr="")
            if args[0] == "useradd":
                raise KeyboardInterrupt("simulated SIGTERM/SIGINT during useradd")
            return subprocess.CompletedProcess(args, 0, stdout="", stderr="")

        with unittest.mock.patch.object(activator.StartupFence, "disarm", side_effect=OSError("disarm failed")):
            with self.assertRaisesRegex(RuntimeError, "incomplete"):
                activator.activate(
                    self.stage,
                    self.host,
                    runner,
                    self.group_output,
                    hold_dir=hold_dir,
                )
        state = json.loads((hold_dir / "state.json").read_text())
        self.assertTrue(state["created_group"])
        self.assertFalse(state["created_user"])
        self.assertTrue(state["pending_user"])
        self.assertTrue(any(cmd[:2] == ["groupdel", "prism"] for cmd in self.commands))
        self.assertFalse(any(cmd[0] == "userdel" for cmd in self.commands))

    def test_failed_useradd_or_existing_race_refuses_userdel_and_retains_recovery(self):
        hold_dir = self.root / "held-useradd-race"
        group_created = False
        user_exists_now = False

        def runner(args, check=False, **kwargs):
            nonlocal group_created, user_exists_now
            self.commands.append(list(args))
            if args[:3] == ["systemctl", "--no-ask-password", "show"]:
                return subprocess.CompletedProcess(args, 0, stdout="LoadState=loaded\nActiveState=inactive\nSubState=dead\nMainPID=0\n", stderr="")
            if args[:2] == ["getent", "group"]:
                if group_created:
                    return subprocess.CompletedProcess(args, 0, stdout="prism:x:123:\n", stderr="")
                return subprocess.CompletedProcess(args, 2, stdout="", stderr="")
            if args[:2] == ["groupadd", "--system"]:
                group_created = True
                return subprocess.CompletedProcess(args, 0, stdout="", stderr="")
            if args[:2] == ["getent", "passwd"]:
                if user_exists_now:
                    return subprocess.CompletedProcess(args, 0, stdout="prism:x:123:123:Prism:/nonexistent:/usr/sbin/nologin\n", stderr="")
                return subprocess.CompletedProcess(args, 2, stdout="", stderr="")
            if args[0] == "useradd":
                user_exists_now = True
                raise subprocess.CalledProcessError(9, args)
            return subprocess.CompletedProcess(args, 0, stdout="", stderr="")

        with self.assertRaisesRegex(RuntimeError, "refusing destructive userdel"):
            activator.activate(self.stage, self.host, runner, self.group_output, hold_dir=hold_dir)
        self.assertFalse(any(cmd[0] == "userdel" for cmd in self.commands))
        self.assertFalse(any(cmd[0] == "groupdel" for cmd in self.commands))
        state = json.loads((hold_dir / "state.json").read_text())
        self.assertTrue(state["pending_user"])
        self.assertFalse(state["created_user"])
        self.assertTrue((self.host / "run/prism-activation.fence").is_file())

    def test_interrupted_groupadd_refuses_unconfirmed_groupdel_and_retains_fence(self):
        hold_dir = self.root / "held-groupadd-interrupt"
        group_exists_now = False

        def runner(args, check=False, **kwargs):
            nonlocal group_exists_now
            self.commands.append(list(args))
            if args[:3] == ["systemctl", "--no-ask-password", "show"]:
                return subprocess.CompletedProcess(args, 0, stdout="LoadState=loaded\nActiveState=inactive\nSubState=dead\nMainPID=0\n", stderr="")
            if args[:2] == ["getent", "group"]:
                if group_exists_now:
                    return subprocess.CompletedProcess(args, 0, stdout="prism:x:123:\n", stderr="")
                return subprocess.CompletedProcess(args, 2, stdout="", stderr="")
            if args[:2] == ["groupadd", "--system"]:
                group_exists_now = True
                raise KeyboardInterrupt("interrupted during groupadd")
            return subprocess.CompletedProcess(args, 0, stdout="", stderr="")

        with self.assertRaisesRegex(RuntimeError, "refusing destructive groupdel"):
            activator.activate(self.stage, self.host, runner, self.group_output, hold_dir=hold_dir)
        self.assertFalse(any(cmd[0] == "groupdel" for cmd in self.commands))
        state = json.loads((hold_dir / "state.json").read_text())
        self.assertTrue(state["pending_group"])
        self.assertFalse(state["created_group"])
        self.assertTrue((self.host / "run/prism-activation.fence").is_file())

    def test_interrupt_during_fence_arm_retains_fence_token_in_state(self):
        hold_dir = self.root / "held-fence-interrupt"

        def runner(args, check=False, **kwargs):
            self.commands.append(list(args))
            if args[:3] == ["systemctl", "--no-ask-password", "show"]:
                return subprocess.CompletedProcess(args, 0, stdout="LoadState=loaded\nActiveState=inactive\nSubState=dead\nMainPID=0\n", stderr="")
            if args == ["systemctl", "daemon-reload"]:
                raise KeyboardInterrupt("interrupted during daemon-reload")
            return subprocess.CompletedProcess(args, 0, stdout="", stderr="")

        with unittest.mock.patch.object(activator.StartupFence, "disarm", side_effect=OSError("disarm blocked")):
            with self.assertRaisesRegex(RuntimeError, "incomplete"):
                activator.activate(
                    self.stage,
                    self.host,
                    runner,
                    self.group_output,
                    hold_dir=hold_dir,
                )
        state = json.loads((hold_dir / "state.json").read_text())
        fence_text = (self.host / "run/prism-activation.fence").read_text()
        self.assertEqual(fence_text, f"token={state['fence_token']}\n")


if __name__ == "__main__":
    unittest.main()
