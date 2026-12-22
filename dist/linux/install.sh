#!/bin/sh
# Install lancache-rs on Linux (Ubuntu 22.04 or newer) and start it as a service.
#   sudo ./install.sh                 # finds this machine's LAN IP
#   sudo ./install.sh --ip 192.168.1.10
# Running it again upgrades the program and keeps your settings.
set -e
if [ "$(id -u)" -ne 0 ]; then
  exec sudo "$0" "$@"
fi
here=$(cd "$(dirname "$0")" && pwd)
command -v systemctl >/dev/null 2>&1 || { echo "error: systemd is required" >&2; exit 1; }
install -m 755 "$here/lancache" /usr/local/bin/lancache
/usr/local/bin/lancache --config /etc/lancache/lancache.toml setup "$@"
echo
echo "Settings: /etc/lancache/lancache.toml (then: sudo systemctl restart lancache)"
echo "Logs:     journalctl -u lancache -f"
echo "Remove:   sudo ./uninstall.sh"
