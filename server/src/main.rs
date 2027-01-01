//! Ministodon: a small ActivityPub server for a handful of accounts that mostly publish.
//!
//! One process, one SQLite file. URLs follow Mastodon's layout (`/users/<name>`,
//! `/users/<name>/statuses/<id>`) so accounts imported from a Mastodon server keep their
//! addresses and other servers see the same actors.

mod admin;
mod api;
mod cards;
mod import;
mod interact;
mod notices;
mod notify;
mod reading;
mod thread;
mod sig;
mod text;

use anyhow::{anyhow, bail, Context, Result};
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PUBLIC: &str = "https://www.w3.org/ns/activitystreams#Public";
const AP_JSON: &str = "application/activity+json";
const AP_CONTEXT: &str = "https://www.w3.org/ns/activitystreams";
/// A delivery is tried this many times, waiting twice as long each time up to 12 hours:
/// a little over 4 days in all.
pub(crate) const MAX_ATTEMPTS: i64 = 18;
/// A server that has not answered for this long gets no new posts until it is heard from.
pub(crate) const PAUSE_AFTER: i64 = 7 * 86_400;
/// After this long without an answer, its followers are offered for removal.
pub(crate) const DEAD_AFTER: i64 = 30 * 86_400;

/// Seconds to wait before the next try, after `attempts` earlier ones.
fn retry_delay(attempts: i64) -> i64 {
    60 * (1i64 << attempts.clamp(0, 10)).min(720)
}

fn host_of(url: &str) -> Option<String> {
    reqwest::Url::parse(url).ok()?.host_str().map(str::to_lowercase)
}

/// Schema changes, applied in order. Append only: `PRAGMA user_version` records how many ran.
const MIGRATIONS: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS actors (
       id INTEGER PRIMARY KEY, username TEXT NOT NULL UNIQUE COLLATE NOCASE, name TEXT NOT NULL,
       private_pem TEXT NOT NULL, public_pem TEXT NOT NULL, created_at TEXT NOT NULL);
     CREATE TABLE IF NOT EXISTS followers (
       actor_id INTEGER NOT NULL, uri TEXT NOT NULL, inbox TEXT NOT NULL, created_at TEXT NOT NULL,
       UNIQUE (actor_id, uri));
     CREATE TABLE IF NOT EXISTS posts (
       id TEXT PRIMARY KEY, actor_id INTEGER NOT NULL, content TEXT NOT NULL, created_at TEXT NOT NULL);
     CREATE TABLE IF NOT EXISTS received (
       id INTEGER PRIMARY KEY, activity_id TEXT UNIQUE, actor TEXT NOT NULL, type TEXT NOT NULL,
       body TEXT NOT NULL, received_at TEXT NOT NULL);
     CREATE TABLE IF NOT EXISTS deliveries (
       id INTEGER PRIMARY KEY, actor_id INTEGER NOT NULL, inbox TEXT NOT NULL, body TEXT NOT NULL,
       attempts INTEGER NOT NULL DEFAULT 0, next_attempt_at INTEGER NOT NULL DEFAULT 0,
       done INTEGER NOT NULL DEFAULT 0, last_result TEXT);
     CREATE TABLE IF NOT EXISTS remote_actors (
       uri TEXT PRIMARY KEY, public_pem TEXT NOT NULL, inbox TEXT NOT NULL, fetched_at INTEGER NOT NULL);",
    // Threads, hashtags and mentions on posts; API tokens; uploads; likes, boosts and replies
    // received for our posts; polls and the votes other servers send.
    "ALTER TABLE posts ADD COLUMN in_reply_to TEXT;
     ALTER TABLE posts ADD COLUMN tags TEXT NOT NULL DEFAULT '[]';
     ALTER TABLE posts ADD COLUMN mentions TEXT NOT NULL DEFAULT '[]';
     ALTER TABLE remote_actors ADD COLUMN url TEXT;
     CREATE TABLE tokens (
       hash TEXT PRIMARY KEY, actor_id INTEGER NOT NULL, label TEXT NOT NULL, created_at TEXT NOT NULL);
     CREATE TABLE media (
       id TEXT PRIMARY KEY, actor_id INTEGER NOT NULL, file TEXT NOT NULL, mime TEXT NOT NULL,
       description TEXT NOT NULL DEFAULT '', post_id TEXT, created_at TEXT NOT NULL);
     CREATE TABLE interactions (
       post_id TEXT NOT NULL, actor TEXT NOT NULL, kind TEXT NOT NULL, ref TEXT NOT NULL DEFAULT '',
       UNIQUE (post_id, actor, kind, ref));
     CREATE TABLE polls (
       post_id TEXT PRIMARY KEY, options TEXT NOT NULL, multiple INTEGER NOT NULL, expires_at INTEGER NOT NULL,
       dirty INTEGER NOT NULL DEFAULT 0, update_sent_at INTEGER NOT NULL DEFAULT 0, closed_sent INTEGER NOT NULL DEFAULT 0);
     CREATE TABLE poll_votes (
       post_id TEXT NOT NULL, actor TEXT NOT NULL, choice INTEGER NOT NULL, UNIQUE (post_id, actor, choice));",
    // Password sign-in for the web app.
    "ALTER TABLE actors ADD COLUMN password_hash TEXT;",
    // Admin accounts, and the Google account emails that may sign in to each account.
    "ALTER TABLE actors ADD COLUMN admin INTEGER NOT NULL DEFAULT 0;
     CREATE TABLE sign_in_emails (email TEXT NOT NULL, actor_id INTEGER NOT NULL, UNIQUE (email, actor_id));",
    // Profiles (bio, pictures, fields), and for accounts moved in from a server that addressed
    // them differently, the address path they must keep, e.g. `ap/users/1234`.
    "ALTER TABLE actors ADD COLUMN path TEXT;
     ALTER TABLE actors ADD COLUMN summary TEXT NOT NULL DEFAULT '';
     ALTER TABLE actors ADD COLUMN avatar TEXT;
     ALTER TABLE actors ADD COLUMN header TEXT;
     ALTER TABLE actors ADD COLUMN fields TEXT NOT NULL DEFAULT '[]';",
    // The reading side: who each account follows, the posts those accounts send (cleaned
    // HTML), each account's feed and direct messages, and which remote pictures may be shown.
    "ALTER TABLE remote_actors ADD COLUMN username TEXT;
     ALTER TABLE remote_actors ADD COLUMN name TEXT;
     ALTER TABLE remote_actors ADD COLUMN avatar TEXT;
     CREATE TABLE following (
       actor_id INTEGER NOT NULL, uri TEXT NOT NULL, state TEXT NOT NULL, follow_id TEXT NOT NULL DEFAULT '',
       created_at TEXT NOT NULL, UNIQUE (actor_id, uri));
     CREATE TABLE remote_posts (
       uri TEXT PRIMARY KEY, actor TEXT NOT NULL, content TEXT NOT NULL, summary TEXT NOT NULL DEFAULT '', url TEXT,
       created_at TEXT NOT NULL, in_reply_to TEXT, attachments TEXT NOT NULL DEFAULT '[]', fetched_at INTEGER NOT NULL);
     CREATE TABLE feed (
       id INTEGER PRIMARY KEY, actor_id INTEGER NOT NULL, post_uri TEXT NOT NULL, boosted_by TEXT NOT NULL DEFAULT '',
       kind TEXT NOT NULL, at TEXT NOT NULL, UNIQUE (actor_id, post_uri, boosted_by, kind));
     CREATE INDEX feed_by_actor ON feed (actor_id, kind, id);
     CREATE TABLE messages (
       id TEXT PRIMARY KEY, actor_id INTEGER NOT NULL, recipient TEXT NOT NULL, content TEXT NOT NULL,
       created_at TEXT NOT NULL, in_reply_to TEXT);
     CREATE TABLE remote_media (url TEXT PRIMARY KEY);",
    // Email about direct messages and replies: where each account wants it, and the queue.
    "ALTER TABLE actors ADD COLUMN notify_email TEXT;
     CREATE TABLE mail (
       id INTEGER PRIMARY KEY, dedupe TEXT UNIQUE, recipient TEXT NOT NULL, subject TEXT NOT NULL, body TEXT NOT NULL,
       created_at INTEGER NOT NULL, attempts INTEGER NOT NULL DEFAULT 0, next_attempt_at INTEGER NOT NULL DEFAULT 0,
       sent INTEGER NOT NULL DEFAULT 0, last_result TEXT);",
    // Likes and boosts our accounts gave to posts on other servers.
    "CREATE TABLE reactions (
       actor_id INTEGER NOT NULL, post_uri TEXT NOT NULL, kind TEXT NOT NULL, author TEXT NOT NULL,
       activity_id TEXT NOT NULL, created_at TEXT NOT NULL, PRIMARY KEY (actor_id, post_uri, kind));",
    // When a delivery was queued, so the admin page can say how long it has been waiting.
    "ALTER TABLE deliveries ADD COLUMN created_at INTEGER;",
    // Whether each other server answers: since when deliveries to it fail without a break,
    // and when it last took a delivery or sent us anything.
    "CREATE TABLE servers (host TEXT PRIMARY KEY, failing_since INTEGER, last_ok INTEGER, last_heard INTEGER);",
    // Which stored posts anyone may see, so threads can show them. Posts stored before this
    // count as not public until they are fetched again.
    "ALTER TABLE remote_posts ADD COLUMN public INTEGER NOT NULL DEFAULT 0;
     CREATE INDEX remote_posts_by_parent ON remote_posts (in_reply_to);
     CREATE INDEX posts_by_parent ON posts (in_reply_to);",
    // Notifications, and the last one each account has seen. Ids are never used again, so a
    // new one is always after the last seen.
    "CREATE TABLE notices (
       id INTEGER PRIMARY KEY AUTOINCREMENT, actor_id INTEGER NOT NULL, kind TEXT NOT NULL, who TEXT NOT NULL,
       post_id TEXT NOT NULL, uri TEXT NOT NULL, at TEXT NOT NULL, UNIQUE (actor_id, kind, who, post_id, uri));
     ALTER TABLE actors ADD COLUMN notices_seen INTEGER NOT NULL DEFAULT 0;",
    // Link previews: the sites they are made for, and what was read. A page that had nothing
    // to show is kept with an empty title.
    "CREATE TABLE preview_sites (host TEXT PRIMARY KEY);
     CREATE TABLE cards (
       url TEXT PRIMARY KEY, title TEXT NOT NULL, description TEXT NOT NULL, image TEXT NOT NULL, fetched_at INTEGER NOT NULL);",
];

struct App {
    domain: String,
    media_dir: PathBuf,
    /// The built Angular app. Without it only the API and federation endpoints answer.
    /// Serve the web app from this folder, not the copy built into the binary.
    web_dir: Option<PathBuf>,
    db: Mutex<Connection>,
    http: reqwest::Client,
    /// Recent failed sign-ins per username: how many, and until when further tries are refused.
    sign_in_failures: Mutex<HashMap<String, (u32, i64)>>,
    /// Google OAuth client id and secret, when Google sign-in is set up.
    google: Option<(String, String)>,
    /// Google sign-ins in flight: a value and the time it stops being accepted.
    pending: Mutex<HashMap<String, (admin::Pending, i64)>>,
    /// Accounts whose address is not `users/<username>`: lowercase username to path.
    paths: std::sync::RwLock<HashMap<String, String>>,
    /// Resend API key and the sender address, when notification email is set up.
    mail: Option<(String, String)>,
}

struct LocalActor {
    id: i64,
    username: String,
    name: String,
    private_pem: String,
    public_pem: String,
    created_at: String,
    /// The bio, as HTML.
    summary: String,
    /// File names in the media folder.
    avatar: Option<String>,
    header: Option<String>,
    /// Profile fields: `[{"name": ..., "value": ...}]`, plain text.
    fields: Value,
}

struct RemoteActor {
    uri: String,
    public_pem: String,
    inbox: String,
    /// The human-facing profile page, which mentions link to.
    url: String,
}

struct Post {
    id: String,
    actor_id: i64,
    username: String,
    content: String,
    created_at: String,
    in_reply_to: Option<String>,
    tags: Value,
    mentions: Vec<String>,
}

struct Poll {
    options: Vec<String>,
    multiple: bool,
    expires_at: i64,
    votes: Vec<i64>,
    voters: i64,
}

/// What a client asks for when it posts.
#[derive(Default)]
struct NewPost {
    text: String,
    in_reply_to_id: Option<String>,
    /// A reply to a post on another server: that post's address, its author's address,
    /// handle (`user@domain`) and profile page.
    reply_to_remote: Option<(String, String, String, String)>,
    media_ids: Vec<String>,
    /// Option titles, seconds until it closes, whether several options may be chosen.
    poll: Option<(Vec<String>, i64, bool)>,
}

fn now() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}
fn unix() -> i64 {
    chrono::Utc::now().timestamp()
}
fn iso(unix: i64) -> String {
    chrono::DateTime::from_timestamp(unix, 0).unwrap_or_default().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}
/// A new post id: the time in milliseconds and three more digits. Never the same twice in
/// one run, even for posts written in the same millisecond.
fn new_id() -> String {
    static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let fresh = chrono::Utc::now().timestamp_millis() as u64 * 1000 + rand::random::<u64>() % 1000;
    let mut last = LAST.load(std::sync::atomic::Ordering::Relaxed);
    loop {
        let id = fresh.max(last + 1);
        match LAST.compare_exchange(last, id, std::sync::atomic::Ordering::Relaxed, std::sync::atomic::Ordering::Relaxed) {
            Ok(_) => return id.to_string(),
            Err(seen) => last = seen,
        }
    }
}
fn sha256_hex(input: &str) -> String {
    Sha256::digest(input.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

fn migrate(db: &Connection) -> Result<()> {
    let done: usize = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    for (i, step) in MIGRATIONS.iter().enumerate().skip(done) {
        db.execute_batch(&format!("BEGIN; {step} PRAGMA user_version = {}; COMMIT;", i + 1))
            .with_context(|| format!("database migration {} failed", i + 1))?;
    }
    Ok(())
}

impl App {
    fn open() -> Result<Arc<App>> {
        let domain = std::env::var("MINISTODON_DOMAIN").context("set MINISTODON_DOMAIN, e.g. social.example.com")?;
        let path = PathBuf::from(std::env::var("MINISTODON_DB").unwrap_or_else(|_| "ministodon.sqlite".into()));
        let media_dir = match std::env::var("MINISTODON_MEDIA") {
            Ok(dir) => PathBuf::from(dir),
            Err(_) => path.parent().unwrap_or(std::path::Path::new(".")).join("media"),
        };
        let db = Connection::open(&path).with_context(|| format!("opening {}", path.display()))?;
        db.busy_timeout(Duration::from_secs(10))?;
        db.execute_batch("PRAGMA journal_mode=WAL;")?;
        let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        migrate(&db)?;
        let http = reqwest::Client::builder()
            .user_agent(concat!("ministodon/", env!("CARGO_PKG_VERSION")))
            .timeout(Duration::from_secs(20))
            .redirect(reqwest::redirect::Policy::limited(3))
            .build()?;
        let web_dir = std::env::var("MINISTODON_WEB").ok().filter(|v| !v.is_empty()).map(PathBuf::from);
        let setting = |name: &str| std::env::var(name).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        let google = setting("MINISTODON_GOOGLE_CLIENT_ID").zip(setting("MINISTODON_GOOGLE_CLIENT_SECRET"));
        let mail = setting("MINISTODON_RESEND_KEY").map(|key| (key, setting("MINISTODON_MAIL_FROM").unwrap_or_else(|| format!("Ministodon <ministodon@{domain}>"))));
        let app = Arc::new(App { domain, media_dir, web_dir, db: Mutex::new(db), http, sign_in_failures: Mutex::default(), google, pending: Mutex::default(), paths: Default::default(), mail });
        app.reload_paths()?;
        // The database is from before notifications were recorded.
        if (1..12).contains(&version) {
            if let Err(e) = notices::backfill(&app) {
                eprintln!("could not fill in earlier notifications: {e:#}");
            }
        }
        Ok(app)
    }

    fn base(&self) -> String {
        format!("https://{}", self.domain)
    }
    /// Reads which accounts have an address of their own. Call after adding such an account.
    fn reload_paths(&self) -> Result<()> {
        let db = self.db.lock().unwrap();
        let mut q = db.prepare("SELECT lower(username), path FROM actors WHERE path IS NOT NULL")?;
        let paths = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        *self.paths.write().unwrap() = paths;
        Ok(())
    }
    /// An account's permanent address. Normally `/users/<username>`; an account moved in from
    /// elsewhere keeps whatever address other servers already know it by.
    fn actor_uri(&self, username: &str) -> String {
        match self.paths.read().unwrap().get(&username.to_lowercase()) {
            Some(path) => format!("{}/{path}", self.base()),
            None => format!("{}/users/{username}", self.base()),
        }
    }
    /// The username whose address has this path (`users/alice`, `ap/users/1234`).
    fn username_at(&self, path: &str) -> Option<String> {
        if let Some((name, _)) = self.paths.read().unwrap().iter().find(|(_, p)| p.as_str() == path) {
            return Some(name.clone());
        }
        let name = path.strip_prefix("users/")?;
        (!name.is_empty() && !name.contains('/')).then(|| name.to_string())
    }
    fn post_uri(&self, username: &str, id: &str) -> String {
        format!("{}/statuses/{id}", self.actor_uri(username))
    }

    fn local_actor(&self, username: &str) -> Result<Option<LocalActor>> {
        self.actor_where("username = ?1 COLLATE NOCASE", params![username])
    }
    fn first_actor(&self) -> Result<Option<LocalActor>> {
        self.actor_where("1 ORDER BY id LIMIT 1", params![])
    }
    fn actor_where(&self, clause: &str, args: impl rusqlite::Params) -> Result<Option<LocalActor>> {
        let sql = format!("SELECT id, username, name, private_pem, public_pem, created_at, summary, avatar, header, fields FROM actors WHERE {clause}");
        Ok(self
            .db
            .lock()
            .unwrap()
            .query_row(&sql, args, |r| {
                Ok(LocalActor {
                    id: r.get(0)?,
                    username: r.get(1)?,
                    name: r.get(2)?,
                    private_pem: r.get(3)?,
                    public_pem: r.get(4)?,
                    created_at: r.get(5)?,
                    summary: r.get(6)?,
                    avatar: r.get(7)?,
                    header: r.get(8)?,
                    fields: serde_json::from_str(&r.get::<_, String>(9)?).unwrap_or_else(|_| json!([])),
                })
            })
            .optional()?)
    }

    /// The local username a URI like `https://<domain>/users/<name>` points at.
    fn local_username(&self, uri: &str) -> Option<String> {
        self.username_at(uri.strip_prefix(&format!("{}/", self.base()))?)
    }

    /// The id of the local post a URI like `https://<domain>/users/<name>/statuses/<id>` names.
    fn local_post_id(&self, uri: &str) -> Option<String> {
        let rest = uri.strip_prefix(&format!("{}/", self.base()))?;
        let (owner, id) = rest.split_once("/statuses/")?;
        self.username_at(owner)?;
        (!id.is_empty() && id.chars().all(|c| c.is_ascii_digit())).then(|| id.to_string())
    }

    fn posts_where(&self, clause: &str, args: impl rusqlite::Params) -> Result<Vec<Post>> {
        let sql = format!(
            "SELECT p.id, p.actor_id, a.username, p.content, p.created_at, p.in_reply_to, p.tags, p.mentions
             FROM posts p JOIN actors a ON a.id = p.actor_id WHERE {clause}"
        );
        let db = self.db.lock().unwrap();
        let mut q = db.prepare(&sql)?;
        let rows = q.query_map(args, |r| {
            Ok(Post {
                id: r.get(0)?,
                actor_id: r.get(1)?,
                username: r.get(2)?,
                content: r.get(3)?,
                created_at: r.get(4)?,
                in_reply_to: r.get(5)?,
                tags: serde_json::from_str(&r.get::<_, String>(6)?).unwrap_or(json!([])),
                mentions: serde_json::from_str(&r.get::<_, String>(7)?).unwrap_or_default(),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
    fn post(&self, id: &str) -> Result<Option<Post>> {
        Ok(self.posts_where("p.id = ?1", params![id])?.pop())
    }

    fn poll(&self, post_id: &str) -> Result<Option<Poll>> {
        let db = self.db.lock().unwrap();
        let row: Option<(String, bool, i64)> = db
            .query_row("SELECT options, multiple, expires_at FROM polls WHERE post_id = ?1", params![post_id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .optional()?;
        let Some((options, multiple, expires_at)) = row else { return Ok(None) };
        let options: Vec<String> = serde_json::from_str(&options)?;
        let mut votes = vec![0; options.len()];
        let mut q = db.prepare("SELECT choice, count(*) FROM poll_votes WHERE post_id = ?1 GROUP BY choice")?;
        for row in q.query_map(params![post_id], |r| Ok((r.get::<_, usize>(0)?, r.get::<_, i64>(1)?)))? {
            let (choice, count) = row?;
            if let Some(slot) = votes.get_mut(choice) {
                *slot = count;
            }
        }
        let voters =
            db.query_row("SELECT count(DISTINCT actor) FROM poll_votes WHERE post_id = ?1", params![post_id], |r| r.get(0))?;
        Ok(Some(Poll { options, multiple, expires_at, votes, voters }))
    }

    /// `(id, file, mime, description)` for each upload attached to a post, in upload order.
    fn attachments(&self, post_id: &str) -> Result<Vec<(String, String, String, String)>> {
        let db = self.db.lock().unwrap();
        let mut q = db.prepare("SELECT id, file, mime, description FROM media WHERE post_id = ?1 ORDER BY id")?;
        let rows = q.query_map(params![post_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
    fn media_url(&self, file: &str) -> String {
        format!("{}/media/{file}", self.base())
    }

    fn actor_json(&self, a: &LocalActor) -> Value {
        let uri = self.actor_uri(&a.username);
        let mut actor = json!({
            "@context": [AP_CONTEXT, "https://w3id.org/security/v1"],
            "id": uri,
            "type": "Person",
            "preferredUsername": a.username,
            "name": a.name,
            "url": format!("{}/@{}", self.base(), a.username),
            "inbox": format!("{uri}/inbox"),
            "outbox": format!("{uri}/outbox"),
            "followers": format!("{uri}/followers"),
            "published": a.created_at,
            "manuallyApprovesFollowers": false,
            "discoverable": true,
            "endpoints": { "sharedInbox": format!("{}/inbox", self.base()) },
            "publicKey": { "id": format!("{uri}#main-key"), "owner": uri, "publicKeyPem": a.public_pem },
        });
        actor["summary"] = json!(a.summary);
        let picture = |file: &String| json!({ "type": "Image", "mediaType": content_type(file), "url": self.media_url(file) });
        if let Some(file) = &a.avatar {
            actor["icon"] = picture(file);
        }
        if let Some(file) = &a.header {
            actor["image"] = picture(file);
        }
        actor["attachment"] = json!(self.profile_fields(a).into_iter().map(|(name, html)| json!({ "type": "PropertyValue", "name": name, "value": html })).collect::<Vec<_>>());
        actor
    }

    /// Profile fields as (name, HTML value). A value that is a web address becomes a link
    /// marked rel="me", which is how other sites verify that the profile is theirs.
    fn profile_fields(&self, a: &LocalActor) -> Vec<(String, String)> {
        let empty = Vec::new();
        a.fields
            .as_array()
            .unwrap_or(&empty)
            .iter()
            .filter_map(|f| Some((f["name"].as_str()?.to_string(), f["value"].as_str()?.trim().to_string())))
            .map(|(name, value)| {
                let safe = text::escape_html(&value);
                let is_link = value.starts_with("https://") && !value.contains(char::is_whitespace);
                (name, if is_link { format!(r#"<a href="{safe}" rel="me nofollow noopener noreferrer" target="_blank">{safe}</a>"#) } else { safe })
            })
            .collect()
    }

    /// The federated form of a post: a Note, or a Question when it carries a poll.
    fn object_json(&self, p: &Post) -> Result<Value> {
        let actor = self.actor_uri(&p.username);
        let mut cc = vec![format!("{actor}/followers")];
        cc.extend(p.mentions.iter().cloned());
        let attachments: Vec<Value> = self
            .attachments(&p.id)?
            .iter()
            .map(|(_, file, mime, description)| {
                json!({ "type": "Document", "mediaType": mime, "url": self.media_url(file), "name": description })
            })
            .collect();
        let mut object = json!({
            "id": self.post_uri(&p.username, &p.id),
            "type": "Note",
            "published": p.created_at,
            "attributedTo": actor,
            "inReplyTo": p.in_reply_to,
            "content": p.content,
            "url": format!("{}/@{}/{}", self.base(), p.username, p.id),
            "to": [PUBLIC],
            "cc": cc,
            "tag": p.tags,
            "attachment": attachments,
        });
        if let Some(poll) = self.poll(&p.id)? {
            let options: Vec<Value> = poll
                .options
                .iter()
                .zip(&poll.votes)
                .map(|(title, count)| json!({ "type": "Note", "name": title, "replies": { "type": "Collection", "totalItems": count } }))
                .collect();
            object["type"] = json!("Question");
            object[if poll.multiple { "anyOf" } else { "oneOf" }] = json!(options);
            object["endTime"] = json!(iso(poll.expires_at));
            object["votersCount"] = json!(poll.voters);
            if poll.expires_at <= unix() {
                object["closed"] = json!(iso(poll.expires_at));
            }
        }
        Ok(object)
    }

    fn activity_json(&self, kind: &str, p: &Post) -> Result<Value> {
        let object = self.object_json(p)?;
        let id = match kind {
            "Create" => format!("{}/activity", object["id"].as_str().unwrap()),
            _ => format!("{}#updates/{}", object["id"].as_str().unwrap(), unix()),
        };
        Ok(json!({
            "@context": AP_CONTEXT,
            "id": id,
            "type": kind,
            "actor": object["attributedTo"],
            "published": p.created_at,
            "to": object["to"],
            "cc": object["cc"],
            "object": object,
        }))
    }

    /// Notes that a server answered a delivery, or sent us something: it is alive.
    fn server_alive(&self, url: &str, heard: bool) {
        let Some(host) = host_of(url) else { return };
        let column = if heard { "last_heard" } else { "last_ok" };
        let _ = self.db.lock().unwrap().execute(
            &format!("INSERT INTO servers (host, {column}) VALUES (?1, ?2) ON CONFLICT (host) DO UPDATE SET {column} = ?2, failing_since = NULL"),
            params![host, unix()],
        );
    }

    /// Notes that a server did not answer. The first failure in a row starts the clock.
    fn server_failed(&self, url: &str) {
        let Some(host) = host_of(url) else { return };
        let _ = self.db.lock().unwrap().execute(
            "INSERT INTO servers (host, failing_since) VALUES (?1, ?2) ON CONFLICT (host) DO UPDATE SET failing_since = coalesce(failing_since, ?2)",
            params![host, unix()],
        );
    }

    /// Follower inboxes of an account, without those on servers that stopped answering.
    fn follower_inboxes(&self, actor_id: i64) -> Result<Vec<String>> {
        let db = self.db.lock().unwrap();
        let mut q = db.prepare("SELECT DISTINCT inbox FROM followers WHERE actor_id = ?1")?;
        let all: Vec<String> = q.query_map(params![actor_id], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        let mut q = db.prepare("SELECT host FROM servers WHERE failing_since <= ?1")?;
        let paused: HashSet<String> = q.query_map(params![unix() - PAUSE_AFTER], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(all.into_iter().filter(|inbox| !host_of(inbox).is_some_and(|h| paused.contains(&h))).collect())
    }

    fn enqueue(&self, actor_id: i64, inbox: &str, body: &Value) -> Result<()> {
        self.db.lock().unwrap().execute(
            "INSERT INTO deliveries (actor_id, inbox, body, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![actor_id, inbox, body.to_string(), unix()],
        )?;
        Ok(())
    }

    /// Queues an activity about a post for every follower's server and everyone it mentions,
    /// once per distinct inbox. Returns how many servers that is.
    fn fan_out(&self, p: &Post, activity: &Value) -> Result<usize> {
        let mut all = self.follower_inboxes(p.actor_id)?;
        let mut inboxes: Vec<String> = {
            let db = self.db.lock().unwrap();
            for mention in &p.mentions {
                let inbox: Option<String> =
                    db.query_row("SELECT inbox FROM remote_actors WHERE uri = ?1", params![mention], |r| r.get(0)).optional()?;
                all.extend(inbox);
            }
            all
        };
        inboxes.sort();
        inboxes.dedup();
        for inbox in &inboxes {
            self.enqueue(p.actor_id, inbox, activity)?;
        }
        Ok(inboxes.len())
    }

    /// Finds `@user@domain` through that domain's WebFinger.
    async fn resolve_mention(&self, user: &str, domain: &str) -> Result<RemoteActor> {
        let url = safe_url(&format!("https://{domain}/.well-known/webfinger?resource=acct:{user}@{domain}"))?;
        let doc: Value = self.http.get(url).header("accept", "application/jrd+json").send().await?.error_for_status()?.json().await?;
        let href = doc["links"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|l| l["rel"] == "self" && l["type"].as_str().is_some_and(|t| t.contains("activity+json")))
            .and_then(|l| l["href"].as_str())
            .context("webfinger has no ActivityPub link")?;
        self.remote_actor(href, false).await
    }

    /// Stores a post and queues it for delivery. Returns it with how many servers it goes to.
    async fn publish(&self, actor: &LocalActor, new: NewPost) -> Result<(Post, usize)> {
        if new.poll.is_some() && !new.media_ids.is_empty() {
            bail!("a post can carry a poll or images, not both");
        }
        if new.text.trim().is_empty() && new.media_ids.is_empty() {
            bail!("a post needs text or an image");
        }
        if let Some((options, seconds, _)) = &new.poll {
            if !(2..=4).contains(&options.len()) || options.iter().any(|o| o.trim().is_empty() || o.chars().count() > 50) {
                bail!("a poll needs 2 to 4 options of up to 50 characters each");
            }
            if !(300..=2_629_746).contains(seconds) {
                bail!("a poll must run between 5 minutes and 1 month");
            }
        }
        let in_reply_to = match &new.in_reply_to_id {
            Some(id) => {
                let parent = self.post(id)?.with_context(|| format!("no post {id} to reply to"))?;
                Some(self.post_uri(&parent.username, &parent.id))
            }
            None => new.reply_to_remote.as_ref().map(|r| r.0.clone()),
        };
        // A reply names the person it answers: that is how it reaches them, and how their
        // server knows to show it to them.
        let mut new = new;
        let mut known = HashMap::new();
        if let Some((_, author, handle, url)) = &new.reply_to_remote {
            let named = text::find_mentions(&new.text).iter().any(|(u, d)| format!("{u}@{d}").eq_ignore_ascii_case(handle));
            if !named {
                new.text = format!("@{handle} {}", new.text);
            }
            known.insert(handle.to_lowercase(), (author.clone(), url.clone()));
        }

        let mut links = HashMap::new();
        let mut mentions = Vec::new();
        let mut tags = Vec::new();
        for (user, domain) in text::find_mentions(&new.text) {
            let handle = format!("{user}@{domain}");
            let found = if let Some(pair) = known.get(&handle.to_lowercase()) {
                Some(pair.clone())
            } else if domain.eq_ignore_ascii_case(&self.domain) {
                self.local_actor(&user)?.map(|a| (self.actor_uri(&a.username), format!("{}/@{}", self.base(), a.username)))
            } else {
                self.resolve_mention(&user, &domain).await.ok().map(|r| (r.uri, r.url))
            };
            if let Some((uri, url)) = found {
                links.insert(handle.clone(), url);
                tags.push(json!({ "type": "Mention", "href": uri, "name": format!("@{handle}") }));
                mentions.push(uri);
            }
        }
        let formatted = text::format(&new.text, &self.base(), &links);
        for tag in &formatted.hashtags {
            tags.push(json!({ "type": "Hashtag", "href": format!("{}/tags/{}", self.base(), tag.to_lowercase()), "name": format!("#{tag}") }));
        }

        let id = new_id();
        {
            let mut db = self.db.lock().unwrap();
            let tx = db.transaction()?;
            tx.execute(
                "INSERT INTO posts (id, actor_id, content, created_at, in_reply_to, tags, mentions) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![id, actor.id, formatted.html, now(), in_reply_to, json!(tags).to_string(), json!(mentions).to_string()],
            )?;
            for media_id in new.media_ids.iter().take(4) {
                let attached = tx.execute(
                    "UPDATE media SET post_id = ?1 WHERE id = ?2 AND actor_id = ?3 AND post_id IS NULL",
                    params![id, media_id, actor.id],
                )?;
                if attached == 0 {
                    bail!("upload {media_id} does not exist or is already on a post");
                }
            }
            if let Some((options, seconds, multiple)) = &new.poll {
                tx.execute(
                    "INSERT INTO polls (post_id, options, multiple, expires_at) VALUES (?1, ?2, ?3, ?4)",
                    params![id, json!(options).to_string(), multiple, unix() + seconds],
                )?;
            }
            tx.commit()?;
        }
        let post = self.post(&id)?.context("post vanished after saving")?;
        let servers = self.fan_out(&post, &self.activity_json("Create", &post)?)?;
        if let Err(e) = notices::written(self, actor, &post) {
            eprintln!("could not record a notification: {e:#}");
        }
        Ok((post, servers))
    }

    async fn signed_post(&self, actor: &LocalActor, inbox: &str, body: &[u8]) -> Result<(u16, String)> {
        let url = safe_url(inbox)?;
        let key_id = format!("{}#main-key", self.actor_uri(&actor.username));
        let mut req = self.http.post(url.clone()).body(body.to_vec());
        for (name, value) in sig::sign_request(&actor.private_pem, &key_id, "POST", &url, Some(body))? {
            req = req.header(name, value);
        }
        let res = req.send().await?;
        let status = res.status().as_u16();
        let text: String = res.text().await.unwrap_or_default().chars().take(300).collect();
        Ok((status, text))
    }

    /// Fetches another server's actor document, signing the request as our first account so
    /// servers that require signed fetches answer too. Cached for a day unless `fresh`.
    async fn remote_actor(&self, uri: &str, fresh: bool) -> Result<RemoteActor> {
        let uri = uri.split('#').next().unwrap_or(uri);
        if !fresh {
            let cached = self
                .db
                .lock()
                .unwrap()
                .query_row(
                    "SELECT uri, public_pem, inbox, coalesce(url, uri) FROM remote_actors WHERE uri = ?1 AND fetched_at > ?2",
                    params![uri, unix() - 86_400],
                    |r| Ok(RemoteActor { uri: r.get(0)?, public_pem: r.get(1)?, inbox: r.get(2)?, url: r.get(3)? }),
                )
                .optional()?;
            if let Some(actor) = cached {
                return Ok(actor);
            }
        }
        let url = safe_url(uri)?;
        let mut req = self.http.get(url.clone()).header("accept", AP_JSON);
        if let Some(me) = self.first_actor()? {
            let key_id = format!("{}#main-key", self.actor_uri(&me.username));
            for (name, value) in sig::sign_request(&me.private_pem, &key_id, "GET", &url, None)? {
                req = req.header(name, value);
            }
        }
        let res = req.send().await?;
        if !res.status().is_success() {
            bail!("{uri} answered {}", res.status());
        }
        let doc: Value = res.json().await.context("actor document is not JSON")?;
        let id = doc["id"].as_str().context("actor has no id")?.to_string();
        let actor = RemoteActor {
            public_pem: doc["publicKey"]["publicKeyPem"].as_str().context("actor has no public key")?.to_string(),
            inbox: doc["endpoints"]["sharedInbox"].as_str().or(doc["inbox"].as_str()).context("actor has no inbox")?.to_string(),
            url: doc["url"].as_str().filter(|u| safe_url(u).is_ok()).unwrap_or(&id).to_string(),
            uri: id,
        };
        // The document must describe the URL we asked for, on that URL's own host.
        if safe_url(&actor.uri)?.host_str() != url.host_str() {
            bail!("actor id {} is not on {}", actor.uri, url.host_str().unwrap_or(""));
        }
        self.db.lock().unwrap().execute(
            "INSERT OR REPLACE INTO remote_actors (uri, public_pem, inbox, url, fetched_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![actor.uri, actor.public_pem, actor.inbox, actor.url, unix()],
        )?;
        reading::remember_actor(self, &actor.uri, &doc)?;
        Ok(actor)
    }

    /// Makes an access token for an account. Only its hash is stored, so it cannot be read
    /// back out of the database; the caller shows it once.
    fn issue_token(&self, actor_id: i64, label: &str) -> Result<String> {
        let token: String = (0..4).map(|_| format!("{:016x}", rand::random::<u64>())).collect();
        self.db.lock().unwrap().execute(
            "INSERT INTO tokens (hash, actor_id, label, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![sha256_hex(&token), actor_id, label, now()],
        )?;
        Ok(token)
    }

    /// One file of the web app: from MINISTODON_WEB if set, else from the copy in the binary.
    async fn web_file(&self, name: &str) -> Option<Vec<u8>> {
        match &self.web_dir {
            Some(dir) => tokio::fs::read(dir.join(name)).await.ok(),
            None => WebApp::get(name).map(|f| f.data.into_owned()),
        }
    }

    fn add_follower(&self, actor_id: i64, remote: &RemoteActor) -> Result<()> {
        self.db.lock().unwrap().execute(
            "INSERT OR REPLACE INTO followers (actor_id, uri, inbox, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![actor_id, remote.uri, remote.inbox, now()],
        )?;
        Ok(())
    }
}

/// Only fetch from or deliver to public HTTPS hosts named by a domain, never an IP address or
/// a bare local name, so a hostile activity cannot point the server at joy's own services.
fn safe_url(raw: &str) -> Result<reqwest::Url> {
    let url = reqwest::Url::parse(raw).with_context(|| format!("bad url {raw}"))?;
    let host = url.host_str().unwrap_or("");
    let is_ip = host.parse::<std::net::IpAddr>().is_ok() || host.starts_with('[');
    let local = host == "localhost" || host.ends_with(".localhost") || host.ends_with(".local") || host.ends_with(".internal");
    if url.scheme() != "https" || is_ip || local || !host.contains('.') || url.port().is_some_and(|p| p != 443) {
        bail!("refusing non-public url {raw}");
    }
    Ok(url)
}

fn ap(value: Value) -> Response {
    ([(header::CONTENT_TYPE, AP_JSON)], value.to_string()).into_response()
}
fn not_found() -> Response {
    (StatusCode::NOT_FOUND, "not found").into_response()
}
fn failure(e: anyhow::Error) -> Response {
    eprintln!("error: {e:#}");
    (StatusCode::INTERNAL_SERVER_ERROR, "internal error").into_response()
}

async fn webfinger(State(app): State<Arc<App>>, Query(q): Query<HashMap<String, String>>) -> Response {
    let resource = q.get("resource").map(String::as_str).unwrap_or("");
    let wanted = resource.strip_prefix("acct:").unwrap_or(resource);
    let username = match wanted.split_once('@') {
        Some((name, domain)) if domain.eq_ignore_ascii_case(&app.domain) => Some(name.to_string()),
        _ => app.local_username(wanted),
    };
    let actor = match username.map(|u| app.local_actor(&u)) {
        Some(Ok(Some(a))) => a,
        Some(Err(e)) => return failure(e),
        _ => return not_found(),
    };
    let uri = app.actor_uri(&actor.username);
    let body = json!({
        "subject": format!("acct:{}@{}", actor.username, app.domain),
        "aliases": [uri],
        "links": [{ "rel": "self", "type": AP_JSON, "href": uri }],
    });
    ([(header::CONTENT_TYPE, "application/jrd+json")], body.to_string()).into_response()
}

async fn actor_doc(State(app): State<Arc<App>>, Path(username): Path<String>) -> Response {
    match app.local_actor(&username) {
        Ok(Some(a)) => ap(app.actor_json(&a)),
        Ok(None) => not_found(),
        Err(e) => failure(e),
    }
}

async fn followers_doc(State(app): State<Arc<App>>, Path(username): Path<String>) -> Response {
    let Ok(Some(a)) = app.local_actor(&username) else { return not_found() };
    let count: i64 = app
        .db
        .lock()
        .unwrap()
        .query_row("SELECT count(*) FROM followers WHERE actor_id = ?1", params![a.id], |r| r.get(0))
        .unwrap_or(0);
    ap(json!({
        "@context": AP_CONTEXT,
        "id": format!("{}/followers", app.actor_uri(&a.username)),
        "type": "OrderedCollection",
        "totalItems": count,
    }))
}

async fn outbox_doc(State(app): State<Arc<App>>, Path(username): Path<String>) -> Response {
    let Ok(Some(a)) = app.local_actor(&username) else { return not_found() };
    let build = || -> Result<Value> {
        let total: i64 =
            app.db.lock().unwrap().query_row("SELECT count(*) FROM posts WHERE actor_id = ?1", params![a.id], |r| r.get(0))?;
        let recent = app.posts_where("p.actor_id = ?1 ORDER BY p.id DESC LIMIT 20", params![a.id])?;
        let items = recent.iter().map(|p| app.activity_json("Create", p)).collect::<Result<Vec<_>>>()?;
        Ok(json!({
            "@context": AP_CONTEXT,
            "id": format!("{}/outbox", app.actor_uri(&a.username)),
            "type": "OrderedCollection",
            "totalItems": total,
            "orderedItems": items,
        }))
    };
    build().map(ap).unwrap_or_else(failure)
}

async fn status_doc(State(app): State<Arc<App>>, Path((username, id)): Path<(String, String)>) -> Response {
    let found = app.post(&id).and_then(|p| match p {
        Some(p) if p.username.eq_ignore_ascii_case(&username) => app.object_json(&p).map(Some),
        _ => Ok(None),
    });
    match found {
        Ok(Some(mut object)) => {
            object["@context"] = json!(AP_CONTEXT);
            ap(object)
        }
        Ok(None) => not_found(),
        Err(e) => failure(e),
    }
}

/// Uploaded files, named by the server (`<id>.<ext>`), so the name is safe to join to the folder.
async fn media_file(State(app): State<Arc<App>>, Path(file): Path<String>) -> Response {
    if file.is_empty() || !file.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-')) || file.starts_with('.') {
        return not_found();
    }
    let mime: Option<String> =
        app.db.lock().unwrap().query_row("SELECT mime FROM media WHERE file = ?1", params![file], |r| r.get(0)).optional().unwrap_or(None);
    let (Some(mime), Ok(bytes)) = (mime, tokio::fs::read(app.media_dir.join(&file)).await) else { return not_found() };
    ([(header::CONTENT_TYPE, mime), (header::CACHE_CONTROL, "public, max-age=31536000, immutable".into())], bytes).into_response()
}

fn strip_tags(html: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in html.replace("</p><p>", " ").replace("<br>", " ").chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            c if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&amp;", "&")
}

/// Title and link-preview tags for a profile or post page. Crawlers and chat apps read these
/// from the HTML without running the app's JavaScript.
fn page_meta(app: &App, path: &str) -> Result<Option<String>> {
    let Some(rest) = path.strip_prefix("/@") else { return Ok(None) };
    let (username, post_id) = match rest.split_once('/') {
        Some((u, id)) => (u, Some(id)),
        None => (rest, None),
    };
    let Some(actor) = app.local_actor(username)? else { return Ok(None) };
    let handle = format!("@{}@{}", actor.username, app.domain);
    let (title, description, image) = match post_id {
        None => (format!("{} ({handle})", actor.name), format!("Posts from {} on {}", actor.name, app.domain), None),
        Some(id) => match app.post(id)? {
            Some(p) if p.actor_id == actor.id => {
                let image = app.attachments(&p.id)?.into_iter().find(|a| a.2.starts_with("image/")).map(|a| app.media_url(&a.1));
                (format!("{} ({handle})", actor.name), strip_tags(&p.content).chars().take(300).collect(), image)
            }
            _ => return Ok(None),
        },
    };
    let esc = text::escape_html;
    let mut meta = format!(
        r#"<title>{}</title><meta name="description" content="{}"><meta property="og:title" content="{}"><meta property="og:description" content="{}"><meta property="og:type" content="article"><meta property="og:url" content="{}{}">"#,
        esc(&title), esc(&description), esc(&title), esc(&description), app.base(), esc(path)
    );
    if let Some(image) = image {
        meta.push_str(&format!(r#"<meta property="og:image" content="{}"><meta name="twitter:card" content="summary_large_image">"#, esc(&image)));
    }
    Ok(Some(meta))
}

fn content_type(file: &str) -> &'static str {
    match file.rsplit('.').next().unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "webmanifest" => "application/manifest+json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// Everything that is not an API or federation endpoint. Other servers asking `/@name` or
/// `/@name/<id>` for JSON get the ActivityPub object. Browsers get the Angular app: its own
/// files by name, and for any other address its `index.html`, which then routes in the browser.
async fn web(State(app): State<Arc<App>>, uri: Uri, headers: HeaderMap) -> Response {
    let path = uri.path();
    if ["/api/", "/auth/", "/ap/", "/proxy/", "/users/", "/media/", "/.well-known/", "/nodeinfo/", "/inbox"].iter().any(|p| path.starts_with(p)) {
        return not_found();
    }
    let wants_json = headers.get(header::ACCEPT).and_then(|v| v.to_str().ok()).is_some_and(|a| a.contains("json"));
    if let (true, Some(rest)) = (wants_json, path.strip_prefix("/@")) {
        let (username, post_id) = match rest.split_once('/') {
            Some((u, id)) => (u, Some(id)),
            None => (rest, None),
        };
        let Ok(Some(actor)) = app.local_actor(username) else { return not_found() };
        return match post_id.map(|id| app.post(id)) {
            None => ap(app.actor_json(&actor)),
            Some(Ok(Some(p))) if p.actor_id == actor.id => app
                .object_json(&p)
                .map(|mut o| {
                    o["@context"] = json!(AP_CONTEXT);
                    ap(o)
                })
                .unwrap_or_else(failure),
            Some(Err(e)) => failure(e),
            Some(Ok(_)) => not_found(),
        };
    }
    // A file of the app: every path segment is a plain name, so it cannot leave the folder.
    let segments: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    let plain = |s: &&str| !s.is_empty() && !s.starts_with('.') && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
    if segments.iter().all(plain) && segments.last().is_some_and(|s| s.contains('.')) {
        return match app.web_file(&segments.join("/")).await {
            // Built files carry a content hash in their name, so they never change.
            Some(bytes) => {
                let hashed = segments.last().is_some_and(|s| s.matches(['-', '.']).count() >= 2 && !s.ends_with(".html"));
                let cache = if hashed { "public, max-age=31536000, immutable" } else { "no-cache" };
                ([(header::CONTENT_TYPE, content_type(segments.last().unwrap())), (header::CACHE_CONTROL, cache)], bytes).into_response()
            }
            None => not_found(),
        };
    }
    let Some(shell) = app.web_file("index.html").await.and_then(|b| String::from_utf8(b).ok()) else { return not_found() };
    let html = match page_meta(&app, path) {
        Ok(Some(meta)) => match (shell.find("<title>"), shell.find("</title>")) {
            (Some(a), Some(b)) if a < b => format!("{}{meta}{}", &shell[..a], &shell[b + "</title>".len()..]),
            _ => shell,
        },
        Ok(None) => shell,
        Err(e) => return failure(e),
    };
    // The app only ever loads its own scripts, so injected markup cannot run code or reach the
    // sign-in tokens kept in the browser. Angular adds its component styles inline.
    let csp = "default-src 'self'; img-src 'self' blob: data:; media-src 'self' blob:; style-src 'self' 'unsafe-inline'; object-src 'none'; base-uri 'self'; frame-ancestors 'none'";
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
            (header::CONTENT_SECURITY_POLICY, csp),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::REFERRER_POLICY, "same-origin"),
        ],
        html,
    )
        .into_response()
}

async fn nodeinfo_links(State(app): State<Arc<App>>) -> Response {
    axum::Json(json!({ "links": [{
        "rel": "http://nodeinfo.diaspora.software/ns/schema/2.0",
        "href": format!("{}/nodeinfo/2.0", app.base()),
    }]}))
    .into_response()
}

async fn nodeinfo(State(app): State<Arc<App>>) -> Response {
    let db = app.db.lock().unwrap();
    let users: i64 = db.query_row("SELECT count(*) FROM actors", [], |r| r.get(0)).unwrap_or(0);
    let posts: i64 = db.query_row("SELECT count(*) FROM posts", [], |r| r.get(0)).unwrap_or(0);
    axum::Json(json!({
        "version": "2.0",
        "software": { "name": "ministodon", "version": env!("CARGO_PKG_VERSION") },
        "protocols": ["activitypub"],
        "services": { "inbound": [], "outbound": [] },
        "openRegistrations": false,
        "usage": { "users": { "total": users }, "localPosts": posts },
        "metadata": {},
    }))
    .into_response()
}

/// Every server-to-server message arrives here. Nothing is acted on until its HTTP signature
/// verifies against the sending actor's published key.
async fn inbox(State(app): State<Arc<App>>, uri: Uri, headers: HeaderMap, body: Bytes) -> Response {
    let reject = |why: String| (StatusCode::UNAUTHORIZED, why).into_response();
    let Ok(activity) = serde_json::from_slice::<Value>(&body) else {
        return (StatusCode::BAD_REQUEST, "body is not JSON").into_response();
    };
    let kind = activity["type"].as_str().unwrap_or("").to_string();
    let Some(sig_header) = headers.get("signature").and_then(|v| v.to_str().ok()) else {
        return reject("request is not signed".into());
    };
    let parsed = match sig::parse_signature_header(sig_header) {
        Ok(p) => p,
        Err(e) => return reject(format!("{e:#}")),
    };
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).map(str::to_string);
    let path = uri.path_and_query().map(|p| p.as_str()).unwrap_or(uri.path());

    let mut verified = None;
    for fresh in [false, true] {
        match app.remote_actor(&parsed.key_id, fresh).await {
            Ok(remote) => match sig::verify_request(&parsed, &remote.public_pem, "POST", path, header, &body) {
                Ok(()) => {
                    verified = Some(remote);
                    break;
                }
                // A cached key may be stale after the sender rotated it: fetch once more.
                Err(e) if fresh => return reject(format!("{e:#}")),
                Err(_) => {}
            },
            // Servers announce deleted accounts whose keys are already gone. Nothing to do.
            Err(_) if kind == "Delete" => return StatusCode::ACCEPTED.into_response(),
            Err(e) if fresh => return reject(format!("could not fetch the signing key: {e:#}")),
            Err(_) => {}
        }
    }
    let Some(remote) = verified else { return reject("signature does not verify".into()) };
    let claimed = activity["actor"].as_str().or(activity["actor"]["id"].as_str()).unwrap_or("");
    if claimed != remote.uri {
        return reject(format!("signed by {} but the activity is from {claimed}", remote.uri));
    }
    match handle_activity(&app, &remote, &kind, &activity) {
        Ok(()) => {
            // A boost names a post on a third server: fetch it after answering.
            if let (true, Some(post)) = (kind == "Announce", activity["object"].as_str().map(str::to_string)) {
                let (app, booster) = (app.clone(), remote.uri.clone());
                let at = activity["published"].as_str().map(str::to_string).unwrap_or_else(now);
                tokio::spawn(async move {
                    if let Err(e) = reading::on_boost(&app, &booster, &post, &at).await {
                        eprintln!("could not show a boost by {booster}: {e:#}");
                    }
                });
            }
            StatusCode::ACCEPTED.into_response()
        }
        Err(e) => failure(e),
    }
}

fn handle_activity(app: &App, remote: &RemoteActor, kind: &str, activity: &Value) -> Result<()> {
    let object = &activity["object"];
    let object_id = object.as_str().or(object["id"].as_str()).unwrap_or("");
    app.server_alive(&remote.uri, true);
    // The feed and direct messages. A post this side cannot use must not stop the rest.
    if let Err(e) = reading::on_activity(app, &remote.uri, kind, activity) {
        eprintln!("could not read a {kind} from {}: {e:#}", remote.uri);
    }
    let local_actor = |uri: &str| app.local_username(uri).and_then(|u| app.local_actor(&u).ok().flatten());
    let interact = |post_id: &str, kind: &str, reference: &str| -> Result<()> {
        app.db.lock().unwrap().execute(
            "INSERT OR IGNORE INTO interactions (post_id, actor, kind, ref) VALUES (?1, ?2, ?3, ?4)",
            params![post_id, remote.uri, kind, reference],
        )?;
        Ok(())
    };
    match kind {
        "Follow" => {
            let Some(local) = local_actor(object_id) else { return Ok(()) };
            app.add_follower(local.id, remote)?;
            notices::add(app, local.id, "follow", &remote.uri, "", "", &now())?;
            let me = app.actor_uri(&local.username);
            let accept = json!({
                "@context": AP_CONTEXT,
                "id": format!("{me}#accepts/follows/{}", rand::random::<u64>()),
                "type": "Accept",
                "actor": me,
                "object": activity,
            });
            return app.enqueue(local.id, &remote.inbox, &accept);
        }
        "Undo" => {
            let target = object["object"].as_str().or(object["object"]["id"].as_str()).unwrap_or("");
            match object["type"].as_str() {
                Some("Follow") => {
                    if let Some(local) = local_actor(target) {
                        app.db.lock().unwrap().execute(
                            "DELETE FROM followers WHERE actor_id = ?1 AND uri = ?2",
                            params![local.id, remote.uri],
                        )?;
                        notices::undo(app, local.id, "follow", &remote.uri, "")?;
                    }
                }
                Some(undone @ ("Like" | "Announce")) => {
                    if let Some(post_id) = app.local_post_id(target) {
                        let kind = if undone == "Like" { "like" } else { "boost" };
                        app.db.lock().unwrap().execute(
                            "DELETE FROM interactions WHERE post_id = ?1 AND actor = ?2 AND kind = ?3",
                            params![post_id, remote.uri, kind],
                        )?;
                        if let Some(post) = app.post(&post_id)? {
                            notices::undo(app, post.actor_id, kind, &remote.uri, &post_id)?;
                        }
                    }
                }
                _ => {}
            }
            return Ok(());
        }
        "Like" | "Announce" => {
            if let Some(post_id) = app.local_post_id(object_id) {
                let kind = if kind == "Like" { "like" } else { "boost" };
                interact(&post_id, kind, "")?;
                return notices::reaction(app, &post_id, kind, &remote.uri);
            }
        }
        "Delete" => {
            let db = app.db.lock().unwrap();
            if object_id == remote.uri {
                db.execute("DELETE FROM followers WHERE uri = ?1", params![remote.uri])?;
                db.execute("DELETE FROM interactions WHERE actor = ?1", params![remote.uri])?;
                db.execute("DELETE FROM notices WHERE who = ?1", params![remote.uri])?;
            } else {
                db.execute("DELETE FROM interactions WHERE actor = ?1 AND kind = 'reply' AND ref = ?2", params![remote.uri, object_id])?;
                db.execute("DELETE FROM notices WHERE who = ?1 AND uri = ?2 AND uri != ''", params![remote.uri, object_id])?;
            }
            return Ok(());
        }
        "Create" => {
            if let Some(post_id) = object["inReplyTo"].as_str().and_then(|uri| app.local_post_id(uri)) {
                // Mastodon sends a poll vote as a Note with no content, named after the option.
                let vote = object["name"].as_str().filter(|_| object["content"].as_str().unwrap_or("").is_empty());
                match (vote, app.poll(&post_id)?) {
                    (Some(option), Some(poll)) => {
                        let choice = poll.options.iter().position(|o| o == option);
                        if let (Some(choice), true) = (choice, poll.expires_at > unix()) {
                            let db = app.db.lock().unwrap();
                            if !poll.multiple {
                                db.execute("DELETE FROM poll_votes WHERE post_id = ?1 AND actor = ?2", params![post_id, remote.uri])?;
                            }
                            db.execute(
                                "INSERT OR IGNORE INTO poll_votes (post_id, actor, choice) VALUES (?1, ?2, ?3)",
                                params![post_id, remote.uri, choice as i64],
                            )?;
                            db.execute("UPDATE polls SET dirty = 1 WHERE post_id = ?1", params![post_id])?;
                        }
                        return Ok(());
                    }
                    _ => {
                        interact(&post_id, "reply", object_id)?;
                        if let Err(e) = notify::reply(app, &post_id, &reading::person(app, &remote.uri), object) {
                            eprintln!("could not queue a reply email: {e:#}");
                        }
                    }
                }
            }
            if let Err(e) = notices::arrived(app, &remote.uri, activity, &now()) {
                eprintln!("could not record a notification: {e:#}");
            }
        }
        _ => {}
    }
    // Posts and boosts are also kept whole for a week, so a feed or notifications can be filled
    // in from them later. Nothing else is: video servers report every view and download.
    if !["Create", "Announce"].contains(&kind) {
        return Ok(());
    }
    app.db.lock().unwrap().execute(
        "INSERT OR IGNORE INTO received (activity_id, actor, type, body, received_at) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![activity["id"].as_str(), remote.uri, kind, activity.to_string(), now()],
    )?;
    Ok(())
}

/// Tells followers a poll's new tallies: at most once a minute while votes arrive, and once
/// more when it closes.
fn queue_poll_updates(app: &App) -> Result<()> {
    let due: Vec<(String, bool)> = {
        let db = app.db.lock().unwrap();
        let mut q = db.prepare(
            "SELECT post_id, expires_at <= ?1 FROM polls
             WHERE (dirty = 1 AND update_sent_at <= ?1 - 60) OR (expires_at <= ?1 AND closed_sent = 0)",
        )?;
        let rows = q.query_map(params![unix()], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        rows
    };
    for (post_id, closed) in due {
        if let Some(post) = app.post(&post_id)? {
            app.fan_out(&post, &app.activity_json("Update", &post)?)?;
        }
        app.db.lock().unwrap().execute(
            "UPDATE polls SET dirty = 0, update_sent_at = ?2, closed_sent = closed_sent OR ?3 WHERE post_id = ?1",
            params![post_id, unix(), closed],
        )?;
    }
    Ok(())
}

/// Sends queued activities, retrying failures with a growing delay (1 min, 2, 4 ... up to
/// 12 hours apart, about 4 days in total) before giving up on that delivery.
async fn delivery_worker(app: Arc<App>) {
    // For rehearsing a migration beside the live server: everything works and is queued, but
    // nothing is sent, so other servers never hear from the copy.
    let sending = !std::env::var("MINISTODON_DELIVERY").is_ok_and(|v| v.eq_ignore_ascii_case("off"));
    if !sending {
        eprintln!("MINISTODON_DELIVERY=off: outgoing activities are queued, not sent");
    }
    loop {
        if let Err(e) = queue_poll_updates(&app) {
            eprintln!("poll update failed: {e:#}");
        }
        if !sending {
            tokio::time::sleep(Duration::from_secs(3)).await;
            continue;
        }
        let due: Vec<(i64, i64, String, String, i64)> = {
            let db = app.db.lock().unwrap();
            let mut q = db
                .prepare("SELECT id, actor_id, inbox, body, attempts FROM deliveries WHERE done = 0 AND next_attempt_at <= ?1 ORDER BY id LIMIT 20")
                .unwrap();
            let rows = q
                .query_map(params![unix()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
                .and_then(|rows| rows.collect())
                .unwrap_or_default();
            rows
        };
        for (id, actor_id, inbox, body, attempts) in due {
            let sender = app.actor_where("id = ?1", params![actor_id]);
            let outcome = match sender {
                Ok(Some(actor)) => app.signed_post(&actor, &inbox, body.as_bytes()).await,
                _ => Err(anyhow!("sending account no longer exists")),
            };
            let (ok, result) = match outcome {
                Ok((status, _)) if (200..300).contains(&status) => (true, status.to_string()),
                Ok((status, text)) => (false, format!("{status} {text}")),
                Err(e) => (false, format!("{e:#}")),
            };
            // 4xx other than rate limiting means the receiver will never take it.
            let hopeless = result.starts_with('4') && !result.starts_with("429");
            let done = ok || hopeless || attempts + 1 >= MAX_ATTEMPTS;
            let next = unix() + retry_delay(attempts);
            // Any answer below 500 shows the server is there, even one that refuses us.
            if ok || result.starts_with(['1', '2', '3', '4']) && result.as_bytes().get(3) == Some(&b' ') {
                app.server_alive(&inbox, false);
            } else {
                app.server_failed(&inbox);
            }
            if !ok {
                eprintln!("delivery {id} to {inbox} failed (attempt {}): {result}", attempts + 1);
            }
            let _ = app.db.lock().unwrap().execute(
                "UPDATE deliveries SET attempts = attempts + 1, done = ?2, next_attempt_at = ?3, last_result = ?4 WHERE id = ?1",
                params![id, done, next, result],
            );
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
}

async fn serve(app: Arc<App>) -> Result<()> {
    let port: u16 = std::env::var("MINISTODON_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(11770);
    tokio::fs::create_dir_all(&app.media_dir).await.with_context(|| format!("creating {}", app.media_dir.display()))?;
    let router = Router::new()
        .route("/health", get(|| async { "OK" }))
        .route("/.well-known/webfinger", get(webfinger))
        .route("/.well-known/nodeinfo", get(nodeinfo_links))
        .route("/nodeinfo/2.0", get(nodeinfo))
        .route("/inbox", post(inbox))
        // Accounts moved in from Mastodon 4.5 or later are addressed by number.
        .route("/ap/users/{id}", get(|s: State<Arc<App>>, Path(id): Path<String>| async move {
            match s.username_at(&format!("ap/users/{id}")) {
                Some(name) => actor_doc(s, Path(name)).await,
                None => not_found(),
            }
        }))
        .route("/ap/users/{id}/inbox", post(inbox))
        .route("/ap/users/{id}/outbox", get(|s: State<Arc<App>>, Path(id): Path<String>| async move {
            match s.username_at(&format!("ap/users/{id}")) {
                Some(name) => outbox_doc(s, Path(name)).await,
                None => not_found(),
            }
        }))
        .route("/ap/users/{id}/followers", get(|s: State<Arc<App>>, Path(id): Path<String>| async move {
            match s.username_at(&format!("ap/users/{id}")) {
                Some(name) => followers_doc(s, Path(name)).await,
                None => not_found(),
            }
        }))
        .route("/ap/users/{id}/statuses/{post}", get(|s: State<Arc<App>>, Path((id, post)): Path<(String, String)>| async move {
            match s.username_at(&format!("ap/users/{id}")) {
                Some(name) => status_doc(s, Path((name, post))).await,
                None => not_found(),
            }
        }))
        .route("/users/{username}", get(actor_doc))
        .route("/users/{username}/inbox", post(inbox))
        .route("/users/{username}/outbox", get(outbox_doc))
        .route("/users/{username}/followers", get(followers_doc))
        .route("/users/{username}/statuses/{id}", get(status_doc))
        .route("/media/{file}", get(media_file))
        .route("/api/v1/accounts/verify_credentials", get(api::verify_credentials))
        .route("/api/v1/statuses", post(api::create_status))
        .route("/api/v1/statuses/{id}", get(api::get_status))
        .route("/api/v2/media", post(api::upload_media).layer(DefaultBodyLimit::max(api::MAX_UPLOAD + 64 * 1024)))
        .route("/auth/google", get(admin::google_start))
        .route("/auth/google/callback", get(admin::google_callback))
        .route("/api/ministodon/sign_in_methods", get(admin::methods))
        .route("/api/ministodon/google/redeem", post(admin::google_redeem))
        .route("/api/ministodon/admin/overview", get(admin::overview))
        .route("/api/ministodon/admin/followers", get(admin::followers))
        .route("/api/ministodon/admin/action", post(admin::action))
        .route("/api/ministodon/sign_in", post(api::sign_in))
        .route("/api/ministodon/sign_out", post(api::sign_out))
        .route("/api/ministodon/password", post(api::change_password))
        .route("/api/ministodon/feed", get(reading::feed))
        .route("/api/ministodon/following", get(reading::following))
        .route("/api/ministodon/follow", post(reading::follow_account))
        .route("/api/ministodon/unfollow", post(reading::unfollow_account))
        .route("/api/ministodon/conversations", get(reading::conversations))
        .route("/api/ministodon/conversation", get(reading::conversation))
        .route("/api/ministodon/messages", post(reading::send_message))
        .route("/api/ministodon/handles", get(reading::handles))
        .route("/api/ministodon/lookup", get(reading::lookup))
        .route("/api/ministodon/interact", get(interact::interact))
        .route("/api/ministodon/card", get(cards::card))
        .route("/api/ministodon/thread", get(thread::thread))
        .route("/api/ministodon/notices", get(notices::list))
        .route("/api/ministodon/notices/unread", get(notices::unread))
        .route("/api/ministodon/notices/seen", post(notices::seen))
        .route("/api/ministodon/react", post(reading::react_to))
        .route("/api/ministodon/dead_followers", get(reading::dead_followers).post(reading::remove_dead_followers))
        .route("/api/ministodon/reply", post(reading::reply_to))
        .route("/api/ministodon/notifications", get(notify::settings).post(notify::save_settings))
        .route("/proxy/media", get(reading::proxy_media))
        .route("/api/v1/directory", get(api::directory))
        .route("/api/v1/accounts/lookup", get(api::lookup))
        .route("/api/v1/accounts/{id}/statuses", get(api::account_statuses))
        .route("/api/v1/statuses/{id}/context", get(api::context))
        .fallback(get(web))
        .with_state(app.clone());
    tokio::spawn(delivery_worker(app.clone()));
    tokio::spawn(notify::worker(app.clone()));
    let reader = app.clone();
    tokio::spawn(async move {
        let (mut tried, mut ticks) = (std::collections::HashSet::new(), 0u64);
        loop {
            if ticks % 180 == 0 {
                if let Err(e) = reading::prune(&reader) {
                    eprintln!("could not prune old posts: {e:#}");
                }
            }
            reading::learn_accounts(&reader, &mut tried).await;
            ticks += 1;
            tokio::time::sleep(std::time::Duration::from_secs(20)).await;
        }
    });
    // `ministodon import` runs as its own process: pick up the addresses it adds.
    let watcher = app.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(15)).await;
            if let Err(e) = watcher.reload_paths() {
                eprintln!("could not re-read account addresses: {e:#}");
            }
        }
    });
    // Loopback unless told otherwise: the server expects a proxy in front of it for HTTPS.
    let bind = std::env::var("MINISTODON_BIND").unwrap_or_else(|_| "127.0.0.1".into());
    let listener = tokio::net::TcpListener::bind((bind.as_str(), port)).await.with_context(|| format!("listening on {bind}:{port}"))?;
    eprintln!("ministodon for {} listening on {bind}:{port}", app.domain);
    axum::serve(listener, router)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}

/// The built Angular app, compiled into the binary.
#[derive(rust_embed::RustEmbed)]
#[folder = "../web/dist/web/browser"]
struct WebApp;

const USAGE: &str = "usage:
  ministodon serve
  ministodon actor create <username> [display name]
  ministodon actor import <username> <private-key.pem> [display name]   keep an existing account's key
  ministodon actor list
  ministodon password set <username>           lets the account sign in on the web
  ministodon email add <username> <email>      that Google account may sign in to this account
  ministodon email remove <username> <email>
  ministodon email list
  ministodon admin grant <username>            may use the admin page; also: admin revoke
  ministodon token create <username> [label]   access token for apps that speak Mastodon's API; shown once
  ministodon token list
  ministodon token revoke <username> <label>
  ministodon post <username> <text>
  ministodon follower add <username> <remote actor url>                 e.g. from a Mastodon backup
  ministodon follower list <username>
  ministodon probe <username> <inbox url>      send one signed post straight to an inbox, print the answer
  ministodon queue                             pending and failed deliveries
  ministodon notify <username> <email|off>     email about direct messages and replies
  ministodon follow <username> <user@domain>   follow an account on another server
  ministodon previews list                     sites whose links show a preview; also:
                                               previews add <site>..., previews remove <site>
  ministodon feed backfill                     put already-received posts into feeds (after an import)
  ministodon import <export folder>            accounts, followers, posts and media from another
                                               server (see docs/migrating.md); safe to repeat
  ministodon backup <new file>                 consistent copy of the database, while running
  ministodon version

environment: MINISTODON_DOMAIN (required), MINISTODON_DB (default ministodon.sqlite),
  MINISTODON_MEDIA (default: media/ beside the database), MINISTODON_PORT (default 11770),
  MINISTODON_BIND (default 127.0.0.1; the address to listen on),
  MINISTODON_RESEND_KEY and MINISTODON_MAIL_FROM to send notification email through Resend,
  MINISTODON_WEB (serve the web app from this folder, not the copy built into the binary),
  MINISTODON_DELIVERY=off to queue outgoing activities without sending them,
  MINISTODON_GOOGLE_CLIENT_ID and MINISTODON_GOOGLE_CLIENT_SECRET to offer Google sign-in";

fn need_actor(app: &App, username: &str) -> Result<LocalActor> {
    app.local_actor(username)?.with_context(|| format!("no local account named {username}"))
}

async fn run(args: Vec<String>) -> Result<()> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    if matches!(args.as_slice(), ["version" | "--version" | "-V"]) {
        println!("ministodon {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    let app = App::open()?;
    match args.as_slice() {
        ["serve"] => serve(app).await?,
        ["actor", "create", username, rest @ ..] | ["actor", "import", username, _, rest @ ..] => {
            let private = if args[1] == "import" {
                let pem = std::fs::read_to_string(args[3]).with_context(|| format!("reading {}", args[3]))?;
                sig::parse_private(&pem)?;
                pem
            } else {
                sig::generate_key()?
            };
            if !admin::valid_username(username) {
                bail!("a username is 1 to 30 letters, digits or underscores");
            }
            let name = if rest.is_empty() { username.to_string() } else { rest.join(" ") };
            app.db.lock().unwrap().execute(
                "INSERT INTO actors (username, name, private_pem, public_pem, created_at) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT (username) DO UPDATE SET name = ?2, private_pem = ?3, public_pem = ?4",
                params![username, name, private, sig::public_pem(&private)?, now()],
            )?;
            println!("{}", app.actor_uri(username));
        }
        ["actor", "list"] => {
            let db = app.db.lock().unwrap();
            let mut q = db.prepare(
                "SELECT username, (SELECT count(*) FROM posts WHERE actor_id = actors.id),
                        (SELECT count(*) FROM followers WHERE actor_id = actors.id) FROM actors ORDER BY id",
            )?;
            for row in q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?)))? {
                let (username, posts, followers) = row?;
                println!("{username}\t{posts} posts\t{followers} followers");
            }
        }
        ["token", "create", username, rest @ ..] => {
            let actor = need_actor(&app, username)?;
            let label = if rest.is_empty() { "default".to_string() } else { rest.join(" ") };
            let token = app.issue_token(actor.id, &label)?;
            println!("{token}");
        }
        ["previews", "list"] => {
            for site in cards::sites(&app)? {
                println!("{site}");
            }
        }
        ["previews", "add", typed @ ..] if !typed.is_empty() => {
            for site in typed {
                println!("{}", cards::add_site(&app, site)?);
            }
        }
        ["previews", "remove", site] => cards::remove_site(&app, site)?,
        ["token", "list"] => {
            let db = app.db.lock().unwrap();
            let mut q = db.prepare("SELECT a.username, t.label, t.created_at FROM tokens t JOIN actors a ON a.id = t.actor_id ORDER BY t.created_at")?;
            for row in q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))? {
                let (username, label, created) = row?;
                println!("{username}\t{label}\t{created}");
            }
        }
        ["token", "revoke", username, label @ ..] if !label.is_empty() => {
            let actor = need_actor(&app, username)?;
            let removed =
                app.db.lock().unwrap().execute("DELETE FROM tokens WHERE actor_id = ?1 AND label = ?2", params![actor.id, label.join(" ")])?;
            println!("{removed} token(s) revoked");
        }
        ["password", "set", username] => {
            use std::io::IsTerminal;
            let actor = need_actor(&app, username)?;
            let password = if std::io::stdin().is_terminal() {
                let first = rpassword::prompt_password(format!("New password for {}: ", actor.username))?;
                if first != rpassword::prompt_password("Again: ")? {
                    bail!("the two passwords differ; nothing changed");
                }
                first
            } else {
                let mut line = String::new();
                std::io::stdin().read_line(&mut line)?;
                line.trim_end_matches(['\r', '\n']).to_string()
            };
            api::set_password(&app, actor.id, &password)?;
            println!("password set for {}; they can now sign in on the web", actor.username);
        }
        ["admin", change @ ("grant" | "revoke"), username] => {
            let actor = need_actor(&app, username)?;
            admin::set_admin(&app, actor.id, *change == "grant", false)?;
            println!("{} is {} an admin", actor.username, if *change == "grant" { "now" } else { "no longer" });
        }
        ["email", "add", username, email] => {
            let actor = need_actor(&app, username)?;
            admin::link_email(&app, actor.id, email)?;
            println!("signing in with Google as {} now signs in to {}", email.to_lowercase(), actor.username);
        }
        ["email", "remove", username, email] => {
            let actor = need_actor(&app, username)?;
            println!("{} link(s) removed", admin::unlink_email(&app, actor.id, email)?);
        }
        ["email", "list"] => {
            let db = app.db.lock().unwrap();
            let mut q = db.prepare("SELECT a.username, e.email FROM sign_in_emails e JOIN actors a ON a.id = e.actor_id ORDER BY a.username, e.email")?;
            for row in q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
                let (username, email) = row?;
                println!("{username}\t{email}");
            }
        }
        ["import", dir] => {
            let report = import::run(&app, std::path::Path::new(dir))?;
            print!("{report}");
        }
        ["backup", file] => {
            // A consistent copy of the whole database, safe to take while the server runs.
            app.db.lock().unwrap().execute("VACUUM INTO ?1", params![file]).with_context(|| format!("writing {file}"))?;
            println!("database copied to {file}; uploads are separate, in {}", app.media_dir.display());
        }
        ["post", username, text @ ..] if !text.is_empty() => {
            let actor = need_actor(&app, username)?;
            let (post, servers) = app.publish(&actor, NewPost { text: text.join(" "), ..Default::default() }).await?;
            println!("{} queued for {servers} server(s)", app.post_uri(&post.username, &post.id));
        }
        ["follower", "add", username, uri] => {
            let actor = need_actor(&app, username)?;
            let remote = app.remote_actor(uri, true).await?;
            app.add_follower(actor.id, &remote)?;
            println!("{} now receives {}'s posts at {}", remote.uri, actor.username, remote.inbox);
        }
        ["follower", "list", username] => {
            let actor = need_actor(&app, username)?;
            let db = app.db.lock().unwrap();
            let mut q = db.prepare("SELECT uri, inbox FROM followers WHERE actor_id = ?1 ORDER BY created_at")?;
            for row in q.query_map(params![actor.id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
                let (uri, inbox) = row?;
                println!("{uri}\t{inbox}");
            }
        }
        ["probe", username, inbox] => {
            let actor = need_actor(&app, username)?;
            let (post, _) = app.publish(&actor, NewPost { text: "Ministodon signature probe.".into(), ..Default::default() }).await?;
            let body = app.activity_json("Create", &post)?.to_string();
            let (status, text) = app.signed_post(&actor, inbox, body.as_bytes()).await?;
            println!("{inbox} answered {status} {text}");
        }
        ["notify", username, email] => {
            let me = need_actor(&app, username)?;
            notify::set_address(&app, me.id, email)?;
            println!("{}", if email.eq_ignore_ascii_case("off") { format!("{} gets no email", me.username) } else { format!("{} is emailed at {email} about messages and replies", me.username) });
        }
        ["feed", "backfill"] => {
            println!("{} feed entries added from activities already received", reading::backfill(&app).await?);
        }
        ["follow", username, account] => {
            let me = need_actor(&app, username)?;
            let who = reading::follow(&app, &me, account).await?;
            println!("{} asked to follow {}", me.username, who["acct"].as_str().unwrap_or(""));
        }
        ["queue"] => {
            let db = app.db.lock().unwrap();
            let mut q = db.prepare(
                "SELECT inbox, attempts, done, coalesce(last_result, '') FROM deliveries
                 WHERE done = 0 OR last_result NOT LIKE '2%' ORDER BY id DESC LIMIT 50",
            )?;
            let rows = q.query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, bool>(2)?, r.get::<_, String>(3)?))
            })?;
            for row in rows {
                let (inbox, attempts, done, result) = row?;
                println!("{}\t{inbox}\tattempts {attempts}\t{result}", if done { "gave up" } else { "pending" });
            }
        }
        _ => bail!("{USAGE}"),
    }
    Ok(())
}

#[tokio::main]
async fn main() {
    if let Err(e) = run(std::env::args().skip(1).collect()).await {
        eprintln!("{e:#}");
        std::process::exit(1);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// An in-memory server for tests, with one account named `alice`.
    pub(crate) fn test_app() -> (Arc<App>, LocalActor) {
        let db = Connection::open_in_memory().unwrap();
        migrate(&db).unwrap();
        let media_dir = std::env::temp_dir().join(format!("ministodon-test-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&media_dir).unwrap();
        let app = Arc::new(App { domain: "mini.test".into(), web_dir: Some(media_dir.join("web")), media_dir, db: Mutex::new(db), http: reqwest::Client::new(), sign_in_failures: Mutex::default(), google: None, pending: Mutex::default(), paths: Default::default(), mail: Some(("test key".into(), "Ministodon <ministodon@mini.test>".into())) });
        let key = sig::generate_key().unwrap();
        app.db
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO actors (username, name, private_pem, public_pem, created_at) VALUES ('alice', 'Alice', ?1, ?2, ?3)",
                params![key, sig::public_pem(&key).unwrap(), now()],
            )
            .unwrap();
        let alice = app.local_actor("alice").unwrap().unwrap();
        (app, alice)
    }

    fn remote(name: &str) -> RemoteActor {
        let uri = format!("https://far.test/users/{name}");
        RemoteActor { public_pem: String::new(), inbox: "https://far.test/inbox".into(), url: uri.clone(), uri }
    }

    #[test]
    fn only_public_https_hosts_are_contacted() {
        assert!(safe_url("https://mastodon.social/users/a").is_ok());
        for bad in [
            "http://mastodon.social/users/a",
            "https://127.0.0.1/inbox",
            "https://[::1]/inbox",
            "https://localhost/inbox",
            "https://joy/inbox",
            "https://metadata.google.internal/x",
            "https://example.com:11740/inbox",
        ] {
            assert!(safe_url(bad).is_err(), "{bad} should be refused");
        }
    }

    #[test]
    fn migrations_bring_an_old_database_up_to_date() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(MIGRATIONS[0]).unwrap();
        db.execute("INSERT INTO posts (id, actor_id, content, created_at) VALUES ('1', 1, '<p>old</p>', 'then')", []).unwrap();
        migrate(&db).unwrap();
        migrate(&db).unwrap();
        let (tags, version): (String, usize) =
            (db.query_row("SELECT tags FROM posts", [], |r| r.get(0)).unwrap(), db.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap());
        assert_eq!((tags.as_str(), version), ("[]", MIGRATIONS.len()));
    }

    #[tokio::test]
    async fn a_thread_federates_as_replies_and_goes_to_each_follower_server_once() {
        let (app, alice) = test_app();
        app.add_follower(alice.id, &remote("bob")).unwrap();
        app.add_follower(alice.id, &remote("carol")).unwrap();
        let (first, servers) = app.publish(&alice, NewPost { text: "one #Rust".into(), ..Default::default() }).await.unwrap();
        assert_eq!(servers, 1, "bob and carol share one inbox");
        let (second, _) =
            app.publish(&alice, NewPost { text: "two".into(), in_reply_to_id: Some(first.id.clone()), ..Default::default() }).await.unwrap();
        let note = app.object_json(&second).unwrap();
        assert_eq!(note["inReplyTo"], json!(app.post_uri("alice", &first.id)));
        assert_eq!(app.object_json(&first).unwrap()["tag"][0]["name"], "#Rust");
        let queued: i64 = app.db.lock().unwrap().query_row("SELECT count(*) FROM deliveries", [], |r| r.get(0)).unwrap();
        assert_eq!(queued, 2);
    }

    #[tokio::test]
    async fn likes_boosts_and_replies_are_counted_and_can_be_undone() {
        let (app, alice) = test_app();
        let (post, _) = app.publish(&alice, NewPost { text: "hello".into(), ..Default::default() }).await.unwrap();
        let uri = app.post_uri("alice", &post.id);
        let bob = remote("bob");
        let like = json!({ "id": "https://far.test/l/1", "type": "Like", "object": uri });
        handle_activity(&app, &bob, "Like", &like).unwrap();
        handle_activity(&app, &bob, "Like", &like).unwrap();
        handle_activity(&app, &bob, "Announce", &json!({ "id": "https://far.test/a/1", "type": "Announce", "object": uri })).unwrap();
        let reply = json!({ "id": "https://far.test/c/1", "type": "Create",
            "object": { "id": "https://far.test/n/1", "type": "Note", "content": "<p>hi</p>", "inReplyTo": uri } });
        handle_activity(&app, &bob, "Create", &reply).unwrap();
        assert_eq!(api::counts(&app, &post.id).unwrap(), (1, 1, 1));
        handle_activity(&app, &bob, "Undo", &json!({ "type": "Undo", "object": { "type": "Like", "object": uri } })).unwrap();
        handle_activity(&app, &bob, "Delete", &json!({ "type": "Delete", "object": "https://far.test/n/1" })).unwrap();
        assert_eq!(api::counts(&app, &post.id).unwrap(), (0, 1, 0));
    }

    #[tokio::test]
    async fn poll_votes_are_tallied_and_followers_get_an_update() {
        let (app, alice) = test_app();
        app.add_follower(alice.id, &remote("bob")).unwrap();
        let poll = Some((vec!["Tabs".to_string(), "Spaces".to_string()], 3600, false));
        let (post, _) = app.publish(&alice, NewPost { text: "Which?".into(), poll, ..Default::default() }).await.unwrap();
        let uri = app.post_uri("alice", &post.id);
        let vote = |who: &str, option: &str| {
            let activity = json!({ "id": format!("https://far.test/v/{who}/{option}"), "type": "Create",
                "object": { "id": format!("https://far.test/vn/{who}/{option}"), "type": "Note", "name": option, "inReplyTo": uri } });
            handle_activity(&app, &remote(who), "Create", &activity).unwrap();
        };
        vote("bob", "Tabs");
        vote("bob", "Spaces"); // single choice: replaces bob's earlier vote
        vote("carol", "Spaces");
        vote("dave", "Neither"); // not an option: ignored
        let question = app.object_json(&post).unwrap();
        assert_eq!(question["type"], "Question");
        assert_eq!(question["oneOf"][0]["replies"]["totalItems"], 0);
        assert_eq!(question["oneOf"][1]["replies"]["totalItems"], 2);
        assert_eq!(question["votersCount"], 2);
        assert_eq!(api::counts(&app, &post.id).unwrap().2, 0, "votes are not replies");

        let updates = || -> i64 {
            app.db.lock().unwrap().query_row("SELECT count(*) FROM deliveries WHERE body LIKE '%\"type\":\"Update\"%'", [], |r| r.get(0)).unwrap()
        };
        queue_poll_updates(&app).unwrap();
        queue_poll_updates(&app).unwrap();
        assert_eq!(updates(), 1, "one update for the burst of votes");
        // Once it closes, late votes are ignored and followers get the final tallies once.
        app.db.lock().unwrap().execute("UPDATE polls SET expires_at = ?1", params![unix() - 1]).unwrap();
        vote("erin", "Tabs");
        queue_poll_updates(&app).unwrap();
        queue_poll_updates(&app).unwrap();
        assert_eq!(updates(), 2);
        let closed = app.object_json(&post).unwrap();
        assert!(closed["closed"].is_string());
        assert_eq!(closed["oneOf"][0]["replies"]["totalItems"], 0);
    }

    #[tokio::test]
    async fn pages_get_preview_tags_and_only_the_apps_own_files_are_served() {
        let (app, alice) = test_app();
        let web_dir = app.web_dir.clone().unwrap();
        std::fs::create_dir_all(&web_dir).unwrap();
        std::fs::write(web_dir.join("index.html"), "<html><head><title>Ministodon</title></head><body></body></html>").unwrap();
        std::fs::write(web_dir.join("main-ABC123.js"), "console.log(1)").unwrap();
        std::fs::write(app.media_dir.join("secret.txt"), "outside the app folder").unwrap();
        let (post, _) = app.publish(&alice, NewPost { text: "Tom & \"Jerry\" <3".into(), ..Default::default() }).await.unwrap();
        let fetch = |path: String, accept: &'static str| {
            let app = app.clone();
            async move {
                let mut headers = HeaderMap::new();
                headers.insert(header::ACCEPT, accept.parse().unwrap());
                let res = web(State(app), path.parse().unwrap(), headers).await;
                let status = res.status();
                (status, String::from_utf8_lossy(&axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap()).to_string())
            }
        };
        let (_, page) = fetch(format!("/@alice/{}", post.id), "text/html").await;
        assert!(page.contains(r#"<meta property="og:description" content="Tom &amp; &quot;Jerry&quot; &lt;3">"#), "{page}");
        assert!(!page.contains("<title>Ministodon</title>"));
        let (_, json_body) = fetch(format!("/@alice/{}", post.id), "application/activity+json").await;
        assert_eq!(serde_json::from_str::<Value>(&json_body).unwrap()["type"], "Note");
        assert!(fetch("/compose".into(), "text/html").await.1.contains("<title>Ministodon</title>"));
        assert_eq!(fetch("/main-ABC123.js".into(), "*/*").await.1, "console.log(1)");
        for outside in ["/../secret.txt", "/..%2Fsecret.txt", "/.hidden.js", "/api/v1/nothing", "/missing.js"] {
            let (status, body) = fetch(outside.into(), "*/*").await;
            assert!(status == StatusCode::NOT_FOUND || !body.contains("outside"), "{outside} leaked: {status} {body}");
            assert!(!body.contains("outside the app folder"));
        }
        assert_eq!(fetch("/api/v1/nothing".into(), "text/html").await.0, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn a_post_rejects_a_poll_with_images_and_bad_polls() {
        let (app, alice) = test_app();
        let poll = |options: &[&str], seconds| Some((options.iter().map(|s| s.to_string()).collect(), seconds, false));
        let try_post = |new: NewPost| {
            let (app, alice) = (app.clone(), &alice);
            async move { app.publish(alice, new).await.is_ok() }
        };
        assert!(!try_post(NewPost { text: "x".into(), poll: poll(&["a"], 3600), ..Default::default() }).await);
        assert!(!try_post(NewPost { text: "x".into(), poll: poll(&["a", "b"], 10), ..Default::default() }).await);
        assert!(!try_post(NewPost { text: "x".into(), poll: poll(&["a", "b"], 3600), media_ids: vec!["1".into()], ..Default::default() }).await);
        assert!(!try_post(NewPost { text: "  ".into(), ..Default::default() }).await);
        assert!(!try_post(NewPost { text: "x".into(), media_ids: vec!["nope".into()], ..Default::default() }).await);
        let stored: i64 = app.db.lock().unwrap().query_row("SELECT count(*) FROM posts", [], |r| r.get(0)).unwrap();
        assert_eq!(stored, 0, "a refused post leaves nothing behind");
    }
}
