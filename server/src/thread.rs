//! The conversation around a post, wherever its parts live: everything it answers, up to the
//! first post, and the answers below it.
//!
//! Only public posts are given out. A signed-in account causes missing posts to be fetched
//! from their servers; other visitors see what is already here, so that opening a page
//! cannot be used to make this server send requests.

use crate::reading::{looked_up, public_post, strings, with_reactions};
use crate::{api, failure, safe_url, App};
use anyhow::Result;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use rusqlite::params;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use tokio::task::JoinSet;
use tokio::time::{timeout_at, Instant};

const MOST_ABOVE: usize = 40;
const MOST_BELOW: usize = 100;
/// How many posts one page view may fetch below the post, and how long fetching may take.
const MOST_FETCHED: usize = 40;
const PATIENCE: Duration = Duration::from_secs(10);

/// One post of a thread: where it is, what it answers, and what the web app shows.
struct Entry {
    uri: String,
    parent: Option<String>,
    at: String,
    shown: Value,
}

/// A post that is already here: one of ours, or a public one from another server.
fn stored(app: &App, me: Option<i64>, uri: &str) -> Result<Option<Entry>> {
    if let Some(id) = app.local_post_id(uri) {
        let Some(post) = app.post(&id)? else { return Ok(None) };
        let status = api::status_entity(app, &post)?;
        return Ok(Some(Entry {
            uri: app.post_uri(&post.username, &post.id),
            parent: post.in_reply_to,
            at: post.created_at,
            shown: json!({ "kind": "local", "status": status }),
        }));
    }
    let Some(mut post) = public_post(app, uri)? else { return Ok(None) };
    if let Some(me) = me {
        post = with_reactions(app, me, post);
    }
    Ok(Some(Entry {
        uri: uri.to_string(),
        parent: post["in_reply_to"].as_str().map(str::to_string),
        at: post["created_at"].as_str().unwrap_or("").to_string(),
        shown: json!({ "kind": "remote", "post": post }),
    }))
}

/// Fetches a post from its server and stores it. Gives its address, which can differ from
/// the one asked for.
async fn fetch(app: &App, uri: &str) -> Result<String> {
    let doc = app.signed_get(uri).await?;
    let (kind, id) = looked_up(app, uri, &doc)?;
    if kind != "post" {
        anyhow::bail!("{uri} is not a post");
    }
    if let Some(author) = strings(&doc["attributedTo"]).first() {
        // For the author's name and picture; the post shows without them if this fails.
        let _ = app.remote_actor(author, false).await;
    }
    Ok(id)
}

/// What a post answers, oldest first. When the trail leads to a post that cannot be shown,
/// the first item is `{kind: "link", uri}`.
async fn above(app: &App, me: Option<i64>, first: Option<String>, until: Instant) -> Result<Vec<Value>> {
    let mut chain = Vec::new();
    let mut seen = HashSet::new();
    let mut next = first;
    while let Some(uri) = next.take() {
        if !seen.insert(uri.clone()) {
            break;
        }
        let mut found = if chain.len() < MOST_ABOVE { stored(app, me, &uri)? } else { None };
        if found.is_none() && chain.len() < MOST_ABOVE && me.is_some() && app.local_post_id(&uri).is_none() {
            if let Ok(Ok(id)) = timeout_at(until, fetch(app, &uri)).await {
                found = stored(app, me, &id)?;
            }
        }
        match found {
            Some(entry) => {
                next = entry.parent;
                chain.push(entry.shown);
            }
            // One of our own posts that was deleted leaves nothing to link to.
            None if app.local_post_id(&uri).is_some() || safe_url(&uri).is_err() => {}
            None => chain.push(json!({ "kind": "link", "uri": uri })),
        }
    }
    chain.reverse();
    Ok(chain)
}

/// The addresses of the answers to a post that this server knows of.
fn known_answers(app: &App, uri: &str) -> Result<Vec<String>> {
    let mut found: Vec<String> =
        app.posts_where("p.in_reply_to = ?1 ORDER BY p.id LIMIT 100", params![uri])?.iter().map(|p| app.post_uri(&p.username, &p.id)).collect();
    let db = app.db.lock().unwrap();
    let mut q = db.prepare("SELECT uri FROM remote_posts WHERE in_reply_to = ?1 AND public = 1 LIMIT 100")?;
    found.extend(q.query_map(params![uri], |r| r.get(0))?.collect::<rusqlite::Result<Vec<String>>>()?);
    if let Some(id) = app.local_post_id(uri) {
        let mut q = db.prepare("SELECT ref FROM interactions WHERE post_id = ?1 AND kind = 'reply' AND ref != '' LIMIT 100")?;
        found.extend(q.query_map(params![id], |r| r.get(0))?.collect::<rusqlite::Result<Vec<String>>>()?);
    }
    Ok(found)
}

/// The answers another server lists for one of its posts.
async fn listed_answers(app: &App, uri: &str) -> Result<Vec<String>> {
    let host = safe_url(uri)?.host_str().map(str::to_string);
    let doc = app.signed_get(uri).await?;
    let mut found = Vec::new();
    let mut page = doc["replies"].clone();
    for _ in 0..4 {
        if let Some(address) = page.as_str().map(str::to_string) {
            if safe_url(&address)?.host_str().map(str::to_string) != host {
                break;
            }
            let Ok(doc) = app.signed_get(&address).await else { break };
            page = doc;
        }
        found.extend(strings(&page["items"]));
        found.extend(strings(&page["orderedItems"]));
        page = if page["first"].is_null() { page["next"].clone() } else { page["first"].clone() };
        if page.is_null() || found.len() >= MOST_FETCHED {
            break;
        }
    }
    Ok(found)
}

/// The answers to a post, and the answers to those, each directly under what it answers.
async fn below(app: &Arc<App>, me: Option<i64>, top: &str, until: Instant) -> Result<Vec<Value>> {
    let mut seen = HashSet::from([top.to_string()]);
    let mut answers: HashMap<String, Vec<Entry>> = HashMap::new();
    let (mut count, mut fetched) = (0, 0);
    let mut level = vec![top.to_string()];
    while !level.is_empty() && count < MOST_BELOW {
        let mut wanted: Vec<String> = Vec::new();
        for uri in &level {
            wanted.extend(known_answers(app, uri)?);
        }
        if level[0] == top && me.is_some() && app.local_post_id(top).is_none() {
            if let Ok(Ok(listed)) = timeout_at(until, listed_answers(app, top)).await {
                wanted.extend(listed);
            }
        }
        let (mut entries, mut fetching) = (Vec::new(), JoinSet::new());
        for uri in wanted {
            if !seen.insert(uri.clone()) {
                continue;
            }
            match stored(app, me, &uri)? {
                Some(entry) => entries.push(entry),
                None if me.is_some() && fetched < MOST_FETCHED && app.local_post_id(&uri).is_none() => {
                    fetched += 1;
                    let app = app.clone();
                    fetching.spawn(async move { timeout_at(until, fetch(&app, &uri)).await });
                }
                None => {}
            }
        }
        while let Some(done) = fetching.join_next().await {
            if let Ok(Ok(Ok(id))) = done {
                entries.extend(stored(app, me, &id)?);
            }
        }
        let parents: HashSet<String> = level.drain(..).collect();
        for entry in entries {
            // A server can list anything as an answer; the post itself has to say so.
            let Some(parent) = entry.parent.clone().filter(|p| parents.contains(p)) else { continue };
            seen.insert(entry.uri.clone());
            let siblings = answers.entry(parent).or_default();
            if count < MOST_BELOW && !siblings.iter().any(|e| e.uri == entry.uri) {
                count += 1;
                level.push(entry.uri.clone());
                siblings.push(entry);
            }
        }
    }
    for siblings in answers.values_mut() {
        siblings.sort_by(|a, b| b.at.cmp(&a.at));
    }
    let mut out = Vec::new();
    let mut stack = answers.remove(top).unwrap_or_default();
    while let Some(entry) = stack.pop() {
        out.push(entry.shown);
        stack.extend(answers.remove(&entry.uri).unwrap_or_default());
    }
    Ok(out)
}

/// `{above, below}` around the post at `uri`. Each item is `{kind: "local", status}`,
/// `{kind: "remote", post}` or, above only, `{kind: "link", uri}`.
pub async fn thread(State(app): State<Arc<App>>, headers: HeaderMap, Query(q): Query<HashMap<String, String>>) -> Response {
    let me = api::authenticate(&app, &headers).ok().map(|a| a.id);
    let asked = q.get("uri").map(|u| u.trim()).unwrap_or("");
    let build = async {
        let Some(top) = stored(&app, me, asked)? else { return Ok(None) };
        let until = Instant::now() + PATIENCE;
        let (above, below) = tokio::join!(above(&app, me, top.parent.clone(), until), below(&app, me, &top.uri, until));
        anyhow::Ok(Some(json!({ "above": above?, "below": below? })))
    };
    match build.await {
        Ok(Some(v)) => axum::Json(v).into_response(),
        Ok(None) => api::error(StatusCode::NOT_FOUND, "Record not found"),
        Err(e) => failure(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reading::{on_activity, prune};
    use crate::tests::test_app;
    use crate::{NewPost, PUBLIC};

    const STAR: &str = "https://far.example/users/star";

    fn answer(id: &str, to: &str, parent: &str) -> Value {
        json!({ "type": "Create", "actor": STAR, "to": [to], "object": {
            "id": id, "type": "Note", "attributedTo": STAR, "published": "2026-12-27T10:00:00Z", "to": [to], "content": format!("<p>{id}</p>"), "inReplyTo": parent } })
    }

    fn names(items: &[Value]) -> Vec<String> {
        items.iter().map(|i| i["status"]["id"].as_str().or(i["post"]["uri"].as_str()).or(i["uri"].as_str()).unwrap().to_string()).collect()
    }

    #[tokio::test]
    async fn a_thread_crosses_servers_and_leaves_out_what_is_not_public() {
        let (app, alice) = test_app();
        let app = Arc::new(app);
        let soon = Instant::now() + Duration::from_secs(1);
        let (one, _) = app.publish(&alice, NewPost { text: "one".into(), ..Default::default() }).await.unwrap();
        let one_uri = app.post_uri("alice", &one.id);
        // Nobody here follows them: the answer is kept because it is to one of our posts.
        on_activity(&app, STAR, "Create", &answer("https://far.example/p/2", PUBLIC, &one_uri)).unwrap();
        on_activity(&app, STAR, "Create", &answer("https://far.example/p/secret", &app.actor_uri("alice"), &one_uri)).unwrap();
        let to_star = |post: &str| NewPost { text: "hi".into(), reply_to_remote: Some((post.into(), STAR.into(), "star@far.example".into(), STAR.into())), ..Default::default() };
        let (three, _) = app.publish(&alice, to_star("https://far.example/p/2")).await.unwrap();
        let three_uri = app.post_uri("alice", &three.id);
        on_activity(&app, STAR, "Create", &answer("https://far.example/p/4", PUBLIC, &three_uri)).unwrap();

        // Everyone gets the same: the message sent only to alice is in neither.
        for me in [None, Some(alice.id)] {
            assert_eq!(names(&above(&app, me, Some("https://far.example/p/4".into()), soon).await.unwrap()), [&one.id, "https://far.example/p/2", &three.id, "https://far.example/p/4"]);
        }
        assert_eq!(names(&below(&app, None, &one_uri, soon).await.unwrap()), ["https://far.example/p/2", &three.id, "https://far.example/p/4"]);

        // A trail that leads to a post we do not have ends in its address.
        let (lost, _) = app.publish(&alice, to_star("https://far.example/p/gone")).await.unwrap();
        let trail = above(&app, None, app.post(&lost.id).unwrap().unwrap().in_reply_to, soon).await.unwrap();
        assert_eq!(trail, [json!({ "kind": "link", "uri": "https://far.example/p/gone" })]);

        // Tidying up keeps both sides of our conversations, and drops the rest.
        on_activity(&app, STAR, "Create", &answer("https://far.example/p/5", PUBLIC, "https://far.example/p/4")).unwrap();
        for (post, reply) in [(&one.id, "https://far.example/p/2"), (&three.id, "https://far.example/p/4")] {
            app.db.lock().unwrap().execute("INSERT INTO interactions (post_id, actor, kind, ref) VALUES (?1, ?2, 'reply', ?3)", params![post, STAR, reply]).unwrap();
        }
        app.db.lock().unwrap().execute("UPDATE remote_posts SET fetched_at = 0", []).unwrap();
        prune(&app).unwrap();
        assert_eq!(names(&below(&app, None, &one_uri, soon).await.unwrap()), ["https://far.example/p/2", &three.id, "https://far.example/p/4"]);
        assert!(public_post(&app, "https://far.example/p/5").unwrap().is_none());
    }

    #[tokio::test]
    async fn answers_that_go_in_circles_end() {
        let (app, alice) = test_app();
        let app = Arc::new(app);
        let soon = Instant::now() + Duration::from_secs(1);
        let (one, _) = app.publish(&alice, NewPost { text: "one".into(), ..Default::default() }).await.unwrap();
        on_activity(&app, STAR, "Create", &answer("https://far.example/p/a", PUBLIC, &app.post_uri("alice", &one.id))).unwrap();
        on_activity(&app, STAR, "Create", &answer("https://far.example/p/b", PUBLIC, "https://far.example/p/a")).unwrap();
        app.db.lock().unwrap().execute("UPDATE remote_posts SET in_reply_to = 'https://far.example/p/b' WHERE uri = 'https://far.example/p/a'", []).unwrap();
        assert_eq!(above(&app, None, Some("https://far.example/p/a".into()), soon).await.unwrap().len(), 2);
        assert_eq!(names(&below(&app, None, "https://far.example/p/a", soon).await.unwrap()), ["https://far.example/p/b"]);
    }
}
