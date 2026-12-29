//! The reading side: following accounts on other servers, keeping what they post for the
//! home feed, and direct messages in both directions.
//!
//! Everything kept here came from other servers and is treated as hostile: HTML is reduced to
//! a short list of harmless tags before it is stored, and pictures are only ever loaded
//! through this server, from addresses a stored post or profile named.

use crate::{api, failure, now, safe_url, text, unix, App, LocalActor, RemoteActor, AP_CONTEXT, AP_JSON, PUBLIC};
use anyhow::{bail, Context, Result};
use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

const KEEP_DAYS: i64 = 30;
const MAX_PROXIED: usize = 25 * 1024 * 1024;

fn host_of(uri: &str) -> String {
    reqwest::Url::parse(uri).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_default()
}

/// The address pictures from other servers are shown from: this server fetches them, so a
/// reader's browser never talks to the other server.
fn proxied(url: &str) -> String {
    if url.is_empty() {
        return String::new();
    }
    let encoded: String = url
        .bytes()
        .map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect();
    format!("/proxy/media?u={encoded}")
}

fn strings(v: &Value) -> Vec<String> {
    match v {
        Value::String(s) => vec![s.clone()],
        Value::Array(items) => items.iter().filter_map(|i| i.as_str().or(i["id"].as_str()).map(str::to_string)).collect(),
        _ => Vec::new(),
    }
}

fn first_link(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Array(items) => items.iter().find_map(first_link),
        Value::Object(_) => v["href"].as_str().or(v["url"].as_str()).map(str::to_string),
        _ => None,
    }
}

/// Keeps the parts of an actor document the reading side shows: handle, name and picture.
pub fn remember_actor(app: &App, uri: &str, doc: &Value) -> Result<()> {
    let avatar = first_link(&doc["icon"]).filter(|u| safe_url(u).is_ok());
    let db = app.db.lock().unwrap();
    db.execute(
        "UPDATE remote_actors SET username = ?2, name = ?3, avatar = ?4 WHERE uri = ?1",
        params![uri, doc["preferredUsername"].as_str(), doc["name"].as_str().filter(|n| !n.trim().is_empty()), avatar],
    )?;
    if let Some(avatar) = avatar {
        db.execute("INSERT OR IGNORE INTO remote_media (url) VALUES (?1)", params![avatar])?;
    }
    Ok(())
}

/// Who an account is, for display: `{uri, acct, name, avatar, url, local}`.
pub fn person(app: &App, uri: &str) -> Value {
    if let Some(a) = app.local_username(uri).and_then(|name| app.local_actor(&name).ok().flatten()) {
        return json!({
            "uri": uri, "acct": format!("{}@{}", a.username, app.domain), "name": a.name, "local": true,
            "avatar": a.avatar.as_ref().map(|f| app.media_url(f)).unwrap_or_default(),
            "url": format!("{}/@{}", app.base(), a.username),
        });
    }
    let known: Option<(Option<String>, Option<String>, Option<String>, Option<String>)> = app
        .db
        .lock()
        .unwrap()
        .query_row("SELECT username, name, avatar, url FROM remote_actors WHERE uri = ?1", params![uri], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .optional()
        .unwrap_or(None);
    let (username, name, avatar, url) = known.unwrap_or((None, None, None, None));
    let host = host_of(uri);
    let acct = match &username {
        Some(u) => format!("{u}@{host}"),
        None => host.clone(),
    };
    json!({
        "uri": uri, "acct": acct, "name": name.or(username).unwrap_or(host), "local": false,
        "avatar": proxied(avatar.as_deref().unwrap_or("")), "url": url.unwrap_or_else(|| uri.to_string()),
    })
}

/// Local accounts that follow this remote account.
fn local_followers(app: &App, uri: &str) -> Result<Vec<i64>> {
    let db = app.db.lock().unwrap();
    let mut q = db.prepare("SELECT actor_id FROM following WHERE uri = ?1")?;
    let ids = q.query_map(params![uri], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    Ok(ids)
}

fn is_public(recipients: &[String]) -> bool {
    recipients.iter().any(|r| r == PUBLIC || r == "as:Public" || r == "Public")
}

/// Stores a post from another server, cleaned. Returns its address and when it was written.
/// The post must be by `author`, on the author's own server.
fn store_note(app: &App, object: &Value, author: &str) -> Result<(String, String)> {
    let uri = object["id"].as_str().context("post has no id")?;
    let kind = object["type"].as_str().unwrap_or("");
    if !["Note", "Question", "Article", "Page", "Video", "Audio", "Event"].contains(&kind) {
        bail!("a {kind} is not a post");
    }
    if strings(&object["attributedTo"]).first().map(String::as_str) != Some(author) {
        bail!("post {uri} is not by {author}");
    }
    if safe_url(uri)?.host_str() != safe_url(author)?.host_str() {
        bail!("post {uri} is not on its author's server");
    }
    let url = first_link(&object["url"]).filter(|u| safe_url(u).is_ok()).unwrap_or_else(|| uri.to_string());
    let mut content = text::sanitize(object["content"].as_str().unwrap_or(""));
    if let Some(title) = object["name"].as_str().filter(|_| kind != "Note" && kind != "Question") {
        // Articles and videos: the title and a link, not the whole body.
        let link = text::escape_html(&url);
        content = format!(r#"<p><strong>{}</strong></p><p><a href="{link}" rel="nofollow noopener noreferrer" target="_blank">{link}</a></p>"#, text::escape_html(title));
    }
    let options: Vec<String> = object["oneOf"]
        .as_array()
        .or(object["anyOf"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|o| o["name"].as_str().map(text::escape_html))
        .collect();
    if !options.is_empty() {
        content.push_str(&format!("<p>Poll: {}</p>", options.join(" · ")));
    }
    let attachments: Vec<Value> = object["attachment"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| {
            let url = first_link(&a["url"]).filter(|u| safe_url(u).is_ok())?;
            let mime = a["mediaType"].as_str().unwrap_or("");
            let kind = ["image", "video", "audio"].into_iter().find(|k| mime.starts_with(k))?;
            Some(json!({ "url": url, "type": kind, "description": a["name"].as_str().unwrap_or("") }))
        })
        .take(8)
        .collect();
    let looks_like_a_time = |t: &&str| t.len() >= 20 && t.as_bytes()[4] == b'-' && t.as_bytes()[10] == b'T' && t.is_ascii();
    let created_at = object["published"].as_str().filter(looks_like_a_time).map(str::to_string).unwrap_or_else(now);
    let db = app.db.lock().unwrap();
    db.execute(
        "INSERT OR REPLACE INTO remote_posts (uri, actor, content, summary, url, created_at, in_reply_to, attachments, fetched_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            uri,
            author,
            content,
            object["summary"].as_str().unwrap_or(""),
            url,
            created_at,
            object["inReplyTo"].as_str(),
            json!(attachments).to_string(),
            unix()
        ],
    )?;
    for a in &attachments {
        db.execute("INSERT OR IGNORE INTO remote_media (url) VALUES (?1)", params![a["url"].as_str()])?;
    }
    Ok((uri.to_string(), created_at))
}

/// Returns whether the entry is new.
fn add_to_feed(app: &App, actor_id: i64, post_uri: &str, boosted_by: &str, kind: &str, at: &str) -> Result<bool> {
    let added = app.db.lock().unwrap().execute(
        "INSERT OR IGNORE INTO feed (actor_id, post_uri, boosted_by, kind, at) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![actor_id, post_uri, boosted_by, kind, at],
    )?;
    Ok(added > 0)
}

/// What an activity from `sender` means for the reading side. The caller has already checked
/// that `sender` signed it.
pub fn on_activity(app: &App, sender: &str, kind: &str, activity: &Value) -> Result<()> {
    let object = &activity["object"];
    let object_id = object.as_str().or(object["id"].as_str()).unwrap_or("");
    match kind {
        "Create" if object.is_object() => {
            let mut recipients = strings(&activity["to"]);
            for list in [&activity["cc"], &object["to"], &object["cc"]] {
                recipients.extend(strings(list));
            }
            let open = is_public(&recipients) || recipients.iter().any(|r| r.ends_with("/followers"));
            let (mut homes, mut directs) = (Vec::new(), Vec::new());
            if open {
                // Replies show only when they continue the author's own thread or answer us.
                let relevant = match object["inReplyTo"].as_str() {
                    None => true,
                    Some(parent) => {
                        app.local_post_id(parent).is_some()
                            || app
                                .db
                                .lock()
                                .unwrap()
                                .query_row("SELECT 1 FROM remote_posts WHERE uri = ?1 AND actor = ?2", params![parent, sender], |_| Ok(()))
                                .optional()?
                                .is_some()
                    }
                };
                if relevant {
                    homes = local_followers(app, sender)?;
                }
            } else {
                for r in &recipients {
                    if let Some(local) = app.local_username(r).and_then(|name| app.local_actor(&name).ok().flatten()) {
                        directs.push(local.id);
                    }
                }
            }
            if homes.is_empty() && directs.is_empty() {
                return Ok(());
            }
            let (uri, at) = store_note(app, object, sender)?;
            for id in homes {
                add_to_feed(app, id, &uri, "", "home", &at)?;
            }
            for id in directs {
                if add_to_feed(app, id, &uri, "", "direct", &at)? {
                    let html = text::sanitize(object["content"].as_str().unwrap_or(""));
                    if let Err(e) = crate::notify::direct_message(app, id, &person(app, sender), &uri, &html) {
                        eprintln!("could not queue a message email: {e:#}");
                    }
                }
            }
        }
        "Update" if object.is_object() => {
            let known = app
                .db
                .lock()
                .unwrap()
                .query_row("SELECT 1 FROM remote_posts WHERE uri = ?1 AND actor = ?2", params![object_id, sender], |_| Ok(()))
                .optional()?
                .is_some();
            if known {
                store_note(app, object, sender)?;
            }
        }
        "Delete" => {
            let db = app.db.lock().unwrap();
            if object_id == sender {
                db.execute("DELETE FROM feed WHERE boosted_by = ?1 OR post_uri IN (SELECT uri FROM remote_posts WHERE actor = ?1)", params![sender])?;
                db.execute("DELETE FROM remote_posts WHERE actor = ?1", params![sender])?;
                db.execute("DELETE FROM following WHERE uri = ?1", params![sender])?;
            } else if db.execute("DELETE FROM remote_posts WHERE uri = ?1 AND actor = ?2", params![object_id, sender])? > 0 {
                db.execute("DELETE FROM feed WHERE post_uri = ?1", params![object_id])?;
            }
        }
        "Accept" | "Reject" => {
            // The answer to a Follow of ours: it names the Follow by id, or carries it whole.
            let db = app.db.lock().unwrap();
            let local: Option<i64> = match object["actor"].as_str().and_then(|uri| app.local_username(uri)) {
                Some(name) => db.query_row("SELECT id FROM actors WHERE username = ?1 COLLATE NOCASE", params![name], |r| r.get(0)).optional()?,
                None => db
                    .query_row("SELECT actor_id FROM following WHERE follow_id = ?1 AND uri = ?2", params![object_id, sender], |r| r.get(0))
                    .optional()?,
            };
            if let Some(local) = local {
                if kind == "Accept" {
                    db.execute("UPDATE following SET state = 'accepted' WHERE actor_id = ?1 AND uri = ?2", params![local, sender])?;
                } else {
                    db.execute("DELETE FROM following WHERE actor_id = ?1 AND uri = ?2", params![local, sender])?;
                }
            }
        }
        "Undo" if object["type"] == "Announce" => {
            let target = object["object"].as_str().or(object["object"]["id"].as_str()).unwrap_or("");
            app.db.lock().unwrap().execute("DELETE FROM feed WHERE boosted_by = ?1 AND post_uri = ?2", params![sender, target])?;
        }
        _ => {}
    }
    Ok(())
}

impl App {
    /// Fetches a document from another server, signed as our first account so that servers
    /// which only answer signed requests answer too.
    async fn signed_get(&self, uri: &str) -> Result<Value> {
        let url = safe_url(uri)?;
        let mut req = self.http.get(url.clone()).header("accept", AP_JSON);
        if let Some(me) = self.first_actor()? {
            let key_id = format!("{}#main-key", self.actor_uri(&me.username));
            for (name, value) in crate::sig::sign_request(&me.private_pem, &key_id, "GET", &url, None)? {
                req = req.header(name, value);
            }
        }
        let res = req.send().await?;
        if !res.status().is_success() {
            bail!("{uri} answered {}", res.status());
        }
        res.json().await.context("the answer is not JSON")
    }

    /// An account from what a person typed: `user@domain`, `@user@domain` or its address.
    async fn find_account(&self, typed: &str) -> Result<RemoteActor> {
        let typed = typed.trim();
        let remote = if typed.starts_with("https://") {
            self.remote_actor(typed, false).await?
        } else {
            let (user, domain) = typed.trim_start_matches('@').split_once('@').context("write the account as user@domain")?;
            if domain.eq_ignore_ascii_case(&self.domain) {
                bail!("{user} is an account on this server");
            }
            // An account this server already knows needs no lookup.
            let known: Option<String> = self
                .db
                .lock()
                .unwrap()
                .query_row(
                    "SELECT uri FROM remote_actors WHERE username = ?1 COLLATE NOCASE AND uri LIKE ?2 ESCAPE '\\'",
                    params![user, format!("https://{}/%", domain.to_lowercase().replace('_', "\\_").replace('%', ""))],
                    |r| r.get(0),
                )
                .optional()?;
            match known {
                Some(uri) => self.remote_actor(&uri, false).await?,
                None => self.resolve_mention(user, domain).await.with_context(|| format!("could not find {user}@{domain}"))?,
            }
        };
        if self.local_username(&remote.uri).is_some() {
            bail!("that is an account on this server");
        }
        Ok(remote)
    }
}

/// A followed account boosted something: fetch the post it points at and show it to the
/// followers. Runs after the inbox has answered, since it has to ask another server.
pub async fn on_boost(app: &App, booster: &str, post_uri: &str, at: &str) -> Result<()> {
    let followers = local_followers(app, booster)?;
    if followers.is_empty() || app.local_post_id(post_uri).is_some() {
        return Ok(());
    }
    let known = app.db.lock().unwrap().query_row("SELECT 1 FROM remote_posts WHERE uri = ?1", params![post_uri], |_| Ok(())).optional()?.is_some();
    if !known {
        let doc = app.signed_get(post_uri).await?;
        if doc["id"].as_str() != Some(post_uri) {
            bail!("{post_uri} answered with a different post");
        }
        let recipients: Vec<String> = [&doc["to"], &doc["cc"]].into_iter().flat_map(strings).collect();
        if !is_public(&recipients) {
            bail!("{post_uri} is not public");
        }
        let author = strings(&doc["attributedTo"]).into_iter().next().context("boosted post has no author")?;
        store_note(app, &doc, &author)?;
        // For the author's name and picture; the post shows without them if this fails.
        let _ = app.remote_actor(&author, false).await;
    }
    for id in followers {
        add_to_feed(app, id, post_uri, booster, "home", at)?;
    }
    Ok(())
}

/// Starts following an account: recorded as pending until its server accepts.
pub async fn follow(app: &App, me: &LocalActor, typed: &str) -> Result<Value> {
    let remote = app.find_account(typed).await?;
    let mine = app.actor_uri(&me.username);
    let follow_id = format!("{mine}#follows/{}", rand::random::<u64>());
    let added = app.db.lock().unwrap().execute(
        "INSERT OR IGNORE INTO following (actor_id, uri, state, follow_id, created_at) VALUES (?1, ?2, 'pending', ?3, ?4)",
        params![me.id, remote.uri, follow_id, now()],
    )?;
    if added > 0 {
        let activity = json!({ "@context": AP_CONTEXT, "id": follow_id, "type": "Follow", "actor": mine, "object": remote.uri });
        app.enqueue(me.id, &remote.inbox, &activity)?;
    }
    Ok(person(app, &remote.uri))
}

pub async fn unfollow(app: &App, me: &LocalActor, uri: &str) -> Result<()> {
    let follow_id: Option<String> = app
        .db
        .lock()
        .unwrap()
        .query_row("SELECT follow_id FROM following WHERE actor_id = ?1 AND uri = ?2", params![me.id, uri], |r| r.get(0))
        .optional()?;
    let Some(follow_id) = follow_id else { return Ok(()) };
    app.db.lock().unwrap().execute("DELETE FROM following WHERE actor_id = ?1 AND uri = ?2", params![me.id, uri])?;
    let mine = app.actor_uri(&me.username);
    // Follows carried over from another server have no id of ours; servers match on who and whom.
    let follow_id = if follow_id.is_empty() { format!("{mine}#follows/moved") } else { follow_id };
    let undo = json!({
        "@context": AP_CONTEXT,
        "id": format!("{follow_id}/undo"),
        "type": "Undo",
        "actor": mine,
        "object": { "id": follow_id, "type": "Follow", "actor": mine, "object": uri },
    });
    // The inbox comes from the cache: asking the server again could fail for an account that is gone.
    let inbox: Option<String> = app.db.lock().unwrap().query_row("SELECT inbox FROM remote_actors WHERE uri = ?1", params![uri], |r| r.get(0)).optional()?;
    let inbox = match inbox {
        Some(inbox) => inbox,
        None => app.remote_actor(uri, false).await?.inbox,
    };
    app.enqueue(me.id, &inbox, &undo)
}

/// Sends a post only its recipient can see. Returns the stored message.
pub async fn send_direct(app: &App, me: &LocalActor, to: &str, body: &str) -> Result<Value> {
    let body = body.trim();
    if body.is_empty() || body.chars().count() > 5000 {
        bail!("a message needs 1 to 5000 characters");
    }
    let remote = app.find_account(to).await?;
    let them = person(app, &remote.uri);
    let handle = them["acct"].as_str().filter(|a| a.contains('@')).context("that account's handle is not known yet; try again in a moment")?.to_string();
    // Mastodon shows a direct post only to accounts it mentions.
    let already = text::find_mentions(body).iter().any(|(u, d)| format!("{u}@{d}").eq_ignore_ascii_case(&handle));
    let written = if already { body.to_string() } else { format!("@{handle} {body}") };
    let links = HashMap::from([(handle.to_lowercase(), remote.url.clone())]);
    let formatted = text::format(&written, &app.base(), &links);
    let mine = app.actor_uri(&me.username);
    let id = crate::new_id();
    let uri = format!("{mine}/statuses/{id}");
    let created_at = now();
    // Threads under their last message to us, so their client shows a conversation.
    let in_reply_to: Option<String> = app
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT p.uri FROM feed f JOIN remote_posts p ON p.uri = f.post_uri
             WHERE f.actor_id = ?1 AND f.kind = 'direct' AND p.actor = ?2 ORDER BY f.id DESC LIMIT 1",
            params![me.id, remote.uri],
            |r| r.get(0),
        )
        .optional()?;
    let note = json!({
        "id": uri, "type": "Note", "published": created_at, "attributedTo": mine, "inReplyTo": in_reply_to,
        "content": formatted.html, "url": uri, "to": [remote.uri], "cc": [],
        "tag": [{ "type": "Mention", "href": remote.uri, "name": format!("@{handle}") }], "attachment": [],
    });
    let activity = json!({
        "@context": AP_CONTEXT, "id": format!("{uri}/activity"), "type": "Create", "actor": mine,
        "published": created_at, "to": [remote.uri], "cc": [], "object": note,
    });
    app.db.lock().unwrap().execute(
        "INSERT INTO messages (id, actor_id, recipient, content, created_at, in_reply_to) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![id, me.id, remote.uri, formatted.html, created_at, in_reply_to],
    )?;
    app.enqueue(me.id, &remote.inbox, &activity)?;
    Ok(json!({ "id": id, "mine": true, "content": formatted.html, "created_at": created_at, "attachments": [] }))
}

/// The inbox of an account on another server, from the cache when it is there.
async fn inbox_of(app: &App, uri: &str) -> Result<String> {
    let known: Option<String> = app.db.lock().unwrap().query_row("SELECT inbox FROM remote_actors WHERE uri = ?1", params![uri], |r| r.get(0)).optional()?;
    match known {
        Some(inbox) => Ok(inbox),
        None => Ok(app.remote_actor(uri, false).await?.inbox),
    }
}

/// Who wrote a post from another server that this server has seen.
fn author_of(app: &App, post_uri: &str) -> Result<String> {
    app.db
        .lock()
        .unwrap()
        .query_row("SELECT actor FROM remote_posts WHERE uri = ?1", params![post_uri], |r| r.get(0))
        .optional()?
        .context("this server no longer has that post; open it again")
}

/// Likes or boosts a post from another server, or takes that back. A like goes to the
/// author alone; a boost also goes to our followers, whose servers then show them the post.
pub async fn react(app: &App, me: &LocalActor, post_uri: &str, kind: &str, on: bool) -> Result<()> {
    let verb = match kind {
        "like" => "Like",
        "boost" => "Announce",
        _ => bail!("unknown reaction {kind}"),
    };
    let mine = app.actor_uri(&me.username);
    let existing: Option<(String, String)> = app
        .db
        .lock()
        .unwrap()
        .query_row("SELECT activity_id, author FROM reactions WHERE actor_id = ?1 AND post_uri = ?2 AND kind = ?3", params![me.id, post_uri, kind], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    let (activity_id, author) = match (&existing, on) {
        (Some(_), true) | (None, false) => return Ok(()),
        (Some(e), false) => e.clone(),
        (None, true) => (format!("{mine}#{kind}s/{}", rand::random::<u64>()), author_of(app, post_uri)?),
    };
    let mut activity = json!({ "id": activity_id, "type": verb, "actor": mine, "object": post_uri });
    if kind == "boost" {
        activity["published"] = json!(now());
        activity["to"] = json!([PUBLIC]);
        activity["cc"] = json!([format!("{mine}/followers"), author]);
    } else {
        activity["to"] = json!([author]);
    }
    let body = if on {
        activity["@context"] = json!(AP_CONTEXT);
        activity
    } else {
        json!({ "@context": AP_CONTEXT, "id": format!("{activity_id}/undo"), "type": "Undo", "actor": mine, "to": activity["to"], "cc": activity["cc"], "object": activity })
    };
    let mut inboxes = vec![inbox_of(app, &author).await?];
    if kind == "boost" {
        inboxes.extend(app.follower_inboxes(me.id)?);
    }
    inboxes.sort();
    inboxes.dedup();
    if on {
        app.db.lock().unwrap().execute(
            "INSERT OR IGNORE INTO reactions (actor_id, post_uri, kind, author, activity_id, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![me.id, post_uri, kind, author, activity_id, now()],
        )?;
    } else {
        app.db.lock().unwrap().execute("DELETE FROM reactions WHERE actor_id = ?1 AND post_uri = ?2 AND kind = ?3", params![me.id, post_uri, kind])?;
    }
    for inbox in &inboxes {
        app.enqueue(me.id, inbox, &body)?;
    }
    Ok(())
}

/// Publishes a public reply to a post from another server. Returns the reply's page.
pub async fn reply(app: &App, me: &LocalActor, post_uri: &str, body: &str, media_ids: Vec<String>) -> Result<String> {
    if body.trim().is_empty() && media_ids.is_empty() {
        bail!("a reply needs text or an image");
    }
    if body.chars().count() > 5000 {
        bail!("a reply can have up to 5000 characters");
    }
    let author = author_of(app, post_uri)?;
    inbox_of(app, &author).await?;
    let them = person(app, &author);
    let handle = them["acct"].as_str().filter(|a| a.contains('@')).context("that account's handle is not known yet; try again in a moment")?.to_string();
    let url = them["url"].as_str().unwrap_or(&author).to_string();
    let new = crate::NewPost { text: body.trim().to_string(), reply_to_remote: Some((post_uri.to_string(), author, handle, url)), media_ids, ..Default::default() };
    let (post, _) = app.publish(me, new).await?;
    Ok(format!("/@{}/{}", post.username, post.id))
}

/// Adds `liked` and `boosted`, as the signed-in account sees the post.
fn with_reactions(app: &App, actor_id: i64, mut post: Value) -> Value {
    let kinds: Vec<String> = {
        let db = app.db.lock().unwrap();
        db.prepare("SELECT kind FROM reactions WHERE actor_id = ?1 AND post_uri = ?2")
            .and_then(|mut q| q.query_map(params![actor_id, post["uri"].as_str()], |r| r.get(0))?.collect())
            .unwrap_or_default()
    };
    post["liked"] = json!(kinds.iter().any(|k| k == "like"));
    post["boosted"] = json!(kinds.iter().any(|k| k == "boost"));
    post
}

pub async fn react_to(State(app): State<Arc<App>>, headers: HeaderMap, body: axum::body::Bytes) -> Response {
    let me = match api::authenticate(&app, &headers) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let v: Value = serde_json::from_slice(&body).unwrap_or_default();
    match react(&app, &me, v["uri"].as_str().unwrap_or(""), v["kind"].as_str().unwrap_or(""), v["on"].as_bool().unwrap_or(true)).await {
        Ok(()) => axum::Json(json!({})).into_response(),
        Err(e) => api::error(StatusCode::UNPROCESSABLE_ENTITY, format!("{e:#}")),
    }
}

pub async fn reply_to(State(app): State<Arc<App>>, headers: HeaderMap, body: axum::body::Bytes) -> Response {
    let me = match api::authenticate(&app, &headers) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let media_ids = serde_json::from_slice::<Value>(&body)
        .ok()
        .and_then(|v| v["media_ids"].as_array().map(|ids| ids.iter().filter_map(|id| id.as_str().map(str::to_string)).collect()))
        .unwrap_or_default();
    match reply(&app, &me, &body_text(&body, "uri"), &body_text(&body, "text"), media_ids).await {
        Ok(path) => axum::Json(json!({ "path": path })).into_response(),
        Err(e) => api::error(StatusCode::UNPROCESSABLE_ENTITY, format!("{e:#}")),
    }
}

/// Forgets old feed posts, posts nothing points at any more, and raw received activities.
pub fn prune(app: &App) -> Result<()> {
    let db = app.db.lock().unwrap();
    db.execute("DELETE FROM feed WHERE kind = 'home' AND at < ?1", params![crate::iso(unix() - KEEP_DAYS * 86_400)])?;
    db.execute("DELETE FROM remote_posts WHERE fetched_at < ?1 AND uri NOT IN (SELECT post_uri FROM feed)", params![unix() - 86_400])?;
    db.execute("DELETE FROM received WHERE received_at < ?1", params![crate::iso(unix() - 7 * 86_400)])?;
    Ok(())
}

/// Learns the names and pictures of followers and followed accounts, a few at a time.
pub async fn learn_accounts(app: &App, tried: &mut HashSet<String>) {
    let unknown: Vec<String> = {
        let db = app.db.lock().unwrap();
        let Ok(mut q) = db.prepare(
            "SELECT uri FROM (SELECT uri FROM following UNION SELECT uri FROM followers)
             WHERE uri NOT IN (SELECT uri FROM remote_actors WHERE username IS NOT NULL)",
        ) else {
            return;
        };
        let rows = q.query_map([], |r| r.get::<_, String>(0)).and_then(|rows| rows.collect::<rusqlite::Result<Vec<_>>>());
        rows.unwrap_or_default()
    };
    for uri in unknown.into_iter().filter(|u| !tried.contains(u)).take(3).collect::<Vec<_>>() {
        tried.insert(uri.clone());
        let _ = app.remote_actor(&uri, true).await;
    }
}

/// Runs stored activities through the reading side again: after follows are imported, posts
/// that arrived before then appear in the feed.
pub async fn backfill(app: &App) -> Result<usize> {
    let stored: Vec<(String, String, String)> = {
        let db = app.db.lock().unwrap();
        let mut q = db.prepare("SELECT actor, type, body FROM received WHERE type IN ('Create', 'Announce') ORDER BY id")?;
        let rows = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<_>>()?;
        rows
    };
    let before: i64 = app.db.lock().unwrap().query_row("SELECT count(*) FROM feed", [], |r| r.get(0))?;
    for (sender, kind, body) in stored {
        let Ok(activity) = serde_json::from_str::<Value>(&body) else { continue };
        let outcome = if kind == "Announce" {
            match activity["object"].as_str() {
                Some(post) => on_boost(app, &sender, post, activity["published"].as_str().unwrap_or(&now())).await,
                None => Ok(()),
            }
        } else {
            on_activity(app, &sender, &kind, &activity)
        };
        if let Err(e) = outcome {
            eprintln!("skipped one {kind} from {sender}: {e:#}");
        }
    }
    let after: i64 = app.db.lock().unwrap().query_row("SELECT count(*) FROM feed", [], |r| r.get(0))?;
    Ok((after - before) as usize)
}

// ---- What the web app asks for ----

macro_rules! signed_in {
    ($app:expr, $headers:expr) => {
        match api::authenticate(&$app, &$headers) {
            Ok(actor) => actor,
            Err(response) => return response,
        }
    };
}

fn refused(e: anyhow::Error) -> Response {
    api::error(StatusCode::UNPROCESSABLE_ENTITY, format!("{e:#}"))
}

type Row = (i64, String, String, String, String, String, String, String, Option<String>, String);

fn post_entity(app: &App, row: Row) -> Value {
    let (id, uri, boosted_by, author, content, summary, url, created_at, in_reply_to, attachments) = row;
    let attachments: Vec<Value> = serde_json::from_str::<Vec<Value>>(&attachments)
        .unwrap_or_default()
        .into_iter()
        .map(|a| json!({ "url": proxied(a["url"].as_str().unwrap_or("")), "type": a["type"], "description": a["description"] }))
        .collect();
    json!({
        "id": id.to_string(), "uri": uri, "url": url, "content": content, "summary": summary, "created_at": created_at,
        "in_reply_to": in_reply_to, "attachments": attachments, "account": person(app, &author),
        "boosted_by": if boosted_by.is_empty() { Value::Null } else { person(app, &boosted_by) },
    })
}

fn feed_rows(app: &App, actor_id: i64, kind: &str, before: i64, limit: i64, only_from: Option<&str>) -> Result<Vec<Row>> {
    let db = app.db.lock().unwrap();
    let mut q = db.prepare(
        "SELECT f.id, p.uri, f.boosted_by, p.actor, p.content, p.summary, coalesce(p.url, p.uri), p.created_at, p.in_reply_to, p.attachments
         FROM feed f JOIN remote_posts p ON p.uri = f.post_uri
         WHERE f.actor_id = ?1 AND f.kind = ?2 AND (?3 = 0 OR f.id < ?3) AND (?5 IS NULL OR p.actor = ?5)
         ORDER BY f.id DESC LIMIT ?4",
    )?;
    let rows = q
        .query_map(params![actor_id, kind, before, limit, only_from], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

/// What a fetched document is, for `lookup`: a public post is stored and shown, an account
/// is remembered. `asked` is the address that was fetched.
fn looked_up(app: &App, asked: &str, doc: &Value) -> Result<(String, String)> {
    let id = doc["id"].as_str().context("that address is not a post or an account")?;
    if safe_url(id)?.host_str() != safe_url(asked)?.host_str() {
        bail!("{asked} answered with something from another server");
    }
    let kind = doc["type"].as_str().unwrap_or("");
    if ["Person", "Service", "Application", "Group", "Organization"].contains(&kind) {
        return Ok(("account".into(), id.to_string()));
    }
    let author = strings(&doc["attributedTo"]).into_iter().next().context("that address is not a post or an account")?;
    let mut recipients = strings(&doc["to"]);
    recipients.extend(strings(&doc["cc"]));
    if !is_public(&recipients) {
        bail!("that post is not public");
    }
    store_note(app, doc, &author)?;
    Ok(("post".into(), id.to_string()))
}

fn stored_post(app: &App, uri: &str) -> Result<Value> {
    let row: Row = app.db.lock().unwrap().query_row(
        "SELECT 0, uri, '', actor, content, summary, coalesce(url, uri), created_at, in_reply_to, attachments FROM remote_posts WHERE uri = ?1",
        params![uri],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?)),
    )?;
    Ok(post_entity(app, row))
}

fn remote_parent(app: &App, id: &str) -> Option<String> {
    app.post(id).ok().flatten().and_then(|p| p.in_reply_to).filter(|uri| app.local_post_id(uri).is_none())
}

/// The post on another server that a local post replies to: `{uri, post}`, or null when
/// there is none. The post itself is only given to a signed-in account, and is fetched if
/// it is not already stored; everyone else gets just its address.
pub async fn parent(State(app): State<Arc<App>>, headers: HeaderMap, axum::extract::Path(id): axum::extract::Path<String>) -> Response {
    let Some(uri) = remote_parent(&app, &id) else {
        return axum::Json(Value::Null).into_response();
    };
    let mut post = Value::Null;
    if let Ok(me) = api::authenticate(&app, &headers) {
        let mut stored = stored_post(&app, &uri).ok();
        if stored.is_none() {
            if let Ok(doc) = app.signed_get(&uri).await {
                if let Ok((kind, found)) = looked_up(&app, &uri, &doc) {
                    if kind == "post" {
                        if let Some(author) = strings(&doc["attributedTo"]).first() {
                            let _ = app.remote_actor(author, false).await;
                        }
                        stored = stored_post(&app, &found).ok();
                    }
                }
            }
        }
        if let Some(found) = stored {
            post = with_reactions(&app, me.id, found);
        }
    }
    axum::Json(json!({ "uri": uri, "post": post })).into_response()
}

/// Opens a post or an account by its address, as other sites link to it with `?uri=`.
/// Answers `{kind: "post", post}`, `{kind: "account", account, following}` or, for something
/// on this server, `{kind: "local", path}`.
pub async fn lookup(State(app): State<Arc<App>>, headers: HeaderMap, Query(q): Query<HashMap<String, String>>) -> Response {
    let me = signed_in!(app, headers);
    let asked = q.get("uri").map(|u| u.trim()).unwrap_or("");
    if let Some(id) = app.local_post_id(asked) {
        let owner = app.post(&id).ok().flatten().map(|p| p.username);
        return match owner {
            Some(name) => axum::Json(json!({ "kind": "local", "path": format!("/@{name}/{id}") })).into_response(),
            None => refused(anyhow::anyhow!("that post is gone")),
        };
    }
    if let Some(name) = app.local_username(asked) {
        return axum::Json(json!({ "kind": "local", "path": format!("/@{name}") })).into_response();
    }
    let found = async {
        let doc = app.signed_get(asked).await.context("could not open that address as a post or an account")?;
        let (kind, id) = looked_up(&app, asked, &doc)?;
        if kind == "account" {
            let remote = app.remote_actor(&id, false).await?;
            let state: Option<String> =
                app.db.lock().unwrap().query_row("SELECT state FROM following WHERE actor_id = ?1 AND uri = ?2", params![me.id, remote.uri], |r| r.get(0)).optional()?;
            return Ok(json!({ "kind": "account", "account": person(&app, &remote.uri), "following": state }));
        }
        // Learn who wrote it, so the post shows a name and a picture. Not fatal if that fails.
        if let Some(author) = strings(&doc["attributedTo"]).first() {
            let _ = app.remote_actor(author, false).await;
        }
        Ok(json!({ "kind": "post", "post": with_reactions(&app, me.id, stored_post(&app, &id)?) }))
    };
    match found.await {
        Ok(v) => axum::Json(v).into_response(),
        Err(e) => refused(e),
    }
}

/// Followers of an account whose server has not answered or sent anything for 30 days:
/// `(follower, server, when it stopped answering)`.
fn dead(app: &App, actor_id: i64) -> Result<Vec<(String, String, i64)>> {
    let db = app.db.lock().unwrap();
    let mut q = db.prepare("SELECT host, failing_since FROM servers WHERE failing_since <= ?1")?;
    let gone: HashMap<String, i64> = q.query_map(params![unix() - crate::DEAD_AFTER], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
    if gone.is_empty() {
        return Ok(Vec::new());
    }
    let mut q = db.prepare("SELECT uri, inbox FROM followers WHERE actor_id = ?1 ORDER BY uri")?;
    let all: Vec<(String, String)> = q.query_map(params![actor_id], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
    Ok(all
        .into_iter()
        .filter_map(|(uri, inbox)| {
            let host = crate::host_of(&inbox)?;
            let since = *gone.get(&host)?;
            Some((uri, host, since))
        })
        .collect())
}

/// The signed-in account's followers on servers that have been silent for 30 days.
pub async fn dead_followers(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    let me = signed_in!(app, headers);
    match dead(&app, me.id) {
        Ok(list) => {
            let items: Vec<Value> = list.into_iter().map(|(uri, host, since)| json!({ "account": person(&app, &uri), "server": host, "since": crate::iso(since) })).collect();
            axum::Json(items).into_response()
        }
        Err(e) => failure(e),
    }
}

/// Removes them. Only followers that are on that list right now are removed.
pub async fn remove_dead_followers(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    let me = signed_in!(app, headers);
    let removed = dead(&app, me.id).and_then(|list| {
        let db = app.db.lock().unwrap();
        for (uri, _, _) in &list {
            db.execute("DELETE FROM followers WHERE actor_id = ?1 AND uri = ?2", params![me.id, uri])?;
        }
        Ok(list.len())
    });
    match removed {
        Ok(n) => axum::Json(json!({ "removed": n })).into_response(),
        Err(e) => failure(e),
    }
}

/// The home feed: posts and boosts from followed accounts, newest first.
pub async fn feed(State(app): State<Arc<App>>, headers: HeaderMap, Query(q): Query<HashMap<String, String>>) -> Response {
    let me = signed_in!(app, headers);
    let before = q.get("max_id").and_then(|v| v.parse().ok()).unwrap_or(0);
    let limit = q.get("limit").and_then(|v| v.parse().ok()).unwrap_or(20).clamp(1, 40);
    match feed_rows(&app, me.id, "home", before, limit + 1, None) {
        Ok(mut rows) => {
            let more = rows.len() as i64 > limit;
            rows.truncate(limit as usize);
            let next = rows.last().map(|r| r.0.to_string()).filter(|_| more);
            let items: Vec<Value> = rows.into_iter().map(|r| with_reactions(&app, me.id, post_entity(&app, r))).collect();
            axum::Json(json!({ "items": items, "next": next })).into_response()
        }
        Err(e) => failure(e),
    }
}

pub async fn following(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    let me = signed_in!(app, headers);
    let rows: Result<Vec<(String, String)>> = (|| {
        let db = app.db.lock().unwrap();
        let mut q = db.prepare("SELECT uri, state FROM following WHERE actor_id = ?1 ORDER BY created_at DESC, uri")?;
        let rows = q.query_map(params![me.id], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    })();
    match rows {
        Ok(rows) => {
            let list: Vec<Value> = rows
                .into_iter()
                .map(|(uri, state)| {
                    let mut p = person(&app, &uri);
                    p["state"] = json!(state);
                    p
                })
                .collect();
            axum::Json(list).into_response()
        }
        Err(e) => failure(e),
    }
}

fn body_text(body: &[u8], key: &str) -> String {
    serde_json::from_slice::<Value>(body).ok().and_then(|v| v[key].as_str().map(str::to_string)).unwrap_or_default()
}

pub async fn follow_account(State(app): State<Arc<App>>, headers: HeaderMap, body: axum::body::Bytes) -> Response {
    let me = signed_in!(app, headers);
    match follow(&app, &me, &body_text(&body, "account")).await {
        Ok(person) => axum::Json(person).into_response(),
        Err(e) => refused(e),
    }
}

pub async fn unfollow_account(State(app): State<Arc<App>>, headers: HeaderMap, body: axum::body::Bytes) -> Response {
    let me = signed_in!(app, headers);
    match unfollow(&app, &me, &body_text(&body, "uri")).await {
        Ok(()) => axum::Json(json!({})).into_response(),
        Err(e) => refused(e),
    }
}

/// Conversations, newest first: who with, when the last message was, and how many.
pub async fn conversations(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    let me = signed_in!(app, headers);
    let rows: Result<Vec<(String, String, i64)>> = (|| {
        let db = app.db.lock().unwrap();
        let mut q = db.prepare(
            "SELECT who, max(at), count(*) FROM (
               SELECT p.actor AS who, p.created_at AS at FROM feed f JOIN remote_posts p ON p.uri = f.post_uri
                 WHERE f.actor_id = ?1 AND f.kind = 'direct'
               UNION ALL SELECT recipient, created_at FROM messages WHERE actor_id = ?1)
             GROUP BY who ORDER BY max(at) DESC",
        )?;
        let rows = q.query_map(params![me.id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    })();
    match rows {
        Ok(rows) => axum::Json(rows.into_iter().map(|(who, at, count)| json!({ "with": person(&app, &who), "last_at": at, "count": count })).collect::<Vec<_>>())
            .into_response(),
        Err(e) => failure(e),
    }
}

/// One conversation, oldest first.
pub async fn conversation(State(app): State<Arc<App>>, headers: HeaderMap, Query(q): Query<HashMap<String, String>>) -> Response {
    let me = signed_in!(app, headers);
    let Some(with) = q.get("with") else { return api::error(StatusCode::UNPROCESSABLE_ENTITY, "Say who the conversation is with") };
    let built: Result<Vec<Value>> = (|| {
        let mut items: Vec<Value> = feed_rows(&app, me.id, "direct", 0, 500, Some(with))?
            .into_iter()
            .map(|row| {
                let mut entity = post_entity(&app, row);
                entity["mine"] = json!(false);
                entity
            })
            .collect();
        let db = app.db.lock().unwrap();
        let mut sent = db.prepare("SELECT id, content, created_at FROM messages WHERE actor_id = ?1 AND recipient = ?2 ORDER BY created_at DESC LIMIT 500")?;
        let mine = sent.query_map(params![me.id, with], |r| {
            Ok(json!({ "id": r.get::<_, String>(0)?, "mine": true, "content": r.get::<_, String>(1)?, "created_at": r.get::<_, String>(2)?, "attachments": [] }))
        })?;
        for message in mine {
            items.push(message?);
        }
        items.sort_by(|a, b| a["created_at"].as_str().cmp(&b["created_at"].as_str()));
        Ok(items)
    })();
    match built {
        Ok(items) => axum::Json(json!({ "with": person(&app, with), "items": items })).into_response(),
        Err(e) => failure(e),
    }
}

pub async fn send_message(State(app): State<Arc<App>>, headers: HeaderMap, body: axum::body::Bytes) -> Response {
    let me = signed_in!(app, headers);
    match send_direct(&app, &me, &body_text(&body, "to"), &body_text(&body, "text")).await {
        Ok(message) => axum::Json(message).into_response(),
        Err(e) => refused(e),
    }
}

/// Accounts whose handle or name starts like what was typed, for completing `@name` while
/// writing: local accounts, then accounts this server has met, followed ones first.
pub async fn handles(State(app): State<Arc<App>>, headers: HeaderMap, Query(q): Query<HashMap<String, String>>) -> Response {
    let me = signed_in!(app, headers);
    let typed: String = q.get("q").map(String::as_str).unwrap_or("").chars().filter(|c| c.is_alphanumeric() || "._-@ ".contains(*c)).take(60).collect();
    let (name_part, domain_part) = typed.split_once('@').map(|(n, d)| (n.to_string(), d.to_string())).unwrap_or((typed.clone(), String::new()));
    if name_part.is_empty() {
        return axum::Json(json!([])).into_response();
    }
    let found: Result<Vec<String>> = (|| {
        let db = app.db.lock().unwrap();
        let like = |s: &str| format!("{}%", s.replace('_', "\\_"));
        let mut uris: Vec<String> = Vec::new();
        if domain_part.is_empty() || app.domain.starts_with(&domain_part.to_lowercase()) {
            let mut q = db.prepare("SELECT username FROM actors WHERE username LIKE ?1 ESCAPE '\\' OR name LIKE ?1 ESCAPE '\\' ORDER BY username LIMIT 4")?;
            for name in q.query_map(params![like(&name_part)], |r| r.get::<_, String>(0))? {
                uris.push(app.actor_uri(&name?));
            }
        }
        let mut q = db.prepare(
            "SELECT uri FROM remote_actors
             WHERE username IS NOT NULL AND (username LIKE ?1 ESCAPE '\\' OR name LIKE ?1 ESCAPE '\\' OR name LIKE ?2 ESCAPE '\\')
               AND uri LIKE ?3 ESCAPE '\\'
             ORDER BY (uri IN (SELECT uri FROM following WHERE actor_id = ?4)) DESC,
                      (uri IN (SELECT uri FROM followers WHERE actor_id = ?4)) DESC, username
             LIMIT 8",
        )?;
        let within = format!("https://{}%", domain_part.replace('_', "\\_"));
        for uri in q.query_map(params![like(&name_part), format!("% {}", like(&name_part)), within, me.id], |r| r.get::<_, String>(0))? {
            uris.push(uri?);
        }
        Ok(uris)
    })();
    match found {
        Ok(uris) => axum::Json(uris.iter().take(8).map(|uri| person(&app, uri)).collect::<Vec<_>>()).into_response(),
        Err(e) => failure(e),
    }
}

/// A picture or video from another server, fetched by this one. Only addresses that a stored
/// post or profile named are fetched, so this is not a way to make the server fetch anything.
pub async fn proxy_media(State(app): State<Arc<App>>, Query(q): Query<HashMap<String, String>>) -> Response {
    let missing = || StatusCode::NOT_FOUND.into_response();
    let Some(url) = q.get("u") else { return missing() };
    let known = app.db.lock().unwrap().query_row("SELECT 1 FROM remote_media WHERE url = ?1", params![url], |_| Ok(())).optional().ok().flatten().is_some();
    let Ok(target) = safe_url(url) else { return missing() };
    if !known {
        return missing();
    }
    let Ok(mut res) = app.http.get(target).send().await else { return StatusCode::BAD_GATEWAY.into_response() };
    let mime = res.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("").split(';').next().unwrap_or("").trim().to_lowercase();
    let allowed = (mime.starts_with("image/") && mime != "image/svg+xml") || mime.starts_with("video/") || mime.starts_with("audio/");
    if !res.status().is_success() || !allowed {
        return StatusCode::BAD_GATEWAY.into_response();
    }
    let mut bytes = Vec::new();
    loop {
        match res.chunk().await {
            Ok(Some(chunk)) if bytes.len() + chunk.len() <= MAX_PROXIED => bytes.extend_from_slice(&chunk),
            Ok(Some(_)) => return StatusCode::PAYLOAD_TOO_LARGE.into_response(),
            Ok(None) => break,
            Err(_) => return StatusCode::BAD_GATEWAY.into_response(),
        }
    }
    (
        [
            (header::CONTENT_TYPE, mime),
            (header::CACHE_CONTROL, "private, max-age=604800".to_string()),
            (header::CONTENT_SECURITY_POLICY, "default-src 'none'; sandbox".to_string()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_string()),
        ],
        bytes,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::test_app;

    const STAR: &str = "https://far.example/users/star";

    fn know(app: &App, uri: &str, username: &str) {
        app.db
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO remote_actors (uri, public_pem, inbox, url, fetched_at, username, name) VALUES (?1, '', 'https://far.example/inbox', ?1, ?2, ?3, 'Star')",
                params![uri, unix(), username],
            )
            .unwrap();
    }

    fn note(id: &str, author: &str, to: Value, extra: Value) -> Value {
        let mut object = json!({
            "id": id, "type": "Note", "attributedTo": author, "published": "2026-12-27T10:00:00Z", "to": to, "cc": [format!("{author}/followers")],
            "content": "<p>Hello <script>alert(1)</script><a href=\"https://far.example/x\" onclick=\"y()\">link</a></p>",
            "attachment": [{ "type": "Document", "mediaType": "image/png", "url": "https://far.example/a.png", "name": "A cat" },
                           { "type": "Document", "mediaType": "image/png", "url": "http://10.0.0.1/b.png" }],
        });
        for (k, v) in extra.as_object().unwrap() {
            object[k] = v.clone();
        }
        json!({ "id": format!("{id}/activity"), "type": "Create", "actor": author, "object": object })
    }

    fn feed_of(app: &App, actor_id: i64, kind: &str) -> Vec<Value> {
        feed_rows(app, actor_id, kind, 0, 50, None).unwrap().into_iter().map(|r| post_entity(app, r)).collect()
    }

    #[test]
    fn followed_accounts_fill_the_feed_and_everything_else_stays_out() {
        let (app, alice) = test_app();
        know(&app, STAR, "star");
        app.db.lock().unwrap().execute("INSERT INTO following (actor_id, uri, state, follow_id, created_at) VALUES (?1, ?2, 'pending', 'f1', '')", params![alice.id, STAR]).unwrap();

        // The server's answer to our Follow.
        on_activity(&app, STAR, "Accept", &json!({ "type": "Accept", "actor": STAR, "object": "f1" })).unwrap();
        let state: String = app.db.lock().unwrap().query_row("SELECT state FROM following", [], |r| r.get(0)).unwrap();
        assert_eq!(state, "accepted");

        on_activity(&app, STAR, "Create", &note("https://far.example/p/1", STAR, json!([PUBLIC]), json!({}))).unwrap();
        let feed = feed_of(&app, alice.id, "home");
        assert_eq!(feed.len(), 1);
        assert_eq!(feed[0]["content"], r#"<p>Hello <a href="https://far.example/x" rel="nofollow noopener noreferrer" target="_blank">link</a></p>"#);
        assert_eq!(feed[0]["account"]["acct"], "star@far.example");
        // Pictures come through this server, and only from public addresses.
        assert_eq!(feed[0]["attachments"].as_array().unwrap().len(), 1);
        assert_eq!(feed[0]["attachments"][0]["url"], "/proxy/media?u=https%3A%2F%2Ffar.example%2Fa.png");
        assert_eq!(feed[0]["attachments"][0]["description"], "A cat");

        // Not shown: a stranger's post, a reply to someone else, a post claiming another author,
        // and a post kept on a different server than its author's.
        let stranger = "https://far.example/users/nobody";
        on_activity(&app, stranger, "Create", &note("https://far.example/p/2", stranger, json!([PUBLIC]), json!({}))).unwrap();
        on_activity(&app, STAR, "Create", &note("https://far.example/p/3", STAR, json!([PUBLIC]), json!({ "inReplyTo": "https://else.example/p/9" }))).unwrap();
        assert!(on_activity(&app, STAR, "Create", &note("https://far.example/p/4", stranger, json!([PUBLIC]), json!({}))).is_err());
        assert!(on_activity(&app, STAR, "Create", &note("https://evil.example/p/5", STAR, json!([PUBLIC]), json!({}))).is_err());
        // Shown: the author continuing their own thread.
        on_activity(&app, STAR, "Create", &note("https://far.example/p/6", STAR, json!([PUBLIC]), json!({ "inReplyTo": "https://far.example/p/1" }))).unwrap();
        assert_eq!(feed_of(&app, alice.id, "home").len(), 2);

        // An edit replaces the text; only the author can delete.
        let mut edit = note("https://far.example/p/1", STAR, json!([PUBLIC]), json!({ "content": "<p>Edited</p>" }));
        edit["type"] = json!("Update");
        on_activity(&app, STAR, "Update", &edit).unwrap();
        assert_eq!(feed_of(&app, alice.id, "home")[1]["content"], "<p>Edited</p>");
        on_activity(&app, stranger, "Delete", &json!({ "type": "Delete", "actor": stranger, "object": "https://far.example/p/1" })).unwrap();
        assert_eq!(feed_of(&app, alice.id, "home").len(), 2);
        on_activity(&app, STAR, "Delete", &json!({ "type": "Delete", "actor": STAR, "object": { "id": "https://far.example/p/1", "type": "Tombstone" } })).unwrap();
        assert_eq!(feed_of(&app, alice.id, "home").len(), 1);
    }

    #[tokio::test]
    async fn only_a_reply_to_another_server_has_a_remote_parent() {
        let (app, alice) = test_app();
        know(&app, STAR, "star");
        let theirs = "https://far.example/p/30";
        let first = app.publish(&alice, crate::NewPost { text: "hello".into(), ..Default::default() }).await.unwrap();
        let own = app.publish(&alice, crate::NewPost { text: "more".into(), in_reply_to_id: Some(first.0.id.clone()), ..Default::default() }).await.unwrap();
        let reply = crate::NewPost { text: "hi".into(), reply_to_remote: Some((theirs.into(), STAR.into(), "star@far.example".into(), STAR.into())), ..Default::default() };
        let reply = app.publish(&alice, reply).await.unwrap();
        assert_eq!(remote_parent(&app, &reply.0.id).as_deref(), Some(theirs));
        assert_eq!(remote_parent(&app, &first.0.id), None);
        assert_eq!(remote_parent(&app, &own.0.id), None, "a thread of your own posts has no remote parent");
    }

    #[test]
    fn a_looked_up_address_is_a_public_post_or_an_account_from_the_server_asked() {
        let (app, _alice) = test_app();
        know(&app, STAR, "star");
        let post = json!({ "id": "https://far.example/p/20", "type": "Note", "attributedTo": STAR, "to": [PUBLIC], "content": "<p>Hi <script>x()</script>there</p>" });
        assert_eq!(looked_up(&app, "https://far.example/@star/20", &post).unwrap(), ("post".to_string(), "https://far.example/p/20".to_string()));
        let shown = stored_post(&app, "https://far.example/p/20").unwrap();
        assert_eq!(shown["content"], "<p>Hi there</p>");
        assert_eq!(shown["account"]["acct"], "star@far.example");

        let mut private = post.clone();
        private["id"] = json!("https://far.example/p/21");
        private["to"] = json!(["https://far.example/users/star/followers"]);
        assert!(looked_up(&app, "https://far.example/p/21", &private).is_err(), "only public posts");
        assert!(stored_post(&app, "https://far.example/p/21").is_err());
        assert!(looked_up(&app, "https://other.example/x", &post).is_err(), "the answer must come from the server asked");
        let forged = json!({ "id": "https://far.example/p/22", "type": "Note", "attributedTo": "https://evil.example/users/m", "to": [PUBLIC], "content": "x" });
        assert!(looked_up(&app, "https://far.example/p/22", &forged).is_err(), "a post lives on its author's server");
        let who = json!({ "id": STAR, "type": "Person", "preferredUsername": "star" });
        assert_eq!(looked_up(&app, STAR, &who).unwrap().0, "account");
        assert!(looked_up(&app, "https://far.example/x", &json!({ "type": "Collection" })).is_err());
    }

    #[tokio::test]
    async fn likes_boosts_and_replies_reach_the_author_and_boosts_reach_followers() {
        let (app, alice) = test_app();
        know(&app, STAR, "star");
        app.db.lock().unwrap().execute("INSERT INTO followers (actor_id, uri, inbox, created_at) VALUES (?1, 'https://fan.example/users/f', 'https://fan.example/inbox', '')", params![alice.id]).unwrap();
        let post = "https://far.example/p/30";
        store_note(&app, &note(post, STAR, json!([PUBLIC]), json!({}))["object"], STAR).unwrap();
        let sent = |app: &App| -> Vec<(String, Value)> {
            let db = app.db.lock().unwrap();
            let mut q = db.prepare("SELECT inbox, body FROM deliveries ORDER BY id").unwrap();
            let rows: Vec<(String, String)> = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().collect::<rusqlite::Result<_>>().unwrap();
            rows.into_iter().map(|(i, b)| (i, serde_json::from_str(&b).unwrap())).collect()
        };

        react(&app, &alice, post, "like", true).await.unwrap();
        react(&app, &alice, post, "like", true).await.unwrap();
        let out = sent(&app);
        assert_eq!(out.len(), 1, "a like goes once, to the author only");
        assert_eq!((out[0].0.as_str(), out[0].1["type"].as_str(), out[0].1["object"].as_str()), ("https://far.example/inbox", Some("Like"), Some(post)));
        assert_eq!(with_reactions(&app, alice.id, stored_post(&app, post).unwrap())["liked"], true);

        react(&app, &alice, post, "like", false).await.unwrap();
        let out = sent(&app);
        assert_eq!(out[1].1["type"], "Undo");
        assert_eq!(out[1].1["object"]["id"], out[0].1["id"]);
        assert_eq!(with_reactions(&app, alice.id, stored_post(&app, post).unwrap())["liked"], false);

        react(&app, &alice, post, "boost", true).await.unwrap();
        let out = sent(&app);
        let boosts: Vec<&str> = out[2..].iter().filter(|(_, b)| b["type"] == "Announce").map(|(i, _)| i.as_str()).collect();
        assert_eq!(boosts, ["https://fan.example/inbox", "https://far.example/inbox"]);
        assert_eq!(out[2].1["to"], json!([PUBLIC]));

        let path = reply(&app, &alice, post, "Well said", vec![]).await.unwrap();
        let written = app.post(path.rsplit('/').next().unwrap()).unwrap().unwrap();
        assert_eq!(written.in_reply_to.as_deref(), Some(post));
        assert!(written.content.contains("star") && written.content.contains("Well said"), "{}", written.content);
        let create = sent(&app).into_iter().filter(|(_, b)| b["type"] == "Create").collect::<Vec<_>>();
        assert!(create.iter().any(|(i, _)| i == "https://far.example/inbox"), "the reply reaches the author");
        assert_eq!(create[0].1["object"]["inReplyTo"], post);
        assert_eq!(create[0].1["object"]["tag"][0]["href"], STAR);
        assert!(react(&app, &alice, "https://far.example/p/unknown", "like", true).await.is_err());

        // A reply can be just a picture.
        assert!(reply(&app, &alice, post, " ", vec![]).await.is_err());
        app.db.lock().unwrap().execute("INSERT INTO media (id, actor_id, file, mime, description, created_at) VALUES ('m1', ?1, 'm1.png', 'image/png', 'A chart', '')", params![alice.id]).unwrap();
        let path = reply(&app, &alice, post, "", vec!["m1".into()]).await.unwrap();
        let id = path.rsplit('/').next().unwrap().to_string();
        let with_picture = sent(&app).into_iter().find(|(_, b)| b["type"] == "Create" && b["object"]["id"].as_str().is_some_and(|u| u.ends_with(&id))).unwrap().1;
        assert_eq!(with_picture["object"]["attachment"][0]["name"], "A chart");
        assert_eq!(with_picture["object"]["inReplyTo"], post);
        assert!(reply(&app, &alice, post, "again", vec!["m1".into()]).await.is_err(), "an upload goes on one post");
    }

    #[tokio::test]
    async fn silent_servers_are_paused_after_a_week_and_their_followers_offered_after_a_month() {
        let (app, alice) = test_app();
        let follower = |app: &App, host: &str| {
            app.db.lock().unwrap().execute(
                "INSERT INTO followers (actor_id, uri, inbox, created_at) VALUES (?1, ?2, ?3, '')",
                params![alice.id, format!("https://{host}/users/f"), format!("https://{host}/inbox")],
            ).unwrap();
        };
        let failing_for = |app: &App, host: &str, days: i64| {
            app.server_failed(&format!("https://{host}/inbox"));
            app.db.lock().unwrap().execute("UPDATE servers SET failing_since = ?2 WHERE host = ?1", params![host, unix() - days * 86_400]).unwrap();
        };
        for host in ["well.example", "hiccup.example", "quiet.example", "gone.example"] {
            follower(&app, host);
        }
        failing_for(&app, "hiccup.example", 2);
        failing_for(&app, "quiet.example", 8);
        failing_for(&app, "gone.example", 31);
        // A later failure does not restart the clock.
        app.server_failed("https://gone.example/inbox");

        let mut sent_to = app.follower_inboxes(alice.id).unwrap();
        sent_to.sort();
        assert_eq!(sent_to, ["https://hiccup.example/inbox", "https://well.example/inbox"]);
        let offered = dead(&app, alice.id).unwrap();
        assert_eq!(offered.iter().map(|d| d.1.as_str()).collect::<Vec<_>>(), ["gone.example"]);

        // Hearing from a server, or a delivery it takes, brings it back.
        app.server_alive("https://quiet.example/users/f", true);
        app.server_alive("https://gone.example/inbox", false);
        assert_eq!(app.follower_inboxes(alice.id).unwrap().len(), 4);
        assert!(dead(&app, alice.id).unwrap().is_empty());

        // In all, a delivery is tried for a little over four days.
        let total: i64 = (0..crate::MAX_ATTEMPTS - 1).map(crate::retry_delay).sum();
        assert!((4 * 86_400..5 * 86_400).contains(&total), "{total}");
        assert_eq!(crate::retry_delay(0), 60);
    }

    #[tokio::test]
    async fn direct_messages_go_only_to_the_person_and_arrive_only_for_the_person() {
        let (app, alice) = test_app();
        know(&app, STAR, "star");
        let alice_uri = app.actor_uri("alice");

        // One arrives: addressed to alice alone, from someone she does not follow.
        let mut incoming = note("https://far.example/p/7", STAR, json!([alice_uri]), json!({ "content": "<p>psst</p>" }));
        incoming["object"]["cc"] = json!([]);
        on_activity(&app, STAR, "Create", &incoming).unwrap();
        assert_eq!(feed_of(&app, alice.id, "direct").len(), 1);
        assert!(feed_of(&app, alice.id, "home").is_empty());

        // One goes out, threaded under theirs.
        let sent = send_direct(&app, &alice, STAR, "hello back").await.unwrap();
        assert!(sent["content"].as_str().unwrap().contains("hello back"));
        let (inbox, body): (String, String) = app.db.lock().unwrap().query_row("SELECT inbox, body FROM deliveries", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        let activity: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(inbox, "https://far.example/inbox");
        assert_eq!(activity["object"]["to"], json!([STAR]));
        assert_eq!(activity["object"]["cc"], json!([]));
        assert_eq!(activity["object"]["inReplyTo"], "https://far.example/p/7");
        assert_eq!(activity["object"]["tag"][0]["name"], "@star@far.example");
        assert!(!body.contains(PUBLIC) && !body.contains("/followers"));
        // It is not a post: nothing public shows or counts it.
        assert!(app.posts_where("1 = 1", []).unwrap().is_empty());
        let id = sent["id"].as_str().unwrap();
        assert!(app.post(id).unwrap().is_none());

        assert!(send_direct(&app, &alice, STAR, " ").await.is_err());
        assert!(send_direct(&app, &alice, "alice@mini.test", "hi").await.is_err());
    }
}
