//! Ministodon: a small ActivityPub server for a handful of accounts that mostly publish.
//!
//! One process, one SQLite file. URLs follow Mastodon's layout (`/users/<name>`,
//! `/users/<name>/statuses/<id>`) so accounts imported from a Mastodon server keep their
//! addresses and other servers see the same actors.

mod sig;

use anyhow::{anyhow, bail, Context, Result};
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PUBLIC: &str = "https://www.w3.org/ns/activitystreams#Public";
const AP_JSON: &str = "application/activity+json";
const MAX_ATTEMPTS: i64 = 10;

struct App {
    domain: String,
    db: Mutex<Connection>,
    http: reqwest::Client,
}

struct LocalActor {
    id: i64,
    username: String,
    name: String,
    private_pem: String,
    public_pem: String,
    created_at: String,
}

struct RemoteActor {
    uri: String,
    public_pem: String,
    inbox: String,
}

fn now() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

impl App {
    fn open() -> Result<Arc<App>> {
        let domain = std::env::var("MINISTODON_DOMAIN").context("set MINISTODON_DOMAIN, e.g. social.example.com")?;
        let path = std::env::var("MINISTODON_DB").unwrap_or_else(|_| "ministodon.sqlite".into());
        let db = Connection::open(&path).with_context(|| format!("opening {path}"))?;
        db.busy_timeout(Duration::from_secs(10))?;
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE IF NOT EXISTS actors (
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
        )?;
        let http = reqwest::Client::builder()
            .user_agent(concat!("ministodon/", env!("CARGO_PKG_VERSION")))
            .timeout(Duration::from_secs(20))
            .redirect(reqwest::redirect::Policy::limited(3))
            .build()?;
        Ok(Arc::new(App { domain, db: Mutex::new(db), http }))
    }

    fn base(&self) -> String {
        format!("https://{}", self.domain)
    }
    fn actor_uri(&self, username: &str) -> String {
        format!("{}/users/{username}", self.base())
    }

    fn local_actor(&self, username: &str) -> Result<Option<LocalActor>> {
        self.actor_where("username = ?1 COLLATE NOCASE", params![username])
    }
    fn first_actor(&self) -> Result<Option<LocalActor>> {
        self.actor_where("1 ORDER BY id LIMIT 1", params![])
    }
    fn actor_where(&self, clause: &str, args: impl rusqlite::Params) -> Result<Option<LocalActor>> {
        let sql = format!("SELECT id, username, name, private_pem, public_pem, created_at FROM actors WHERE {clause}");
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
                })
            })
            .optional()?)
    }

    /// The local username a URI like `https://<domain>/users/<name>` points at.
    fn local_username(&self, uri: &str) -> Option<String> {
        let name = uri.strip_prefix(&format!("{}/users/", self.base()))?;
        (!name.is_empty() && !name.contains('/')).then(|| name.to_string())
    }

    fn actor_json(&self, a: &LocalActor) -> Value {
        let uri = self.actor_uri(&a.username);
        json!({
            "@context": ["https://www.w3.org/ns/activitystreams", "https://w3id.org/security/v1"],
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
        })
    }

    fn note_json(&self, username: &str, id: &str, content: &str, created_at: &str) -> Value {
        let actor = self.actor_uri(username);
        json!({
            "id": format!("{actor}/statuses/{id}"),
            "type": "Note",
            "published": created_at,
            "attributedTo": actor,
            "content": content,
            "url": format!("{}/@{username}/{id}", self.base()),
            "to": [PUBLIC],
            "cc": [format!("{actor}/followers")],
        })
    }

    fn create_json(&self, username: &str, id: &str, content: &str, created_at: &str) -> Value {
        let note = self.note_json(username, id, content, created_at);
        json!({
            "@context": "https://www.w3.org/ns/activitystreams",
            "id": format!("{}/activity", note["id"].as_str().unwrap()),
            "type": "Create",
            "actor": note["attributedTo"],
            "published": created_at,
            "to": note["to"],
            "cc": note["cc"],
            "object": note,
        })
    }

    fn enqueue(&self, actor_id: i64, inbox: &str, body: &Value) -> Result<()> {
        self.db.lock().unwrap().execute(
            "INSERT INTO deliveries (actor_id, inbox, body) VALUES (?1, ?2, ?3)",
            params![actor_id, inbox, body.to_string()],
        )?;
        Ok(())
    }

    /// Stores a post and queues it for every follower's server (one delivery per distinct inbox).
    fn publish(&self, actor: &LocalActor, text: &str) -> Result<(String, usize)> {
        let id = format!("{}{:03}", chrono::Utc::now().timestamp_millis(), rand::random::<u16>() % 1000);
        let content = format!("<p>{}</p>", escape_html(text).replace('\n', "<br>"));
        let created = now();
        let inboxes: Vec<String> = {
            let db = self.db.lock().unwrap();
            db.execute(
                "INSERT INTO posts (id, actor_id, content, created_at) VALUES (?1, ?2, ?3, ?4)",
                params![id, actor.id, content, created],
            )?;
            let mut q = db.prepare("SELECT DISTINCT inbox FROM followers WHERE actor_id = ?1")?;
            let rows = q.query_map(params![actor.id], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
            rows
        };
        let activity = self.create_json(&actor.username, &id, &content, &created);
        for inbox in &inboxes {
            self.enqueue(actor.id, inbox, &activity)?;
        }
        Ok((id, inboxes.len()))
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
            let cutoff = chrono::Utc::now().timestamp() - 86_400;
            let cached = self
                .db
                .lock()
                .unwrap()
                .query_row(
                    "SELECT uri, public_pem, inbox FROM remote_actors WHERE uri = ?1 AND fetched_at > ?2",
                    params![uri, cutoff],
                    |r| Ok(RemoteActor { uri: r.get(0)?, public_pem: r.get(1)?, inbox: r.get(2)? }),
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
        let actor = RemoteActor {
            uri: doc["id"].as_str().context("actor has no id")?.to_string(),
            public_pem: doc["publicKey"]["publicKeyPem"].as_str().context("actor has no public key")?.to_string(),
            inbox: doc["endpoints"]["sharedInbox"]
                .as_str()
                .or(doc["inbox"].as_str())
                .context("actor has no inbox")?
                .to_string(),
        };
        // The document must describe the URL we asked for, on that URL's own host.
        if safe_url(&actor.uri)?.host_str() != url.host_str() {
            bail!("actor id {} is not on {}", actor.uri, url.host_str().unwrap_or(""));
        }
        self.db.lock().unwrap().execute(
            "INSERT OR REPLACE INTO remote_actors (uri, public_pem, inbox, fetched_at) VALUES (?1, ?2, ?3, ?4)",
            params![actor.uri, actor.public_pem, actor.inbox, chrono::Utc::now().timestamp()],
        )?;
        Ok(actor)
    }

    fn add_follower(&self, actor_id: i64, remote: &RemoteActor) -> Result<()> {
        self.db.lock().unwrap().execute(
            "INSERT OR REPLACE INTO followers (actor_id, uri, inbox, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![actor_id, remote.uri, remote.inbox, now()],
        )?;
        Ok(())
    }
}

fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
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
        "@context": "https://www.w3.org/ns/activitystreams",
        "id": format!("{}/followers", app.actor_uri(&a.username)),
        "type": "OrderedCollection",
        "totalItems": count,
    }))
}

async fn outbox_doc(State(app): State<Arc<App>>, Path(username): Path<String>) -> Response {
    let Ok(Some(a)) = app.local_actor(&username) else { return not_found() };
    let (total, recent): (i64, Vec<(String, String, String)>) = {
        let db = app.db.lock().unwrap();
        let total = db.query_row("SELECT count(*) FROM posts WHERE actor_id = ?1", params![a.id], |r| r.get(0)).unwrap_or(0);
        let mut q = db
            .prepare("SELECT id, content, created_at FROM posts WHERE actor_id = ?1 ORDER BY id DESC LIMIT 20")
            .unwrap();
        let rows = q
            .query_map(params![a.id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .and_then(|rows| rows.collect())
            .unwrap_or_default();
        (total, rows)
    };
    let items: Vec<Value> = recent.iter().map(|(id, content, at)| app.create_json(&a.username, id, content, at)).collect();
    ap(json!({
        "@context": "https://www.w3.org/ns/activitystreams",
        "id": format!("{}/outbox", app.actor_uri(&a.username)),
        "type": "OrderedCollection",
        "totalItems": total,
        "orderedItems": items,
    }))
}

async fn status_doc(State(app): State<Arc<App>>, Path((username, id)): Path<(String, String)>) -> Response {
    let Ok(Some(a)) = app.local_actor(&username) else { return not_found() };
    let row: Option<(String, String)> = app
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT content, created_at FROM posts WHERE id = ?1 AND actor_id = ?2",
            params![id, a.id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .unwrap_or(None);
    match row {
        Some((content, at)) => {
            let mut note = app.note_json(&a.username, &id, &content, &at);
            note["@context"] = json!("https://www.w3.org/ns/activitystreams");
            ap(note)
        }
        None => not_found(),
    }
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
        Ok(()) => StatusCode::ACCEPTED.into_response(),
        Err(e) => failure(e),
    }
}

fn handle_activity(app: &App, remote: &RemoteActor, kind: &str, activity: &Value) -> Result<()> {
    let object = &activity["object"];
    let object_id = object.as_str().or(object["id"].as_str()).unwrap_or("");
    match kind {
        "Follow" => {
            let Some(local) = app.local_username(object_id).and_then(|u| app.local_actor(&u).ok().flatten()) else {
                return Ok(());
            };
            app.add_follower(local.id, remote)?;
            let me = app.actor_uri(&local.username);
            let accept = json!({
                "@context": "https://www.w3.org/ns/activitystreams",
                "id": format!("{me}#accepts/follows/{}", rand::random::<u64>()),
                "type": "Accept",
                "actor": me,
                "object": activity,
            });
            app.enqueue(local.id, &remote.inbox, &accept)?;
        }
        "Undo" if object["type"] == "Follow" => {
            let target = object["object"].as_str().unwrap_or("");
            if let Some(local) = app.local_username(target).and_then(|u| app.local_actor(&u).ok().flatten()) {
                app.db.lock().unwrap().execute(
                    "DELETE FROM followers WHERE actor_id = ?1 AND uri = ?2",
                    params![local.id, remote.uri],
                )?;
            }
        }
        "Delete" if object_id == remote.uri => {
            app.db.lock().unwrap().execute("DELETE FROM followers WHERE uri = ?1", params![remote.uri])?;
        }
        _ => {
            // Posts, boosts, likes and replies: kept for the reading side to use.
            app.db.lock().unwrap().execute(
                "INSERT OR IGNORE INTO received (activity_id, actor, type, body, received_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![activity["id"].as_str(), remote.uri, kind, activity.to_string(), now()],
            )?;
        }
    }
    Ok(())
}

/// Sends queued activities, retrying failures with a growing delay (1 min, 2, 4 ... up to
/// about 8.5 hours in total) before giving up on that delivery.
async fn delivery_worker(app: Arc<App>) {
    loop {
        let due: Vec<(i64, i64, String, String, i64)> = {
            let db = app.db.lock().unwrap();
            let mut q = db
                .prepare("SELECT id, actor_id, inbox, body, attempts FROM deliveries WHERE done = 0 AND next_attempt_at <= ?1 ORDER BY id LIMIT 20")
                .unwrap();
            let rows = q
                .query_map(params![chrono::Utc::now().timestamp()], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                })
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
            let next = chrono::Utc::now().timestamp() + 60 * (1 << attempts.min(9));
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
    let router = Router::new()
        .route("/health", get(|| async { "OK" }))
        .route("/.well-known/webfinger", get(webfinger))
        .route("/.well-known/nodeinfo", get(nodeinfo_links))
        .route("/nodeinfo/2.0", get(nodeinfo))
        .route("/inbox", post(inbox))
        .route("/users/{username}", get(actor_doc))
        .route("/users/{username}/inbox", post(inbox))
        .route("/users/{username}/outbox", get(outbox_doc))
        .route("/users/{username}/followers", get(followers_doc))
        .route("/users/{username}/statuses/{id}", get(status_doc))
        .with_state(app.clone());
    tokio::spawn(delivery_worker(app.clone()));
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
    eprintln!("ministodon for {} listening on 127.0.0.1:{port}", app.domain);
    axum::serve(listener, router)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}

const USAGE: &str = "usage:
  ministodon serve
  ministodon actor create <username> [display name]
  ministodon actor import <username> <private-key.pem> [display name]   keep an existing account's key
  ministodon actor list
  ministodon post <username> <text>
  ministodon follower add <username> <remote actor url>                 e.g. from a Mastodon backup
  ministodon follower list <username>
  ministodon probe <username> <inbox url>      send one signed post straight to an inbox, print the answer
  ministodon queue                             pending and failed deliveries

environment: MINISTODON_DOMAIN (required), MINISTODON_DB (default ministodon.sqlite), MINISTODON_PORT (default 11770)";

fn need_actor(app: &App, username: &str) -> Result<LocalActor> {
    app.local_actor(username)?.with_context(|| format!("no local account named {username}"))
}

async fn run(args: Vec<String>) -> Result<()> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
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
        ["post", username, text @ ..] if !text.is_empty() => {
            let actor = need_actor(&app, username)?;
            let (id, inboxes) = app.publish(&actor, &text.join(" "))?;
            println!("{}/statuses/{id} queued for {inboxes} server(s)", app.actor_uri(&actor.username));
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
            let (id, _) = app.publish(&actor, "Ministodon signature probe.")?;
            let (content, at): (String, String) = app.db.lock().unwrap().query_row(
                "SELECT content, created_at FROM posts WHERE id = ?1",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let body = app.create_json(&actor.username, &id, &content, &at).to_string();
            let (status, text) = app.signed_post(&actor, inbox, body.as_bytes()).await?;
            println!("{inbox} answered {status} {text}");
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
mod tests {
    use super::*;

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
    fn html_in_posts_is_escaped() {
        assert_eq!(escape_html(r#"<b a="1">&"#), "&lt;b a=&quot;1&quot;&gt;&amp;");
    }
}
