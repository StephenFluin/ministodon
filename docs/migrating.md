# Taking over a domain from Mastodon

This replaces a Mastodon server with Ministodon **on the same domain**, keeping each
account's address, followers, posts and pictures. Read all of it before starting.

If you are starting on a new domain there is nothing to migrate: install, create accounts,
and use Mastodon's own "Move to a different account" on the old accounts if you want their
followers moved over.

## What carries over, and what does not

| Carries over | Does not |
|---|---|
| Account address and signing key, so other servers see the same account | Old home timelines (feeds start filling from the switch) |
| Display name, bio, avatar, header, profile fields | Boosts your accounts made |
| Followers on other servers, and the accounts on other servers each account follows | Followers and follows that were on the same old server |
| Public posts, with images, video, descriptions and reply links | Followers-only and direct posts, polls |
| Like, boost and reply counts on those posts | Old direct messages, bookmarks, lists, filters, mutes and blocks |
| Optionally, the login email, for Google sign-in | Passwords and app logins |

Old post links keep working, including for accounts created on Mastodon 4.5 or later, whose
addresses look like `/ap/users/1234567890` and are kept as they are.

## Why the same domain is delicate

Other servers know each account by its address, its public key and its inbox. A new server
on the same domain must present the same address and sign with the same private key, or it
is treated as an impostor, or as a stranger with no followers. And only the server DNS
points at receives anything, so two live copies drift apart at once.

**Never let two servers that both deliver run as the same domain.** Rehearse with
`MINISTODON_DELIVERY=off`.

## 1. Get a backup

You need three things from the old server: a database dump, the secrets
(`ACTIVE_RECORD_ENCRYPTION_PRIMARY_KEY` and `ACTIVE_RECORD_ENCRYPTION_KEY_DERIVATION_SALT`
from `.env.production`; Mastodon encrypts account keys with them) and the media folder
(`public/system`). Managed hosts provide these as a backup download.

## 2. Export

On any machine with Docker and Python (with the `cryptography` package), restore the dump
into a throwaway database and run the export tool from this repository:

```bash
docker run -d --name old-db -e POSTGRES_PASSWORD=x -v "$PWD/pg_dump.custom:/dump:ro" postgres:17-alpine
```

```bash
docker exec old-db sh -c 'createdb -U postgres mastodon && pg_restore -U postgres --no-owner --no-acl -d mastodon /dump'
```

```bash
tools/mastodon-export.py --psql 'docker exec -i old-db psql -U postgres -d mastodon' --secrets secrets.txt --media media --domain example.social --accounts alice,bob --out export
```

It prints one line per account with what it found and what it skipped, and checks every
decrypted key against the account's public key. Add `--link-emails` to let each account's
login email sign in with Google. The `export` folder contains private keys: treat it like
the backup and delete it when you are done.

## 3. Rehearse

Install Ministodon somewhere DNS does not point at (another port on your own machine is
fine) with the real domain and delivery off:

```bash
MINISTODON_DOMAIN=example.social MINISTODON_DB=rehearsal/ministodon.sqlite MINISTODON_DELIVERY=off ./ministodon import export
```

```bash
MINISTODON_DOMAIN=example.social MINISTODON_DB=rehearsal/ministodon.sqlite MINISTODON_DELIVERY=off ./ministodon serve
```

Importing never sends anything and can be repeated; what is already there is skipped. Then
check, for each account, that the rehearsal serves the same identity the live server does.
The actor document's `id`, `inbox`, `followers` and `publicKey` must match exactly:

```bash
curl -s -H 'Accept: application/activity+json' http://127.0.0.1:11770/users/alice
```

(A live server with "authorized fetch" on will not show you its copy without a signed
request; ask another Mastodon server to look the account up and compare what it stored.)
Open the web app too and look at profiles, pictures and a few posts.

## 4. Switch over

1. Stop the old server, so nothing more arrives there. Take a final backup.
2. Export and import again on the real Ministodon server (repeating is safe; it adds what
   is new since the rehearsal).
3. Set passwords or link Google accounts, and make someone an admin.
   After DNS has moved, `ministodon feed backfill` puts posts that arrived in the meantime
   into the feeds.
4. Point DNS at the Ministodon server and get its certificate.
5. Remove `MINISTODON_DELIVERY=off` if you set it, and restart.
6. Post something and check it reaches a follower on another server.

Activities other servers tried to deliver while DNS was moving are retried by them for a
while, so a short gap loses little. Keep the old server's backup until you are sure.

## Going back

Until you post from the new server, going back is just pointing DNS at the old one again.
Afterwards, posts made on Ministodon exist only there and on followers' servers.
