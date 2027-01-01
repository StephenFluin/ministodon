//! Sign in with Google, and the admin area's API.
//!
//! Google sign-in: an operator links Google account emails to local accounts. Someone who
//! signs in with Google is signed in to every account their email is linked to. Nothing is
//! created from a Google sign-in, so an unknown email gets nowhere.
//!
//! Admin: accounts flagged as admin can do from the web what the command line does.

use crate::api::{self, error, own_account_entity, WEB_SESSION};
use crate::{failure, now, sig, unix, App};
use anyhow::{anyhow, bail, Context, Result};
use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use rusqlite::params;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;

const STATE_COOKIE: &str = "ministodon_oauth";
const STATE_SECONDS: i64 = 600;
const CODE_SECONDS: i64 = 60;

/// Short-lived values kept in memory during a Google sign-in.
pub enum Pending {
    /// A sign-in we started and are waiting for Google to send back.
    State,
    /// Finished: the sessions the browser collects with its one-time code.
    Sessions(Value),
}

fn random() -> String {
    format!("{:016x}{:016x}", rand::random::<u64>(), rand::random::<u64>())
}

fn remember(app: &App, key: &str, value: Pending, seconds: i64) {
    let mut pending = app.pending.lock().unwrap();
    let now = unix();
    pending.retain(|_, (_, until)| *until > now);
    pending.insert(key.to_string(), (value, now + seconds));
}

fn take(app: &App, key: &str) -> Option<Pending> {
    let (value, until) = app.pending.lock().unwrap().remove(key)?;
    (until > unix()).then_some(value)
}

fn redirect(to: &str, cookie: Option<String>) -> Response {
    let mut res = (StatusCode::SEE_OTHER, [(header::LOCATION, to.to_string()), (header::CACHE_CONTROL, "no-store".to_string())]).into_response();
    if let Some(cookie) = cookie {
        res.headers_mut().insert(header::SET_COOKIE, cookie.parse().expect("cookie is plain ASCII"));
    }
    res
}

fn callback_url(app: &App) -> String {
    format!("https://{}/auth/google/callback", app.domain)
}

/// Which ways of signing in this server offers, for the sign-in page.
pub async fn methods(State(app): State<Arc<App>>) -> Response {
    axum::Json(json!({ "password": true, "google": app.google.is_some() })).into_response()
}

/// Sends the browser to Google. The random state is also set as a cookie, so the answer is
/// only accepted in the browser that asked.
pub async fn google_start(State(app): State<Arc<App>>) -> Response {
    let Some((client_id, _)) = &app.google else { return crate::not_found() };
    let state = random();
    remember(&app, &state, Pending::State, STATE_SECONDS);
    let url = reqwest::Url::parse_with_params(
        "https://accounts.google.com/o/oauth2/v2/auth",
        [
            ("client_id", client_id.as_str()),
            ("redirect_uri", &callback_url(&app)),
            ("response_type", "code"),
            ("scope", "openid email"),
            ("state", &state),
            ("prompt", "select_account"),
        ],
    )
    .expect("a fixed, valid address");
    let cookie = format!("{STATE_COOKIE}={state}; Max-Age={STATE_SECONDS}; Path=/auth; HttpOnly; Secure; SameSite=Lax");
    redirect(url.as_str(), Some(cookie))
}

/// The claims of an ID token. It came straight from Google over TLS in answer to our own
/// request, which is what vouches for it, so the signature is not checked again here.
fn id_token_claims(id_token: &str) -> Result<Value> {
    let payload = id_token.split('.').nth(1).context("not an ID token")?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).context("ID token is not base64")?;
    Ok(serde_json::from_slice(&bytes)?)
}

/// The verified email an ID token is for, if the token was issued by Google for this server
/// and has not run out.
fn verified_email(claims: &Value, client_id: &str) -> Result<String> {
    if !matches!(claims["iss"].as_str(), Some("https://accounts.google.com" | "accounts.google.com")) {
        bail!("the token was not issued by Google");
    }
    if claims["aud"].as_str() != Some(client_id) {
        bail!("the token was issued for a different application");
    }
    if claims["exp"].as_i64().unwrap_or(0) < unix() {
        bail!("the token has run out");
    }
    // Google sends a boolean; some older responses used the string "true".
    if !(claims["email_verified"] == json!(true) || claims["email_verified"] == json!("true")) {
        bail!("Google has not verified that email address");
    }
    Ok(claims["email"].as_str().context("the token has no email")?.to_lowercase())
}

async fn exchange_code(app: &App, code: &str) -> Result<String> {
    let (client_id, secret) = app.google.as_ref().context("Google sign-in is not set up")?;
    let form = reqwest::Url::parse_with_params(
        "https://oauth2.googleapis.com/token",
        [
            ("code", code),
            ("client_id", client_id.as_str()),
            ("client_secret", secret.as_str()),
            ("redirect_uri", &callback_url(app)),
            ("grant_type", "authorization_code"),
        ],
    )?;
    let res = app
        .http
        .post("https://oauth2.googleapis.com/token")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(form.query().unwrap_or_default().to_string())
        .send()
        .await?;
    let status = res.status();
    let body: Value = res.json().await.unwrap_or_default();
    if !status.is_success() {
        bail!("Google refused the sign-in ({status}: {})", body["error"].as_str().unwrap_or("no reason given"));
    }
    verified_email(&id_token_claims(body["id_token"].as_str().context("Google sent no ID token")?)?, client_id)
}

/// Signs in every account linked to an email, and returns what the browser needs for each.
pub fn sessions_for_email(app: &App, email: &str) -> Result<Vec<Value>> {
    let ids: Vec<i64> = {
        let db = app.db.lock().unwrap();
        let mut q = db.prepare("SELECT actor_id FROM sign_in_emails WHERE email = ?1 ORDER BY actor_id")?;
        let ids = q.query_map(params![email.to_lowercase()], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        ids
    };
    let mut sessions = Vec::new();
    for id in ids {
        let Some(actor) = app.actor_where("id = ?1", params![id])? else { continue };
        sessions.push(json!({ "access_token": app.issue_token(actor.id, WEB_SESSION)?, "account": own_account_entity(app, &actor)? }));
    }
    Ok(sessions)
}

/// Google sends the browser back here. On success the browser is handed a one-time code in
/// the address fragment (which is never sent to a server or logged) to collect its sessions.
pub async fn google_callback(State(app): State<Arc<App>>, headers: HeaderMap, Query(q): Query<HashMap<String, String>>) -> Response {
    if app.google.is_none() {
        return crate::not_found();
    }
    let clear = Some(format!("{STATE_COOKIE}=; Max-Age=0; Path=/auth; HttpOnly; Secure; SameSite=Lax"));
    let fail = |why: &str| {
        let url = reqwest::Url::parse_with_params("https://x/sign-in", [("google_error", why)]).expect("valid");
        redirect(&format!("/sign-in?{}", url.query().unwrap_or_default()), clear.clone())
    };
    let cookie_state = headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().strip_prefix(&format!("{STATE_COOKIE}=")))
        .next();
    let (Some(state), Some(code)) = (q.get("state"), q.get("code")) else {
        return fail("Google sign-in was cancelled.");
    };
    if cookie_state != Some(state.as_str()) || !matches!(take(&app, state), Some(Pending::State)) {
        return fail("That sign-in took too long or started in another browser. Try again.");
    }
    let email = match exchange_code(&app, code).await {
        Ok(email) => email,
        Err(e) => {
            eprintln!("google sign-in failed: {e:#}");
            return fail("Google sign-in did not complete. Try again.");
        }
    };
    match sessions_for_email(&app, &email) {
        Ok(sessions) if sessions.is_empty() => fail("That Google account is not linked to an account on this server."),
        Ok(sessions) => {
            let code = random();
            remember(&app, &code, Pending::Sessions(json!(sessions)), CODE_SECONDS);
            redirect(&format!("/sign-in#google={code}"), clear)
        }
        Err(e) => failure(e),
    }
}

/// The browser swaps its one-time code for the sessions made in the callback.
pub async fn google_redeem(State(app): State<Arc<App>>, body: axum::body::Bytes) -> Response {
    let req: Value = serde_json::from_slice(&body).unwrap_or_default();
    match req["code"].as_str().and_then(|code| take(&app, code)) {
        Some(Pending::Sessions(sessions)) => ([(header::CACHE_CONTROL, "no-store")], axum::Json(sessions)).into_response(),
        _ => error(StatusCode::UNAUTHORIZED, "That sign-in has run out. Try again."),
    }
}

// --- Admin -------------------------------------------------------------------------------

fn is_admin(app: &App, actor_id: i64) -> bool {
    app.db.lock().unwrap().query_row("SELECT admin FROM actors WHERE id = ?1", params![actor_id], |r| r.get::<_, bool>(0)).unwrap_or(false)
}

fn require_admin(app: &App, headers: &HeaderMap) -> Result<crate::LocalActor, Response> {
    let me = api::authenticate(app, headers)?;
    if is_admin(app, me.id) {
        Ok(me)
    } else {
        Err(error(StatusCode::FORBIDDEN, "This action needs an admin account"))
    }
}

pub fn valid_username(username: &str) -> bool {
    (1..=30).contains(&username.len()) && username.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Creates an account with a new key. Used by the admin area and the command line.
pub fn create_account(app: &App, username: &str, name: &str) -> Result<()> {
    if !valid_username(username) {
        bail!("a username is 1 to 30 letters, digits or underscores");
    }
    if app.local_actor(username)?.is_some() {
        bail!("there is already an account named {username}");
    }
    let private = sig::generate_key()?;
    let name = if name.trim().is_empty() { username } else { name.trim() };
    app.db.lock().unwrap().execute(
        "INSERT INTO actors (username, name, private_pem, public_pem, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![username, name, private, sig::public_pem(&private)?, now()],
    )?;
    Ok(())
}

pub fn link_email(app: &App, actor_id: i64, email: &str) -> Result<()> {
    let email = email.trim().to_lowercase();
    let ok = email.split_once('@').is_some_and(|(user, host)| !user.is_empty() && host.contains('.')) && !email.contains(char::is_whitespace);
    if !ok || email.len() > 254 {
        bail!("that does not look like an email address");
    }
    app.db.lock().unwrap().execute("INSERT OR IGNORE INTO sign_in_emails (email, actor_id) VALUES (?1, ?2)", params![email, actor_id])?;
    Ok(())
}

pub fn unlink_email(app: &App, actor_id: i64, email: &str) -> Result<usize> {
    Ok(app.db.lock().unwrap().execute("DELETE FROM sign_in_emails WHERE email = ?1 AND actor_id = ?2", params![email.trim().to_lowercase(), actor_id])?)
}

/// Grants or removes admin. The last admin cannot be removed from the web, so the admin area
/// cannot lock itself out; the command line can still do it.
pub fn set_admin(app: &App, actor_id: i64, admin: bool, keep_one: bool) -> Result<()> {
    let db = app.db.lock().unwrap();
    if !admin && keep_one {
        let others: i64 = db.query_row("SELECT count(*) FROM actors WHERE admin = 1 AND id != ?1", params![actor_id], |r| r.get(0))?;
        if others == 0 {
            bail!("this is the only admin; make another account an admin first");
        }
    }
    db.execute("UPDATE actors SET admin = ?2 WHERE id = ?1", params![actor_id, admin])?;
    Ok(())
}

fn overview_json(app: &App) -> Result<Value> {
    let preview_sites = crate::cards::sites(app)?;
    let db = app.db.lock().unwrap();
    let list = |sql: &str, id: i64| -> Result<Vec<Value>> {
        let mut q = db.prepare(sql)?;
        let rows = q.query_map(params![id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?.into_iter().map(|(a, b)| json!({ "label": a, "created_at": b })).collect())
    };
    let mut accounts = Vec::new();
    let mut q = db.prepare(
        "SELECT a.id, a.username, a.name, a.admin, a.password_hash IS NOT NULL, a.created_at,
                (SELECT count(*) FROM followers f WHERE f.actor_id = a.id),
                (SELECT count(*) FROM posts p WHERE p.actor_id = a.id)
         FROM actors a ORDER BY a.id",
    )?;
    let rows = q.query_map([], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, bool>(3)?, r.get::<_, bool>(4)?, r.get::<_, String>(5)?, r.get::<_, i64>(6)?, r.get::<_, i64>(7)?))
    })?;
    for row in rows {
        let (id, username, name, admin, has_password, created_at, followers, posts) = row?;
        let emails: Vec<Value> =
            list("SELECT email, NULL FROM sign_in_emails WHERE actor_id = ?1 ORDER BY email", id)?.into_iter().map(|e| e["label"].clone()).collect();
        accounts.push(json!({
            "id": id.to_string(), "username": username, "name": name, "admin": admin, "has_password": has_password,
            "created_at": created_at, "followers": followers, "posts": posts, "emails": emails,
            "tokens": list("SELECT label, created_at FROM tokens WHERE actor_id = ?1 AND label != 'web session' ORDER BY created_at", id)?,
            "web_sessions": db.query_row("SELECT count(*) FROM tokens WHERE actor_id = ?1 AND label = 'web session'", params![id], |r| r.get::<_, i64>(0))?,
        }));
    }
    let waiting: i64 = db.query_row("SELECT count(*) FROM deliveries WHERE done = 0", [], |r| r.get(0))?;
    let servers = delivery_problems(&db)?;
    Ok(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "domain": app.domain,
        "google": app.google.is_some(),
        "delivery": std::env::var("MINISTODON_DELIVERY").map(|v| v != "off").unwrap_or(true),
        "accounts": accounts,
        "queue": { "waiting": waiting, "servers": servers },
        "preview_sites": preview_sites,
    }))
}

/// Everything the admin page shows.
pub async fn overview(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    if let Err(r) = require_admin(&app, &headers) {
        return r;
    }
    overview_json(&app).map(|v| ([(header::CACHE_CONTROL, "no-store")], axum::Json(v)).into_response()).unwrap_or_else(failure)
}

/// Who follows an account.
pub async fn followers(State(app): State<Arc<App>>, headers: HeaderMap, Query(q): Query<HashMap<String, String>>) -> Response {
    if let Err(r) = require_admin(&app, &headers) {
        return r;
    }
    let list = || -> Result<Vec<Value>> {
        let id: i64 = q.get("account").and_then(|v| v.parse().ok()).context("which account?")?;
        let db = app.db.lock().unwrap();
        let mut query = db.prepare("SELECT uri, created_at FROM followers WHERE actor_id = ?1 ORDER BY created_at DESC LIMIT 1000")?;
        let rows = query.query_map(params![id], |r| Ok(json!({ "uri": r.get::<_, String>(0)?, "since": r.get::<_, String>(1)? })))?.collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    };
    list().map(|v| axum::Json(v).into_response()).unwrap_or_else(failure)
}

fn host_of(url: &str) -> String {
    reqwest::Url::parse(url).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_else(|| url.to_string())
}

/// Why a delivery failed, for a person: what is wrong with the other server.
fn plain_reason(result: &str) -> &'static str {
    let r = result.to_lowercase();
    if r.contains("dns error") || r.contains("name does not resolve") || r.contains("failed to lookup") {
        "This server's address no longer exists. It has probably shut down."
    } else if r.contains("timed out") {
        "This server does not answer. It may be down or overloaded."
    } else if r.contains("certificate") || r.contains("tls") || r.contains("ssl") {
        "This server's security certificate is broken."
    } else if r.contains("connect") {
        "This server refuses connections. It may be down."
    } else if r.starts_with("429") {
        "This server says it is getting too many requests."
    } else if r.starts_with("410") || r.starts_with("404") {
        "This server says the account is gone."
    } else if r.starts_with("401") || r.starts_with("403") {
        "This server refuses what we send. It may block this server."
    } else if r.starts_with('4') {
        "This server rejected what we sent."
    } else if r.starts_with('5') {
        "This server reports an error on its side."
    } else if r == "no answer" {
        "This server has not answered for a long time."
    } else if r.is_empty() {
        "Not tried yet."
    } else {
        "Sending failed."
    }
}

/// What an activity is, in a word or two.
fn what(body: &str) -> &'static str {
    let v: Value = serde_json::from_str(body).unwrap_or_default();
    let direct = !v["to"].as_array().is_some_and(|to| to.iter().any(|t| t == crate::PUBLIC)) && !v["cc"].as_array().is_some_and(|cc| cc.iter().any(|t| t == crate::PUBLIC));
    match v["type"].as_str().unwrap_or("") {
        "Create" if direct => "message",
        "Create" => "post",
        "Update" => "post update",
        "Delete" => "deletion",
        "Announce" => "boost",
        "Like" => "like",
        "Follow" => "follow request",
        "Accept" => "follow approval",
        "Undo" => "undo",
        _ => "activity",
    }
}

/// Servers that deliveries are failing to: what is waiting, since when, when the next try
/// is, why it fails, and how many followers are there. Gave-up deliveries count for a week.
fn delivery_problems(db: &rusqlite::Connection) -> Result<Vec<Value>> {
    struct Server {
        waiting: i64,
        gave_up: i64,
        attempts: i64,
        since: i64,
        next_try: i64,
        result: String,
        kinds: Vec<(&'static str, i64)>,
    }
    let mut q = db.prepare(
        "SELECT inbox, attempts, done, coalesce(last_result, ''), next_attempt_at, coalesce(created_at, 0), body FROM deliveries
         WHERE (done = 0 AND attempts > 0) OR (done = 1 AND last_result NOT LIKE '2%' AND next_attempt_at > ?1) ORDER BY id LIMIT 2000",
    )?;
    let rows: Vec<(String, i64, bool, String, i64, i64, String)> =
        q.query_map(params![unix() - 7 * 86_400], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)))?.collect::<rusqlite::Result<_>>()?;
    let mut servers: Vec<(String, Server)> = Vec::new();
    for (inbox, attempts, done, result, next, created, body) in rows {
        let host = host_of(&inbox);
        let at = match servers.iter().position(|(h, _)| *h == host) {
            Some(at) => at,
            None => {
                servers.push((host, Server { waiting: 0, gave_up: 0, attempts: 0, since: 0, next_try: 0, result: String::new(), kinds: Vec::new() }));
                servers.len() - 1
            }
        };
        let s = &mut servers[at].1;
        // Older rows carry no queue time: the activity's own date is close enough.
        let created = if created > 0 {
            created
        } else {
            serde_json::from_str::<Value>(&body).ok().and_then(|v| v["published"].as_str().and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())).map(|t| t.timestamp()).unwrap_or(0)
        };
        if created > 0 && (s.since == 0 || created < s.since) {
            s.since = created;
        }
        if done {
            s.gave_up += 1;
        } else {
            s.waiting += 1;
            s.attempts = s.attempts.max(attempts);
            if s.next_try == 0 || next < s.next_try {
                s.next_try = next;
            }
            let kind = what(&body);
            match s.kinds.iter_mut().find(|(k, _)| *k == kind) {
                Some(found) => found.1 += 1,
                None => s.kinds.push((kind, 1)),
            }
        }
        s.result = result;
    }
    // Servers that have been failing for a while may have nothing queued any more.
    let mut q = db.prepare("SELECT host, failing_since FROM servers WHERE failing_since IS NOT NULL ORDER BY failing_since")?;
    let failing: Vec<(String, i64)> = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
    for (host, since) in &failing {
        if unix() - since >= crate::PAUSE_AFTER && !servers.iter().any(|(h, _)| h == host) {
            servers.push((host.clone(), Server { waiting: 0, gave_up: 0, attempts: 0, since: 0, next_try: 0, result: "no answer".into(), kinds: Vec::new() }));
        }
    }
    let mut out = Vec::new();
    for (host, s) in servers {
        let failing_since = failing.iter().find(|(h, _)| *h == host).map(|(_, since)| *since);
        let followers: i64 = db.query_row(
            "SELECT count(*) FROM followers WHERE inbox LIKE ?1 ESCAPE '\\'",
            params![format!("https://{}/%", host.replace('\\', "").replace('%', "\\%").replace('_', "\\_"))],
            |r| r.get(0),
        )?;
        let kinds: Vec<String> = s.kinds.iter().map(|(k, n)| if *n == 1 { format!("1 {k}") } else { format!("{n} {k}s") }).collect();
        out.push(json!({
            "host": host, "waiting": s.waiting, "gave_up": s.gave_up, "attempts": s.attempts, "max_attempts": crate::MAX_ATTEMPTS,
            "since": if s.since > 0 { json!(crate::iso(s.since)) } else { Value::Null },
            "next_try": if s.waiting > 0 && s.next_try > 0 { json!(crate::iso(s.next_try)) } else { Value::Null },
            "what": kinds.join(", "), "reason": plain_reason(&s.result), "detail": s.result, "followers": followers,
            "failing_since": failing_since.map(crate::iso),
            "paused": failing_since.is_some_and(|since| unix() - since >= crate::PAUSE_AFTER),
        }));
    }
    Ok(out)
}

/// Stops sending to a server that is gone: drops what is queued for it and removes the
/// followers there, so new posts are no longer sent to it. Returns how many of each.
fn forget_server(app: &App, host: &str) -> Result<Value> {
    if host.is_empty() || host.contains(['/', '%', '_', ' ']) || !host.contains('.') {
        bail!("that is not a server name");
    }
    let like = format!("https://{host}/%");
    let db = app.db.lock().unwrap();
    let dropped = db.execute("UPDATE deliveries SET done = 1, last_result = 'stopped by an admin' WHERE done = 0 AND inbox LIKE ?1", params![like])?;
    let followers = db.execute("DELETE FROM followers WHERE inbox LIKE ?1", params![like])?;
    db.execute("DELETE FROM servers WHERE host = ?1", params![host])?;
    Ok(json!({ "dropped": dropped, "followers": followers }))
}

fn act(app: &App, me: &crate::LocalActor, req: &Value) -> Result<Value> {
    let text = |key: &str| req[key].as_str().map(str::trim).filter(|v| !v.is_empty()).with_context(|| format!("missing {key}"));
    let action = text("action")?;
    if action == "create_account" {
        create_account(app, text("username")?, req["name"].as_str().unwrap_or(""))?;
        return Ok(json!({}));
    }
    if action == "forget_server" {
        return forget_server(app, text("host")?);
    }
    if action == "add_preview_site" {
        return Ok(json!({ "site": crate::cards::add_site(app, text("site")?)? }));
    }
    if action == "remove_preview_site" {
        crate::cards::remove_site(app, text("site")?)?;
        return Ok(json!({}));
    }
    let id: i64 = text("account")?.parse().context("which account?")?;
    let account = app.actor_where("id = ?1", params![id])?.ok_or_else(|| anyhow!("there is no such account"))?;
    match action {
        "set_password" => {
            api::set_password(app, account.id, req["password"].as_str().unwrap_or(""))?;
            // A reset is for a lost or leaked password, so browsers signed in with the old one go.
            app.db.lock().unwrap().execute(
                "DELETE FROM tokens WHERE actor_id = ?1 AND label = ?2 AND ?1 != ?3",
                params![account.id, WEB_SESSION, me.id],
            )?;
            Ok(json!({}))
        }
        "add_email" => link_email(app, account.id, text("email")?).map(|_| json!({})),
        "remove_email" => unlink_email(app, account.id, text("email")?).map(|_| json!({})),
        "create_token" => {
            let label = text("label")?;
            if label == WEB_SESSION || label.len() > 60 {
                bail!("choose a different name for the token");
            }
            Ok(json!({ "token": app.issue_token(account.id, label)? }))
        }
        "revoke_token" => {
            let label = text("label")?;
            if label == WEB_SESSION {
                bail!("use sign out everywhere for web sign-ins");
            }
            let n = app.db.lock().unwrap().execute("DELETE FROM tokens WHERE actor_id = ?1 AND label = ?2", params![account.id, label])?;
            Ok(json!({ "revoked": n }))
        }
        "sign_out_everywhere" => {
            let n = app.db.lock().unwrap().execute("DELETE FROM tokens WHERE actor_id = ?1 AND label = ?2", params![account.id, WEB_SESSION])?;
            Ok(json!({ "revoked": n }))
        }
        "set_admin" => set_admin(app, account.id, req["admin"].as_bool().context("missing admin")?, true).map(|_| json!({})),
        _ => bail!("unknown action"),
    }
}

/// One change from the admin page: `{"action": "...", "account": "<id>", ...}`.
pub async fn action(State(app): State<Arc<App>>, headers: HeaderMap, body: axum::body::Bytes) -> Response {
    let me = match require_admin(&app, &headers) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let req: Value = serde_json::from_slice(&body).unwrap_or_default();
    match act(&app, &me, &req) {
        Ok(v) => {
            eprintln!("admin {} did {}", me.username, req["action"].as_str().unwrap_or("?"));
            ([(header::CACHE_CONTROL, "no-store")], axum::Json(v)).into_response()
        }
        Err(e) => error(StatusCode::UNPROCESSABLE_ENTITY, format!("{e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::test_app;

    fn bearer(token: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(header::AUTHORIZATION, format!("Bearer {token}").parse().unwrap());
        h
    }

    async fn json_of(res: Response) -> (StatusCode, Value) {
        let status = res.status();
        (status, serde_json::from_slice(&axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap()).unwrap_or_default())
    }

    #[test]
    fn failing_deliveries_are_grouped_by_server_with_dates_and_reasons() {
        let (app, alice) = test_app();
        let add = |inbox: &str, kind: &str, attempts: i64, done: bool, result: &str| {
            app.db.lock().unwrap().execute(
                "INSERT INTO deliveries (actor_id, inbox, body, attempts, done, last_result, next_attempt_at, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![alice.id, inbox, json!({ "type": kind, "to": [crate::PUBLIC] }).to_string(), attempts, done, result, unix() + 600, unix() - 3600],
            ).unwrap();
        };
        add("https://gone.example/inbox", "Create", 3, false, "error sending request: dns error: Name does not resolve");
        add("https://gone.example/users/x/inbox", "Create", 6, false, "error sending request: dns error: Name does not resolve");
        add("https://gone.example/inbox", "Announce", 10, true, "dns error");
        add("https://fine.example/inbox", "Create", 1, true, "202");
        add("https://new.example/inbox", "Create", 0, false, "");
        app.db.lock().unwrap().execute_batch(
            "INSERT INTO followers (actor_id, uri, inbox, created_at) VALUES (1, 'https://gone.example/users/x', 'https://gone.example/users/x/inbox', '');
             INSERT INTO followers (actor_id, uri, inbox, created_at) VALUES (1, 'https://fine.example/users/y', 'https://fine.example/inbox', '');",
        ).unwrap();
        let servers = delivery_problems(&app.db.lock().unwrap()).unwrap();
        assert_eq!(servers.len(), 1, "delivered and not yet tried are not problems: {servers:?}");
        let s = &servers[0];
        assert_eq!((s["host"].as_str(), s["waiting"].as_i64(), s["gave_up"].as_i64(), s["attempts"].as_i64(), s["followers"].as_i64()), (Some("gone.example"), Some(2), Some(1), Some(6), Some(1)));
        assert_eq!(s["what"], "2 posts");
        assert!(s["reason"].as_str().unwrap().contains("no longer exists"));
        assert!(s["since"].is_string() && s["next_try"].is_string());

        assert!(forget_server(&app, "gone.example/%").is_err());
        assert_eq!(forget_server(&app, "gone.example").unwrap(), json!({ "dropped": 2, "followers": 1 }));
        let left: i64 = app.db.lock().unwrap().query_row("SELECT count(*) FROM followers", [], |r| r.get(0)).unwrap();
        assert_eq!(left, 1);
        assert_eq!(delivery_problems(&app.db.lock().unwrap()).unwrap()[0]["waiting"], 0);
    }

    #[test]
    fn id_tokens_are_only_accepted_from_google_for_this_server_with_a_verified_email() {
        let good = json!({ "iss": "https://accounts.google.com", "aud": "client-1", "exp": unix() + 60, "email": "Alice@Example.com", "email_verified": true });
        assert_eq!(verified_email(&good, "client-1").unwrap(), "alice@example.com");
        let with = |key: &str, value: Value| {
            let mut c = good.clone();
            c[key] = value;
            c
        };
        assert!(verified_email(&good, "another-client").is_err());
        assert!(verified_email(&with("iss", json!("https://evil.example")), "client-1").is_err());
        assert!(verified_email(&with("exp", json!(unix() - 1)), "client-1").is_err());
        assert!(verified_email(&with("email_verified", json!(false)), "client-1").is_err());
        let token = format!("x.{}.y", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(good.to_string()));
        assert_eq!(id_token_claims(&token).unwrap()["aud"], "client-1");
        assert!(id_token_claims("not-a-token").is_err());
    }

    #[tokio::test]
    async fn a_google_email_signs_in_to_every_linked_account_once() {
        let (app, alice) = test_app();
        create_account(&app, "events", "Events").unwrap();
        let events = app.local_actor("events").unwrap().unwrap();
        link_email(&app, alice.id, "Owner@Example.com").unwrap();
        link_email(&app, events.id, "owner@example.com").unwrap();
        assert!(link_email(&app, alice.id, "not an email").is_err());
        assert!(sessions_for_email(&app, "stranger@example.com").unwrap().is_empty());

        let sessions = sessions_for_email(&app, "OWNER@example.com").unwrap();
        assert_eq!(sessions.len(), 2);
        assert!(api::authenticate(&app, &bearer(sessions[1]["access_token"].as_str().unwrap())).is_ok());

        // The browser collects them with a one-time code, which works once.
        remember(&app, "code-1", Pending::Sessions(json!(sessions)), CODE_SECONDS);
        let redeem = |code: &'static str| google_redeem(State(app.clone()), json!({ "code": code }).to_string().into());
        let (status, body) = json_of(redeem("code-1").await).await;
        assert_eq!((status, body.as_array().unwrap().len()), (StatusCode::OK, 2));
        assert_eq!(json_of(redeem("code-1").await).await.0, StatusCode::UNAUTHORIZED);
        // A state value cannot be redeemed as if it were a finished sign-in, nor an old code.
        remember(&app, "state-1", Pending::State, STATE_SECONDS);
        assert_eq!(json_of(redeem("state-1").await).await.0, StatusCode::UNAUTHORIZED);
        remember(&app, "old", Pending::Sessions(json!([])), -1);
        assert_eq!(json_of(redeem("old").await).await.0, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn only_admins_reach_the_admin_api_and_it_does_what_the_command_line_does() {
        let (app, alice) = test_app();
        create_account(&app, "bob", "Bob").unwrap();
        let bob = app.local_actor("bob").unwrap().unwrap();
        set_admin(&app, alice.id, true, false).unwrap();
        let (admin, other) = (bearer(&app.issue_token(alice.id, WEB_SESSION).unwrap()), bearer(&app.issue_token(bob.id, WEB_SESSION).unwrap()));
        let run = |who: &HeaderMap, req: Value| {
            let (app, who) = (app.clone(), who.clone());
            async move { json_of(action(State(app), who, req.to_string().into()).await).await }
        };

        assert_eq!(json_of(overview(State(app.clone()), other.clone()).await).await.0, StatusCode::FORBIDDEN);
        assert_eq!(json_of(overview(State(app.clone()), HeaderMap::new()).await).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(run(&other, json!({ "action": "create_account", "username": "mallory" })).await.0, StatusCode::FORBIDDEN);

        assert_eq!(run(&admin, json!({ "action": "create_account", "username": "carol", "name": "Carol" })).await.0, StatusCode::OK);
        assert_eq!(run(&admin, json!({ "action": "create_account", "username": "carol" })).await.0, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(run(&admin, json!({ "action": "create_account", "username": "../etc" })).await.0, StatusCode::UNPROCESSABLE_ENTITY);
        let bob_id = bob.id.to_string();
        assert_eq!(run(&admin, json!({ "action": "set_password", "account": bob_id, "password": "short" })).await.0, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(run(&admin, json!({ "action": "set_password", "account": bob_id, "password": "long enough now" })).await.0, StatusCode::OK);
        assert!(api::authenticate(&app, &other).is_err(), "a password reset signs that account's browsers out");
        assert_eq!(run(&admin, json!({ "action": "add_email", "account": bob_id, "email": "bob@example.com" })).await.0, StatusCode::OK);
        let (_, made) = run(&admin, json!({ "action": "create_token", "account": bob_id, "label": "skydesk" })).await;
        assert!(api::authenticate(&app, &bearer(made["token"].as_str().unwrap())).is_ok());

        let (_, seen) = json_of(overview(State(app.clone()), admin.clone()).await).await;
        let bob_seen = seen["accounts"].as_array().unwrap().iter().find(|a| a["username"] == "bob").unwrap().clone();
        assert_eq!(bob_seen["emails"], json!(["bob@example.com"]));
        assert_eq!(bob_seen["has_password"], true);
        assert_eq!(bob_seen["tokens"][0]["label"], "skydesk");
        assert!(!seen.to_string().contains("PRIVATE KEY") && !seen.to_string().contains("argon2"));

        assert_eq!(run(&admin, json!({ "action": "revoke_token", "account": bob_id, "label": "skydesk" })).await.1["revoked"], 1);
        // The only admin cannot remove their own admin from the web.
        assert_eq!(run(&admin, json!({ "action": "set_admin", "account": alice.id.to_string(), "admin": false })).await.0, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(run(&admin, json!({ "action": "set_admin", "account": bob_id, "admin": true })).await.0, StatusCode::OK);
        assert_eq!(run(&admin, json!({ "action": "set_admin", "account": alice.id.to_string(), "admin": false })).await.0, StatusCode::OK);
        assert_eq!(run(&admin, json!({ "action": "create_account", "username": "dave" })).await.0, StatusCode::FORBIDDEN);
    }
}
