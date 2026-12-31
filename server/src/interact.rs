//! Sends a visitor from another server back there to follow, boost, like or reply.
//!
//! The visitor names their server and this finds the page on it that takes a post or an
//! account by address, the way Mastodon's own "enter your server" box does. The browser fills
//! in the address itself.
//!
//! Anyone can ask, so what one question makes this server do is kept small: at most three
//! short requests to fixed paths on a public host, and only a few questions at a time.

use crate::api::error;
use crate::{safe_url, App};
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, LazyLock};
use std::time::Duration;
use tokio::sync::Semaphore;

const SUBSCRIBE: &str = "http://ostatus.org/schema/1.0/subscribe";
const PATIENCE: Duration = Duration::from_secs(8);
const MOST_BYTES: usize = 64 * 1024;

static AT_ONCE: Semaphore = Semaphore::const_new(8);
static HTTP: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .user_agent(concat!("ministodon/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(5))
        // A domain may keep its accounts on another host, but never a private one.
        .redirect(reqwest::redirect::Policy::custom(|hop| {
            if hop.previous().len() > 3 || safe_url(hop.url().as_str()).is_err() {
                hop.stop()
            } else {
                hop.follow()
            }
        }))
        .build()
        .expect("an HTTP client")
});

/// Reads what people type: `example.social`, `@me@example.social` or a link to their profile.
fn typed_server(typed: &str) -> Option<(Option<String>, String)> {
    let typed = typed.trim();
    let typed = typed.strip_prefix("https://").or_else(|| typed.strip_prefix("http://")).unwrap_or(typed);
    let typed = typed.split(['/', '?', '#']).next()?;
    let (user, host) = match typed.trim_start_matches('@').rsplit_once('@') {
        Some((user, host)) => (Some(user), host),
        None => (None, typed.trim_start_matches('@')),
    };
    let user = match user {
        Some(u) if !u.is_empty() && u.chars().all(|c| c.is_alphanumeric() || "_.-".contains(c)) => Some(u.to_string()),
        Some(_) => return None,
        None => None,
    };
    let host = safe_url(&format!("https://{host}/")).ok()?.host_str()?.to_string();
    Some((user, host))
}

/// The page address in a WebFinger answer, with `{uri}` where the post or account goes.
fn subscribe_template(doc: &Value) -> Option<String> {
    let links = doc["links"].as_array()?;
    let template = links.iter().find(|l| l["rel"] == SUBSCRIBE)?["template"].as_str()?;
    let usable = template.contains("{uri}") && safe_url(&template.replace("{uri}", "x")).is_ok();
    usable.then(|| template.to_string())
}

/// `Err` when the host did not answer at all, `Ok(None)` when the answer was not JSON.
async fn get_json(url: &str) -> Result<Option<Value>, ()> {
    let mut res = HTTP.get(url).header("accept", "application/jrd+json, application/json").send().await.map_err(|_| ())?;
    if !res.status().is_success() {
        return Ok(None);
    }
    let mut body = Vec::new();
    while let Some(chunk) = res.chunk().await.map_err(|_| ())? {
        body.extend_from_slice(&chunk);
        if body.len() > MOST_BYTES {
            return Ok(None);
        }
    }
    Ok(serde_json::from_slice(&body).ok())
}

async fn find_template(user: Option<&str>, host: &str) -> Result<Option<String>, ()> {
    let finger = format!("https://{host}/.well-known/webfinger?resource=");
    let account = user.map(|user| format!("{finger}acct:{user}@{host}"));
    for url in account.into_iter().chain([format!("{finger}https://{host}/")]) {
        if let Some(template) = get_json(&url).await?.as_ref().and_then(subscribe_template) {
            return Ok(Some(template));
        }
    }
    // Fediverse servers that do not say where the page is mostly have it where Mastodon does.
    let info = get_json(&format!("https://{host}/.well-known/nodeinfo")).await?;
    Ok(info.filter(|i| i["links"].is_array()).map(|_| mastodon_page(host)))
}

fn mastodon_page(host: &str) -> String {
    format!("https://{host}/authorize_interaction?uri={{uri}}")
}

/// `GET /api/ministodon/interact?server=…` answers `{server, template}`.
pub async fn interact(State(app): State<Arc<App>>, Query(q): Query<HashMap<String, String>>) -> Response {
    let Some((user, host)) = typed_server(q.get("server").map(String::as_str).unwrap_or("")) else {
        return error(StatusCode::UNPROCESSABLE_ENTITY, "Enter a server such as mastodon.social, or your full handle.");
    };
    let found = |template: String| axum::Json(json!({ "server": host, "template": template })).into_response();
    if host.eq_ignore_ascii_case(&app.domain) {
        return found(mastodon_page(&host));
    }
    let Ok(_turn) = AT_ONCE.try_acquire() else {
        return error(StatusCode::SERVICE_UNAVAILABLE, "Too many people are doing this right now. Try again in a moment.");
    };
    match tokio::time::timeout(PATIENCE, find_template(user.as_deref(), &host)).await {
        Ok(Ok(Some(template))) => found(template),
        Ok(Ok(None)) => error(StatusCode::UNPROCESSABLE_ENTITY, format!("{host} is not a Mastodon or other fediverse server.")),
        Ok(Err(())) | Err(_) => error(StatusCode::BAD_GATEWAY, format!("Could not reach {host}. Check the spelling.")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_server_is_read_from_whatever_people_type() {
        let bob = |host: &str| Some((Some("bob".to_string()), host.to_string()));
        let bare = |host: &str| Some((None, host.to_string()));
        assert_eq!(typed_server(" Mastodon.Social "), bare("mastodon.social"));
        assert_eq!(typed_server("@bob@mastodon.social"), bob("mastodon.social"));
        assert_eq!(typed_server("bob@mastodon.social"), bob("mastodon.social"));
        assert_eq!(typed_server("https://mastodon.social/@bob"), bare("mastodon.social"));
        for bad in ["", "bob", "@bob", "localhost", "127.0.0.1", "bob@10.0.0.1", "a.example:8080", "b&x=1@a.example", "metadata.google.internal"] {
            assert_eq!(typed_server(bad), None, "{bad}");
        }
    }

    #[test]
    fn only_a_public_web_page_is_accepted_from_the_other_server() {
        let doc = |template: &str| json!({ "links": [{ "rel": "self", "href": "https://a.example/x" }, { "rel": SUBSCRIBE, "template": template }] });
        let good = "https://a.example/authorize_interaction?uri={uri}";
        assert_eq!(subscribe_template(&doc(good)), Some(good.to_string()));
        for bad in ["javascript:alert('{uri}')", "http://a.example/?uri={uri}", "https://a.example/", "https://127.0.0.1/?uri={uri}"] {
            assert_eq!(subscribe_template(&doc(bad)), None, "{bad}");
        }
        assert_eq!(subscribe_template(&json!({ "subject": "x" })), None);
    }
}
