#!/usr/bin/env bash
set -euo pipefail

systemctl --user disable --now surface-dial-renewed.service || true
rm -f "${HOME}/.config/systemd/user/surface-dial-renewed.service"
systemctl --user daemon-reload

sudo rm -f /etc/udev/rules.d/70-surface-dial-renewed-uinput.rules
sudo rm -f /etc/udev/rules.d/70-surface-dial-renewed-input.rules
sudo rm -f /etc/udev/rules.d/70-surface-dial-renewed-hidraw.rules
sudo udevadm control --reload-rules

cargo uninstall surface-dial-renewed || true
