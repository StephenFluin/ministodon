# Running Ministodon

## Day to day

There is little to do. Check that it is up:

```bash
systemctl status ministodon
```

```bash
journalctl -u ministodon -n 50
```

```bash
sudo ministodon queue
```

`queue` shows deliveries waiting or failed. A few failures are normal: servers go away.
Each delivery is retried up to ten times over about eight hours, then given up.

## Updating

Releases are on the [releases page](https://github.com/StephenFluin/ministodon/releases).
To move to the newest one:

```bash
sudo /usr/local/lib/ministodon/ministodon-update
```

It compares versions, downloads the release for your CPU, checks it against the release's
SHA-256 list, backs up the database, and runs the new installer. The server restarts in
about a second. Database changes are applied automatically at start.

To have that happen daily without you:

```bash
sudo systemctl enable --now ministodon-update.timer
```

Automatic updates mean running new code without reading the release notes first. While the
version starts with `0.`, read them: a release may change behaviour.

To update by hand, download and unpack a release and run `sudo ./install.sh` with no
arguments. To go back, do the same with the older release; if its notes say the database
changed in between, restore the backup taken before the update as well.

## Backups

What to keep:

| What | Where | Notes |
|---|---|---|
| Database | `/var/lib/ministodon/ministodon.sqlite` | Accounts, **their private keys**, posts, followers. |
| Uploads | `/var/lib/ministodon/media/` | Plain files, never changed once written. |
| Settings | `/etc/ministodon.env` | Three lines; easy to rewrite. |

A timer copies the database every day into `/var/lib/ministodon/backups/`, compressed, and
keeps 14 days. That protects against a bad update or a mistake. It does not protect against
losing the disk: copy `backups/` and `media/` to another machine with whatever you use for
file backups.

Take a copy now:

```bash
sudo systemctl start ministodon-backup && ls -l /var/lib/ministodon/backups/
```

Do not copy `ministodon.sqlite` directly while the server runs; use the command above, or
`sudo ministodon backup /path/to/new-file.sqlite`, which is safe at any time.

**The private keys are the accounts.** Other servers recognise your accounts by them. If you
lose the database and have no backup, the accounts cannot be recovered, even on the same
domain. Anyone who gets a copy of the database can post as your accounts.

### Restoring

```bash
sudo systemctl stop ministodon
```

```bash
sudo sh -c 'gunzip -c /var/lib/ministodon/backups/ministodon-YYYYMMDD-HHMMSS.sqlite.gz > /var/lib/ministodon/ministodon.sqlite && rm -f /var/lib/ministodon/ministodon.sqlite-wal /var/lib/ministodon/ministodon.sqlite-shm && chown ministodon: /var/lib/ministodon/ministodon.sqlite'
```

```bash
sudo systemctl start ministodon
```

Posts made after that backup are gone from your server but remain on your followers'
servers. Followers gained after it will not receive new posts until they follow again.

To move to a new machine: install there with the same domain, stop the service, copy the
database and `media/` across, start it, then point DNS at the new machine.

## Accounts and sign-in

```bash
sudo ministodon actor list
```

```bash
sudo ministodon password set alice
```

Link previews are only made for sites on a list, which starts empty. A site stands for its
subdomains too:

```bash
sudo ministodon previews add github.com youtube.com
```

Everything in this section can also be done on the Admin page by an admin account
(`sudo ministodon admin grant alice`).

Link or unlink a Google account for sign-in (see install.md for turning Google sign-in on):

```bash
sudo ministodon email add alice you@gmail.com
```

```bash
sudo ministodon email list
```

People change their own password on the Account page; that signs out their other browsers.
Web sign-ins last 90 days. Five wrong passwords from one address lock that address out of
that account for 15 minutes.

Tokens for tools do not expire. List and revoke them:

```bash
sudo ministodon token list
```

```bash
sudo ministodon token revoke alice "my tool"
```

There is no command to delete an account or a post yet.

## Settings

In `/etc/ministodon.env`; restart after changing.

| Setting | Default | Meaning |
|---|---|---|
| `MINISTODON_DOMAIN` | required | The public domain. Do not change once in use. |
| `MINISTODON_DB` | `ministodon.sqlite` | The database file. |
| `MINISTODON_MEDIA` | `media/` beside the database | Where uploads are kept. |
| `MINISTODON_PORT` | `11770` | Port to listen on. |
| `MINISTODON_RESEND_KEY` | unset | Resend API key. With it, accounts can get email about messages and replies. |
| `MINISTODON_MAIL_FROM` | `Ministodon <ministodon@<domain>>` | Sender of that email; its domain must be verified in Resend. |
| `MINISTODON_BIND` | `127.0.0.1` | Address to listen on. Leave it unless the proxy is on another machine, or you are rehearsing a migration and want to browse it from another device (`0.0.0.0`). |
| `MINISTODON_DELIVERY` | on | `off` queues outgoing activities without sending them. |
| `MINISTODON_GOOGLE_CLIENT_ID`, `MINISTODON_GOOGLE_CLIENT_SECRET` | unset | Both set: offer "Sign in with Google". |
| `MINISTODON_WEB` | unset | Serve the web app from this folder, not the built-in copy. |

## Commands

Run `sudo ministodon` with no arguments for the list. The ones not covered above:

- `ministodon post <username> <text>`: publish from the command line.
- `ministodon follower list <username>`: who follows an account.
- `ministodon follower add <username> <actor url>`: record a follower by hand (for moving in).
- `ministodon actor import <username> <key.pem> [name]`: create an account with an existing key.
- `ministodon probe <username> <inbox url>`: send one signed post to an inbox and print the
  answer. Useful to see whether another server accepts your signatures.

## Troubleshooting

**Nobody can find `@alice@example.social`.** From another machine, this must return JSON:

```bash
curl 'https://example.social/.well-known/webfinger?resource=acct:alice@example.social'
```

If it does not, the proxy or DNS is wrong, or `MINISTODON_DOMAIN` differs from the public name.

**Follows stay "pending" on the other side, or replies never arrive.** The log shows
rejected signatures. Nearly always the proxy is rewriting the `Host` header (nginx needs
`proxy_set_header Host $host`, Apache needs `ProxyPreserveHost On`), or the server's clock
is wrong: requests more than 12 hours off are refused.

**Posts do not reach followers.** `sudo ministodon queue` shows the error per server. Check
that `MINISTODON_DELIVERY` is not `off`, and that the machine can open outgoing HTTPS.

**"Too many wrong passwords".** Wait 15 minutes, or set a new password from the command
line; restarting the service also clears the count.

**It will not start after an update.** `journalctl -u ministodon -n 50` says why. Reinstall
the previous release; see Updating.

## Servers that stop answering

A delivery that fails is tried again 18 times over a little more than four days, waiting
twice as long each time up to 12 hours. Ministodon also remembers, per server, since when
nothing sent there has been answered:

- **After 7 days** it stops sending new posts to followers on that server. Anything arriving
  from the server, or a delivery it takes, switches sending back on.
- **After 30 days** each account sees its followers on that server under Account settings
  and can remove them. Nothing is removed automatically.

The admin page lists failing servers with the reason, and can forget one outright.
