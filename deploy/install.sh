#!/usr/bin/env bash
# Installs or updates Ministodon on this machine. Run it as root from an unpacked release:
#   sudo ./install.sh example.social      first install: the domain accounts will live at
#   sudo ./install.sh                     update: keeps the settings and data already there
# Set MINISTODON_DATA_DIR before the first install to keep the database and uploads somewhere
# other than /var/lib/ministodon. Safe to run again at any time.
set -euo pipefail
cd "$(dirname "$0")"
[ "$(id -u)" = 0 ] || { echo "run this as root (sudo ./install.sh)" >&2; exit 1; }
[ -x ./ministodon ] || { echo "no ministodon binary beside this script" >&2; exit 1; }
command -v systemctl >/dev/null || { echo "this installer needs systemd" >&2; exit 1; }

ENV=/etc/ministodon.env
if [ ! -f "$ENV" ]; then
  DOMAIN=${1:-}
  [ -n "$DOMAIN" ] || { echo "first install needs the domain: sudo ./install.sh example.social" >&2; exit 1; }
  DATA=${MINISTODON_DATA_DIR:-/var/lib/ministodon}
  umask 022
  cat >"$ENV" <<CONF
# Ministodon settings. Restart after changing: systemctl restart ministodon
# The domain is part of every account's address. Do not change it once accounts have followers.
MINISTODON_DOMAIN=$DOMAIN
MINISTODON_DB=$DATA/ministodon.sqlite
MINISTODON_PORT=11770
CONF
fi
# shellcheck disable=SC1090
. "$ENV"
DATA=$(dirname "$MINISTODON_DB")

id ministodon >/dev/null 2>&1 || useradd --system --home-dir "$DATA" --shell /usr/sbin/nologin ministodon
install -d -m 0700 -o ministodon -g ministodon "$DATA" "$DATA/backups"
install -d -m 0755 /usr/local/lib/ministodon
# Replace the binary in one step, so a running server never sees half a file.
install -m 0755 ./ministodon /usr/local/lib/ministodon/ministodon.new
mv /usr/local/lib/ministodon/ministodon.new /usr/local/lib/ministodon/ministodon
install -m 0755 ./ministodon-ctl /usr/local/sbin/ministodon
install -m 0755 ./ministodon-backup ./ministodon-update /usr/local/lib/ministodon/
sed "s|__DATA__|$DATA|" ./ministodon.service >/etc/systemd/system/ministodon.service
install -m 0644 ./ministodon-backup.service ./ministodon-backup.timer ./ministodon-update.service ./ministodon-update.timer /etc/systemd/system/
systemctl daemon-reload
systemctl enable -q ministodon ministodon-backup.timer
systemctl start ministodon-backup.timer
systemctl restart ministodon

for _ in 1 2 3 4 5 6 7 8 9 10; do
  if curl -fsS -m 3 "http://127.0.0.1:$MINISTODON_PORT/health" >/dev/null 2>&1; then
    echo "$(/usr/local/lib/ministodon/ministodon version) is running for $MINISTODON_DOMAIN on 127.0.0.1:$MINISTODON_PORT"
    echo "Next: put an HTTPS reverse proxy in front of it (see proxy/), then: sudo ministodon actor create <username>"
    exit 0
  fi
  sleep 1
done
echo "ministodon did not answer on port $MINISTODON_PORT; see: journalctl -u ministodon -n 50" >&2
exit 1
