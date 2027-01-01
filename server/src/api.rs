//! The part of Mastodon's client API that posting tools use: check the account, upload
//! images, post a status or thread (optionally with a poll), and read a status back with
//! its like, boost and reply counts. Responses use Mastodon's field names and shapes.

use crate::{failure, new_id, now, sha256_hex, App, LocalActor, NewPost, Post};
use anyhow::Result;
use axum::extract::{Multipart, Path, Query, State};
use std::collections::HashMap;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use std::sync::Arc;

pub const MAX_UPLOAD: usize = 16 * 1024 * 1024;
pub const WEB_SESSION: &str = "web session";
const SESSION_DAYS: i64 = 90;
const MAX_FAILURES: u32 = 5;
const LOCKOUT_SECONDS: i64 = 15 * 60;

pub fn error(status: StatusCode, message: impl Into<String>) -> Response {
    (status, axum::Json(json!({ "error": message.into() }))).into_response()
}

/// The account an `Authorization: Bearer <token>` header belongs to.
pub fn authenticate(app: &App, headers: &HeaderMap) -> Result<LocalActor, Response> {
    let denied = || error(StatusCode::UNAUTHORIZED, "The access token is invalid");
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer ").or(v.strip_prefix("bearer ")))
        .ok_or_else(denied)?;
    // Tokens made for apps last until revoked. Web sign-ins lapse after 90 days.
    let oldest_session = crate::iso(crate::unix() - SESSION_DAYS * 86_400);
    let actor_id: Option<i64> = app
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT actor_id FROM tokens WHERE hash = ?1 AND (label != ?2 OR created_at > ?3)",
            params![sha256_hex(token.trim()), WEB_SESSION, oldest_session],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| failure(e.into()))?;
    let actor_id = actor_id.ok_or_else(denied)?;
    app.actor_where("id = ?1", params![actor_id]).map_err(failure)?.ok_or_else(denied)
}

/// Mastodon timestamps carry milliseconds.
fn api_time(stored: &str) -> String {
    stored.replace('Z', ".000Z")
}

/// `(likes, boosts, replies)` other servers have sent for a post.
pub fn counts(app: &App, post_id: &str) -> Result<(i64, i64, i64)> {
    let db = app.db.lock().unwrap();
    let count = |kind: &str| -> rusqlite::Result<i64> {
        db.query_row("SELECT count(*) FROM interactions WHERE post_id = ?1 AND kind = ?2", params![post_id, kind], |r| r.get(0))
    };
    Ok((count("like")?, count("boost")?, count("reply")?))
}

fn account_entity(app: &App, a: &LocalActor) -> Result<Value> {
    let db = app.db.lock().unwrap();
    let followers: i64 = db.query_row("SELECT count(*) FROM followers WHERE actor_id = ?1", params![a.id], |r| r.get(0))?;
    let (statuses, last): (i64, Option<String>) =
        db.query_row("SELECT count(*), max(created_at) FROM posts WHERE actor_id = ?1", params![a.id], |r| Ok((r.get(0)?, r.get(1)?)))?;
    let following: i64 = db.query_row("SELECT count(*) FROM following WHERE actor_id = ?1", params![a.id], |r| r.get(0))?;
    let picture = |file: &Option<String>| file.as_ref().map(|f| app.media_url(f)).unwrap_or_default();
    let (avatar, header) = (picture(&a.avatar), picture(&a.header));
    Ok(json!({
        "id": a.id.to_string(),
        "username": a.username,
        "acct": a.username,
        "display_name": a.name,
        "locked": false,
        "bot": false,
        "discoverable": true,
        "group": false,
        "created_at": api_time(&a.created_at),
        "note": a.summary,
        "url": format!("{}/@{}", app.base(), a.username),
        "uri": app.actor_uri(&a.username),
        "avatar": avatar,
        "avatar_static": avatar,
        "header": header,
        "header_static": header,
        "followers_count": followers,
        "following_count": following,
        "statuses_count": statuses,
        "last_status_at": last.map(|t| t[..10].to_string()),
        "emojis": [],
        "fields": app.profile_fields(a).into_iter().map(|(name, value)| json!({ "name": name, "value": value, "verified_at": null })).collect::<Vec<_>>(),
    }))
}

/// An account as its own signed-in user sees it: the public fields, plus whether it is an admin.
pub fn own_account_entity(app: &App, a: &LocalActor) -> Result<Value> {
    let mut entity = account_entity(app, a)?;
    let admin: bool = app.db.lock().unwrap().query_row("SELECT admin FROM actors WHERE id = ?1", params![a.id], |r| r.get(0))?;
    entity["admin"] = json!(admin);
    Ok(entity)
}

fn media_entity(app: &App, id: &str, file: &str, mime: &str, description: &str) -> Value {
    let kind = match mime.split('/').next() {
        Some("image") if mime != "image/gif" => "image",
        Some("image") => "gifv",
        Some("video") => "video",
        Some("audio") => "audio",
        _ => "unknown",
    };
    let url = app.media_url(file);
    json!({ "id": id, "type": kind, "url": url, "preview_url": url, "remote_url": null, "meta": {}, "description": description, "blurhash": null })
}

pub fn status_entity(app: &App, p: &Post) -> Result<Value> {
    let author = app.actor_where("id = ?1", params![p.actor_id])?.ok_or_else(|| anyhow::anyhow!("post without an author"))?;
    let (likes, boosts, replies) = counts(app, &p.id)?;
    let media: Vec<Value> =
        app.attachments(&p.id)?.iter().map(|(id, file, mime, description)| media_entity(app, id, file, mime, description)).collect();
    let poll = app.poll(&p.id)?.map(|poll| {
        json!({
            "id": p.id,
            "expires_at": api_time(&crate::iso(poll.expires_at)),
            "expired": poll.expires_at <= crate::unix(),
            "multiple": poll.multiple,
            "votes_count": poll.votes.iter().sum::<i64>(),
            "voters_count": poll.voters,
            "options": poll.options.iter().zip(&poll.votes).map(|(title, n)| json!({ "title": title, "votes_count": n })).collect::<Vec<_>>(),
            "emojis": [],
            "voted": false,
            "own_votes": [],
        })
    });
    let tags = p.tags.as_array().cloned().unwrap_or_default();
    let named = |kind: &str| tags.iter().filter(|t| t["type"] == kind).cloned().collect::<Vec<_>>();
    let mentions: Vec<Value> = named("Mention")
        .iter()
        .map(|t| {
            let handle = t["name"].as_str().unwrap_or("").trim_start_matches('@');
            json!({ "id": t["href"], "username": handle.split('@').next(), "acct": handle, "url": t["href"] })
        })
        .collect();
    let hashtags: Vec<Value> = named("Hashtag")
        .iter()
        .map(|t| json!({ "name": t["name"].as_str().unwrap_or("").trim_start_matches('#').to_lowercase(), "url": t["href"] }))
        .collect();
    let reply_to = p.in_reply_to.as_deref().and_then(|uri| app.local_post_id(uri));
    let reply_to_account = match &reply_to {
        Some(id) => app.post(id)?.map(|parent| parent.actor_id.to_string()),
        None => None,
    };
    let mut status = json!({
        "id": p.id,
        "created_at": api_time(&p.created_at),
        "edited_at": null,
        "in_reply_to_id": reply_to,
        "in_reply_to_account_id": reply_to_account,
        "sensitive": false,
        "spoiler_text": "",
        "visibility": "public",
        "language": null,
        "uri": app.post_uri(&p.username, &p.id),
        "url": format!("{}/@{}/{}", app.base(), p.username, p.id),
        "replies_count": replies,
        "reblogs_count": boosts,
        "favourites_count": likes,
        "favourited": false,
        "reblogged": false,
        "muted": false,
        "bookmarked": false,
        "pinned": false,
        "content": p.content,
        "reblog": null,
        "application": null,
        "account": account_entity(app, &author)?,
        "media_attachments": media,
        "mentions": mentions,
        "tags": hashtags,
        "emojis": [],
        "poll": poll,
    });
    crate::cards::add_to(app, &mut status, &p.content, !media.is_empty());
    Ok(status)
}

pub async fn verify_credentials(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    let actor = match authenticate(&app, &headers) {
        Ok(a) => a,
        Err(r) => return r,
    };
    own_account_entity(&app, &actor).map(|a| axum::Json(a).into_response()).unwrap_or_else(failure)
}

/// What kind of file this is, from its first bytes. The name and declared type are not trusted.
fn sniff(bytes: &[u8]) -> Option<(&'static str, &'static str)> {
    match bytes {
        [0xFF, 0xD8, 0xFF, ..] => Some(("image/jpeg", "jpg")),
        [0x89, b'P', b'N', b'G', ..] => Some(("image/png", "png")),
        [b'G', b'I', b'F', b'8', ..] => Some(("image/gif", "gif")),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some(("image/webp", "webp")),
        [_, _, _, _, b'f', b't', b'y', b'p', b'a', b'v', b'i', b'f', ..] => Some(("image/avif", "avif")),
        [_, _, _, _, b'f', b't', b'y', b'p', ..] => Some(("video/mp4", "mp4")),
        _ => None,
    }
}

pub async fn upload_media(State(app): State<Arc<App>>, headers: HeaderMap, mut form: Multipart) -> Response {
    let actor = match authenticate(&app, &headers) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let (mut file, mut description) = (None, String::new());
    loop {
        let field = match form.next_field().await {
            Ok(Some(f)) => f,
            Ok(None) => break,
            Err(e) => return error(StatusCode::UNPROCESSABLE_ENTITY, format!("Upload could not be read: {e}")),
        };
        match field.name() {
            Some("file") => match field.bytes().await {
                Ok(bytes) => file = Some(bytes),
                Err(e) => return error(StatusCode::UNPROCESSABLE_ENTITY, format!("Upload could not be read: {e}")),
            },
            Some("description") => description = field.text().await.unwrap_or_default(),
            _ => {}
        }
    }
    let Some(bytes) = file else { return error(StatusCode::UNPROCESSABLE_ENTITY, "Validation failed: File can't be blank") };
    if bytes.len() > MAX_UPLOAD {
        return error(StatusCode::UNPROCESSABLE_ENTITY, "Validation failed: File is larger than 16 MB");
    }
    let Some((mime, ext)) = sniff(&bytes) else {
        return error(StatusCode::UNPROCESSABLE_ENTITY, "Validation failed: File type is not supported (JPEG, PNG, GIF, WebP, AVIF or MP4)");
    };
    let id = new_id();
    let name = format!("{id}.{ext}");
    if let Err(e) = tokio::fs::write(app.media_dir.join(&name), &bytes).await {
        return failure(e.into());
    }
    let description: String = description.chars().take(1500).collect();
    let saved = app.db.lock().unwrap().execute(
        "INSERT INTO media (id, actor_id, file, mime, description, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![id, actor.id, name, mime, description, now()],
    );
    match saved {
        Ok(_) => axum::Json(media_entity(&app, &id, &name, mime, &description)).into_response(),
        Err(e) => failure(e.into()),
    }
}

pub async fn create_status(State(app): State<Arc<App>>, headers: HeaderMap, body: axum::body::Bytes) -> Response {
    let actor = match authenticate(&app, &headers) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let Ok(req) = serde_json::from_slice::<Value>(&body) else {
        return error(StatusCode::UNPROCESSABLE_ENTITY, "Send the status as JSON");
    };
    if req["visibility"].as_str().is_some_and(|v| v != "public") {
        return error(StatusCode::UNPROCESSABLE_ENTITY, "Only public posts are supported");
    }
    // Clients send ids as strings; accept numbers too.
    let as_id = |v: &Value| v.as_str().map(str::to_string).or(v.as_i64().map(|n| n.to_string()));
    let poll = req.get("poll").filter(|p| !p.is_null()).map(|p| {
        let options = p["options"].as_array().into_iter().flatten().filter_map(|o| o.as_str().map(str::to_string)).collect();
        let seconds = p["expires_in"].as_i64().or(p["expires_in"].as_str().and_then(|s| s.parse().ok())).unwrap_or(0);
        (options, seconds, p["multiple"].as_bool().unwrap_or(false))
    });
    let new = NewPost {
        text: req["status"].as_str().unwrap_or("").to_string(),
        in_reply_to_id: as_id(&req["in_reply_to_id"]),
        media_ids: req["media_ids"].as_array().into_iter().flatten().filter_map(as_id).collect(),
        poll,
        reply_to_remote: None,
    };
    if new.text.chars().count() > 5000 {
        return error(StatusCode::UNPROCESSABLE_ENTITY, "Validation failed: Text is longer than 5000 characters");
    }
    match app.publish(&actor, new).await {
        Ok((post, _)) => status_entity(&app, &post).map(|s| axum::Json(s).into_response()).unwrap_or_else(failure),
        Err(e) => error(StatusCode::UNPROCESSABLE_ENTITY, format!("Validation failed: {e}")),
    }
}

/// Public posts are readable without a token, as on Mastodon.
pub async fn get_status(State(app): State<Arc<App>>, Path(id): Path<String>) -> Response {
    match app.post(&id) {
        Ok(Some(post)) => status_entity(&app, &post).map(|s| axum::Json(s).into_response()).unwrap_or_else(failure),
        Ok(None) => error(StatusCode::NOT_FOUND, "Record not found"),
        Err(e) => failure(e),
    }
}

fn bearer(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    Some(value.strip_prefix("Bearer ").or(value.strip_prefix("bearer "))?.trim().to_string())
}

fn hash_password(password: &str) -> Result<String> {
    use argon2::password_hash::{rand_core::OsRng, PasswordHasher, SaltString};
    let salt = SaltString::generate(&mut OsRng);
    Ok(argon2::Argon2::default().hash_password(password.as_bytes(), &salt).map_err(|e| anyhow::anyhow!("hashing failed: {e}"))?.to_string())
}

fn password_matches(hash: &str, password: &str) -> bool {
    use argon2::password_hash::{PasswordHash, PasswordVerifier};
    PasswordHash::new(hash).is_ok_and(|parsed| argon2::Argon2::default().verify_password(password.as_bytes(), &parsed).is_ok())
}

/// Stores a new password (Argon2id hash) after checking it is long enough to be worth having.
pub fn set_password(app: &App, actor_id: i64, password: &str) -> Result<()> {
    let length = password.chars().count();
    if !(10..=200).contains(&length) {
        anyhow::bail!("a password needs 10 to 200 characters");
    }
    app.db.lock().unwrap().execute("UPDATE actors SET password_hash = ?1 WHERE id = ?2", params![hash_password(password)?, actor_id])?;
    Ok(())
}

/// Who is asking, for counting wrong passwords. The reverse proxy appends the address it saw to
/// X-Forwarded-For, so the last entry is the one a client cannot make up.
fn client(headers: &HeaderMap) -> String {
    headers
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.rsplit(',').next())
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "direct".into())
}

/// Checks a username and password. Wrong guesses are counted per username and client address:
/// after five, that client is refused for that username for fifteen minutes whatever it sends.
/// Counting per client means a stranger cannot lock the real owner out by guessing.
async fn check_password(app: &Arc<App>, headers: &HeaderMap, username: &str, password: &str) -> Result<LocalActor, Response> {
    let key = format!("{} {}", username.trim().to_lowercase(), client(headers));
    if let Some((_, until)) = app.sign_in_failures.lock().unwrap().get(&key).filter(|(n, until)| *n >= MAX_FAILURES && *until > crate::unix()) {
        let minutes = (until - crate::unix()) / 60 + 1;
        return Err(error(StatusCode::TOO_MANY_REQUESTS, format!("Too many wrong passwords. Try again in {minutes} minutes.")));
    }
    let actor = app.local_actor(username.trim()).map_err(failure)?;
    let stored: Option<String> = match &actor {
        Some(a) => app
            .db
            .lock()
            .unwrap()
            .query_row("SELECT password_hash FROM actors WHERE id = ?1", params![a.id], |r| r.get(0))
            .map_err(|e| failure(e.into()))?,
        None => None,
    };
    // Hashing is slow on purpose, so it runs off the async threads. An unknown account is
    // checked against a throwaway hash, so it takes as long as a real one and reveals nothing.
    let password = password.to_string();
    let ok = tokio::task::spawn_blocking(move || match stored {
        Some(hash) => password_matches(&hash, &password),
        None => {
            static DUMMY: std::sync::OnceLock<String> = std::sync::OnceLock::new();
            password_matches(DUMMY.get_or_init(|| hash_password("not a real password").unwrap_or_default()), &password);
            false
        }
    })
    .await
    .unwrap_or(false);
    let mut failures = app.sign_in_failures.lock().unwrap();
    match (ok, actor) {
        (true, Some(actor)) => {
            failures.remove(&key);
            Ok(actor)
        }
        _ => {
            let entry = failures.entry(key).or_insert((0, 0));
            // A lockout that has run out starts the count again.
            if entry.0 >= MAX_FAILURES {
                *entry = (0, 0);
            }
            entry.0 += 1;
            entry.1 = crate::unix() + LOCKOUT_SECONDS;
            // Keep the table small however many names are tried.
            let now = crate::unix();
            failures.retain(|_, (_, until)| *until > now);
            Err(error(StatusCode::UNAUTHORIZED, "Wrong username or password"))
        }
    }
}

/// Signs in with a username and password and returns an access token for this browser.
pub async fn sign_in(State(app): State<Arc<App>>, headers: HeaderMap, body: axum::body::Bytes) -> Response {
    let req: Value = serde_json::from_slice(&body).unwrap_or_default();
    let (Some(username), Some(password)) = (req["username"].as_str(), req["password"].as_str()) else {
        return error(StatusCode::UNPROCESSABLE_ENTITY, "Send a username and a password");
    };
    let actor = match check_password(&app, &headers, username.trim_start_matches('@'), password).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    let reply = || -> Result<Value> {
        Ok(json!({ "access_token": app.issue_token(actor.id, WEB_SESSION)?, "token_type": "Bearer", "account": own_account_entity(&app, &actor)? }))
    };
    reply().map(|r| axum::Json(r).into_response()).unwrap_or_else(failure)
}

/// Ends this browser's sign-in by deleting its token.
pub async fn sign_out(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    if let Some(token) = bearer(&headers) {
        let _ = app.db.lock().unwrap().execute("DELETE FROM tokens WHERE hash = ?1 AND label = ?2", params![sha256_hex(&token), WEB_SESSION]);
    }
    axum::Json(json!({})).into_response()
}

/// Changes the password. Needs the current one, and signs out every other browser.
pub async fn change_password(State(app): State<Arc<App>>, headers: HeaderMap, body: axum::body::Bytes) -> Response {
    let me = match authenticate(&app, &headers) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let req: Value = serde_json::from_slice(&body).unwrap_or_default();
    let (Some(current), Some(new)) = (req["current_password"].as_str(), req["new_password"].as_str()) else {
        return error(StatusCode::UNPROCESSABLE_ENTITY, "Send the current password and a new one");
    };
    if let Err(r) = check_password(&app, &headers, &me.username, current).await {
        return r;
    }
    if let Err(e) = set_password(&app, me.id, new) {
        return error(StatusCode::UNPROCESSABLE_ENTITY, format!("Validation failed: {e}"));
    }
    let keep = bearer(&headers).map(|t| sha256_hex(&t)).unwrap_or_default();
    let _ = app.db.lock().unwrap().execute(
        "DELETE FROM tokens WHERE actor_id = ?1 AND label = ?2 AND hash != ?3",
        params![me.id, WEB_SESSION, keep],
    );
    axum::Json(json!({})).into_response()
}

/// Every account on this server, for the front page.
pub async fn directory(State(app): State<Arc<App>>) -> Response {
    let list = || -> Result<Vec<Value>> {
        let ids: Vec<i64> = {
            let db = app.db.lock().unwrap();
            let mut q = db.prepare("SELECT id FROM actors ORDER BY id")?;
            let rows = q.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
            rows
        };
        let mut out = Vec::new();
        for id in ids {
            if let Some(actor) = app.actor_where("id = ?1", params![id])? {
                out.push(account_entity(&app, &actor)?);
            }
        }
        Ok(out)
    };
    list().map(|l| axum::Json(l).into_response()).unwrap_or_else(failure)
}

pub async fn lookup(State(app): State<Arc<App>>, Query(q): Query<HashMap<String, String>>) -> Response {
    let acct = q.get("acct").map(String::as_str).unwrap_or("");
    let username = match acct.trim_start_matches('@').split_once('@') {
        Some((name, domain)) if domain.eq_ignore_ascii_case(&app.domain) => name,
        Some(_) => return error(StatusCode::NOT_FOUND, "Record not found"),
        None => acct.trim_start_matches('@'),
    };
    match app.local_actor(username) {
        Ok(Some(actor)) => account_entity(&app, &actor).map(|a| axum::Json(a).into_response()).unwrap_or_else(failure),
        Ok(None) => error(StatusCode::NOT_FOUND, "Record not found"),
        Err(e) => failure(e),
    }
}

/// An account's posts, newest first. `max_id` pages back through older ones.
pub async fn account_statuses(State(app): State<Arc<App>>, Path(id): Path<String>, Query(q): Query<HashMap<String, String>>) -> Response {
    let limit = q.get("limit").and_then(|l| l.parse::<i64>().ok()).unwrap_or(20).clamp(1, 40);
    let max_id = q.get("max_id").cloned().unwrap_or_else(|| "~".into());
    let list = || -> Result<Vec<Value>> {
        let posts = app.posts_where("p.actor_id = ?1 AND p.id < ?2 ORDER BY p.id DESC LIMIT ?3", params![id.parse::<i64>().unwrap_or(-1), max_id, limit])?;
        posts.iter().map(|p| status_entity(&app, p)).collect()
    };
    list().map(|l| axum::Json(l).into_response()).unwrap_or_else(failure)
}

/// The rest of a post's thread on this server: what it replies to, and what replies to it.
pub async fn context(State(app): State<Arc<App>>, Path(id): Path<String>) -> Response {
    let build = || -> Result<Option<Value>> {
        let Some(post) = app.post(&id)? else { return Ok(None) };
        let mut ancestors = Vec::new();
        let mut parent = post.in_reply_to.as_deref().and_then(|uri| app.local_post_id(uri));
        while let Some(parent_id) = parent.take() {
            let Some(p) = app.post(&parent_id)? else { break };
            parent = p.in_reply_to.as_deref().and_then(|uri| app.local_post_id(uri));
            ancestors.insert(0, status_entity(&app, &p)?);
            if ancestors.len() >= 100 {
                break;
            }
        }
        let mut descendants = Vec::new();
        let mut frontier = vec![app.post_uri(&post.username, &post.id)];
        while let Some(uri) = frontier.pop() {
            for child in app.posts_where("p.in_reply_to = ?1 ORDER BY p.id", params![uri])? {
                frontier.push(app.post_uri(&child.username, &child.id));
                descendants.push(status_entity(&app, &child)?);
            }
            if descendants.len() >= 100 {
                break;
            }
        }
        descendants.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
        Ok(Some(json!({ "ancestors": ancestors, "descendants": descendants })))
    };
    match build() {
        Ok(Some(context)) => axum::Json(context).into_response(),
        Ok(None) => error(StatusCode::NOT_FOUND, "Record not found"),
        Err(e) => failure(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::test_app;

    #[test]
    fn files_are_recognised_by_content() {
        assert_eq!(sniff(&[0xFF, 0xD8, 0xFF, 0xE0]), Some(("image/jpeg", "jpg")));
        assert_eq!(sniff(b"\x89PNG\r\n\x1a\n"), Some(("image/png", "png")));
        assert_eq!(sniff(b"RIFF\0\0\0\0WEBPVP8 "), Some(("image/webp", "webp")));
        assert_eq!(sniff(b"<html><script>"), None);
        assert_eq!(sniff(b"<svg xmlns="), None);
    }

    #[tokio::test]
    async fn tokens_identify_an_account_and_wrong_ones_are_refused() {
        let (app, alice) = test_app();
        app.db
            .lock()
            .unwrap()
            .execute("INSERT INTO tokens (hash, actor_id, label, created_at) VALUES (?1, ?2, 'test', 'now')", params![sha256_hex("s3cret"), alice.id])
            .unwrap();
        let with = |value: &str| {
            let mut h = HeaderMap::new();
            h.insert(header::AUTHORIZATION, value.parse().unwrap());
            h
        };
        assert_eq!(authenticate(&app, &with("Bearer s3cret")).ok().map(|a| a.username), Some("alice".into()));
        assert!(authenticate(&app, &with("Bearer wrong")).is_err());
        assert!(authenticate(&app, &with("s3cret")).is_err());
        assert!(authenticate(&app, &HeaderMap::new()).is_err());
    }

    #[tokio::test]
    async fn a_status_has_the_fields_posting_tools_read() {
        let (app, alice) = test_app();
        let (first, _) = app.publish(&alice, NewPost { text: "Hello #Fediverse https://example.com".into(), ..Default::default() }).await.unwrap();
        let poll = Some((vec!["Yes".to_string(), "No".to_string()], 3600, false));
        let (second, _) = app
            .publish(&alice, NewPost { text: "Agree?".into(), in_reply_to_id: Some(first.id.clone()), poll, ..Default::default() })
            .await
            .unwrap();
        let s = status_entity(&app, &first).unwrap();
        assert_eq!(s["id"], json!(first.id));
        assert_eq!(s["url"], json!(format!("https://mini.test/@alice/{}", first.id)));
        assert!(s["created_at"].as_str().unwrap().ends_with(".000Z"));
        assert_eq!((&s["favourites_count"], &s["reblogs_count"], &s["replies_count"]), (&json!(0), &json!(0), &json!(0)));
        assert_eq!(s["tags"][0]["name"], "fediverse");
        assert!(s["content"].as_str().unwrap().contains(r#"<a href="https://example.com""#));
        let reply = status_entity(&app, &second).unwrap();
        assert_eq!(reply["in_reply_to_id"], json!(first.id));
        assert_eq!(reply["poll"]["options"][1]["title"], "No");
        assert_eq!(reply["poll"]["expired"], false);
        let me = account_entity(&app, &alice).unwrap();
        assert_eq!((&me["acct"], &me["statuses_count"], &me["followers_count"]), (&json!("alice"), &json!(2), &json!(0)));
    }

    #[tokio::test]
    async fn a_thread_reads_back_in_order_from_any_post_in_it() {
        let (app, alice) = test_app();
        let mut ids = Vec::new();
        for n in 1..=3 {
            let new = NewPost { text: format!("part {n}"), in_reply_to_id: ids.last().cloned(), ..Default::default() };
            ids.push(app.publish(&alice, new).await.unwrap().0.id);
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
        let res = context(State(app.clone()), Path(ids[1].clone())).await;
        let body = axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap();
        let ctx: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(ctx["ancestors"].as_array().unwrap().iter().map(|s| s["id"].clone()).collect::<Vec<_>>(), vec![json!(ids[0])]);
        assert_eq!(ctx["descendants"].as_array().unwrap().iter().map(|s| s["id"].clone()).collect::<Vec<_>>(), vec![json!(ids[2])]);

        let page = |max: Option<String>| {
            let app = app.clone();
            let actor = alice.id.to_string();
            async move {
                let mut q = HashMap::from([("limit".to_string(), "2".to_string())]);
                q.extend(max.map(|m| ("max_id".to_string(), m)));
                let res = account_statuses(State(app), Path(actor), Query(q)).await;
                let list: Vec<Value> = serde_json::from_slice(&axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap()).unwrap();
                list.iter().map(|s| s["id"].as_str().unwrap().to_string()).collect::<Vec<_>>()
            }
        };
        assert_eq!(page(None).await, vec![ids[2].clone(), ids[1].clone()]);
        assert_eq!(page(Some(ids[1].clone())).await, vec![ids[0].clone()]);
    }

    async fn body_of(res: Response) -> (StatusCode, Value) {
        let status = res.status();
        (status, serde_json::from_slice(&axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap()).unwrap_or_default())
    }

    #[tokio::test]
    async fn password_sign_in_issues_a_session_and_locks_out_after_five_wrong_tries() {
        let (app, alice) = test_app();
        assert!(set_password(&app, alice.id, "short").is_err());
        set_password(&app, alice.id, "correct horse battery").unwrap();
        let from = |address: &'static str| {
            let mut h = HeaderMap::new();
            h.insert("x-forwarded-for", address.parse().unwrap());
            h
        };
        let attempt_from = |address: &'static str, username: &'static str, password: &'static str| {
            let app = app.clone();
            async move { body_of(sign_in(State(app), from(address), json!({ "username": username, "password": password }).to_string().into()).await).await }
        };
        let attempt = |username: &'static str, password: &'static str| attempt_from("spoofed, 203.0.113.5", username, password);
        // Someone who does not exist gets the same answer as a wrong password.
        assert_eq!(attempt("nobody", "correct horse battery").await.0, StatusCode::UNAUTHORIZED);
        let (status, body) = attempt("@Alice", "correct horse battery").await;
        assert_eq!(status, StatusCode::OK);
        let token = body["access_token"].as_str().unwrap().to_string();
        assert_eq!(body["account"]["username"], "alice");
        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, format!("Bearer {token}").parse().unwrap());
        assert!(authenticate(&app, &headers).is_ok());

        // An old session stops working; signing out deletes the token.
        app.db.lock().unwrap().execute("UPDATE tokens SET created_at = '2020-01-01T00:00:00Z'", []).unwrap();
        assert!(authenticate(&app, &headers).is_err());
        app.db.lock().unwrap().execute("UPDATE tokens SET created_at = ?1", params![now()]).unwrap();
        sign_out(State(app.clone()), headers.clone()).await;
        assert!(authenticate(&app, &headers).is_err());

        for _ in 0..5 {
            assert_eq!(attempt("alice", "wrong password!").await.0, StatusCode::UNAUTHORIZED);
        }
        let (status, body) = attempt("alice", "correct horse battery").await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
        // Someone else's wrong guesses do not lock the owner out from their own address.
        assert_eq!(attempt_from("198.51.100.9", "alice", "correct horse battery").await.0, StatusCode::OK);
        // When the lockout runs out, the right password works again.
        app.sign_in_failures.lock().unwrap().get_mut("alice 203.0.113.5").unwrap().1 = 0;
        assert_eq!(attempt("alice", "correct horse battery").await.0, StatusCode::OK);
    }

    #[tokio::test]
    async fn changing_the_password_needs_the_old_one_and_signs_out_other_browsers() {
        let (app, alice) = test_app();
        set_password(&app, alice.id, "first password").unwrap();
        let session = |label: &'static str| {
            let token = app.issue_token(alice.id, label).unwrap();
            let mut h = HeaderMap::new();
            h.insert(header::AUTHORIZATION, format!("Bearer {token}").parse().unwrap());
            h
        };
        let (here, elsewhere, app_token) = (session(WEB_SESSION), session(WEB_SESSION), session("skydesk"));
        let change = |current: &'static str, new: &'static str| {
            let (app, headers) = (app.clone(), here.clone());
            async move { change_password(State(app), headers, json!({ "current_password": current, "new_password": new }).to_string().into()).await.status() }
        };
        assert_eq!(change("not it at all", "second password").await, StatusCode::UNAUTHORIZED);
        assert_eq!(change("first password", "tiny").await, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(change("first password", "second password").await, StatusCode::OK);
        assert!(authenticate(&app, &here).is_ok());
        assert!(authenticate(&app, &elsewhere).is_err());
        assert!(authenticate(&app, &app_token).is_ok(), "tokens made for apps are left alone");
        let stored: String = app.db.lock().unwrap().query_row("SELECT password_hash FROM actors", [], |r| r.get(0)).unwrap();
        assert!(stored.starts_with("$argon2id$") && password_matches(&stored, "second password"));
    }
}
