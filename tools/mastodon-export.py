#!/usr/bin/env python3
"""Writes a Ministodon export folder from a Mastodon server's backup.

You need the three parts of a Mastodon backup:
  * the database, restored into a PostgreSQL you can reach with psql;
  * the secrets (.env.production, or the secrets file a host gives you), because Mastodon
    encrypts each account's private key with them;
  * the media folder (the one holding accounts/ and media_attachments/).

Example, with the database restored into a throwaway container:

  docker run -d --name old-db -e POSTGRES_PASSWORD=x -v $PWD/pg_dump.custom:/dump:ro postgres:17-alpine
  docker exec old-db sh -c 'createdb -U postgres mastodon && pg_restore -U postgres --no-owner -d mastodon /dump'
  tools/mastodon-export.py --psql 'docker exec -i old-db psql -U postgres -d mastodon' \\
      --secrets secrets.txt --media media --domain example.social --accounts alice,bob --out export

Then, on the Ministodon server:  ministodon import export

The export holds private keys. Keep it as safe as the backup, and delete it afterwards.
Needs Python 3.9+ and the `cryptography` package. Reads only; changes nothing in the database.
"""
import argparse
import base64
import json
import os
import shlex
import shutil
import subprocess
import sys
import zlib
from pathlib import Path

try:
    from cryptography.hazmat.primitives import hashes, serialization
    from cryptography.hazmat.primitives.ciphers.aead import AESGCM
    from cryptography.hazmat.primitives.kdf.pbkdf2 import PBKDF2HMAC
except ImportError:
    sys.exit("This needs the 'cryptography' package: pip install cryptography")


def fail(message):
    sys.exit(f"error: {message}")


class Database:
    def __init__(self, command):
        self.command = shlex.split(command)

    def rows(self, sql):
        """Runs a query and returns its rows as a list of dicts."""
        wrapped = f"select coalesce(json_agg(q), '[]'::json) from ({sql}) q"
        result = subprocess.run(self.command + ["-X", "-At", "-v", "ON_ERROR_STOP=1", "-c", wrapped], capture_output=True, text=True)
        if result.returncode != 0:
            fail(f"psql failed: {result.stderr.strip()}")
        return json.loads(result.stdout)


def read_secrets(path):
    secrets = {}
    for line in Path(path).read_text().splitlines():
        line = line.strip()
        if "=" in line and not line.startswith("#"):
            key, value = line.split("=", 1)
            secrets[key.strip()] = value.strip().strip("'\"")
    return secrets


class Decryptor:
    """Rails' ActiveRecord encryption: AES-256-GCM, key derived from the primary key with PBKDF2."""

    def __init__(self, secrets):
        try:
            primary = secrets["ACTIVE_RECORD_ENCRYPTION_PRIMARY_KEY"]
            salt = secrets["ACTIVE_RECORD_ENCRYPTION_KEY_DERIVATION_SALT"]
        except KeyError as missing:
            fail(f"the secrets file has no {missing.args[0]}; without it the account keys cannot be read")
        # Which digest Rails uses depends on the version the server was set up with.
        self.keys = [
            PBKDF2HMAC(algorithm=digest, length=32, salt=salt.encode(), iterations=2**16).derive(primary.encode())
            for digest in (hashes.SHA256(), hashes.SHA1())
        ]

    def decrypt(self, stored):
        if stored.startswith("-----BEGIN"):
            return stored  # older servers stored the key as it is
        message = json.loads(stored)
        headers = message["h"]
        payload = base64.b64decode(message["p"])
        iv, tag = base64.b64decode(headers["iv"]), base64.b64decode(headers["at"])
        for key in self.keys:
            try:
                plain = AESGCM(key).decrypt(iv, payload + tag, None)
            except Exception:
                continue
            if headers.get("c"):
                plain = zlib.decompress(plain)
            return plain.decode()
        fail("could not decrypt an account key: the secrets do not match this database")


def public_pem(private_pem):
    key = serialization.load_pem_private_key(private_pem.encode(), password=None)
    return key.public_key().public_bytes(serialization.Encoding.PEM, serialization.PublicFormat.SubjectPublicKeyInfo).decode()


def same_key(a, b):
    return "".join(a.split()) == "".join(b.split())


def attachment_path(kind, record_id, style, name):
    """Where Mastodon's file store keeps an upload: the id split into groups of three digits."""
    digits = str(record_id).rjust(18, "0")
    groups = "/".join(digits[i : i + 3] for i in range(0, len(digits), 3))
    return f"{kind}/{groups}/{style}/{name}"


def iso(timestamp):
    return timestamp.split(".")[0].replace(" ", "T") + "Z"


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--psql", default="psql", help="command that runs psql against the restored database")
    parser.add_argument("--secrets", required=True, help="file with the ACTIVE_RECORD_ENCRYPTION_* values")
    parser.add_argument("--media", required=True, help="the backup's media folder")
    parser.add_argument("--domain", required=True, help="the server's domain, e.g. example.social")
    parser.add_argument("--accounts", required=True, help="usernames to export, separated by commas")
    parser.add_argument("--out", required=True, help="folder to write (must not exist)")
    parser.add_argument("--link-emails", action="store_true", help="let each account's login email sign in to it with Google")
    args = parser.parse_args()

    db, media, out = Database(args.psql), Path(args.media), Path(args.out)
    decryptor = Decryptor(read_secrets(args.secrets))
    if out.exists():
        fail(f"{out} already exists")
    for folder in ("accounts", "media_attachments"):
        if not (media / folder).is_dir():
            print(f"warning: {media}/{folder} is missing; pictures of that kind will be skipped", file=sys.stderr)
    out.mkdir(parents=True)
    os.chmod(out, 0o700)
    (out / "files").mkdir()
    base = f"https://{args.domain}"
    copied = {}

    def copy(source_relative, name):
        source = media / source_relative
        if not source.is_file():
            return None
        target = f"files/{name}{source.suffix.lower()}"
        if target not in copied:
            shutil.copyfile(source, out / target)
            copied[target] = True
        return target

    def actor_uri(row):
        """A local account's address: by number for those created on Mastodon 4.5 or later."""
        if row["domain"] is not None:
            return row["uri"]
        return f"{base}/ap/users/{row['id']}" if row.get("id_scheme") == 1 else f"{base}/users/{row['username']}"

    wanted = [name.strip().lstrip("@") for name in args.accounts.split(",") if name.strip()]
    exported = []
    for name in wanted:
        if not name.replace("_", "").isalnum():
            fail(f"{name!r} is not a username")
        found = db.rows(
            f"""select a.id, a.username, a.domain, a.display_name, a.note, a.fields, a.created_at, a.id_scheme,
                       a.avatar_file_name, a.header_file_name, a.suspended_at, a.moved_to_account_id,
                       k.private_key, k.public_key, u.email
                from accounts a
                left join keypairs k on k.account_id = a.id and not k.revoked
                left join users u on u.account_id = a.id
                where a.domain is null and lower(a.username) = lower('{name}')"""
        )
        if not found:
            fail(f"there is no local account named {name}")
        a = found[0]
        if not a["private_key"]:
            fail(f"{name} has no private key in this database")
        private = decryptor.decrypt(a["private_key"])
        if a["public_key"] and not same_key(public_pem(private), a["public_key"]):
            fail(f"the decrypted key of {name} does not match its public key")
        account_id = a["id"]
        path = f"ap/users/{account_id}" if a["id_scheme"] == 1 else f"users/{a['username']}"

        followers = db.rows(
            f"""select f.uri, coalesce(nullif(f.shared_inbox_url, ''), f.inbox_url) as inbox, fo.created_at
                from follows fo join accounts f on f.id = fo.account_id
                where fo.target_account_id = {account_id} and f.domain is not null and f.suspended_at is null
                order by fo.created_at"""
        )
        following = db.rows(
            f"""select t.uri from follows fo join accounts t on t.id = fo.target_account_id
                where fo.account_id = {account_id} and t.domain is not null and t.suspended_at is null and t.uri <> ''
                order by fo.created_at"""
        )
        local_followers = db.rows(f"select count(*) as n from follows fo join accounts f on f.id = fo.account_id where fo.target_account_id = {account_id} and f.domain is null")[0]["n"]

        statuses = db.rows(
            f"""select s.id::text as id, s.text, s.created_at, s.visibility, s.spoiler_text, s.poll_id, s.reblog_of_id is not null as boost,
                       p.uri as parent_uri, p.local as parent_local, p.id::text as parent_id,
                       pa.id as parent_account_id, pa.username as parent_username, pa.id_scheme as parent_id_scheme
                from statuses s
                left join statuses p on p.id = s.in_reply_to_id
                left join accounts pa on pa.id = p.account_id
                where s.account_id = {account_id} and s.deleted_at is null
                order by s.id"""
        )
        skipped = {"boosts": 0, "not public": 0, "with a poll": 0}
        keep = []
        for s in statuses:
            if s["boost"]:
                skipped["boosts"] += 1
            elif s["visibility"] != 0:
                skipped["not public"] += 1
            elif s["poll_id"]:
                skipped["with a poll"] += 1
            else:
                keep.append(s)
        ids = ",".join(s["id"] for s in keep) or "0"

        def grouped(sql):
            groups = {}
            for row in db.rows(sql):
                groups.setdefault(row.pop("status_id"), []).append(row)
            return groups

        account_fields = "x.id, x.username, x.domain, x.uri, x.url, x.id_scheme"
        mentions = grouped(f"select m.status_id::text as status_id, {account_fields} from mentions m join accounts x on x.id = m.account_id where m.status_id in ({ids}) and not m.silent")
        attachments = grouped(
            f"""select m.status_id::text as status_id, m.id::text as id, m.file_file_name, m.file_content_type, coalesce(m.description, '') as description
                from media_attachments m where m.status_id in ({ids}) order by m.id"""
        )
        likes = grouped(f"select f.status_id::text as status_id, {account_fields} from favourites f join accounts x on x.id = f.account_id where f.status_id in ({ids})")
        boosts = grouped(f"select r.reblog_of_id::text as status_id, {account_fields} from statuses r join accounts x on x.id = r.account_id where r.reblog_of_id in ({ids}) and r.deleted_at is null")
        replies = grouped(
            f"""select r.in_reply_to_id::text as status_id, r.uri as reply_uri, r.id::text as reply_id, {account_fields}
                from statuses r join accounts x on x.id = r.account_id
                where r.in_reply_to_id in ({ids}) and r.deleted_at is null and r.visibility in (0, 1)"""
        )

        posts, missing_media = [], 0
        for s in keep:
            media_list = []
            for m in attachments.get(s["id"], []):
                copied_file = copy(attachment_path("media_attachments/files", m["id"], "original", m["file_file_name"]), f"post-{m['id']}")
                if copied_file is None:
                    missing_media += 1
                    continue
                media_list.append({"file": copied_file, "mime": m["file_content_type"], "description": m["description"]})
            in_reply_to = None
            if s["parent_id"]:
                parent = {"id": s["parent_account_id"], "username": s["parent_username"], "domain": None, "id_scheme": s["parent_id_scheme"]}
                in_reply_to = s["parent_uri"] or f"{actor_uri(parent)}/statuses/{s['parent_id']}"
            text = s["text"]
            if s["spoiler_text"]:
                text = f"{s['spoiler_text']}\n\n{text}"
            posts.append(
                {
                    "id": s["id"],
                    "created_at": iso(s["created_at"]),
                    "text": text,
                    "in_reply_to": in_reply_to,
                    "mentions": [
                        {
                            "handle": f"{m['username']}@{m['domain'] or args.domain}",
                            "uri": actor_uri(m),
                            "url": m["url"] or f"{base}/@{m['username']}",
                        }
                        for m in mentions.get(s["id"], [])
                    ],
                    "media": media_list,
                    "likes": sorted({actor_uri(x) for x in likes.get(s["id"], [])}),
                    "boosts": sorted({actor_uri(x) for x in boosts.get(s["id"], [])}),
                    "replies": [
                        {"actor": actor_uri(r), "uri": r["reply_uri"] or f"{actor_uri(r)}/statuses/{r['reply_id']}"} for r in replies.get(s["id"], [])
                    ],
                }
            )

        fields = [{"name": f.get("name", ""), "value": f.get("value", "")} for f in (a["fields"] or []) if f.get("name")]
        exported.append(
            {
                "username": a["username"],
                "name": a["display_name"] or a["username"],
                "path": path,
                "private_key_pem": private,
                "created_at": iso(a["created_at"]),
                "summary": a["note"] or "",
                "fields": fields,
                "avatar": a["avatar_file_name"] and copy(attachment_path("accounts/avatars", account_id, "original", a["avatar_file_name"]), f"avatar-{account_id}"),
                "header": a["header_file_name"] and copy(attachment_path("accounts/headers", account_id, "original", a["header_file_name"]), f"header-{account_id}"),
                "sign_in_emails": [a["email"]] if args.link_emails and a["email"] else [],
                "following": [f["uri"] for f in following],
                "followers": [{"uri": f["uri"], "inbox": f["inbox"], "since": iso(f["created_at"])} for f in followers if f["uri"] and f["inbox"]],
                "posts": posts,
            }
        )
        notes = [f"{count} {what} skipped" for what, count in skipped.items() if count]
        if local_followers:
            notes.append(f"{local_followers} followers on this same server not carried over")
        if missing_media:
            notes.append(f"{missing_media} media files missing from the backup")
        if a["suspended_at"] or a["moved_to_account_id"]:
            notes.append("NOTE: this account is suspended or has moved away")
        print(f"{a['username']}: {base}/{path}, {len(followers)} followers, follows {len(following)}, {len(posts)} posts, {sum(len(p['media']) for p in posts)} media files" + "".join(f"; {n}" for n in notes))

    target = out / "export.json"
    with open(os.open(target, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600), "w") as f:
        json.dump({"format": "ministodon-export-1", "domain": args.domain, "accounts": exported}, f)
    print(f"wrote {out} ({len(copied)} files). It contains private keys: delete it once imported.")


if __name__ == "__main__":
    main()
