//! Moving in from another server: reads an export folder and fills the database.
//!
//! The folder holds `export.json` and the files it names. `tools/mastodon-export.py` writes
//! one from a Mastodon database backup. Keeping the two apart means this server needs no
//! Postgres or Rails knowledge, and other sources can write the same format.
//!
//! Importing never sends anything, and can be repeated: what is already here is skipped.

use crate::{sig, text, App};
use anyhow::{bail, Context, Result};
use rusqlite::params;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fmt::Write;
use std::path::Path;

fn text_of<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or("")
}

fn list<'a>(v: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    v[key].as_array().into_iter().flatten()
}

/// Copies one of the export's files into the media folder under a new name, and returns that
/// name. The path must stay inside the export folder.
fn copy_file(app: &App, dir: &Path, relative: &str, name: &str) -> Result<String> {
    if relative.split('/').any(|part| part == ".." || part.is_empty()) || relative.starts_with('/') {
        bail!("{relative} is not a path inside the export folder");
    }
    let ext = relative.rsplit('.').next().filter(|e| e.len() <= 5 && e.chars().all(|c| c.is_ascii_alphanumeric())).unwrap_or("bin").to_lowercase();
    let file = format!("{name}.{ext}");
    let target = app.media_dir.join(&file);
    if !target.exists() {
        std::fs::create_dir_all(&app.media_dir)?;
        std::fs::copy(dir.join(relative), &target).with_context(|| format!("copying {relative}"))?;
    }
    Ok(file)
}

pub fn run(app: &App, dir: &Path) -> Result<String> {
    let export: Value = serde_json::from_slice(&std::fs::read(dir.join("export.json")).context("reading export.json")?).context("export.json is not JSON")?;
    if export["format"] != json!("ministodon-export-1") {
        bail!("export.json is not a ministodon-export-1 file");
    }
    if text_of(&export, "domain") != app.domain {
        bail!(
            "this export is for {}, but MINISTODON_DOMAIN is {}. Accounts keep their followers only on the domain they came from.",
            text_of(&export, "domain"),
            app.domain
        );
    }
    let mut report = String::new();
    for account in list(&export, "accounts") {
        let username = text_of(account, "username");
        if !crate::admin::valid_username(username) {
            bail!("{username:?} is not a username this server can hold");
        }
        let private = text_of(account, "private_key_pem");
        sig::parse_private(private).with_context(|| format!("the private key of {username}"))?;
        let path = account["path"].as_str().filter(|p| *p != format!("users/{username}"));
        if let Some(path) = path {
            if !path.strip_prefix("ap/users/").is_some_and(|id| !id.is_empty() && id.chars().all(|c| c.is_ascii_digit())) {
                bail!("{username} has an address this server cannot serve: {path}");
            }
        }
        let picture = |key: &str| -> Result<Option<String>> {
            account[key].as_str().map(|rel| copy_file(app, dir, rel, &format!("{}-{key}", username.to_lowercase()))).transpose()
        };
        let (avatar, header) = (picture("avatar")?, picture("header")?);
        let summary = text::format(text_of(account, "summary"), &app.base(), &HashMap::new()).html;
        let existing = app.local_actor(username)?;
        if let Some(existing) = &existing {
            if sig::public_pem(private)? != existing.public_pem {
                bail!("there is already an account named {username} here with a different key; importing over it would break its followers");
            }
        }
        app.db.lock().unwrap().execute(
            "INSERT INTO actors (username, name, private_pem, public_pem, created_at, path, summary, avatar, header, fields)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT (username) DO UPDATE SET name = ?2, path = ?6, summary = ?7, avatar = ?8, header = ?9, fields = ?10",
            params![
                username,
                Some(text_of(account, "name")).filter(|n| !n.is_empty()).unwrap_or(username),
                private,
                sig::public_pem(private)?,
                text_of(account, "created_at"),
                path,
                summary,
                avatar,
                header,
                account["fields"].as_array().map(|_| account["fields"].to_string()).unwrap_or_else(|| "[]".into()),
            ],
        )?;
        app.reload_paths()?;
        let actor = app.local_actor(username)?.context("account vanished after saving")?;
        // Pictures are served only if the media table knows them and their type.
        for file in [&actor.avatar, &actor.header].into_iter().flatten() {
            app.db.lock().unwrap().execute(
                "INSERT OR IGNORE INTO media (id, actor_id, file, mime, post_id, created_at) VALUES (?1, ?2, ?1, ?3, 'profile', ?4)",
                params![file, actor.id, crate::content_type(file), actor.created_at],
            )?;
        }
        for email in list(account, "sign_in_emails").filter_map(Value::as_str) {
            crate::admin::link_email(app, actor.id, email)?;
        }

        let mut followers = 0;
        {
            let db = app.db.lock().unwrap();
            for f in list(account, "followers") {
                let (uri, inbox) = (text_of(f, "uri"), text_of(f, "inbox"));
                // Deliveries only ever go to public HTTPS addresses.
                if crate::safe_url(uri).is_err() || crate::safe_url(inbox).is_err() {
                    continue;
                }
                followers += db.execute(
                    "INSERT OR IGNORE INTO followers (actor_id, uri, inbox, created_at) VALUES (?1, ?2, ?3, ?4)",
                    params![actor.id, uri, inbox, f["since"].as_str().unwrap_or(text_of(account, "created_at"))],
                )?;
            }
        }

        // The other servers already count these accounts as followers, so nothing is sent.
        let mut following = 0;
        {
            let db = app.db.lock().unwrap();
            for uri in list(account, "following").filter_map(Value::as_str).filter(|u| crate::safe_url(u).is_ok()) {
                following += db.execute(
                    "INSERT OR IGNORE INTO following (actor_id, uri, state, created_at) VALUES (?1, ?2, 'accepted', ?3)",
                    params![actor.id, uri, crate::now()],
                )?;
            }
        }

        let (mut posts, mut media, mut skipped) = (0, 0, 0);
        for post in list(account, "posts") {
            let id = text_of(post, "id");
            if id.is_empty() || !id.chars().all(|c| c.is_ascii_digit()) {
                bail!("a post of {username} has an id this server cannot hold: {id:?}");
            }
            if app.post(id)?.is_some() {
                skipped += 1;
                continue;
            }
            let (mut links, mut mentions, mut tags) = (HashMap::new(), Vec::new(), Vec::new());
            for m in list(post, "mentions") {
                let (handle, uri) = (text_of(m, "handle"), text_of(m, "uri"));
                links.insert(handle.to_lowercase(), m["url"].as_str().unwrap_or(uri).to_string());
                tags.push(json!({ "type": "Mention", "href": uri, "name": format!("@{handle}") }));
                mentions.push(uri.to_string());
            }
            let formatted = text::format(text_of(post, "text"), &app.base(), &links);
            for tag in &formatted.hashtags {
                tags.push(json!({ "type": "Hashtag", "href": format!("{}/tags/{}", app.base(), tag.to_lowercase()), "name": format!("#{tag}") }));
            }
            // Copy the files first, so a missing one stops the import before the post is saved.
            let mut files = Vec::new();
            for (n, m) in list(post, "media").enumerate() {
                let file = copy_file(app, dir, text_of(m, "file"), &format!("{id}-{n}"))?;
                files.push((format!("{id}{n:02}"), file, text_of(m, "mime").to_string(), text_of(m, "description").to_string()));
            }
            let mut db = app.db.lock().unwrap();
            let tx = db.transaction()?;
            tx.execute(
                "INSERT INTO posts (id, actor_id, content, created_at, in_reply_to, tags, mentions) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![id, actor.id, formatted.html, text_of(post, "created_at"), post["in_reply_to"].as_str(), json!(tags).to_string(), json!(mentions).to_string()],
            )?;
            for (media_id, file, mime, description) in &files {
                tx.execute(
                    "INSERT OR IGNORE INTO media (id, actor_id, file, mime, description, post_id, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![media_id, actor.id, file, mime, description, id, text_of(post, "created_at")],
                )?;
                media += 1;
            }
            if let Some(options) = post["poll"]["options"].as_array() {
                let titles: Vec<&str> = options.iter().filter_map(|o| o["title"].as_str()).collect();
                // Marked as already announced: the poll closed on the old server.
                tx.execute(
                    "INSERT INTO polls (post_id, options, multiple, expires_at, closed_sent) VALUES (?1, ?2, ?3, ?4, 1)",
                    params![id, json!(titles).to_string(), post["poll"]["multiple"].as_bool().unwrap_or(false), post["poll"]["expires_at"].as_i64().unwrap_or(0)],
                )?;
            }
            for (kind, key) in [("like", "likes"), ("boost", "boosts")] {
                for who in list(post, key).filter_map(Value::as_str) {
                    tx.execute("INSERT OR IGNORE INTO interactions (post_id, actor, kind, ref) VALUES (?1, ?2, ?3, '')", params![id, who, kind])?;
                }
            }
            for reply in list(post, "replies") {
                tx.execute(
                    "INSERT OR IGNORE INTO interactions (post_id, actor, kind, ref) VALUES (?1, ?2, 'reply', ?3)",
                    params![id, text_of(reply, "actor"), text_of(reply, "uri")],
                )?;
            }
            tx.commit()?;
            posts += 1;
        }
        writeln!(
            report,
            "{username}: {} ({}), {followers} followers added, {following} follows added, {posts} posts and {media} media files added{}",
            if existing.is_some() { "updated" } else { "created" },
            app.actor_uri(username),
            if skipped > 0 { format!(", {skipped} posts already here") } else { String::new() },
        )?;
    }
    if report.is_empty() {
        bail!("the export has no accounts");
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::test_app;

    #[test]
    fn an_export_brings_accounts_followers_posts_and_media_and_repeating_it_adds_nothing() {
        let (app, _) = test_app();
        let dir = app.media_dir.join("export");
        std::fs::create_dir_all(dir.join("files")).unwrap();
        std::fs::write(dir.join("files/a.png"), b"png bytes").unwrap();
        std::fs::write(dir.join("files/me.jpg"), b"jpg bytes").unwrap();
        let key = sig::generate_key().unwrap();
        let export = json!({
            "format": "ministodon-export-1",
            "domain": "mini.test",
            "accounts": [{
                "username": "Events", "name": "Events", "path": "ap/users/1234", "private_key_pem": key,
                "created_at": "2025-12-10T00:00:00Z", "summary": "Hello #world", "avatar": "files/me.jpg",
                "fields": [{ "name": "Site", "value": "https://example.com" }, { "name": "Where", "value": "<Here>" }],
                "sign_in_emails": ["Owner@Example.com"],
                "following": ["https://far.example/users/star", "http://10.0.0.1/users/x"],
                "followers": [
                    { "uri": "https://far.example/users/fan", "inbox": "https://far.example/inbox", "since": "2026-01-01T00:00:00Z" },
                    { "uri": "http://10.0.0.1/users/x", "inbox": "http://10.0.0.1/inbox" },
                ],
                "posts": [{
                    "id": "117700092633522942", "created_at": "2026-11-29T12:00:00Z", "text": "Hi @fan@far.example see https://example.com #news",
                    "in_reply_to": "https://far.example/users/fan/statuses/9",
                    "mentions": [{ "handle": "fan@far.example", "uri": "https://far.example/users/fan", "url": "https://far.example/@fan" }],
                    "media": [{ "file": "files/a.png", "mime": "image/png", "description": "A picture" }],
                    "likes": ["https://far.example/users/fan"], "boosts": [],
                    "replies": [{ "actor": "https://far.example/users/fan", "uri": "https://far.example/users/fan/statuses/10" }],
                }],
            }],
        });
        std::fs::write(dir.join("export.json"), export.to_string()).unwrap();

        let report = run(&app, &dir).unwrap();
        assert!(report.contains("created (https://mini.test/ap/users/1234), 1 followers added, 1 follows added, 1 posts and 1 media files added"), "{report}");
        let events = app.local_actor("events").unwrap().unwrap();
        let actor = app.actor_json(&events);
        assert_eq!(actor["id"], "https://mini.test/ap/users/1234");
        assert_eq!(actor["inbox"], "https://mini.test/ap/users/1234/inbox");
        assert_eq!(actor["publicKey"]["id"], "https://mini.test/ap/users/1234#main-key");
        assert_eq!(actor["publicKey"]["publicKeyPem"], sig::public_pem(&key).unwrap());
        assert!(actor["summary"].as_str().unwrap().contains("world</"), "{}", actor["summary"]);
        assert_eq!(actor["icon"]["url"], "https://mini.test/media/events-avatar.jpg");
        assert!(actor["attachment"][0]["value"].as_str().unwrap().contains(r#"rel="me"#));
        assert_eq!(actor["attachment"][1]["value"], "&lt;Here&gt;");
        // Other servers address the account and its posts by the old paths.
        assert_eq!(app.local_username("https://mini.test/ap/users/1234").as_deref(), Some("events"));
        assert_eq!(app.local_post_id("https://mini.test/ap/users/1234/statuses/117700092633522942").as_deref(), Some("117700092633522942"));
        assert_eq!(app.local_post_id("https://mini.test/ap/users/999/statuses/1"), None);

        let post = app.post("117700092633522942").unwrap().unwrap();
        let note = app.object_json(&post).unwrap();
        assert_eq!(note["id"], "https://mini.test/ap/users/1234/statuses/117700092633522942");
        assert_eq!(note["published"], "2026-11-29T12:00:00Z");
        assert_eq!(note["inReplyTo"], "https://far.example/users/fan/statuses/9");
        assert!(note["content"].as_str().unwrap().contains(r#"href="https://far.example/@fan""#), "{note}");
        assert_eq!(note["attachment"][0]["name"], "A picture");
        assert_eq!(crate::api::counts(&app, &post.id).unwrap(), (1, 0, 1));
        assert_eq!(std::fs::read(app.media_dir.join("117700092633522942-0.png")).unwrap(), b"png bytes");
        // The copied files are served, with their type.
        let served = |file: &'static str| {
            let app = app.clone();
            async move {
                let res = crate::media_file(axum::extract::State(app), axum::extract::Path(file.to_string())).await;
                (res.status(), res.headers().get("content-type").map(|v| v.to_str().unwrap().to_string()))
            }
        };
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        assert_eq!(runtime.block_on(served("117700092633522942-0.png")), (axum::http::StatusCode::OK, Some("image/png".into())));
        assert_eq!(runtime.block_on(served("events-avatar.jpg")), (axum::http::StatusCode::OK, Some("image/jpeg".into())));
        assert_eq!(runtime.block_on(served("nothing-here.png")).0, axum::http::StatusCode::NOT_FOUND);
        assert_eq!(crate::admin::sessions_for_email(&app, "owner@example.com").unwrap().len(), 1);
        // Nothing was queued for delivery: importing is silent.
        let queued: i64 = app.db.lock().unwrap().query_row("SELECT count(*) FROM deliveries", [], |r| r.get(0)).unwrap();
        assert_eq!(queued, 0);

        let again = run(&app, &dir).unwrap();
        assert!(again.contains("updated") && again.contains("0 followers added, 0 follows added, 0 posts and 0 media files added, 1 posts already here"), "{again}");

        // A different key for the same name, another domain, or a path outside the folder is refused.
        let mut other = export.clone();
        other["accounts"][0]["private_key_pem"] = json!(sig::generate_key().unwrap());
        std::fs::write(dir.join("export.json"), other.to_string()).unwrap();
        assert!(run(&app, &dir).unwrap_err().to_string().contains("different key"));
        let mut elsewhere = export.clone();
        elsewhere["domain"] = json!("other.test");
        std::fs::write(dir.join("export.json"), elsewhere.to_string()).unwrap();
        assert!(run(&app, &dir).is_err());
        let mut escape = export.clone();
        escape["accounts"][0]["posts"][0]["id"] = json!("5");
        escape["accounts"][0]["posts"][0]["media"][0]["file"] = json!("../secret.txt");
        std::fs::write(dir.join("export.json"), escape.to_string()).unwrap();
        assert!(run(&app, &dir).unwrap_err().to_string().contains("not a path inside"));
        assert!(app.post("5").unwrap().is_none());
    }
}
