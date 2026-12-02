#!/usr/bin/env bash
# Remove only this service registration. Data, model files and backups remain.
set -euo pipefail
if [ "$(id -u)" != 0 ]; then
  printf 'Administrator rights are required to remove the system service.\n' >&2
  exit 1
fi
systemctl stop cortex-api.service || true
systemctl disable cortex-api.service || true
if [ -e /etc/systemd/system/prism.service ] || [ -L /etc/systemd/system/prism.service ]; then
  systemctl stop prism.service || true
  rm -f /etc/systemd/system/prism.service
fi
rm -f /etc/systemd/system/prism.service.d/80-gpu-validation-hold.conf /etc/prism/gpu-validation-hold
rm -f /etc/systemd/system/cortex-api.service
systemctl daemon-reload
