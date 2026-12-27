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

## 4. Make yourself an admin

```bash
sudo ministodon admin grant alice
```

Admin accounts get an **Admin** entry in the account menu. From there you can create
accounts, set passwords, link Google accounts, make and revoke access tokens, and see
followers and failed deliveries, without going back to the command line.

## 5. Sign in with Google (optional)

With this on, the sign-in page has a "Sign in with Google" button. It signs you in to every
account your Google email is linked to, which is convenient if you run several. Nobody can
create an account this way: an email that is not linked gets nowhere.

1. In the [Google Cloud console](https://console.cloud.google.com/apis/credentials), pick or
   create a project, and set up the OAuth consent screen if asked ("External", and only the
   `openid` and `email` scopes are used).
2. Create credentials → OAuth client ID → **Web application**. Under "Authorized redirect
   URIs" add exactly `https://example.social/auth/google/callback`.
3. Add the client ID and secret to `/etc/ministodon.env`, and keep that file private since
   it now holds a secret:

   ```
   MINISTODON_GOOGLE_CLIENT_ID=1234567890-abc.apps.googleusercontent.com
   MINISTODON_GOOGLE_CLIENT_SECRET=...
   ```

   ```bash
   sudo chown root:ministodon /etc/ministodon.env && sudo chmod 640 /etc/ministodon.env && sudo systemctl restart ministodon
   ```

4. Link Google accounts to local accounts, on the Admin page or with:

   ```bash
   sudo ministodon email add alice you@gmail.com
   ```

Password sign-in keeps working beside it.

## 6. Posting from other tools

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

## Email about messages and replies (optional)

Ministodon can email an account's owner when a direct message or a reply to one of their
posts arrives. It sends through [Resend](https://resend.com), from a domain you have
verified there. Add to `/etc/ministodon.env` and restart (keep the quotes: scripts read this file too):

```
MINISTODON_RESEND_KEY=re_...
MINISTODON_MAIL_FROM="Ministodon <ministodon@example.social>"
```

Each account then chooses its address under Account settings, or you set it with
`sudo ministodon notify <username> <email>` (`off` to stop). At most 20 emails an hour go
to one address, each event is emailed once, and a failed email is retried a few times.
