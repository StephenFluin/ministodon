# Ministodon

A small ActivityPub server for a handful of accounts that mostly publish. One Rust
binary, one SQLite file. The planned frontend is a client-rendered Angular app.

It exists to replace a Mastodon server that needed about 1.1 GB of memory and four
minutes to boot for four accounts. This runs in under 10 MB and starts instantly.

URLs follow Mastodon's layout (`/users/<name>`, `/users/<name>/statuses/<id>`), so an
account imported with its signing key keeps its address and other servers see the
same actor.

## What works

- WebFinger, actor documents, outbox, post objects, NodeInfo.
- Inbox with HTTP signature verification: follows are accepted, unfollows and account
  deletions honoured, everything else is stored for the reading side.
- Signed delivery to followers' servers with a retry queue.
- Importing an account's existing private key (PKCS#1 as Mastodon stores it, or PKCS#8).

Checked against Mastodon 5.0.4 on 2026-12-26: it fetched the account, verified the
signature and answered 202, including after the database was wiped and only the key
re-imported.

## Not built yet

- The Angular frontend and any way to post other than the command line.
- Reading: following accounts, a home timeline, fetching profiles and threads on demand.
- Media, replies, boosts, likes, edits, deletes.
- Importing posts, followers and follows from a Mastodon backup.
- Mastodon's client API (for phone apps).

## Run

```bash
cd server
MINISTODON_DOMAIN=social.example.com cargo run -- serve
cargo run -- actor create alice "Alice"
cargo run -- post alice "Hello"
cargo test
```

`ministodon` with no arguments lists every command. Deploy to joy with
`deploy/deploy.sh`; on joy, `sudo ministodon ...` runs admin commands against the
live database and `journalctl -t ministodon` shows logs.
