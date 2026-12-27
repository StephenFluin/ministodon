//! Email about things an account's owner would want to know soon: a direct message, or a
//! reply to one of their posts. Sent through Resend (https://resend.com).
//!
//! Emails are written to a table first and sent by a worker, so a slow or failing mail
//! service never holds up the inbox, and a failed email is tried again.

use crate::{api, strip_tags, unix, App};
use anyhow::{bail, Result};
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

/// A flood of replies must not become a flood of email.
const MAX_PER_HOUR: i64 = 20;
const MAX_ATTEMPTS: i64 = 6;

fn plain(html: &str) -> String {
    let text = strip_tags(html).replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'").replace("&amp;", "&");
    let text = text.trim();
    if text.chars().count() > 1000 {
        format!("{}…", text.chars().take(1000).collect::<String>())
    } else {
        text.to_string()
    }
}

fn encode(value: &str) -> String {
    value.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

/// Queues an email to the account's notification address, if it has one and mail is set up.
/// `key` names the event: the same event is only ever emailed once.
fn queue(app: &App, actor_id: i64, key: &str, subject: &str, body: &str) -> Result<()> {
    if app.mail.is_none() {
        return Ok(());
    }
    let db = app.db.lock().unwrap();
    let found: Option<(String, Option<String>)> =
        db.query_row("SELECT username, notify_email FROM actors WHERE id = ?1", params![actor_id], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
    let Some((username, Some(recipient))) = found else { return Ok(()) };
    let recent: i64 = db.query_row("SELECT count(*) FROM mail WHERE recipient = ?1 AND created_at > ?2", params![recipient, unix() - 3600], |r| r.get(0))?;
    if recent >= MAX_PER_HOUR {
        return Ok(());
    }
    let footer = format!("You get this because email notifications are on for @{username}@{}.\nChange it: {}/account", app.domain, app.base());
    db.execute(
        "INSERT OR IGNORE INTO mail (dedupe, recipient, subject, body, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![format!("{actor_id} {key}"), recipient, subject, format!("{body}\n\n--\n{footer}"), unix()],
    )?;
    Ok(())
}

/// A direct message arrived for a local account.
pub fn direct_message(app: &App, actor_id: i64, sender: &Value, post_uri: &str, html: &str) -> Result<()> {
    let (name, acct, uri) = (sender["name"].as_str().unwrap_or("Someone"), sender["acct"].as_str().unwrap_or(""), sender["uri"].as_str().unwrap_or(""));
    queue(
        app,
        actor_id,
        &format!("message {post_uri}"),
        &format!("Message from {name}"),
        &format!("{name} (@{acct}) sent you a direct message:\n\n{}\n\nRead and answer: {}/messages/with?who={}", plain(html), app.base(), encode(uri)),
    )
}

/// Someone on another server replied to a local account's post.
pub fn reply(app: &App, post_id: &str, sender: &Value, object: &Value) -> Result<()> {
    // Only real posts: a direct message answering one of ours is announced as a message.
    let Some(post) = app.post(post_id)? else { return Ok(()) };
    let (name, acct) = (sender["name"].as_str().unwrap_or("Someone"), sender["acct"].as_str().unwrap_or(""));
    let reply_uri = object["id"].as_str().unwrap_or("");
    let link = object["url"].as_str().filter(|u| crate::safe_url(u).is_ok()).unwrap_or(reply_uri);
    queue(
        app,
        post.actor_id,
        &format!("reply {reply_uri}"),
        &format!("{name} replied to your post"),
        &format!(
            "{name} (@{acct}) replied to your post:\n\n{}\n\nTheir reply: {link}\nYour post: {}/@{}/{}",
            plain(&crate::text::sanitize(object["content"].as_str().unwrap_or(""))),
            app.base(),
            post.username,
            post.id
        ),
    )
}

async fn send(app: &App, key: &str, from: &str, recipient: &str, subject: &str, body: &str) -> Result<()> {
    let res = app
        .http
        .post("https://api.resend.com/emails")
        .bearer_auth(key)
        .json(&json!({ "from": from, "to": [recipient], "subject": subject, "text": body }))
        .send()
        .await?;
    if !res.status().is_success() {
        let status = res.status();
        let said: String = res.text().await.unwrap_or_default().chars().take(200).collect();
        bail!("Resend answered {status}: {said}");
    }
    Ok(())
}

/// Sends queued email, retrying failures with growing waits and giving up after a few.
pub async fn worker(app: Arc<App>) {
    let Some((key, from)) = app.mail.clone() else { return };
    loop {
        let due: Vec<(i64, String, String, String, i64)> = {
            let db = app.db.lock().unwrap();
            let rows = db.prepare("SELECT id, recipient, subject, body, attempts FROM mail WHERE sent = 0 AND attempts < ?1 AND next_attempt_at <= ?2 ORDER BY id LIMIT 5").and_then(|mut q| {
                q.query_map(params![MAX_ATTEMPTS, unix()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?.collect::<rusqlite::Result<Vec<_>>>()
            });
            rows.unwrap_or_default()
        };
        for (id, recipient, subject, body, attempts) in due {
            let outcome = send(&app, &key, &from, &recipient, &subject, &body).await;
            if let Err(e) = &outcome {
                eprintln!("email {id} was not sent (attempt {}): {e:#}", attempts + 1);
            }
            let _ = app.db.lock().unwrap().execute(
                "UPDATE mail SET sent = ?2, attempts = attempts + 1, next_attempt_at = ?3, last_result = ?4 WHERE id = ?1",
                params![id, outcome.is_ok(), unix() + 60 * (1 << attempts.min(8)), outcome.err().map(|e| format!("{e:#}")).unwrap_or_else(|| "sent".into())],
            );
        }
        // Sent mail is kept a week, so a repeated event is still recognised.
        let _ = app.db.lock().unwrap().execute("DELETE FROM mail WHERE created_at < ?1", params![unix() - 7 * 86_400]);
        tokio::time::sleep(Duration::from_secs(10)).await;
    }
}

/// Sets or clears the address an account's notifications go to.
pub fn set_address(app: &App, actor_id: i64, email: &str) -> Result<()> {
    let email = email.trim();
    let address = if email.is_empty() || email.eq_ignore_ascii_case("off") {
        None
    } else {
        let ok = email.len() <= 200
            && email.split_once('@').is_some_and(|(name, host)| !name.is_empty() && host.contains('.') && !host.starts_with('.') && !host.ends_with('.'))
            && !email.contains(|c: char| c.is_whitespace() || c.is_control() || "<>,;\"".contains(c));
        if !ok {
            bail!("that does not look like an email address");
        }
        Some(email)
    };
    app.db.lock().unwrap().execute("UPDATE actors SET notify_email = ?1 WHERE id = ?2", params![address, actor_id])?;
    Ok(())
}

/// `{email, available}`: where the signed-in account's notifications go, and whether this
/// server can send email at all.
pub async fn settings(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    let me = match api::authenticate(&app, &headers) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let email: Option<String> = app.db.lock().unwrap().query_row("SELECT notify_email FROM actors WHERE id = ?1", params![me.id], |r| r.get(0)).unwrap_or(None);
    axum::Json(json!({ "email": email.unwrap_or_default(), "available": app.mail.is_some() })).into_response()
}

pub async fn save_settings(State(app): State<Arc<App>>, headers: HeaderMap, body: axum::body::Bytes) -> Response {
    let me = match api::authenticate(&app, &headers) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let email = serde_json::from_slice::<Value>(&body).ok().and_then(|v| v["email"].as_str().map(str::to_string)).unwrap_or_default();
    match set_address(&app, me.id, &email) {
        Ok(()) => axum::Json(json!({})).into_response(),
        Err(e) => api::error(StatusCode::UNPROCESSABLE_ENTITY, format!("{e:#}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::test_app;

    fn queued(app: &App) -> Vec<(String, String, String)> {
        let db = app.db.lock().unwrap();
        let mut q = db.prepare("SELECT recipient, subject, body FROM mail ORDER BY id").unwrap();
        let rows = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().collect::<rusqlite::Result<_>>().unwrap();
        rows
    }

    #[tokio::test]
    async fn messages_and_replies_are_emailed_once_and_only_when_asked_for() {
        let (app, alice) = test_app();
        let star = "https://far.example/users/star";
        let alice_uri = app.actor_uri("alice");
        let dm = |id: &str| {
            json!({ "id": format!("{id}/activity"), "type": "Create", "actor": star, "object": {
                "id": id, "type": "Note", "attributedTo": star, "published": "2026-12-27T10:00:00Z", "to": [alice_uri], "cc": [],
                "content": "<p>psst <b>hello</b> &amp; welcome<script>x()</script></p>" } })
        };
        // No address yet: nothing is queued.
        crate::reading::on_activity(&app, star, "Create", &dm("https://far.example/p/1")).unwrap();
        assert!(queued(&app).is_empty());

        assert!(set_address(&app, alice.id, "not an address").is_err());
        assert!(set_address(&app, alice.id, "a@b.example\nBcc: x@y.example").is_err());
        set_address(&app, alice.id, "owner@example.com").unwrap();
        crate::reading::on_activity(&app, star, "Create", &dm("https://far.example/p/2")).unwrap();
        crate::reading::on_activity(&app, star, "Create", &dm("https://far.example/p/2")).unwrap();
        let mail = queued(&app);
        assert_eq!(mail.len(), 1, "the same message is emailed once");
        assert_eq!(mail[0].0, "owner@example.com");
        assert!(mail[0].2.contains("psst hello & welcome") && !mail[0].2.contains("x()") && !mail[0].2.contains('<'), "{}", mail[0].2);
        assert!(mail[0].2.contains("https://mini.test/messages/with?who=https%3A%2F%2Ffar.example%2Fusers%2Fstar"));

        // A reply to one of her posts.
        let (post, _) = app.publish(&alice, crate::NewPost { text: "Hello".into(), ..Default::default() }).await.unwrap();
        let remote = crate::RemoteActor { uri: star.into(), public_pem: String::new(), inbox: "https://far.example/inbox".into(), url: star.into() };
        let answer = json!({ "id": "https://far.example/p/3/activity", "type": "Create", "actor": star, "object": {
            "id": "https://far.example/p/3", "type": "Note", "attributedTo": star, "to": [crate::PUBLIC], "url": "https://far.example/@star/3",
            "inReplyTo": app.post_uri("alice", &post.id), "content": "<p>Nice post</p>" } });
        crate::handle_activity(&app, &remote, "Create", &answer).unwrap();
        crate::handle_activity(&app, &remote, "Create", &answer).unwrap();
        let mail = queued(&app);
        assert_eq!(mail.len(), 2);
        assert!(mail[1].1.contains("replied to your post"));
        assert!(mail[1].2.contains("Nice post") && mail[1].2.contains("https://far.example/@star/3") && mail[1].2.contains(&format!("https://mini.test/@alice/{}", post.id)));

        // Turned off again: nothing more.
        set_address(&app, alice.id, "").unwrap();
        crate::reading::on_activity(&app, star, "Create", &dm("https://far.example/p/4")).unwrap();
        assert_eq!(queued(&app).len(), 2);
    }
}
