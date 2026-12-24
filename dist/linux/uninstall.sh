#!/bin/sh
# Remove the lancache-rs service and program. Settings in /etc/lancache and /var/lib/lancache
# and the cache in /var/cache/lancache are kept; delete them yourself if you don't need them.
set -e
if [ "$(id -u)" -ne 0 ]; then
  exec sudo "$0" "$@"
fi
if [ -x /usr/local/bin/lancache ]; then
  /usr/local/bin/lancache service uninstall || true
  rm -f /usr/local/bin/lancache
fi
echo "lancache-rs removed. Kept /etc/lancache, /var/lib/lancache and /var/cache/lancache."
