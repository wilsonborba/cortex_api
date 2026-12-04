#!/usr/bin/env python3
"""Install the verified Prism host files without enabling or starting the service."""
import argparse
import base64
import importlib.util
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import uuid

ROOT = Path(__file__).resolve().parents[1]
STAGER_PATH = ROOT / "scripts/stage_prism.py"
SPEC = importlib.util.spec_from_file_location("stage_prism", STAGER_PATH)
stager = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(stager)


def parse_unit_status(output):
    fields = {}
    for line in output.splitlines():
        if "=" in line:
            key, value = line.split("=", 1)
            fields[key.strip()] = value.strip()
    required = {"LoadState", "ActiveState", "SubState", "MainPID"}
    if not required.issubset(fields):
        raise RuntimeError("systemd Prism status is incomplete")
    try:
        main_pid = int(fields["MainPID"])
    except ValueError as error:
        raise RuntimeError("systemd Prism MainPID is invalid") from error
    return fields, main_pid


def _read_cgroup_events_populated(events_file):
    if events_file.is_symlink():
        raise RuntimeError(f"cgroup events path cannot be a symlink: {events_file}")
    if not events_file.is_file():
        raise RuntimeError(f"missing cgroup.events proof: {events_file}")
    try:
        lines = events_file.read_text().splitlines()
    except OSError as error:
        raise RuntimeError(f"could not read cgroup events {events_file}: {error}") from error
    for line in lines:
        parts = line.split()
        if len(parts) == 2 and parts[0] == "populated":
            if parts[1] == "0":
                return
            raise RuntimeError(f"cgroup subtree {events_file.parent} is populated: {line}")
    raise RuntimeError(f"cgroup.events missing populated field: {events_file}")


def _cgroup_subtree_empty(cgroup_dir, require_present=False):
    if cgroup_dir.is_symlink():
        raise RuntimeError(f"cgroup path cannot be a symlink: {cgroup_dir}")
    if not cgroup_dir.exists():
        if require_present:
            raise RuntimeError(f"missing cgroup directory for active/lingering cgroup: {cgroup_dir}")
        return
    if not cgroup_dir.is_dir():
        raise RuntimeError(f"cgroup path is not a directory: {cgroup_dir}")
    _read_cgroup_events_populated(cgroup_dir / "cgroup.events")
    for raw_dir, dirnames, filenames in os.walk(cgroup_dir, followlinks=False):
        current = Path(raw_dir)
        for name in dirnames:
            child = current / name
            if child.is_symlink():
                raise RuntimeError(f"cgroup child cannot be a symlink: {child}")
        for name in filenames:
            entry = current / name
            if entry.is_symlink():
                raise RuntimeError(f"cgroup entry cannot be a symlink: {entry}")
        procs_file = current / "cgroup.procs"
        if procs_file.is_symlink():
            raise RuntimeError(f"cgroup procs path cannot be a symlink: {procs_file}")
        if not procs_file.is_file():
            raise RuntimeError(f"missing cgroup procs proof: {procs_file}")
        try:
            pids = procs_file.read_text().split()
        except OSError as error:
            raise RuntimeError(f"could not read cgroup procs {procs_file}: {error}") from error
        if pids:
            raise RuntimeError(f"cgroup {current} is not empty: PIDs={','.join(pids)}")
        events_file = current / "cgroup.events"
        if events_file.exists() or events_file.is_symlink():
            _read_cgroup_events_populated(events_file)


def assert_unit_quiescent(unit_name, run=subprocess.run, filesystem_root=Path("/")):
    result = run([
        "systemctl", "--no-ask-password", "show", unit_name,
        "--property=LoadState,ActiveState,SubState,MainPID,ControlGroup,InvocationID",
    ], check=False, capture_output=True, text=True)
    if result.returncode != 0:
        raise RuntimeError(f"could not query {unit_name} quiescence")
    fields, main_pid = parse_unit_status(result.stdout)
    inactive = fields["ActiveState"] in {"inactive", "failed"} or fields["LoadState"] == "not-found"
    if not inactive or main_pid != 0:
        raise RuntimeError(f"{unit_name} is not quiescent: {fields['ActiveState']}/{fields['SubState']} MainPID={main_pid}")
    cgroup_fs = filesystem_root / "sys/fs/cgroup"
    pinned_cgroup = cgroup_fs / "system.slice" / unit_name
    _cgroup_subtree_empty(pinned_cgroup, require_present=False)
    control_group = fields.get("ControlGroup", "").strip()
    if control_group:
        if not control_group.startswith("/"):
            raise RuntimeError(f"unexpected ControlGroup path for {unit_name}: {control_group}")
        reported_cgroup = cgroup_fs / control_group.lstrip("/")
        _cgroup_subtree_empty(reported_cgroup, require_present=cgroup_fs.is_dir())


def assert_prism_quiescent(run=subprocess.run, filesystem_root=Path("/")):
    assert_unit_quiescent("prism.service", run=run, filesystem_root=filesystem_root)


class StartupFence:
    """Blocks on-demand or manual prism.service starts with an exclusive token."""

    def __init__(self, filesystem_root, token=None):
        self.root = Path(filesystem_root)
        self.token = token or uuid.uuid4().hex
        self.fence_file = self.root / "run/prism-activation.fence"
        self.dropin_dir = self.root / "run/systemd/system/prism.service.d"
        self.dropin_file = self.dropin_dir / "99-activation-fence.conf"

    @staticmethod
    def _write_exclusive(path, content):
        flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL
        if hasattr(os, "O_NOFOLLOW"):
            flags |= os.O_NOFOLLOW
        fd = os.open(path, flags, 0o644)
        try:
            with os.fdopen(fd, "w", encoding="utf-8") as stream:
                stream.write(content)
        except Exception:
            try:
                path.unlink()
            except OSError:
                pass
            raise

    def assert_clear(self):
        for path in (self.fence_file, self.dropin_file):
            if path.exists() or path.is_symlink():
                raise RuntimeError(f"existing Prism activation fence blocks activation: {path}")

    def arm(self, run=subprocess.run):
        self.assert_clear()
        self.fence_file.parent.mkdir(parents=True, exist_ok=True)
        self.dropin_dir.mkdir(parents=True, exist_ok=True)
        try:
            self._write_exclusive(self.fence_file, f"token={self.token}\n")
            self._write_exclusive(
                self.dropin_file,
                f"# token={self.token}\n[Unit]\nConditionPathExists=!{self.fence_file}\n",
            )
            run(["systemctl", "daemon-reload"], check=True)
        except Exception:
            try:
                self.disarm(run, check_reload=False)
            except Exception:
                pass
            raise

    def disarm(self, run=subprocess.run, check_reload=True):
        if self.fence_file.exists() or self.fence_file.is_symlink():
            if self.fence_file.is_symlink() or self.fence_file.read_text() != f"token={self.token}\n":
                raise RuntimeError(f"refusing to remove foreign Prism activation fence: {self.fence_file}")
        if self.dropin_file.exists() or self.dropin_file.is_symlink():
            if self.dropin_file.is_symlink() or not self.dropin_file.read_text().startswith(f"# token={self.token}\n"):
                raise RuntimeError(f"refusing to remove foreign Prism activation drop-in: {self.dropin_file}")
        if self.dropin_file.exists():
            self.dropin_file.unlink()
        if self.dropin_dir.is_dir() and not any(self.dropin_dir.iterdir()):
            self.dropin_dir.rmdir()
        if self.fence_file.exists():
            self.fence_file.unlink()
        run(["systemctl", "daemon-reload"], check=check_reload)


class RuntimePathSnapshot:
    """Reversible state for the two fixed tmpfiles-managed runtime paths."""

    def __init__(self, directory, selector):
        self.directory = Path(directory)
        self.selector = Path(selector)
        self.directory_state = self._capture(self.directory)
        self.selector_state = self._capture(self.selector)

    @staticmethod
    def _capture(path):
        if path.is_symlink():
            raise RuntimeError(f"tmpfiles-managed path cannot be a symlink: {path}")
        if not path.exists():
            return None
        info = path.lstat()
        if path.is_file():
            kind, content = "file", path.read_bytes()
        elif path.is_dir():
            kind, content = "directory", None
        else:
            raise RuntimeError(f"unsupported tmpfiles-managed path type: {path}")
        return kind, content, info.st_mode & 0o7777, info.st_uid, info.st_gid

    @staticmethod
    def _remove_if_created(path):
        if path.is_symlink() or (path.exists() and not path.is_dir()):
            path.unlink()
        elif path.is_dir():
            path.rmdir()

    @staticmethod
    def _restore(path, state):
        if state is None:
            RuntimePathSnapshot._remove_if_created(path)
            return
        kind, content, mode, uid, gid = state
        if kind == "directory":
            if path.is_symlink() or (path.exists() and not path.is_dir()):
                path.unlink()
            path.mkdir(parents=True, exist_ok=True)
            os.chmod(path, mode)
            os.chown(path, uid, gid)
            return
        if path.is_dir() and not path.is_symlink():
            path.rmdir()
        elif path.exists() or path.is_symlink():
            path.unlink()
        tmp = path.with_name(f".{path.name}.restore-{uuid.uuid4().hex}")
        try:
            tmp.write_bytes(content)
            os.chmod(tmp, mode)
            os.chown(tmp, uid, gid)
            os.replace(tmp, path)
        finally:
            if tmp.exists() or tmp.is_symlink():
                tmp.unlink()

    def restore(self):
        self._restore(self.selector, self.selector_state)
        self._restore(self.directory, self.directory_state)

    def export_state(self):
        def dump_state(state):
            if state is None:
                return None
            kind, content, mode, uid, gid = state
            encoded = base64.b64encode(content).decode("ascii") if content is not None else None
            return [kind, encoded, mode, uid, gid]

        return {
            "directory": str(self.directory),
            "selector": str(self.selector),
            "directory_state": dump_state(self.directory_state),
            "selector_state": dump_state(self.selector_state),
        }

    @classmethod
    def from_state(cls, payload):
        def load_state(state):
            if state is None:
                return None
            kind, encoded, mode, uid, gid = state
            content = base64.b64decode(encoded) if encoded is not None else None
            return kind, content, mode, uid, gid

        instance = cls.__new__(cls)
        instance.directory = Path(payload["directory"])
        instance.selector = Path(payload["selector"])
        instance.directory_state = load_state(payload["directory_state"])
        instance.selector_state = load_state(payload["selector_state"])
        return instance


def _remove_tree_strict(path):
    target = Path(path)
    if target.is_symlink() or target.is_file():
        target.unlink()
    elif os.path.lexists(target):
        shutil.rmtree(target)
    if os.path.lexists(target):
        raise RuntimeError(f"cleanup path still exists after removal: {target}")


class Transaction:
    def __init__(self, check_output=subprocess.check_output, hold_dir=None, on_change=None):
        self.backups = {}
        self.metadata = {}
        self.created_dirs = []
        self.temp_paths = []
        self.check_output = check_output
        self.hold_dir = Path(hold_dir) if hold_dir is not None else None
        self.on_change = on_change
        self.backup_counter = 0
        if self.hold_dir is not None:
            (self.hold_dir / "backups").mkdir(parents=True, exist_ok=True)

    def _notify_change(self):
        if self.on_change is not None:
            self.on_change()

    def mkdir(self, path, mode, group=None):
        self.remember_metadata(path)
        missing = []
        current = path
        while not current.exists() and not current.is_symlink():
            missing.append(current)
            current = current.parent
        # Write-ahead directory intent before mkdir so interrupts cannot orphan untracked paths.
        if missing:
            self.created_dirs.extend(reversed(missing))
            self._notify_change()
        path.mkdir(parents=True, exist_ok=True)
        os.chmod(path, mode)
        if group is not None:
            gid = int(self.check_output(["getent", "group", group], text=True).split(":")[2])
            os.chown(path, 0, gid)

    def remember_metadata(self, path):
        if path.exists() and not path.is_symlink() and path not in self.metadata:
            old = path.stat()
            self.metadata[path] = (old.st_mode & 0o7777, old.st_uid, old.st_gid)
            self._notify_change()

    def ensure_parent(self, path):
        missing = []
        current = path
        while not current.exists() and not current.is_symlink():
            missing.append(current)
            current = current.parent
        if missing:
            self.created_dirs.extend(reversed(missing))
            self._notify_change()
        path.mkdir(parents=True, exist_ok=True)

    def backup(self, path):
        if path in self.backups:
            return
        if not path.exists() and not path.is_symlink():
            self.backups[path] = None
            self._notify_change()
            return
        if self.hold_dir is not None:
            backup_root = self.hold_dir / "backups" / str(self.backup_counter)
            self.backup_counter += 1
            backup_root.mkdir(parents=True, exist_ok=True)
        else:
            backup_root = Path(tempfile.mkdtemp(prefix="prism-rollback-"))
        self.temp_paths.append(backup_root)
        saved = backup_root / "saved"
        if path.is_symlink():
            saved.symlink_to(os.readlink(path))
        elif path.is_dir():
            shutil.copytree(path, saved, symlinks=True)
        else:
            shutil.copy2(path, saved)
        old = path.lstat()
        self.backups[path] = (saved, old.st_mode & 0o7777, old.st_uid, old.st_gid)
        self._notify_change()

    @staticmethod
    def temporary_sibling(path):
        return path.with_name(f".{path.name}.prism-new-{uuid.uuid4().hex}")

    def replace_file(self, source, destination, mode, group=None):
        self.ensure_parent(destination.parent)
        self.backup(destination)
        tmp = self.temporary_sibling(destination)
        try:
            shutil.copy2(source, tmp)
            os.chmod(tmp, mode)
            if group is not None:
                gid = int(self.check_output(["getent", "group", group], text=True).split(":")[2])
                os.chown(tmp, 0, gid)
            os.replace(tmp, destination)
        finally:
            if tmp.exists() or tmp.is_symlink():
                tmp.unlink()

    def replace_text(self, content, destination, mode, group=None):
        self.ensure_parent(destination.parent)
        self.backup(destination)
        tmp = self.temporary_sibling(destination)
        try:
            tmp.write_text(content, encoding="utf-8")
            os.chmod(tmp, mode)
            if group is not None:
                gid = int(self.check_output(["getent", "group", group], text=True).split(":")[2])
                os.chown(tmp, 0, gid)
            os.replace(tmp, destination)
        finally:
            if tmp.exists() or tmp.is_symlink():
                tmp.unlink()

    def replace_link(self, target, destination):
        self.ensure_parent(destination.parent)
        self.backup(destination)
        tmp = self.temporary_sibling(destination)
        try:
            tmp.symlink_to(target)
            os.replace(tmp, destination)
        finally:
            if tmp.exists() or tmp.is_symlink():
                tmp.unlink()

    def _preflight_backups(self):
        for path, saved_state in self.backups.items():
            if saved_state is None:
                continue
            saved, _mode, _uid, _gid = saved_state
            if not os.path.lexists(saved):
                raise RuntimeError(f"missing Prism rollback backup for {path}: {saved}")
            if saved.is_symlink():
                os.readlink(saved)
            elif saved.is_dir():
                with os.scandir(saved):
                    pass
            elif saved.is_file():
                with saved.open("rb") as handle:
                    handle.read(1)
            else:
                raise RuntimeError(f"unsupported Prism rollback backup type for {path}: {saved}")

    def rollback(self, clean_backups=True):
        self._preflight_backups()
        for path, saved_state in reversed(list(self.backups.items())):
            if path.is_dir() and not path.is_symlink():
                shutil.rmtree(path)
            elif path.exists() or path.is_symlink():
                path.unlink()
            if saved_state is not None:
                saved, mode, uid, gid = saved_state
                path.parent.mkdir(parents=True, exist_ok=True)
                if saved.is_dir() and not saved.is_symlink():
                    shutil.copytree(saved, path, symlinks=True)
                elif saved.is_symlink():
                    path.symlink_to(os.readlink(saved))
                else:
                    shutil.copy2(saved, path)
                if not path.is_symlink():
                    os.chmod(path, mode)
                    os.chown(path, uid, gid)
        for path, (mode, uid, gid) in self.metadata.items():
            if path.exists() and not path.is_symlink():
                os.chmod(path, mode)
                os.chown(path, uid, gid)
        for path in reversed(self.created_dirs):
            try:
                path.rmdir()
            except OSError:
                pass
        if clean_backups:
            self.discard_backups()

    def discard_backups(self):
        remaining = []
        errors = []
        for path in self.temp_paths:
            try:
                _remove_tree_strict(path)
            except Exception as error:
                remaining.append(path)
                errors.append(f"{path}: {error}")
        self.temp_paths = remaining
        if errors:
            raise RuntimeError("failed to remove Prism rollback backup(s): " + "; ".join(errors))

    def commit(self):
        self.discard_backups()

    def export_state(self):
        backups = []
        for path, saved_state in self.backups.items():
            if saved_state is None:
                backups.append([str(path), None])
            else:
                saved, mode, uid, gid = saved_state
                backups.append([str(path), [str(saved), mode, uid, gid]])
        return {
            "backups": backups,
            "metadata": [[str(path), list(vals)] for path, vals in self.metadata.items()],
            "created_dirs": [str(path) for path in self.created_dirs],
            "temp_paths": [str(path) for path in self.temp_paths],
        }

    @classmethod
    def from_state(cls, payload, check_output=subprocess.check_output):
        tx = cls(check_output=check_output)
        for raw_path, raw_saved in payload["backups"]:
            path = Path(raw_path)
            if raw_saved is None:
                tx.backups[path] = None
            else:
                saved, mode, uid, gid = raw_saved
                tx.backups[path] = (Path(saved), mode, uid, gid)
        for raw_path, vals in payload["metadata"]:
            tx.metadata[Path(raw_path)] = tuple(vals)
        tx.created_dirs = [Path(path) for path in payload["created_dirs"]]
        tx.temp_paths = [Path(path) for path in payload["temp_paths"]]
        return tx


def prism_gid(check_output=subprocess.check_output):
    return int(check_output(["getent", "group", "prism"], text=True).split(":")[2])


def apply_release_permissions(release_dir, gid, tx=None):
    if tx is not None:
        tx.remember_metadata(release_dir)
    os.chmod(release_dir, 0o755)
    os.chown(release_dir, 0, gid)
    for path in release_dir.iterdir():
        if path.is_symlink():
            continue
        if tx is not None:
            tx.remember_metadata(path)
        os.chown(path, 0, gid)
        os.chmod(path, 0o750 if path.name == "llama-server" else 0o640)


def _verify_group_entry(stdout):
    fields = stdout.strip().split(":")
    if len(fields) < 3 or fields[0] != "prism" or not fields[2].isdigit():
        raise RuntimeError("prism group entry does not match dedicated group contract")
    return fields


def _verify_passwd_entry(stdout, gid):
    fields = stdout.strip().split(":")
    if (len(fields) < 7 or fields[0] != "prism" or fields[3] != gid
            or fields[5] != "/nonexistent" or fields[6] != "/usr/sbin/nologin"):
        raise RuntimeError("prism account does not match dedicated service account contract")
    return fields


def ensure_prism_account(run=subprocess.run, on_state=None):
    created_group = False
    created_user = False
    pending_group = False
    pending_user = False

    def emit():
        if on_state is not None:
            on_state(created_group, created_user, pending_group, pending_user)

    groups = run(["getent", "group", "prism"], check=False, capture_output=True, text=True)
    if groups.returncode:
        pending_group = True
        emit()
        run(["groupadd", "--system", "prism"], check=True)
        groups = run(["getent", "group", "prism"], check=True, capture_output=True, text=True)
        group_fields = _verify_group_entry(groups.stdout)
        created_group = True
        pending_group = False
        emit()
    else:
        group_fields = _verify_group_entry(groups.stdout)
    gid = group_fields[2]
    try:
        users = run(["getent", "passwd", "prism"], check=False, capture_output=True, text=True)
        if users.returncode:
            pending_user = True
            emit()
            run(["useradd", "--system", "--gid", "prism", "--home-dir", "/nonexistent", "--shell", "/usr/sbin/nologin", "prism"], check=True)
            created_users = run(["getent", "passwd", "prism"], check=True, capture_output=True, text=True)
            _verify_passwd_entry(created_users.stdout, gid)
            created_user = True
            pending_user = False
            emit()
        else:
            _verify_passwd_entry(users.stdout, gid)
    except BaseException:
        if on_state is None and created_group:
            run(["groupdel", "prism"], check=False)
        raise
    return created_group, created_user


def _cleanup_account_state(run, created_group, created_user, pending_group, pending_user, rollback_errors):
    user_uncertain = False
    if created_user:
        res = run(["userdel", "prism"], check=False, capture_output=True, text=True)
        if res.returncode != 0:
            chk = run(["getent", "passwd", "prism"], check=False, capture_output=True, text=True)
            if chk.returncode != 2:
                rollback_errors.append("failed to remove confirmed prism user during rollback")
                user_uncertain = True
    elif pending_user:
        chk = run(["getent", "passwd", "prism"], check=False, capture_output=True, text=True)
        if chk.returncode == 0:
            rollback_errors.append("unconfirmed pending prism user exists; refusing destructive userdel")
            user_uncertain = True
        elif chk.returncode != 2:
            rollback_errors.append("could not verify pending prism user status; retaining recovery state")
            user_uncertain = True

    if user_uncertain:
        if pending_group and not created_group:
            rollback_errors.append("unconfirmed pending prism group requires inspection alongside user")
        return

    if created_group:
        res = run(["groupdel", "prism"], check=False, capture_output=True, text=True)
        if res.returncode != 0:
            chk = run(["getent", "group", "prism"], check=False, capture_output=True, text=True)
            if chk.returncode != 2:
                rollback_errors.append("failed to remove confirmed prism group during rollback")
    elif pending_group:
        chk = run(["getent", "group", "prism"], check=False, capture_output=True, text=True)
        if chk.returncode == 0:
            rollback_errors.append("unconfirmed pending prism group exists; refusing destructive groupdel")
        elif chk.returncode != 2:
            rollback_errors.append("could not verify pending prism group status; retaining recovery state")


def assert_safe_destination(path, filesystem_root, allow_leaf_symlink=False):
    if filesystem_root.is_symlink():
        raise RuntimeError("activation filesystem root cannot be a symlink")
    relative = path.relative_to(filesystem_root)
    cursor = filesystem_root
    for component in relative.parts[:-1]:
        cursor = cursor / component
        if cursor.is_symlink():
            raise RuntimeError(f"activation path contains a symlinked parent: {cursor}")
    if path.is_symlink() and not allow_leaf_symlink:
        raise RuntimeError(f"activation destination cannot be a symlink: {path}")


_HOLD_PHASES = ("mutating_or_held", "commit_cleanup", "rollback_cleanup")


def _fsync_dir(directory):
    dir_fd = os.open(directory, os.O_RDONLY)
    try:
        os.fsync(dir_fd)
    finally:
        os.close(dir_fd)


def _write_hold_state(
    hold_path,
    filesystem_root,
    fence_token,
    tx,
    runtime_paths,
    created_group,
    created_user,
    pending_group=False,
    pending_user=False,
    phase="mutating_or_held",
):
    if hold_path is None:
        return
    if phase not in _HOLD_PHASES:
        raise ValueError(f"unsupported Prism hold journal phase: {phase}")
    hold_path.mkdir(parents=True, exist_ok=True)
    state_file = hold_path / "state.json"
    tmp_state = hold_path / f".state.{uuid.uuid4().hex}.tmp"
    payload = {
        "phase": phase,
        "filesystem_root": str(filesystem_root),
        "fence_token": fence_token,
        "tx": tx.export_state(),
        "runtime_paths": runtime_paths.export_state(),
        "created_group": created_group,
        "created_user": created_user,
        "pending_group": pending_group,
        "pending_user": pending_user,
    }
    encoded = json.dumps(payload).encode("utf-8")
    fd = os.open(tmp_state, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    try:
        view = memoryview(encoded)
        written = 0
        while written < len(view):
            written += os.write(fd, view[written:])
        os.fsync(fd)
    finally:
        os.close(fd)
    os.replace(tmp_state, state_file)
    _fsync_dir(hold_path)


def _load_and_validate_hold_state(hold_path):
    if hold_path.is_symlink() or not hold_path.is_dir():
        raise RuntimeError(f"refusing unsafe Prism hold recovery; invalid hold directory: {hold_path}")
    state_file = hold_path / "state.json"
    if state_file.is_symlink() or not state_file.is_file():
        raise RuntimeError(f"refusing unsafe Prism hold recovery; missing or invalid journal: {state_file}")
    try:
        payload = json.loads(state_file.read_text(encoding="utf-8"))
    except Exception as error:
        raise RuntimeError(f"refusing unsafe Prism hold recovery; corrupt journal {state_file}: {error}") from error
    if not isinstance(payload, dict):
        raise RuntimeError(f"refusing unsafe Prism hold recovery; journal must be a JSON object: {state_file}")
    phase = payload.get("phase")
    if phase not in _HOLD_PHASES:
        raise RuntimeError(f"refusing unsafe Prism hold recovery; unknown or missing journal phase: {phase!r}")
    fs_root = payload.get("filesystem_root")
    token = payload.get("fence_token")
    if not isinstance(fs_root, str) or not fs_root or not isinstance(token, str) or not token:
        raise RuntimeError("refusing unsafe Prism hold recovery; missing filesystem_root or fence_token in journal")
    tx_state = payload.get("tx")
    rt_state = payload.get("runtime_paths")
    if not isinstance(tx_state, dict) or not isinstance(rt_state, dict):
        raise RuntimeError("refusing unsafe Prism hold recovery; missing tx or runtime_paths in journal")
    for list_key in ("backups", "metadata", "created_dirs", "temp_paths"):
        if not isinstance(tx_state.get(list_key), list):
            raise RuntimeError(f"refusing unsafe Prism hold recovery; invalid tx.{list_key} in journal")
    return payload


def _remove_hold_journal_last(hold_path, tx=None):
    if tx is not None:
        tx.discard_backups()
    backups_dir = hold_path / "backups"
    if os.path.lexists(backups_dir):
        _remove_tree_strict(backups_dir)
    if (tx is not None and tx.temp_paths) or os.path.lexists(backups_dir):
        raise RuntimeError(f"Prism hold backup cleanup was incomplete before journal removal: {hold_path}")
    _remove_tree_strict(hold_path)
    if hold_path.parent.is_dir():
        _fsync_dir(hold_path.parent)


class _SignalInterrupt(BaseException):
    pass


def _run_whole_recovery(
    tx,
    runtime_paths,
    run,
    created_group,
    created_user,
    pending_group,
    pending_user,
    rollback_errors,
):
    try:
        tx._preflight_backups()
    except Exception as preflight_error:
        rollback_errors.append(str(preflight_error))
        return
    for rollback in (lambda: tx.rollback(clean_backups=False), runtime_paths.restore):
        try:
            rollback()
        except Exception as rollback_error:
            rollback_errors.append(str(rollback_error))
    run(["systemctl", "daemon-reload"], check=False)
    _cleanup_account_state(
        run,
        created_group,
        created_user,
        pending_group,
        pending_user,
        rollback_errors,
    )


def activate(staged, filesystem_root=Path("/"), run=subprocess.run, check_output=subprocess.check_output, hold_dir=None, expected_cortex_user=None, placement_only=False, recovery_status=None):
    if recovery_status is not None:
        recovery_status["state"] = "pre_mutation"
    stager.verify_staged(staged, cortex_user=expected_cortex_user)
    staged = staged.resolve(strict=True)
    if os.geteuid() != 0 and filesystem_root == Path("/"):
        raise PermissionError("Prism activation requires administrator rights")
    assert_prism_quiescent(run, filesystem_root=filesystem_root)
    hold_path = Path(hold_dir) if hold_dir is not None else None
    host = lambda path: filesystem_root / path.lstrip("/")
    stage_manifest = stager.load_manifest()
    release_name = stage_manifest["release"]
    release_src = staged / "releases" / release_name
    release_dst = host(f"/opt/prism/releases/{release_name}")
    models_src = staged / "models/bonsai"
    system_src = staged / "system"
    fence = StartupFence(filesystem_root)
    gpu_hold_marker = host("/etc/prism/gpu-validation-hold")
    gpu_hold_dropin = host("/etc/systemd/system/prism.service.d/80-gpu-validation-hold.conf")
    destinations = [
        (host("/opt/prism"), False),
        (host("/opt/prism/releases"), False), (release_dst, False),
        (host("/opt/prism/current"), True),
        (host("/var/lib/prism"), False), (host("/var/lib/prism/models"), False),
        (host("/var/lib/prism/models/bonsai"), False),
        (host("/etc/prism"), False),
        (host("/etc/prism/manifest.json"), False), (host("/etc/prism/runtime-manifest.json"), False),
        (host("/etc/systemd/system/prism.service"), False),
        (host("/usr/local/bin/prism-launch"), False),
        (host("/etc/tmpfiles.d/prism.conf"), False),
        (host("/etc/polkit-1/rules.d/49-prism-systemd.rules"), False),
        (host("/run/prism"), False), (host("/run/prism/profile"), False),
        (fence.fence_file, False), (fence.dropin_dir, False), (fence.dropin_file, False),
        (gpu_hold_marker, False), (gpu_hold_dropin.parent, False), (gpu_hold_dropin, False),
        (host("/var/lib/prism/models/bonsai") / next(iter(stager.MODELS)), False),
        (host("/var/lib/prism/models/bonsai") / list(stager.MODELS)[1], False),
    ]
    for destination, allow_symlink in destinations:
        assert_safe_destination(destination, filesystem_root, allow_symlink)
    fence.assert_clear()
    assert_unit_quiescent("cortex-api.service", run=run, filesystem_root=filesystem_root)
    runtime_paths = RuntimePathSnapshot(host("/run/prism"), host("/run/prism/profile"))
    fence_armed = False
    commit_cleanup_started = False
    created_group = False
    created_user = False
    pending_group = False
    pending_user = False

    def persist_state(phase="mutating_or_held"):
        _write_hold_state(
            hold_path,
            filesystem_root,
            fence.token,
            tx,
            runtime_paths,
            created_group,
            created_user,
            pending_group,
            pending_user,
            phase=phase,
        )

    def update_account_state(group_owned, user_owned, group_pend, user_pend):
        nonlocal created_group, created_user, pending_group, pending_user
        created_group = group_owned
        created_user = user_owned
        pending_group = group_pend
        pending_user = user_pend
        persist_state()

    tx = Transaction(check_output, hold_dir=hold_path, on_change=persist_state if hold_path is not None else None)
    prior_signals = {}
    if threading.current_thread() is threading.main_thread():
        def handle_signal(signum, _frame):
            raise _SignalInterrupt(f"Prism activation interrupted by signal {signum}")

        for sig_name in ("SIGTERM", "SIGHUP"):
            sig = getattr(signal, sig_name, None)
            if sig is not None:
                prior_signals[sig] = signal.signal(sig, handle_signal)
    try:
        # Write-ahead fence token and account/dir intents before mutating host paths or accounts.
        fence_armed = True
        if recovery_status is not None:
            recovery_status["state"] = "mutating_or_holding"
        persist_state()
        fence.arm(run)
        assert_prism_quiescent(run, filesystem_root=filesystem_root)
        assert_unit_quiescent("cortex-api.service", run=run, filesystem_root=filesystem_root)
        created_group, created_user = ensure_prism_account(
            run,
            on_state=update_account_state if hold_path is not None else None,
        )
        persist_state()
        gid = prism_gid(check_output)
        for directory, mode, group in (
            (host("/opt/prism"), 0o755, "prism"),
            (host("/opt/prism/releases"), 0o755, "prism"),
            (host("/var/lib/prism"), 0o750, "prism"),
            (host("/var/lib/prism/models"), 0o750, "prism"),
            (host("/var/lib/prism/models/bonsai"), 0o750, "prism"),
            (host("/etc/prism"), 0o750, "prism"),
        ):
            tx.mkdir(directory, mode, group)
        if release_dst.exists():
            stager.check_runtime(release_dst, stage_manifest["entries"])
            apply_release_permissions(release_dst, gid, tx=tx)
        else:
            tx.backup(release_dst)
            tmp = tx.temporary_sibling(release_dst)
            try:
                shutil.copytree(release_src, tmp, symlinks=True)
                apply_release_permissions(tmp, gid)
                os.replace(tmp, release_dst)
            finally:
                if tmp.exists() or tmp.is_symlink():
                    shutil.rmtree(tmp, ignore_errors=True)
        for name, (_, expected_sha) in stager.MODELS.items():
            source = models_src / name
            target = host(f"/var/lib/prism/models/bonsai/{name}")
            if target.exists():
                if target.is_symlink() or stager.digest(target) != expected_sha:
                    raise RuntimeError(f"existing Prism model conflicts with pinned asset: {name}")
                tx.remember_metadata(target)
                os.chmod(target, 0o640)
                os.chown(target, 0, gid)
                continue
            tx.backup(target)
            tmp = tx.temporary_sibling(target)
            try:
                shutil.copy2(source, tmp)
                os.chmod(tmp, 0o640)
                os.chown(tmp, 0, gid)
                os.replace(tmp, target)
            finally:
                if tmp.exists() or tmp.is_symlink():
                    tmp.unlink()
        for name in ("manifest.json", "runtime-manifest.json"):
            tx.replace_file(system_src / name, host(f"/etc/prism/{name}"), 0o640, "prism")
        for name, (target, mode) in stager.DEPLOYMENTS.items():
            tx.replace_file(system_src / name, host(target), mode)
        tx.replace_link(f"releases/{release_name}", host("/opt/prism/current"))
        if placement_only:
            tx.replace_text("GPU validation gate pending\n", gpu_hold_marker, 0o640, "prism")
            tx.replace_text(
                f"[Unit]\nConditionPathExists=!{gpu_hold_marker}\n",
                gpu_hold_dropin,
                0o644,
            )
        run(["systemctl", "daemon-reload"], check=True)
        # Create only the runtime profile directory and selector; never start or enable Prism.
        run(["systemd-tmpfiles", "--create", str(host("/etc/tmpfiles.d/prism.conf"))], check=True)
        assert_prism_quiescent(run, filesystem_root=filesystem_root)
        assert_unit_quiescent("cortex-api.service", run=run, filesystem_root=filesystem_root)
        if hold_path is not None:
            persist_state()
            if recovery_status is not None:
                recovery_status["state"] = "held"
        else:
            commit_cleanup_started = True
            if recovery_status is not None:
                recovery_status["state"] = "committed_cleanup_incomplete"
            commit_errors = []
            try:
                tx.commit()
            except Exception as commit_error:
                commit_errors.append(str(commit_error))
            if not commit_errors:
                try:
                    fence.disarm(run)
                except Exception as disarm_error:
                    commit_errors.append(str(disarm_error))
            if commit_errors or tx.temp_paths:
                raise RuntimeError(
                    "Prism commit cleanup was incomplete (installed files preserved; inspect retained fence/backups): "
                    + "; ".join(commit_errors or [f"remaining backups: {len(tx.temp_paths)}"])
                )
            if recovery_status is not None:
                recovery_status["state"] = "committed"
    except BaseException:
        if commit_cleanup_started:
            if recovery_status is not None:
                recovery_status["state"] = "committed_cleanup_incomplete"
            raise
        rollback_errors = []
        _run_whole_recovery(
            tx,
            runtime_paths,
            run,
            created_group,
            created_user,
            pending_group,
            pending_user,
            rollback_errors,
        )
        quiescent_after_rollback = False
        if not rollback_errors:
            try:
                assert_prism_quiescent(run, filesystem_root=filesystem_root)
                quiescent_after_rollback = True
            except Exception as verify_error:
                rollback_errors.append(str(verify_error))
        if not rollback_errors and quiescent_after_rollback and hold_path is not None:
            try:
                persist_state(phase="rollback_cleanup")
            except Exception as journal_error:
                rollback_errors.append(str(journal_error))
        if not rollback_errors and quiescent_after_rollback and fence_armed:
            try:
                fence.disarm(run, check_reload=False)
            except Exception as disarm_error:
                rollback_errors.append(str(disarm_error))
        if not rollback_errors and quiescent_after_rollback:
            try:
                if hold_path is not None:
                    _remove_hold_journal_last(hold_path, tx)
                else:
                    tx.discard_backups()
            except Exception as cleanup_error:
                rollback_errors.append(str(cleanup_error))
        if (
            not rollback_errors
            and quiescent_after_rollback
            and not tx.temp_paths
            and (hold_path is None or not os.path.lexists(hold_path))
        ):
            if recovery_status is not None:
                recovery_status["state"] = "rolled_back"
        if rollback_errors:
            raise RuntimeError("activation rollback was incomplete: " + "; ".join(rollback_errors))
        raise
    finally:
        for sig, prev_handler in prior_signals.items():
            signal.signal(sig, prev_handler)


def release_gpu_hold(filesystem_root=Path("/"), run=subprocess.run):
    host = lambda path: Path(filesystem_root) / path.lstrip("/")
    if os.geteuid() != 0 and Path(filesystem_root) == Path("/"):
        raise PermissionError("Releasing the Prism GPU gate requires administrator rights")
    assert_prism_quiescent(run, filesystem_root=Path(filesystem_root))
    dropin = host("/etc/systemd/system/prism.service.d/80-gpu-validation-hold.conf")
    marker = host("/etc/prism/gpu-validation-hold")
    if dropin.exists():
        dropin.unlink()
    if dropin.parent.is_dir() and not any(dropin.parent.iterdir()):
        dropin.parent.rmdir()
    if marker.exists():
        marker.unlink()
    run(["systemctl", "daemon-reload"], check=True)


def rollback_held(hold_dir, run=subprocess.run, check_output=subprocess.check_output):
    hold_path = Path(hold_dir)
    payload = _load_and_validate_hold_state(hold_path)
    phase = payload["phase"]
    if phase == "commit_cleanup":
        raise RuntimeError("refusing rollback_held after irreversible commit cleanup started (phase=commit_cleanup)")
    filesystem_root = Path(payload["filesystem_root"])
    if os.geteuid() != 0 and filesystem_root == Path("/"):
        raise PermissionError("Rolling back held Prism activation requires administrator rights")
    fence = StartupFence(filesystem_root, token=payload["fence_token"])
    tx = Transaction.from_state(payload["tx"], check_output=check_output)
    runtime_paths = RuntimePathSnapshot.from_state(payload["runtime_paths"])
    rollback_errors = []
    if phase == "mutating_or_held":
        try:
            assert_prism_quiescent(run, filesystem_root=filesystem_root)
        except RuntimeError:
            run(["systemctl", "stop", "prism.service"], check=False)
            assert_prism_quiescent(run, filesystem_root=filesystem_root)
        _run_whole_recovery(
            tx,
            runtime_paths,
            run,
            bool(payload.get("created_group")),
            bool(payload.get("created_user")),
            bool(payload.get("pending_group")),
            bool(payload.get("pending_user")),
            rollback_errors,
        )
        if not rollback_errors:
            try:
                assert_prism_quiescent(run, filesystem_root=filesystem_root)
            except Exception as verify_error:
                rollback_errors.append(str(verify_error))
        if not rollback_errors:
            try:
                _write_hold_state(
                    hold_path,
                    filesystem_root,
                    payload["fence_token"],
                    tx,
                    runtime_paths,
                    False,
                    False,
                    False,
                    False,
                    phase="rollback_cleanup",
                )
            except Exception as journal_error:
                rollback_errors.append(str(journal_error))
    else:
        try:
            assert_prism_quiescent(run, filesystem_root=filesystem_root)
        except Exception as verify_error:
            rollback_errors.append(str(verify_error))
    if not rollback_errors:
        try:
            tx.discard_backups()
        except Exception as cleanup_error:
            rollback_errors.append(str(cleanup_error))
    if not rollback_errors:
        try:
            fence.disarm(run)
        except Exception as disarm_error:
            rollback_errors.append(str(disarm_error))
    if not rollback_errors:
        try:
            _remove_hold_journal_last(hold_path, tx=None)
        except Exception as hold_error:
            rollback_errors.append(str(hold_error))
    if rollback_errors:
        raise RuntimeError("held activation rollback was incomplete: " + "; ".join(rollback_errors))


def commit_held(hold_dir, run=subprocess.run, check_output=subprocess.check_output):
    hold_path = Path(hold_dir)
    payload = _load_and_validate_hold_state(hold_path)
    phase = payload["phase"]
    if phase == "rollback_cleanup":
        raise RuntimeError("refusing commit_held while hold journal phase is rollback_cleanup")
    filesystem_root = Path(payload["filesystem_root"])
    if os.geteuid() != 0 and filesystem_root == Path("/"):
        raise PermissionError("Committing held Prism activation requires administrator rights")
    tx = Transaction.from_state(payload["tx"], check_output=check_output)
    runtime_paths = RuntimePathSnapshot.from_state(payload["runtime_paths"])
    if phase == "mutating_or_held":
        _write_hold_state(
            hold_path,
            filesystem_root,
            payload["fence_token"],
            tx,
            runtime_paths,
            bool(payload.get("created_group")),
            bool(payload.get("created_user")),
            bool(payload.get("pending_group")),
            bool(payload.get("pending_user")),
            phase="commit_cleanup",
        )
    tx.discard_backups()
    StartupFence(filesystem_root, token=payload["fence_token"]).disarm(run, check_reload=True)
    _remove_hold_journal_last(hold_path, tx=None)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--preflight", action="store_true")
    parser.add_argument("--assert-quiescent", choices=("prism.service", "cortex-api.service"))
    parser.add_argument("--cortex-user", default=None)
    parser.add_argument("--placement-only", action="store_true")
    parser.add_argument("--release-gpu-hold", action="store_true")
    parser.add_argument("--hold-rollback", type=Path)
    parser.add_argument("--rollback", type=Path)
    parser.add_argument("--commit", type=Path)
    parser.add_argument("staged", type=Path, nargs="?")
    args = parser.parse_args()
    recovery_status = {"state": "pre_mutation"}
    try:
        if args.assert_quiescent is not None:
            assert_unit_quiescent(args.assert_quiescent)
            return 0
        if args.release_gpu_hold:
            release_gpu_hold()
            print("Prism GPU validation hold released.")
            return 0
        if args.rollback is not None:
            rollback_held(args.rollback)
            print("Held Prism activation rolled back.")
            return 0
        if args.commit is not None:
            commit_held(args.commit)
            return 0
        if args.preflight:
            if args.staged is not None or args.hold_rollback is not None:
                parser.error("--preflight does not accept extra arguments")
            assert_prism_quiescent()
            print("Prism service is quiescent (inactive/failed/not-found with empty cgroup and MainPID=0).")
            return 0
        if args.staged is None:
            parser.error("a verified staged Prism directory is required")
        activate(
            args.staged,
            hold_dir=args.hold_rollback,
            expected_cortex_user=args.cortex_user,
            placement_only=args.placement_only,
            recovery_status=recovery_status,
        )
    except (_SignalInterrupt, KeyboardInterrupt, Exception) as error:
        if args.staged is None:
            print(f"Prism operation failed: {error}", file=sys.stderr)
        elif recovery_status.get("state") == "rolled_back":
            print(f"Prism activation failed and installed files were rolled back: {error}", file=sys.stderr)
        elif recovery_status.get("state") == "committed_cleanup_incomplete":
            print(f"Prism activation succeeded, but commit cleanup or fence disarm was incomplete; inspect retained fence/backups: {error}", file=sys.stderr)
        elif recovery_status.get("state") == "pre_mutation":
            print(f"Prism activation failed before modifying host state: {error}", file=sys.stderr)
        else:
            print(f"Prism activation failed; rollback is incomplete and retained recovery state/backups must be inspected: {error}", file=sys.stderr)
        return 1
    print("Prism files installed and verified. prism.service remains disabled and stopped.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
