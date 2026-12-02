#!/usr/bin/env bash
# Prepare and install verified release artifacts. Never migrate a database.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
root=$(pwd)
mode=${1:---prepare}
placement_only=false
case "$mode" in
  --prepare|--check|--release-gpu-gate)
    if [ "$#" -gt 1 ]; then printf 'Unexpected argument for %s.\n' "$mode" >&2; exit 1; fi
    ;;
  --activate)
    if [ "${2:-}" = --placement-only ]; then
      placement_only=true
      if [ "$#" -gt 2 ]; then printf 'Use install.sh [--prepare|--check|--activate [--placement-only]|--release-gpu-gate]\n' >&2; exit 1; fi
    elif [ "$#" -gt 1 ]; then
      printf 'Use install.sh [--prepare|--check|--activate [--placement-only]|--release-gpu-gate]\n' >&2; exit 1;
    fi
    ;;
  *)
    printf 'Use install.sh [--prepare|--check|--activate [--placement-only]|--release-gpu-gate]\n' >&2
    exit 1
    ;;
esac
if { [ "$mode" = --activate ] || [ "$mode" = --release-gpu-gate ]; } && [ "$(id -u)" != 0 ]; then
  printf 'Administrator rights are required to activate the system services.\n' >&2
  exit 1
fi
mkdir -p var
exec 9>var/deploy.lock
flock -n 9 || { printf 'Another deployment is in progress.\n' >&2; exit 1; }
if [ "$mode" = --release-gpu-gate ]; then
  python3 scripts/activate_prism.py --release-gpu-hold
  printf 'Prism GPU validation gate released.\n'
  exit 0
fi
binaries=(cortex-api)
units=(cortex-api)
prism_enabled=false
if [ "${CORTEX_BONSAI_ENABLED+x}" = x ]; then
  if [ "${CORTEX_BONSAI_ENABLED,,}" = true ]; then prism_enabled=true; fi
elif [ -f .env ] && python3 -c 'import pathlib,sys; sys.exit(0 if any((p:=line.partition("="))[0].strip()=="CORTEX_BONSAI_ENABLED" and p[2].strip().strip(chr(34)+chr(39)).lower()=="true" for line in pathlib.Path(sys.argv[1]).read_text().splitlines()) else 1)' .env; then
  prism_enabled=true
fi
source_hash() {
  git ls-files -z -- Cargo.toml Cargo.lock build.rs src migrations .cargo scripts/install.sh scripts/stage_prism.py scripts/activate_prism.py deploy/prism |
    LC_ALL=C sort -z | xargs -0 sha256sum | sha256sum | cut -d ' ' -f1
}
if [ "$mode" = --prepare ]; then
  service_user=$(stat -c %U "$root")
  service_group=$(id -gn "$service_user")
  supplementary_groups=""
  if [ "$prism_enabled" = true ]; then
    supplementary_groups="SupplementaryGroups=prism"
    : "${CORTEX_PRISM_RUNTIME_SOURCE:?Set CORTEX_PRISM_RUNTIME_SOURCE to the verified Prism runtime directory}"
    : "${CORTEX_BONSAI_MODEL_SOURCE:?Set CORTEX_BONSAI_MODEL_SOURCE to the directory containing the two pinned Bonsai models}"
    [ -d "$CORTEX_PRISM_RUNTIME_SOURCE" ] || { printf 'Prism runtime source directory is missing.\n' >&2; exit 1; }
    [ -d "$CORTEX_BONSAI_MODEL_SOURCE" ] || { printf 'Bonsai model source directory is missing.\n' >&2; exit 1; }
  fi
  before=$(source_hash)
  if [ -z "${CARGO_TARGET_DIR:-}" ]; then
    export CARGO_TARGET_DIR="$root/var/build-target"
  elif ! python3 -c 'import os,sys; sys.exit(0 if os.path.realpath(sys.argv[1])!=os.path.realpath(sys.argv[2]) else 1)' "$CARGO_TARGET_DIR" "$root/target"; then
    printf 'CARGO_TARGET_DIR cannot match %s during --prepare.\n' "$root/target" >&2
    exit 1
  fi
  cargo build --release --locked --bins -j "${CARGO_BUILD_JOBS:-2}"
  [ "$before" = "$(source_hash)" ] || {
    printf 'Source changed during the build. Prepare again.\n' >&2; exit 1;
  }
  target=$(cargo metadata --no-deps --locked --format-version 1 |
    python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')
  stage=$(mktemp -d "$root/var/deploy.XXXXXX")
  trap 'rm -rf "$stage"' EXIT
  for binary in "${binaries[@]}"; do
    install -m 755 "$target/release/$binary" "$stage/$binary"
  done
  cat > "$stage/cortex-api.service" <<UNIT
[Unit]
Description=Cortex Rust API
After=network-online.target hippocampus-api.service
Wants=network-online.target

[Service]
Type=simple
User=$service_user
Group=$service_group
$supplementary_groups
WorkingDirectory=$root
EnvironmentFile=$root/.env
ExecStart=/usr/bin/env CORTEX_BONSAI_ENABLED=$prism_enabled $root/target/release/cortex-api --production
Restart=on-failure
RestartSec=3
NoNewPrivileges=yes
PrivateTmp=yes
UMask=027

[Install]
WantedBy=multi-user.target
UNIT
  if [ "$prism_enabled" = true ]; then
    python3 scripts/stage_prism.py stage "$stage/prism" \
      --runtime "$CORTEX_PRISM_RUNTIME_SOURCE" \
      --models "$CORTEX_BONSAI_MODEL_SOURCE" \
      --cortex-user "$service_user"
  fi
  source_hash > "$stage/source.sha256"
  (cd "$stage"; sha256sum "${binaries[@]}" *.service > artifacts.sha256)
  rm -rf var/deploy
  mv "$stage" var/deploy
  trap - EXIT
  printf 'Release binaries and service files prepared in var/deploy.\n'
  exit 0
fi
if [ ! -f var/deploy/artifacts.sha256 ] || [ ! -f var/deploy/source.sha256 ]; then
  printf 'No prepared release. Run install.sh --prepare first.\n' >&2
  exit 1
fi
[ "$(source_hash)" = "$(cat var/deploy/source.sha256)" ] || {
  printf 'Source changed. Run install.sh --prepare again.\n' >&2; exit 1;
}
(cd var/deploy; sha256sum --check --status artifacts.sha256) || {
  printf 'Prepared artifacts changed. Run install.sh --prepare again.\n' >&2; exit 1;
}
expected_cortex_user=$(python3 -c 'import pathlib,sys; users=[l.split("=",1)[1].strip() for l in pathlib.Path(sys.argv[1]).read_text().splitlines() if l.startswith("User=")]; print(users[0]) if len(users)==1 and users[0] else sys.exit(1)' var/deploy/cortex-api.service) || {
  printf 'Prepared Cortex unit is missing a valid User setting.\n' >&2; exit 1;
}
if [ -d var/deploy/prism ]; then
  python3 scripts/stage_prism.py check var/deploy/prism --cortex-user "$expected_cortex_user" || {
    printf 'Prepared Prism assets changed or failed verification. Run install.sh --prepare again.\n' >&2; exit 1;
  }
elif [ "$prism_enabled" = true ]; then
  printf 'Prism is enabled, but the prepared release has no Prism artifacts. Run install.sh --prepare.\n' >&2
  exit 1
fi
for unit in "${units[@]}"; do
  grep -Fxq "WorkingDirectory=$root" "var/deploy/$unit.service" || {
    printf 'Prepared units belong to another checkout. Prepare in this checkout.\n' >&2; exit 1;
  }
done
if [ "$mode" = --check ]; then
  printf 'Prepared release verified. No service changed.\n'
  exit 0
fi
rollback_dir=$(mktemp -d "$root/var/rollback.XXXXXX")
tx_dirty=false
tx_committed=false
rollback_ok=false
rollback_preserved=false
prism_held=false
prism_retained_incomplete=false
binaries_written=false
units_written=false
units_enabled=false
cleanup_rollback() {
  if [ "$tx_committed" = true ] || [ "$rollback_ok" = true ] || { [ "$tx_dirty" = false ] && [ "$rollback_preserved" != true ]; }; then
    rm -rf "$rollback_dir"
  else
    printf 'Preserving rollback recovery directory: %s\n' "$rollback_dir" >&2
  fi
}
trap cleanup_rollback EXIT

declare -A prior_bin_exists prior_bin_sha prior_unit_kind prior_unit_target prior_unit_meta prior_enabled prior_active
for binary in "${binaries[@]}"; do
  if [ -f "target/release/$binary" ] && [ ! -L "target/release/$binary" ]; then
    prior_bin_exists["$binary"]=true
    prior_bin_sha["$binary"]=$(sha256sum "target/release/$binary" | cut -d ' ' -f1)
    cp -p "target/release/$binary" "$rollback_dir/$binary"
  elif [ -L "target/release/$binary" ] || [ -e "target/release/$binary" ]; then
    printf 'Unsupported existing binary path type: target/release/%s\n' "$binary" >&2
    exit 1
  else
    prior_bin_exists["$binary"]=false
  fi
done
for unit in "${units[@]}"; do
  unit_path="/etc/systemd/system/$unit.service"
  if [ -L "$unit_path" ]; then
    prior_unit_kind["$unit"]=symlink
    prior_unit_target["$unit"]=$(readlink "$unit_path")
  elif [ -f "$unit_path" ]; then
    prior_unit_kind["$unit"]=file
    prior_unit_meta["$unit"]=$(stat -c '%a:%u:%g' "$unit_path")
    cp -p "$unit_path" "$rollback_dir/$unit.service"
  elif [ -e "$unit_path" ]; then
    printf 'Unsupported existing systemd unit path type: %s\n' "$unit_path" >&2
    exit 1
  else
    prior_unit_kind["$unit"]=absent
  fi
  enabled_state=$(systemctl is-enabled "$unit.service" 2>/dev/null || true)
  case "$enabled_state" in
    enabled|disabled|static|masked) prior_enabled["$unit"]=$enabled_state ;;
    ""|not-found)
      if [ "${prior_unit_kind[$unit]}" = symlink ] && [ "${prior_unit_target[$unit]}" = "/dev/null" ]; then
        prior_enabled["$unit"]=masked
      elif [ "${prior_unit_kind[$unit]}" = absent ]; then
        prior_enabled["$unit"]=absent
      else
        prior_enabled["$unit"]=disabled
      fi
      ;;
    *)
      printf 'Unsupported initial systemd state for %s.service: %s\n' "$unit" "$enabled_state" >&2
      exit 1
      ;;
  esac
  if systemctl is-active --quiet "$unit.service" 2>/dev/null; then
    prior_active["$unit"]=active
  else
    prior_active["$unit"]=inactive
  fi
done

verify_unit_exe() {
  local unit=$1 expected_sha=$2
  local attempt pid
  for attempt in {1..30}; do
    pid=$(systemctl show "$unit.service" --property=MainPID --value 2>/dev/null || true)
    if systemctl is-active --quiet "$unit.service" && [ -n "$pid" ] && [ "$pid" != 0 ] &&
       [ "$(sha256sum "/proc/$pid/exe" 2>/dev/null | cut -d ' ' -f1)" = "$expected_sha" ]; then
      return 0
    fi
    sleep 0.2
  done
  return 1
}

verify_unit_stopped() {
  local unit=$1 attempt raw
  local cgroup_root="${CORTEX_CGROUP_ROOT:-/sys/fs/cgroup}"
  for attempt in {1..30}; do
    if raw=$(systemctl --no-ask-password show "$unit.service" --property=LoadState,ActiveState,SubState,MainPID,ControlGroup 2>/dev/null); then
      if python3 - "$unit.service" "$cgroup_root" "$raw" <<'PY'
import os, sys
from pathlib import Path

unit_name, cg_root_raw, raw = sys.argv[1], sys.argv[2], sys.argv[3]
fields = {}
for line in raw.splitlines():
    if "=" in line:
        k, v = line.split("=", 1)
        fields[k.strip()] = v.strip()
for req in ("LoadState", "ActiveState", "SubState", "MainPID"):
    if req not in fields:
        sys.exit(1)
try:
    pid = int(fields["MainPID"])
except ValueError:
    sys.exit(1)
inactive = fields["ActiveState"] in {"inactive", "failed"} or fields["LoadState"] == "not-found"
if not inactive or pid != 0:
    sys.exit(1)

def subtree_empty(cg_dir, require_present):
    if cg_dir.is_symlink():
        return False
    if not cg_dir.exists():
        return not require_present
    if not cg_dir.is_dir():
        return False
    ev = cg_dir / "cgroup.events"
    if ev.is_symlink() or not ev.is_file():
        return False
    if "populated 0" not in ev.read_text().splitlines():
        return False
    for r, dirs, files in os.walk(cg_dir, followlinks=False):
        cur = Path(r)
        if any((cur / d).is_symlink() for d in dirs) or any((cur / f).is_symlink() for f in files):
            return False
        procs = cur / "cgroup.procs"
        if procs.is_symlink() or not procs.is_file() or procs.read_text().split():
            return False
    return True

cg_root = Path(cg_root_raw)
if not subtree_empty(cg_root / "system.slice" / unit_name, False):
    sys.exit(1)
cg = fields.get("ControlGroup", "").strip()
if cg:
    if not cg.startswith("/"):
        sys.exit(1)
    if not subtree_empty(cg_root / cg.lstrip("/"), cg_root.is_dir()):
        sys.exit(1)
sys.exit(0)
PY
      then
        return 0
      fi
    fi
    sleep 0.2
  done
  return 1
}

rollback_cortex() {
  local restore_ok=true binary unit mode_bits owner_uid owner_gid unit_path
  systemctl stop "${units[@]/%/.service}" || true
  for unit in "${units[@]}"; do
    if ! verify_unit_stopped "$unit"; then
      rollback_preserved=true
      printf 'Owned unit %s.service stop quiescence is unknown or active; refusing file restoration and retaining recovery artifacts.\n' "$unit" >&2
      return 1
    fi
  done
  if [ "$units_enabled" = true ]; then
    for unit in "${units[@]}"; do
      if [ "${prior_enabled[$unit]}" != enabled ]; then
        systemctl disable "$unit.service" || restore_ok=false
      fi
    done
  fi
  if [ "$binaries_written" = true ]; then
    for binary in "${binaries[@]}"; do
      if [ "${prior_bin_exists[$binary]}" = true ]; then
        install -m 755 "$rollback_dir/$binary" "target/release/$binary.rollback" || restore_ok=false
        mv -f "target/release/$binary.rollback" "target/release/$binary" || restore_ok=false
        if [ "$(sha256sum "target/release/$binary" 2>/dev/null | cut -d ' ' -f1)" != "${prior_bin_sha[$binary]}" ]; then
          restore_ok=false
        fi
      else
        rm -f "target/release/$binary" "target/release/$binary.new"
      fi
    done
  fi
  if [ "$units_written" = true ]; then
    for unit in "${units[@]}"; do
      unit_path="/etc/systemd/system/$unit.service"
      case "${prior_unit_kind[$unit]}" in
        file)
          IFS=: read -r mode_bits owner_uid owner_gid <<< "${prior_unit_meta[$unit]}"
          rm -f "$unit_path"
          install -m "$mode_bits" -o "$owner_uid" -g "$owner_gid" "$rollback_dir/$unit.service" "$unit_path" || restore_ok=false
          ;;
        symlink)
          rm -f "$unit_path"
          ln -s "${prior_unit_target[$unit]}" "$unit_path" || restore_ok=false
          ;;
        absent)
          rm -f "$unit_path"
          ;;
      esac
    done
  fi
  if [ "$prism_held" = true ]; then
    if python3 scripts/activate_prism.py --rollback "$rollback_dir/prism"; then
      prism_held=false
    else
      restore_ok=false
    fi
  elif [ "$prism_retained_incomplete" = true ] || [ -e "$rollback_dir/prism" ]; then
    restore_ok=false
  fi
  systemctl daemon-reload || restore_ok=false
  for unit in "${units[@]}"; do
    if [ "${prior_enabled[$unit]}" = enabled ]; then
      systemctl enable "$unit.service" || restore_ok=false
    fi
  done
  for index in "${!units[@]}"; do
    unit=${units[$index]}
    binary=${binaries[$index]}
    if [ "${prior_active[$unit]}" = active ] && [ "${prior_unit_kind[$unit]}" != absent ] && [ "${prior_bin_exists[$unit]}" = true ]; then
      if ! systemctl start "$unit.service" || ! verify_unit_exe "$unit" "${prior_bin_sha[$unit]}"; then
        restore_ok=false
      fi
    fi
  done
  if [ "$restore_ok" = true ]; then
    rollback_ok=true
    return 0
  fi
  rollback_preserved=true
  printf 'Activation rollback was incomplete; inspect owned unit and binary state.\n' >&2
  return 1
}

fail_and_rollback() {
  local reason=$1
  printf '%s\n' "$reason" >&2
  rollback_cortex || true
  exit 1
}

tx_dirty=true
trap 'fail_and_rollback "Activation interrupted by signal."' INT TERM HUP

if [ -d var/deploy/prism ]; then
  for unit in "${units[@]}"; do
    if [ "${prior_active[$unit]}" = active ]; then
      systemctl stop "$unit.service" || fail_and_rollback "Failed to stop active $unit.service before Prism placement."
    fi
  done
  python3 scripts/activate_prism.py --preflight || fail_and_rollback "Prism service preflight failed."
  prism_activate_args=(--cortex-user "$expected_cortex_user" --hold-rollback "$rollback_dir/prism")
  if [ "$placement_only" = true ]; then
    prism_activate_args+=(--placement-only)
  fi
  if python3 scripts/activate_prism.py "${prism_activate_args[@]}" var/deploy/prism; then
    prism_held=true
  else
    if [ -e "$rollback_dir/prism" ]; then
      prism_retained_incomplete=true
    fi
    fail_and_rollback "Prism activation failed."
  fi
fi
mkdir -p target/release
binaries_written=true
for binary in "${binaries[@]}"; do
  install -m 755 "var/deploy/$binary" "target/release/$binary.new" || fail_and_rollback "Failed to stage $binary binary."
  mv -f "target/release/$binary.new" "target/release/$binary" || fail_and_rollback "Failed to install $binary binary."
done
units_written=true
for unit in "${units[@]}"; do
  install -m 644 "var/deploy/$unit.service" "/etc/systemd/system/$unit.service" || fail_and_rollback "Failed to install $unit.service."
done
systemctl daemon-reload || fail_and_rollback "systemctl daemon-reload failed."
units_enabled=true
for unit in "${units[@]}"; do
  systemctl enable "$unit.service" || fail_and_rollback "Failed to enable $unit.service."
done
systemctl restart "${units[@]/%/.service}" || fail_and_rollback "Failed to restart Cortex service."
for index in "${!units[@]}"; do
  unit=${units[$index]}
  binary=${binaries[$index]}
  expected=$(sha256sum "var/deploy/$binary" | cut -d ' ' -f1)
  if ! verify_unit_exe "$unit" "$expected"; then
    fail_and_rollback "Running binary verification failed for $unit.service."
  fi
done
if [ "$prism_held" = true ]; then
  if ! python3 scripts/activate_prism.py --commit "$rollback_dir/prism"; then
    rollback_preserved=true
    printf 'Prism commit failed; preserving rollback directory %s\n' "$rollback_dir" >&2
    exit 1
  fi
  prism_held=false
fi
tx_committed=true
trap - INT TERM HUP
printf 'Services are active and run the prepared release binaries.\n'
