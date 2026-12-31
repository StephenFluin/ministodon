//! What happened to an account: replies, mentions, likes, boosts and new followers, for the
//! web app's notifications page. Direct messages have their own page and are not listed.

use crate::reading::{self, is_public, person, strings, with_reactions};
use crate::{api, failure, now, App, LocalActor, Post};
use anyhow::Result;
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use rusqlite::params;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;

const PAGE: i64 = 40;

/// Records an event once. `post_id` is the account's own post it is about, `uri` the reply or
/// mention itself; either may be empty.
pub fn add(app: &App, actor_id: i64, kind: &str, who: &str, post_id: &str, uri: &str, at: &str) -> Result<()> {
    app.db.lock().unwrap().execute(
        "INSERT OR IGNORE INTO notices (actor_id, kind, who, post_id, uri, at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![actor_id, kind, who, post_id, uri, at],
    )?;
    Ok(())
}

/// Forgets a like or boost that was taken back, or a follow (with an empty `post_id`).
pub fn undo(app: &App, actor_id: i64, kind: &str, who: &str, post_id: &str) -> Result<()> {
    app.db.lock().unwrap().execute("DELETE FROM notices WHERE actor_id = ?1 AND kind = ?2 AND who = ?3 AND post_id = ?4", params![actor_id, kind, who, post_id])?;
    Ok(())
}

/// Another server's account liked or boosted a post here.
pub fn reaction(app: &App, post_id: &str, kind: &str, who: &str) -> Result<()> {
    match app.post(post_id)? {
        Some(post) => add(app, post.actor_id, kind, who, post_id, "", &now()),
        None => Ok(()),
    }
}

/// A post arrived from another server: tells the author of the post it answers, and everyone
/// here it mentions.
pub fn arrived(app: &App, who: &str, activity: &Value, at: &str) -> Result<()> {
    let object = &activity["object"];
    let Some(uri) = object["id"].as_str() else { return Ok(()) };
    let recipients: Vec<String> = [&activity["to"], &activity["cc"], &object["to"], &object["cc"]].into_iter().flat_map(strings).collect();
    if !is_public(&recipients) && !recipients.iter().any(|r| r.ends_with("/followers")) {
        return Ok(()); // A direct message.
    }
    let answered = object["inReplyTo"].as_str().and_then(|uri| app.local_post_id(uri)).map(|id| app.post(&id)).transpose()?.flatten();
    let mut told = Vec::new();
    if let Some(post) = &answered {
        told.push((post.actor_id, "reply", post.id.clone()));
    }
    for tag in object["tag"].as_array().into_iter().flatten().filter(|t| t["type"] == "Mention") {
        let named = tag["href"].as_str().and_then(|uri| app.local_username(uri)).map(|name| app.local_actor(&name)).transpose()?.flatten();
        if let Some(named) = named.filter(|n| !told.iter().any(|t| t.0 == n.id)) {
            told.push((named.id, "mention", String::new()));
        }
    }
    if told.is_empty() {
        return Ok(());
    }
    // Kept so the page can show it, even when nobody here follows its author.
    reading::store_note(app, object, who)?;
    for (actor_id, kind, post_id) in told {
        add(app, actor_id, kind, who, &post_id, uri, at)?;
    }
    Ok(())
}

/// One of our own accounts wrote a post: tells the other accounts here it answers or mentions.
pub fn written(app: &App, author: &LocalActor, post: &Post) -> Result<()> {
    let (who, uri) = (app.actor_uri(&author.username), app.post_uri(&post.username, &post.id));
    let mut told = vec![author.id];
    if let Some(answered) = post.in_reply_to.as_deref().and_then(|uri| app.local_post_id(uri)).map(|id| app.post(&id)).transpose()?.flatten() {
        if answered.actor_id != author.id {
            told.push(answered.actor_id);
            add(app, answered.actor_id, "reply", &who, &answered.id, &uri, &post.created_at)?;
        }
    }
    for mention in &post.mentions {
        let Some(named) = app.local_username(mention).map(|name| app.local_actor(&name)).transpose()?.flatten() else { continue };
        if !told.contains(&named.id) {
            told.push(named.id);
            add(app, named.id, "mention", &who, "", &uri, &post.created_at)?;
        }
    }
    Ok(())
}

/// Fills in what can still be known from before notifications were recorded: recent followers,
/// and replies and mentions that are still stored. All of it counts as seen.
pub fn backfill(app: &App) -> Result<()> {
    let (follows, posts) = {
        let db = app.db.lock().unwrap();
        let recent = crate::iso(crate::unix() - 30 * 86_400);
        let mut q = db.prepare("SELECT created_at, actor_id, uri FROM followers WHERE created_at > ?1")?;
        let follows = q.query_map(params![recent], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<Vec<(String, i64, String)>>>()?;
        let mut q = db.prepare("SELECT received_at, actor, body FROM received WHERE type = 'Create' ORDER BY id")?;
        let posts = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<Vec<(String, String, String)>>>()?;
        (follows, posts)
    };
    let mut follows = follows;
    follows.sort();
    let mut follows = follows.into_iter().peekable();
    for (at, who, body) in posts {
        while let Some((at, actor_id, uri)) = follows.next_if(|f| f.0 <= at) {
            add(app, actor_id, "follow", &uri, "", "", &at)?;
        }
        if let Ok(activity) = serde_json::from_str::<Value>(&body) {
            if let Err(e) = arrived(app, &who, &activity, &at) {
                eprintln!("skipped a post from {who}: {e:#}");
            }
        }
    }
    for (at, actor_id, uri) in follows {
        add(app, actor_id, "follow", &uri, "", "", &at)?;
    }
    app.db.lock().unwrap().execute("UPDATE actors SET notices_seen = (SELECT coalesce(max(id), 0) FROM notices)", [])?;
    Ok(())
}

type Row = (i64, String, String, String, String, String);

/// `{items, next, seen, latest}`, newest first; `latest` is the id to mark as seen. An item is `{id, kind, at, who}`, with `yours` (the
/// post it is about) and, for replies and mentions, `post` or, from an account here, `status`.
fn page(app: &App, me: &LocalActor, before: i64) -> Result<Value> {
    let (rows, seen): (Vec<Row>, i64) = {
        let db = app.db.lock().unwrap();
        let mut q = db.prepare("SELECT id, kind, who, post_id, uri, at FROM notices WHERE actor_id = ?1 AND (?2 = 0 OR id < ?2) ORDER BY id DESC LIMIT ?3")?;
        let rows = q.query_map(params![me.id, before, PAGE], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))?.collect::<rusqlite::Result<_>>()?;
        (rows, db.query_row("SELECT notices_seen FROM actors WHERE id = ?1", params![me.id], |r| r.get(0))?)
    };
    let next = if rows.len() as i64 == PAGE { rows.last().map(|r| r.0.to_string()) } else { None };
    let latest = rows.first().map_or(0, |r| r.0);
    let status = |id: &str| -> Result<Option<Value>> { app.post(id)?.map(|p| api::status_entity(app, &p)).transpose() };
    let mut items = Vec::new();
    for (id, kind, who, post_id, uri, at) in rows {
        let mut item = json!({ "id": id, "kind": kind, "at": at, "who": person(app, &who), "yours": status(&post_id)? });
        if let Some(local) = app.local_post_id(&uri) {
            item["status"] = json!(status(&local)?);
        } else if !uri.is_empty() {
            // Gone when its author deleted it.
            let Ok(post) = reading::stored_post(app, &uri) else { continue };
            item["post"] = with_reactions(app, me.id, post);
        }
        items.push(item);
    }
    Ok(json!({ "items": items, "next": next, "seen": seen, "latest": latest }))
}

pub async fn list(State(app): State<Arc<App>>, headers: HeaderMap, Query(q): Query<HashMap<String, String>>) -> Response {
    let me = match api::authenticate(&app, &headers) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let before = q.get("max_id").and_then(|v| v.parse().ok()).unwrap_or(0);
    page(&app, &me, before).map(|v| axum::Json(v).into_response()).unwrap_or_else(failure)
}

fn unread_count(app: &App, me: &LocalActor) -> Result<i64> {
    let sql = "SELECT count(*) FROM notices WHERE actor_id = ?1 AND id > (SELECT notices_seen FROM actors WHERE id = ?1)";
    Ok(app.db.lock().unwrap().query_row(sql, params![me.id], |r| r.get(0))?)
}

pub async fn unread(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    let me = match api::authenticate(&app, &headers) {
        Ok(a) => a,
        Err(r) => return r,
    };
    unread_count(&app, &me).map(|n| axum::Json(json!({ "count": n })).into_response()).unwrap_or_else(failure)
}

/// Marks everything up to `id` as seen; never backwards, and never past what exists.
fn mark_seen(app: &App, me: &LocalActor, id: i64) -> Result<()> {
    app.db.lock().unwrap().execute(
        "UPDATE actors SET notices_seen = max(notices_seen, min(?2, (SELECT coalesce(max(id), 0) FROM notices WHERE actor_id = ?1))) WHERE id = ?1",
        params![me.id, id],
    )?;
    Ok(())
}

pub async fn seen(State(app): State<Arc<App>>, headers: HeaderMap, body: axum::body::Bytes) -> Response {
    let me = match api::authenticate(&app, &headers) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let id = serde_json::from_slice::<Value>(&body).ok().and_then(|v| v["id"].as_i64()).unwrap_or(0);
    mark_seen(&app, &me, id).map(|_| axum::Json(json!({})).into_response()).unwrap_or_else(failure)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::test_app;
    use crate::{handle_activity, NewPost, RemoteActor, PUBLIC};

    const STAR: &str = "https://far.example/users/star";

    fn kinds(app: &App, me: &LocalActor) -> Vec<String> {
        page(app, me, 0).unwrap()["items"].as_array().unwrap().iter().map(|i| i["kind"].as_str().unwrap().to_string()).collect()
    }

    fn note(id: &str, to: Value, parent: Option<&str>, mentions: &[String]) -> Value {
        let tags: Vec<Value> = mentions.iter().map(|m| json!({ "type": "Mention", "href": m })).collect();
        json!({ "id": format!("{id}/activity"), "type": "Create", "actor": STAR, "to": to, "object": {
            "id": id, "type": "Note", "attributedTo": STAR, "to": to, "content": "<p>Hi</p>", "inReplyTo": parent, "tag": tags } })
    }

    #[tokio::test]
    async fn a_stranger_is_noticed_once_and_can_take_it_back() {
        let (app, alice) = test_app();
        let star = RemoteActor { uri: STAR.into(), public_pem: String::new(), inbox: "https://far.example/inbox".into(), url: STAR.into() };
        let hear = |kind: &str, activity: Value| handle_activity(&app, &star, kind, &activity).unwrap();
        let me = app.actor_uri("alice");
        let (post, _) = app.publish(&alice, NewPost { text: "Hello".into(), ..Default::default() }).await.unwrap();
        let mine = app.post_uri("alice", &post.id);

        for _ in 0..2 {
            hear("Follow", json!({ "type": "Follow", "actor": STAR, "object": me }));
            hear("Like", json!({ "type": "Like", "actor": STAR, "object": mine }));
            hear("Announce", json!({ "type": "Announce", "actor": STAR, "object": mine }));
            // A reply also mentions her, and is one notice. Then a mention out of the blue.
            hear("Create", note("https://far.example/p/1", json!([PUBLIC]), Some(&mine), &[me.clone()]));
            hear("Create", note("https://far.example/p/2", json!([PUBLIC]), None, &[me.clone()]));
            // Not here: a direct message, and a post about someone else.
            hear("Create", note("https://far.example/p/3", json!([me]), None, &[me.clone()]));
            hear("Create", note("https://far.example/p/4", json!([PUBLIC]), None, &["https://far.example/users/mo".into()]));
        }
        assert_eq!(kinds(&app, &alice), ["mention", "reply", "boost", "like", "follow"]);
        let items = page(&app, &alice, 0).unwrap()["items"].clone();
        assert_eq!(items[0]["post"]["content"], "<p>Hi</p>");
        assert_eq!(items[1]["yours"]["id"], json!(post.id));

        assert_eq!(unread_count(&app, &alice).unwrap(), 5);
        mark_seen(&app, &alice, 1_000_000).unwrap();
        assert_eq!(unread_count(&app, &alice).unwrap(), 0);

        hear("Undo", json!({ "type": "Undo", "actor": STAR, "object": { "type": "Like", "object": mine } }));
        hear("Undo", json!({ "type": "Undo", "actor": STAR, "object": { "type": "Follow", "object": me } }));
        hear("Delete", json!({ "type": "Delete", "actor": STAR, "object": "https://far.example/p/2" }));
        assert_eq!(kinds(&app, &alice), ["reply", "boost"]);
        hear("Like", json!({ "type": "Like", "actor": STAR, "object": mine }));
        assert_eq!(unread_count(&app, &alice).unwrap(), 1, "something new is unread even after others were marked seen");
        hear("Delete", json!({ "type": "Delete", "actor": STAR, "object": STAR }));
        assert!(kinds(&app, &alice).is_empty());
    }

    #[tokio::test]
    async fn only_posts_and_boosts_are_kept_whole() {
        let (app, _alice) = test_app();
        let star = RemoteActor { uri: STAR.into(), public_pem: String::new(), inbox: "https://far.example/inbox".into(), url: STAR.into() };
        for kind in ["View", "Download", "Update", "Announce", "Create"] {
            let activity = json!({ "id": format!("https://far.example/{kind}"), "type": kind, "actor": STAR, "object": "https://far.example/v/1" });
            handle_activity(&app, &star, kind, &activity).unwrap();
        }
        let kept = || -> Vec<String> {
            let db = app.db.lock().unwrap();
            let mut q = db.prepare("SELECT type FROM received ORDER BY type").unwrap();
            let rows = q.query_map([], |r| r.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap();
            rows
        };
        assert_eq!(kept(), ["Announce", "Create"]);
        // Copies saved by earlier versions are cleared too.
        app.db.lock().unwrap().execute("INSERT INTO received (activity_id, actor, type, body, received_at) VALUES ('x', '', 'View', '{}', ?1)", params![now()]).unwrap();
        reading::prune(&app).unwrap();
        assert_eq!(kept(), ["Announce", "Create"]);
    }

    #[tokio::test]
    async fn accounts_here_notice_each_other_and_the_past_is_filled_in_as_seen() {
        let (app, alice) = test_app();
        app.db.lock().unwrap().execute("INSERT INTO actors (username, name, private_pem, public_pem, created_at) SELECT 'bob', 'Bob', private_pem, public_pem, created_at FROM actors", []).unwrap();
        let bob = app.local_actor("bob").unwrap().unwrap();
        let (post, _) = app.publish(&alice, NewPost { text: "Hello @bob@mini.test and @alice@mini.test".into(), ..Default::default() }).await.unwrap();
        app.publish(&bob, NewPost { text: "Hi @alice@mini.test".into(), in_reply_to_id: Some(post.id.clone()), ..Default::default() }).await.unwrap();
        assert_eq!(kinds(&app, &bob), ["mention"]);
        assert_eq!(kinds(&app, &alice), ["reply"]);

        let db = |sql: &str| app.db.lock().unwrap().execute(sql, []).unwrap();
        db("DELETE FROM notices");
        let said = note("https://far.example/p/1", json!([PUBLIC]), Some(&app.post_uri("alice", &post.id)), &[]);
        app.db.lock().unwrap().execute("INSERT INTO received (activity_id, actor, type, body, received_at) VALUES ('x', ?1, 'Create', ?2, ?3)", params![STAR, said.to_string(), now()]).unwrap();
        db("INSERT INTO followers (actor_id, uri, inbox, created_at) VALUES (1, 'https://far.example/users/old', '', '2023-01-01T00:00:00Z')");
        app.db.lock().unwrap().execute("INSERT INTO followers (actor_id, uri, inbox, created_at) VALUES (1, 'https://far.example/users/new', '', ?1)", params![crate::iso(crate::unix() - 60)]).unwrap();
        backfill(&app).unwrap();
        assert_eq!(kinds(&app, &alice), ["reply", "follow"]);
        assert_eq!(unread_count(&app, &alice).unwrap(), 0);
    }
}
