#!/usr/bin/env bash
# Prepare and install verified release artifacts. Never migrate a database.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
root=$(pwd)
mode=${1:---prepare}
case "$mode" in --prepare|--check|--activate) ;; *) printf 'Use install.sh [--prepare|--check|--activate]\n' >&2; exit 1;; esac
if [ "$mode" = --activate ] && [ "$(id -u)" != 0 ]; then
  printf 'Administrator rights are required to activate the system services.\n' >&2
  exit 1
fi
mkdir -p var
exec 9>var/deploy.lock
flock -n 9 || { printf 'Another deployment is in progress.\n' >&2; exit 1; }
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
prism_held=false
binaries_written=false
units_written=false
cleanup_rollback() { rm -rf "$rollback_dir"; }
trap cleanup_rollback EXIT

declare -A prior_bin_exists prior_bin_sha prior_unit_exists prior_enabled prior_active
for binary in "${binaries[@]}"; do
  if [ -f "target/release/$binary" ] && [ ! -L "target/release/$binary" ]; then
    prior_bin_exists["$binary"]=true
    prior_bin_sha["$binary"]=$(sha256sum "target/release/$binary" | cut -d ' ' -f1)
    cp -p "target/release/$binary" "$rollback_dir/$binary"
  else
    prior_bin_exists["$binary"]=false
  fi
done
for unit in "${units[@]}"; do
  if [ -f "/etc/systemd/system/$unit.service" ]; then
    prior_unit_exists["$unit"]=true
    cp -p "/etc/systemd/system/$unit.service" "$rollback_dir/$unit.service"
  else
    prior_unit_exists["$unit"]=false
  fi
  enabled_state=$(systemctl is-enabled "$unit.service" 2>/dev/null || true)
  case "$enabled_state" in
    enabled|enabled-runtime|disabled|masked|static|indirect) prior_enabled["$unit"]=$enabled_state ;;
    *) prior_enabled["$unit"]=absent ;;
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

rollback_cortex() {
  local restore_ok=true binary unit
  systemctl stop "${units[@]/%/.service}" || true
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
      if [ "${prior_unit_exists[$unit]}" = true ]; then
        install -m 644 "$rollback_dir/$unit.service" "/etc/systemd/system/$unit.service" || restore_ok=false
      else
        rm -f "/etc/systemd/system/$unit.service"
      fi
    done
  fi
  if [ "$prism_held" = true ]; then
    python3 scripts/activate_prism.py --rollback "$rollback_dir/prism" || restore_ok=false
  fi
  systemctl daemon-reload || restore_ok=false
  for unit in "${units[@]}"; do
    case "${prior_enabled[$unit]}" in
      enabled) systemctl enable "$unit.service" || restore_ok=false ;;
      disabled) systemctl disable "$unit.service" || restore_ok=false ;;
    esac
  done
  for index in "${!units[@]}"; do
    unit=${units[$index]}
    binary=${binaries[$index]}
    if [ "${prior_active[$unit]}" = active ] && [ "${prior_unit_exists[$unit]}" = true ] && [ "${prior_bin_exists[$unit]}" = true ]; then
      if ! systemctl start "$unit.service" || ! verify_unit_exe "$unit" "${prior_bin_sha[$unit]}"; then
        restore_ok=false
      fi
    fi
  done
  if [ "$restore_ok" != true ]; then
    printf 'Activation rollback was incomplete; inspect owned unit and binary state.\n' >&2
  fi
}

if [ -d var/deploy/prism ]; then
  for unit in "${units[@]}"; do
    if [ "${prior_active[$unit]}" = active ]; then
      systemctl stop "$unit.service" || { rollback_cortex; exit 1; }
    fi
  done
  python3 scripts/activate_prism.py --preflight
  python3 scripts/activate_prism.py --cortex-user "$expected_cortex_user" --hold-rollback "$rollback_dir/prism" var/deploy/prism
  prism_held=true
fi
mkdir -p target/release
binaries_written=true
for binary in "${binaries[@]}"; do
  install -m 755 "var/deploy/$binary" "target/release/$binary.new" || { rollback_cortex; exit 1; }
  mv -f "target/release/$binary.new" "target/release/$binary" || { rollback_cortex; exit 1; }
done
units_written=true
for unit in "${units[@]}"; do
  install -m 644 "var/deploy/$unit.service" "/etc/systemd/system/$unit.service" || { rollback_cortex; exit 1; }
done
systemctl daemon-reload || { rollback_cortex; exit 1; }
for unit in "${units[@]}"; do systemctl enable "$unit.service" || { rollback_cortex; exit 1; }; done
systemctl restart "${units[@]/%/.service}" || { rollback_cortex; exit 1; }
for index in "${!units[@]}"; do
  unit=${units[$index]}
  binary=${binaries[$index]}
  expected=$(sha256sum "var/deploy/$binary" | cut -d ' ' -f1)
  if ! verify_unit_exe "$unit" "$expected"; then
    rollback_cortex
    printf 'Running binary verification failed for %s.\n' "$unit.service" >&2; exit 1
  fi
done
if [ "$prism_held" = true ]; then
  python3 scripts/activate_prism.py --commit "$rollback_dir/prism"
fi
printf 'Services are active and run the prepared release binaries.\n'
