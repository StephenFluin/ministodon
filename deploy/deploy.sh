#!/usr/bin/env bash
# Builds the server here and installs it on joy (joy's shared CPU is too slow to compile on).
#   deploy/deploy.sh [domain]     domain is only needed for the first install
set -euo pipefail
cd "$(dirname "$0")/.."
HOST=${MINISTODON_HOST:-joy.fluin.io}
(cd server && cargo build --release)
scp -q server/target/release/ministodon deploy/ministodon.service deploy/apache.conf "$HOST:/tmp/"
ssh "$HOST" "sudo -n bash -s -- ${1:-}" <<'REMOTE'
set -euo pipefail
ROOT=/www/ministodon
id ministodon >/dev/null 2>&1 || useradd --system --home-dir /var/www/ministodon --shell /usr/sbin/nologin ministodon
# /www is closed to other users; each service account is let through by name.
setfacl -m u:ministodon:--x /www
install -d -m 0755 "$ROOT" "$ROOT/bin"
install -d -m 0700 -o ministodon -g ministodon "$ROOT/data"
if [ ! -f "$ROOT/ministodon.env" ]; then
  [ -n "${1:-}" ] || { echo "first install needs a domain" >&2; exit 1; }
  printf 'MINISTODON_DOMAIN=%s\nMINISTODON_DB=/www/ministodon/data/ministodon.sqlite\nMINISTODON_PORT=11770\n' "$1" >"$ROOT/ministodon.env"
fi
. "$ROOT/ministodon.env"
install -m 0755 /tmp/ministodon "$ROOT/bin/ministodon.new" && mv "$ROOT/bin/ministodon.new" "$ROOT/bin/ministodon"
install -m 0644 /tmp/ministodon.service /etc/systemd/system/ministodon.service
# Admin commands run as the service user against the same database.
cat >/usr/local/sbin/ministodon <<'WRAP'
#!/usr/bin/env bash
set -a; . /www/ministodon/ministodon.env; set +a
exec runuser -u ministodon -- /www/ministodon/bin/ministodon "$@"
WRAP
chmod 0755 /usr/local/sbin/ministodon
if ! grep -qs "ServerName $MINISTODON_DOMAIN\$" /etc/apache2/sites-available/ministodon.conf; then
  sed "s/__DOMAIN__/$MINISTODON_DOMAIN/g" /tmp/apache.conf >/etc/apache2/sites-available/ministodon.conf
fi
a2ensite -q ministodon >/dev/null
apache2ctl configtest 2>&1 | tail -1
systemctl reload apache2
systemctl daemon-reload
systemctl enable -q ministodon
systemctl restart ministodon
sleep 1
curl -fsS -m 5 http://127.0.0.1:11770/health && echo " $MINISTODON_DOMAIN is up"
rm -f /tmp/ministodon /tmp/ministodon.service /tmp/apache.conf
REMOTE
