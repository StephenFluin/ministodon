<img src="web/public/logo.svg" alt="" width="96" align="right">

# Ministodon

A small [ActivityPub](https://www.w3.org/TR/activitypub/) server for a handful of accounts
that mostly publish. People on Mastodon and the rest of the fediverse can follow your
accounts, see your posts, and like, boost and reply to them.

It is one Rust binary with the web app built in, and one SQLite file. On a small VM it idles
at about 10 MB of memory. A trimmed Mastodon 5 on the same machine (web, Sidekiq, streaming,
Postgres and Redis) idled at about 1.1 GB.

**Status: early.** It runs one small server. It publishes well and has a simple feed and
direct messages. Check the limits below before you rely on it.

## Is it for you?

It fits if you want your own domain on the fediverse for yourself, a family, a project or an
event, you mostly post, and you would rather not run Postgres, Redis and a job queue to do it.

It does not fit yet if you want to:

- **Do everything from the feed.** You can follow accounts, read their posts and boosts,
  like, boost and reply to them, and exchange direct messages. You cannot yet
  search. Your boosts go to your followers but are
  not listed on your profile here.
- **Use a phone app.** Mastodon apps need OAuth sign-in, which is not built. You post from
  the built-in web page or over the API.
- **Run a community.** There is no sign-up, no moderation tools and no block lists. Accounts
  are created by whoever runs the server.
- **Edit or delete posts**, or post to followers only. Posts are public and stay; direct
  messages go to one account.

If those matter, look at [GoToSocial](https://gotosocial.org/) (single binary, works with
Mastodon apps) or [Mastodon](https://joinmastodon.org/) itself.

## What works

- **Federation.** WebFinger, actors, outbox, NodeInfo. An inbox that checks HTTP signatures.
  Follows are accepted automatically; unfollows and account deletions are honoured. Posts are
  delivered to followers' servers with signed requests and a retry queue.
- **Posts.** Links, hashtags and mentions. Up to four images (JPEG, PNG, GIF, WebP, AVIF) or
  an MP4, with descriptions, 16 MB each. Threads. Polls, with votes tallied and pushed to
  followers. Like, boost and reply counts.
- **Web app.** Profile and post pages, whole conversations across servers, notifications, and a compose page. Sign in with a username
  and password, or with Google. One browser can be signed in to several accounts and switch
  between them. An admin page covers accounts, sign-in, tokens, followers and deliveries.
  Visitors without an account here can follow, reply, boost and like through their own server.
  Links to sites the admin has listed show a preview card, read when a post is first viewed.
  Pages carry title and link-preview tags without server-side rendering.
- **API.** The part of Mastodon's API a posting tool needs: `verify_credentials`, media
  upload, create and read statuses (with `in_reply_to_id`, `media_ids`, `poll`), account
  lookup and account statuses. Access tokens are made on the command line.
- **Moving in from Mastodon.** `tools/mastodon-export.py` reads a Mastodon backup and
  `ministodon import` loads it: accounts with their keys and exact addresses, profiles,
  followers, public posts with media, and like, boost and reply counts. A server taking
  over a domain keeps the identities other servers already trust.
- **Rehearsal mode.** `MINISTODON_DELIVERY=off` queues outgoing activities without sending.

Checked against Mastodon 5.0.4 in December 2026: a Mastodon account followed a Ministodon
account, saw its thread, image and poll in its home timeline, and its like, boost, reply and
poll vote came back as counts here.

## Install

You need a Linux server with systemd, a domain pointing at it, and a reverse proxy that
handles HTTPS. Download the release for your CPU from the
[releases page](https://github.com/StephenFluin/ministodon/releases), unpack it, and:

```bash
sudo ./install.sh example.social
```

```bash
sudo ministodon actor create alice "Alice Example"
```

```bash
sudo ministodon password set alice
```

Then put HTTPS in front of port 11770. The full walk-through, with proxy configurations for
Caddy, nginx and Apache, is in [docs/install.md](docs/install.md).

**Choose the domain carefully.** It is part of every account's address and of every post's
link. Changing it later means starting again with no followers.

## Run it

- [docs/install.md](docs/install.md): first install, proxy, first account.
- [docs/maintain.md](docs/maintain.md): updates, backups and restore, logs, settings,
  command reference, troubleshooting.
- [docs/migrating.md](docs/migrating.md): taking over a domain from Mastodon.
- [SECURITY.md](SECURITY.md): how sign-in and federation are protected, and how to report
  a problem.

## Build from source

Needs Rust (stable) and Node 22.

```bash
cd web && npm ci && npx ng build
```

```bash
cd server && cargo test && cargo build --release
```

The web app is compiled into the binary, so build it first. To work on the web app with
live reload, run the server on port 11770 and `npx ng serve` in `web/` with a proxy to it,
or set `MINISTODON_WEB=web/dist/web/browser` and rebuild the app as you go.

CI is a [Buildkite](https://buildkite.com) pipeline in `.buildkite/`: every push is tested
and built, the main branch is deployed to a test server, and a tag like `v1.2.3` publishes a
GitHub release with static binaries for x86-64 and ARM64 (cross-compiled with
[cargo-zigbuild](https://github.com/rust-cross/cargo-zigbuild)).

`deploy/package.sh` builds a release tarball. `deploy/deploy.sh <ssh host>` builds and
installs it on a server of yours.

## How it is built

- `server/`: Rust, [axum](https://github.com/tokio-rs/axum), SQLite through rusqlite.
  `main.rs` holds storage, federation and the command line; `api.rs` the Mastodon-shaped
  API and password sign-in; `admin.rs` Google sign-in and the admin API; `cards.rs` link previews; `sig.rs` HTTP signatures; `text.rs` turning post text into HTML.
- `web/`: Angular, client-rendered, no SSR. About 70 KB over the wire.
- `tools/`: the Mastodon export tool.
- `deploy/`: the installer, systemd units, backup and update scripts, proxy examples.

## License

[AGPL-3.0-or-later](LICENSE). If you run a changed version for other people, the license
asks you to offer them your source; the footer link in the web app is where to point it.
