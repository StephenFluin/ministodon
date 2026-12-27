# Installing Ministodon

## What you need

- A Linux server with systemd, x86-64 or 64-bit ARM. 1 vCPU and 512 MB of memory is plenty;
  Ministodon itself uses about 10 MB.
- A domain name with an A (and, if you have IPv6, AAAA) record pointing at the server.
- Ports 80 and 443 open, and a reverse proxy that handles HTTPS: Caddy, nginx or Apache.
- `curl`, which the installer uses to check the server came up.

**The domain is permanent.** Accounts are `@name@your.domain` and every post's address
contains it. Other servers remember those addresses. If you change the domain later, your
followers do not come with you.

## 1. Install

Pick the file for your CPU from the
[releases page](https://github.com/StephenFluin/ministodon/releases): `x86_64` for Intel and
AMD, `aarch64` for ARM (Raspberry Pi 4 and later, most ARM cloud servers). Check it against
`SHA256SUMS` from the same release, unpack it, and run the installer with your domain:

```bash
sha256sum -c --ignore-missing SHA256SUMS
```

```bash
tar -xzf ministodon-*-linux-*.tar.gz && cd ministodon-*-linux-*/
```

```bash
sudo ./install.sh example.social
```

The installer:

- creates a `ministodon` system user;
- puts the binary and helper scripts in `/usr/local/lib/ministodon/`;
- writes settings to `/etc/ministodon.env`;
- keeps the database, uploads and backups in `/var/lib/ministodon/` (set
  `MINISTODON_DATA_DIR=/some/where` before the first install to change that);
- installs and starts `ministodon.service`, listening on `127.0.0.1:11770`;
- turns on a daily database backup;
- adds the `ministodon` admin command.

It prints one line when the server answers. Nothing is reachable from outside yet.

## 2. Put HTTPS in front

Ministodon speaks plain HTTP on localhost. A reverse proxy adds HTTPS. Two things matter:

- **Pass the `Host` header through unchanged.** Other servers sign it; if the proxy rewrites
  it, every incoming follow and reply is rejected.
- **Set `X-Forwarded-For` to the client's address.** Sign-in counts wrong passwords per
  address, and reads the last entry of that header.

Ready-made configurations are in `proxy/` in the release:

**Caddy** (gets the certificate by itself). Put this in `/etc/caddy/Caddyfile` and reload:

```
example.social {
	reverse_proxy 127.0.0.1:11770
}
```

**nginx**: copy `proxy/nginx.conf` to `/etc/nginx/sites-available/ministodon`, replace the
domain, link it into `sites-enabled`, reload, then run `certbot --nginx -d example.social`.

**Apache**: copy `proxy/apache.conf` to `/etc/apache2/sites-available/ministodon.conf`,
replace the domain, run `a2enmod proxy proxy_http && a2ensite ministodon`, reload, then run
`certbot --apache -d example.social`.

Check it from another machine:

```bash
curl https://example.social/health
```

It answers `OK`.

## 3. Create an account

```bash
sudo ministodon actor create alice "Alice Example"
```

```bash
sudo ministodon password set alice
```

The second command asks for a password twice (at least 10 characters). Open
`https://example.social/sign-in`, sign in, and write a post.

To check federation, search for `@alice@example.social` from an account on any Mastodon
server and follow it. Then:

```bash
sudo ministodon follower list alice
```

shows the follower, and your next post appears in their home timeline.

## 4. Posting from other tools

Tools that speak Mastodon's API with a bearer token can post here. Make a token:

```bash
sudo ministodon token create alice "my tool"
```

The token is shown once; only its hash is stored. Give the tool `https://example.social` as
the server and that token. Supported calls are listed in the README. Phone apps need OAuth,
which is not built yet.

## Without systemd, or in a container

The binary needs no installer. Set the environment and run it:

```bash
MINISTODON_DOMAIN=example.social MINISTODON_DB=/data/ministodon.sqlite ./ministodon serve
```

It listens on `127.0.0.1` only, so a proxy must run beside it (in a container: in the same
network namespace). Admin commands are the same binary with the same environment.

## Removing it

```bash
sudo systemctl disable --now ministodon ministodon-backup.timer ministodon-update.timer
```

Then delete `/etc/systemd/system/ministodon*`, `/usr/local/lib/ministodon`,
`/usr/local/sbin/ministodon`, `/etc/ministodon.env` and, once you are sure,
`/var/lib/ministodon`. Other servers keep their copies of your posts.
