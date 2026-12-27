# Ministodon

A small ActivityPub server for a handful of accounts that mostly publish. One Rust
binary, one SQLite file, and a client-rendered Angular frontend.

It exists to replace a Mastodon server that needed about 1.1 GB of memory and four
minutes to boot for four accounts. This runs in under 10 MB and starts instantly.

URLs follow Mastodon's layout (`/users/<name>`, `/users/<name>/statuses/<id>`), so an
account imported with its signing key keeps its address and other servers see the
same actor.

## What works

- **Federation:** WebFinger, actor documents, outbox, post objects, NodeInfo. Inbox with
  HTTP signature verification: follows are accepted, unfollows and account deletions
  honoured. Signed delivery to followers' servers with a retry queue.
- **Posting API (Mastodon-shaped):** access tokens, `verify_credentials`, media upload,
  create and read statuses, threads, polls, account lookup, account posts, thread context.
  Skydesk's Mastodon client works against it unchanged.
- **Posts:** links, hashtags and mentions; up to four images or an MP4 with descriptions;
  polls whose votes are tallied and pushed to followers; like, boost and reply counts.
- **Frontend:** Angular, client-rendered, served by the same binary. Profile, post and
  thread pages, and a compose page (sign in by pasting an access token). The server adds
  title and link-preview tags to the page shell, so previews work without SSR.
- **Accounts:** import an existing private key (PKCS#1 as Mastodon stores it, or PKCS#8).
- **Rehearsal mode:** `MINISTODON_DELIVERY=off` queues outgoing activities without sending.

Checked end to end against Mastodon 5.0.4 on 2026-12-27: a Mastodon account followed a
Ministodon account, saw its thread, image and poll in the home timeline, and its like,
boost, reply and poll vote came back as counts here.

## Not built yet

- Importing posts, followers and follows from a Mastodon backup. Accounts created on
  Mastodon 4.5 or later have addresses like `/ap/users/<id>`, not `/users/<name>`; import
  needs a per-account address for those.
- Reading: following accounts, a home timeline, fetching profiles and threads on demand.
- Boosting, liking, editing and deleting posts; profile fields, avatars and headers.
- Sign-in other than an access token (OAuth, for phone apps).
- Remote replies shown in threads (they are counted and stored, not displayed).

## Run

```bash
cd server
MINISTODON_DOMAIN=social.example.com cargo run -- serve
cargo run -- actor create alice "Alice"
cargo run -- post alice "Hello"
cargo test

cd ../web && npm install && npx ng build   # then MINISTODON_WEB=web/dist/web/browser
```

`ministodon` with no arguments lists every command. Deploy to joy with
`deploy/deploy.sh`; on joy, `sudo ministodon ...` runs admin commands against the
live database and `journalctl -t ministodon` shows logs.
