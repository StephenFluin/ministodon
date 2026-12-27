# Taking over a domain from Mastodon

This is for replacing a Mastodon server with Ministodon **on the same domain**, keeping the
accounts' addresses and followers. It is the hard case, and the tooling is not finished.
Read all of it first.

If you are starting on a new domain there is nothing to migrate: install, create accounts,
and use Mastodon's own "Move to a different account" feature on the old accounts if you want
followers to be moved over.

## Why the same domain is delicate

Other servers know each of your accounts by three things: its address
(`https://example.social/users/alice`), its public key, and the inbox to deliver to. A new
server on the same domain must present the same address and sign with the same private key,
or other servers treat it as an impostor, or as a stranger with no followers.

## What exists today

- `ministodon actor import <username> <private-key.pem>` creates an account with a key taken
  from Mastodon's database (`accounts.private_key`, PKCS#1 PEM). Tested: a Mastodon server
  kept accepting posts after the account moved to Ministodon with its key.
- `ministodon follower add <username> <actor url>` records one follower, fetching their inbox.
- `MINISTODON_DELIVERY=off` lets you run a copy that never sends anything.

## What is missing

- **An importer** for a Mastodon backup: accounts, followers, old posts and media in one step.
  Until it exists, followers are added one at a time and old posts are not carried over, so
  old post links stop working.
- **Per-account addresses.** Accounts created on Mastodon 4.5 or later have addresses like
  `/ap/users/1234567890`, not `/users/alice`. Ministodon only uses the second form today, so
  such an account cannot keep its identity yet. Check yours:

  ```bash
  curl -s 'https://example.social/.well-known/webfinger?resource=acct:alice@example.social'
  ```

  and look at the `self` link.
- **The accounts your users follow.** Ministodon has no following or timeline.

## Rehearse without touching the live server

1. Get a backup of the Mastodon database.
2. Install Ministodon on another machine or port with `MINISTODON_DOMAIN` set to the real
   domain and `MINISTODON_DELIVERY=off`. Do not point DNS at it.
3. Import the keys and followers, then compare what it serves with the live server: the
   actor document's `id` and `publicKey` must match exactly.

Never let two servers that both deliver run as the same domain. Only the one DNS points at
receives anything, so their follower lists drift apart at once; and posts sent by the other
one carry links that do not exist on the live server.

## Switching over

Stop the old server, take a final backup, import, point DNS at Ministodon, remove
`MINISTODON_DELIVERY=off`, restart. Keep the old server's data until you are sure.
