//! Link previews: a card with the title, description and picture of a page a post links to.
//!
//! Only sites on a list the admin keeps are ever contacted, redirects included, so a post
//! from elsewhere cannot make this server fetch whatever it names. Nothing is fetched ahead
//! of time: a page is read when someone has a post that links to it on screen, and then kept.

use crate::api::{self, error};
use crate::reading::proxied;
use crate::{failure, safe_url, unix, App};
use anyhow::{bail, Context, Result};
use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use regex::Regex;
use reqwest::Url;
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, LazyLock};
use std::time::Duration;
use tokio::sync::Semaphore;

const DAY: i64 = 86_400;
/// How long a card is shown before the page is read again, and how long a page without one
/// is left alone.
const FRESH: i64 = 30 * DAY;
const RETRY: i64 = DAY;
/// Cards nobody has needed for this long are dropped.
pub const KEEP: i64 = 90 * DAY;
/// YouTube puts its preview tags nearly a megabyte into the page.
const MOST_BYTES: usize = 2 * 1024 * 1024;
const MOST_HOPS: usize = 5;

static AT_ONCE: Semaphore = Semaphore::const_new(4);
static HTTP: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .user_agent(concat!("ministodon/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(10))
        // Followed by hand, so that every hop is checked against the list.
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("an HTTP client")
});

// ---- The list of sites ----

/// The site in what an admin typed: `github.com`, or any address on it.
fn typed_site(typed: &str) -> Result<String> {
    let typed = typed.trim().to_lowercase();
    let typed = typed.strip_prefix("https://").or(typed.strip_prefix("http://")).unwrap_or(&typed);
    let host = typed.split(['/', '?', '#']).next().unwrap_or("");
    let host = host.strip_prefix("www.").unwrap_or(host);
    let site = safe_url(&format!("https://{host}/")).ok().filter(|u| u.username().is_empty() && u.password().is_none());
    site.and_then(|u| u.host_str().map(str::to_string)).context("enter a site such as github.com")
}

pub fn sites(app: &App) -> Result<Vec<String>> {
    let db = app.db.lock().unwrap();
    let mut q = db.prepare("SELECT host FROM preview_sites ORDER BY host")?;
    let list = q.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    Ok(list)
}

/// Returns the site as it was added.
pub fn add_site(app: &App, typed: &str) -> Result<String> {
    let host = typed_site(typed)?;
    app.db.lock().unwrap().execute("INSERT OR IGNORE INTO preview_sites (host) VALUES (?1)", params![host])?;
    Ok(host)
}

pub fn remove_site(app: &App, typed: &str) -> Result<()> {
    if app.db.lock().unwrap().execute("DELETE FROM preview_sites WHERE host = ?1", params![typed_site(typed)?])? == 0 {
        bail!("{typed} is not on the list");
    }
    Ok(())
}

/// A listed site stands for its subdomains too.
fn listed(sites: &[String], url: &Url) -> bool {
    let host = url.host_str().unwrap_or("");
    sites.iter().any(|s| host == s || host.strip_suffix(s.as_str()).is_some_and(|rest| rest.ends_with('.')))
}

// ---- Which page a post's card is about ----

/// The first link in a post's HTML to a listed site, leaving out mentions and hashtags.
fn link_in(html: &str, sites: &[String]) -> Option<Url> {
    static LINK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"<a ([^>]*)>"#).unwrap());
    static HREF: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"href="([^"]*)""#).unwrap());
    if sites.is_empty() {
        return None;
    }
    LINK.captures_iter(html).filter(|a| !a[1].contains("mention") || !a[1].contains("class=")).find_map(|a| {
        let mut url = safe_url(&plain(&HREF.captures(&a[1])?[1])).ok()?;
        url.set_fragment(None);
        listed(sites, &url).then_some(url)
    })
}

/// Adds `card`, and `card_waiting` when viewing the post should have the page read.
pub fn add_to(app: &App, post: &mut Value, html: &str, has_media: bool) {
    let found = || -> Result<(Value, bool)> {
        let link = if has_media { None } else { link_in(html, &sites(app)?) };
        match link {
            Some(url) => stored(app, &url),
            None => Ok((Value::Null, false)),
        }
    };
    let (card, waiting) = found().unwrap_or_else(|e| {
        eprintln!("could not read a link preview: {e:#}");
        (Value::Null, false)
    });
    post["card"] = card;
    post["card_waiting"] = json!(waiting);
}

/// The card kept for a page, and whether the page should be read (again).
fn stored(app: &App, url: &Url) -> Result<(Value, bool)> {
    let row: Option<(String, String, String, i64)> = app
        .db
        .lock()
        .unwrap()
        .query_row("SELECT title, description, image, fetched_at FROM cards WHERE url = ?1", params![url.as_str()], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .optional()?;
    let Some((title, description, image, at)) = row else { return Ok((Value::Null, true)) };
    let age = unix() - at;
    if title.is_empty() {
        return Ok((Value::Null, age > RETRY));
    }
    let image = if image.is_empty() { Value::Null } else { json!(format!("{}{}", app.base(), proxied(&image))) };
    let host = url.host_str().unwrap_or("");
    let card = json!({
        "url": url.as_str(), "title": title, "description": description, "type": "link", "image": image,
        "provider_name": host.strip_prefix("www.").unwrap_or(host), "provider_url": "", "author_name": "", "author_url": "",
        "html": "", "width": 0, "height": 0, "embed_url": "", "blurhash": null,
    });
    Ok((card, age > FRESH))
}

// ---- Reading a page ----

#[derive(Debug, PartialEq)]
struct Page {
    title: String,
    description: String,
    image: String,
}

/// Turns HTML character references into the characters they stand for.
fn plain(text: &str) -> String {
    static REFERENCE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"&(#[0-9]{1,7}|#[xX][0-9a-fA-F]{1,6}|[a-zA-Z]{2,8});").unwrap());
    REFERENCE
        .replace_all(text, |c: &regex::Captures| {
            let name = &c[1];
            let code = match name.strip_prefix('#') {
                Some(n) => n.strip_prefix(['x', 'X']).map_or_else(|| n.parse().ok(), |hex| u32::from_str_radix(hex, 16).ok()).and_then(char::from_u32),
                None => match name {
                    "amp" => Some('&'),
                    "lt" => Some('<'),
                    "gt" => Some('>'),
                    "quot" => Some('"'),
                    "apos" => Some('\''),
                    "nbsp" => Some(' '),
                    "ndash" => Some('–'),
                    "mdash" => Some('—'),
                    "hellip" => Some('…'),
                    "lsquo" => Some('‘'),
                    "rsquo" => Some('’'),
                    "ldquo" => Some('“'),
                    "rdquo" => Some('”'),
                    "middot" => Some('·'),
                    _ => None,
                },
            };
            code.map_or_else(|| c[0].to_string(), String::from)
        })
        .into_owned()
}

/// One line of plain text, cut at `most` characters.
fn line(text: &str, most: usize) -> String {
    let text = plain(text).split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() <= most {
        return text;
    }
    format!("{}…", text.chars().take(most).collect::<String>().trim_end())
}

/// What a page says about itself, from its Open Graph tags or what comes closest.
fn read_page(html: &str, url: &Url) -> Option<Page> {
    static META: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?i)<meta\s(?:[^>"']|"[^"]*"|'[^']*')*>"#).unwrap());
    static ATTRIBUTE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"([a-zA-Z:-]+)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'>]+))"#).unwrap());
    static TITLE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?is)<title[^>]*>(.*?)</title>").unwrap());
    let mut tags: HashMap<String, String> = HashMap::new();
    for tag in META.find_iter(html) {
        let (mut name, mut content) = (None, None);
        for a in ATTRIBUTE.captures_iter(tag.as_str()) {
            let value = a.get(2).or(a.get(3)).or(a.get(4)).map_or("", |m| m.as_str());
            match a[1].to_lowercase().as_str() {
                "property" | "name" => name = Some(value.to_lowercase()),
                "content" => content = Some(value.to_string()),
                _ => {}
            }
        }
        if let (Some(name), Some(content)) = (name, content) {
            if !content.trim().is_empty() {
                tags.entry(name).or_insert(content);
            }
        }
    }
    let first = |names: &[&str]| names.iter().find_map(|n| tags.get(*n)).cloned();
    let title = first(&["og:title", "twitter:title"]).or_else(|| TITLE.captures(html).map(|c| c[1].to_string()))?;
    let title = line(&title, 200);
    let image = first(&["og:image:secure_url", "og:image", "og:image:url", "twitter:image"])
        .and_then(|i| url.join(plain(&i).trim()).ok())
        .filter(|i| safe_url(i.as_str()).is_ok());
    (!title.is_empty()).then(|| Page {
        title,
        description: line(&first(&["og:description", "twitter:description", "description"]).unwrap_or_default(), 300),
        image: image.map(String::from).unwrap_or_default(),
    })
}

/// Where a redirect leads, if that is still on the list.
fn next_hop(from: &Url, location: &str, sites: &[String]) -> Result<Url> {
    let to = safe_url(from.join(location).context("bad redirect")?.as_str())?;
    if !listed(sites, &to) {
        bail!("{from} leads to {}, which is not on the list", to.host_str().unwrap_or(""));
    }
    Ok(to)
}

async fn fetch(link: &Url, sites: &[String]) -> Result<Page> {
    let mut url = link.clone();
    for _ in 0..MOST_HOPS {
        let mut res = HTTP.get(url.clone()).header("accept", "text/html").send().await?;
        if res.status().is_redirection() {
            let location = res.headers().get(header::LOCATION).and_then(|v| v.to_str().ok()).context("a redirect to nowhere")?;
            url = next_hop(&url, location, sites)?;
            continue;
        }
        let kind = res.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("").to_lowercase();
        if !res.status().is_success() || !kind.starts_with("text/html") {
            bail!("{url} answered {} {kind}", res.status());
        }
        let mut body = Vec::new();
        while let Some(chunk) = res.chunk().await? {
            body.extend_from_slice(&chunk);
            if body.len() >= MOST_BYTES {
                break;
            }
        }
        return read_page(&String::from_utf8_lossy(&body), &url).with_context(|| format!("{url} has no title"));
    }
    bail!("{link} redirects too often")
}

/// Keeps what was read. A page that fails keeps the card it had, if any.
fn keep(app: &App, url: &Url, page: Result<Page>) -> Result<()> {
    let page = page.unwrap_or_else(|e| {
        eprintln!("no link preview: {e:#}");
        Page { title: String::new(), description: String::new(), image: String::new() }
    });
    let db = app.db.lock().unwrap();
    db.execute(
        "INSERT INTO cards (url, title, description, image, fetched_at) VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT (url) DO UPDATE SET fetched_at = ?5,
           title = iif(?2 = '', title, ?2), description = iif(?2 = '', description, ?3), image = iif(?2 = '', image, ?4)",
        params![url.as_str(), page.title, page.description, page.image, unix()],
    )?;
    if !page.image.is_empty() {
        db.execute("INSERT OR IGNORE INTO remote_media (url) VALUES (?1)", params![page.image])?;
    }
    Ok(())
}

/// The HTML of a post this reader may see, and whether it has media. Visitors see what the
/// public pages show; everything else needs a signed-in account.
fn readable(app: &App, uri: &str, signed_in: bool) -> Result<Option<(String, bool)>> {
    if let Some(id) = app.local_post_id(uri) {
        return Ok(match app.post(&id)? {
            Some(p) => Some((p.content, !app.attachments(&id)?.is_empty())),
            None => None,
        });
    }
    let row = app.db.lock().unwrap().query_row(
        "SELECT content, attachments != '[]' FROM remote_posts WHERE uri = ?1 AND (public = 1 OR ?2)",
        params![uri, signed_in],
        |r| Ok((r.get(0)?, r.get(1)?)),
    );
    Ok(row.optional()?)
}

/// `GET /api/ministodon/card?uri=<a post>` answers `{card}`. The web app asks when a post
/// whose card is waiting comes on screen. It names the post, not the page, so this only ever
/// reads pages that stored posts link to.
pub async fn card(State(app): State<Arc<App>>, headers: HeaderMap, Query(q): Query<HashMap<String, String>>) -> Response {
    let signed_in = api::authenticate(&app, &headers).is_ok();
    let uri = q.get("uri").map(String::as_str).unwrap_or("");
    let answer = async {
        let sites = sites(&app)?;
        let Some(url) = readable(&app, uri, signed_in)?.filter(|(_, media)| !media).and_then(|(html, _)| link_in(&html, &sites)) else {
            return Ok(Value::Null);
        };
        if stored(&app, &url)?.1 {
            let _turn = AT_ONCE.acquire().await?;
            // Someone else may have had it read while this waited.
            if stored(&app, &url)?.1 {
                let page = fetch(&url, &sites).await;
                keep(&app, &url, page)?;
            }
        }
        Ok::<_, anyhow::Error>(stored(&app, &url)?.0)
    };
    match tokio::time::timeout(Duration::from_secs(30), answer).await {
        Ok(Ok(card)) => axum::Json(json!({ "card": card })).into_response(),
        Ok(Err(e)) => failure(e),
        Err(_) => error(StatusCode::GATEWAY_TIMEOUT, "That page did not answer in time."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::test_app;
    use crate::NewPost;

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn only_listed_sites_and_their_subdomains_count_even_after_a_redirect() {
        let (app, _) = test_app();
        assert_eq!(add_site(&app, " https://www.GitHub.com/StephenFluin ").unwrap(), "github.com");
        assert_eq!(add_site(&app, "youtu.be").unwrap(), "youtu.be");
        for bad in ["", "github", "localhost", "10.0.0.1", "a.example:8080", "me@a.example"] {
            assert!(add_site(&app, bad).is_err(), "{bad}");
        }
        let list = sites(&app).unwrap();
        assert_eq!(list, ["github.com", "youtu.be"]);
        for (link, yes) in [
            ("https://github.com/a", true),
            ("https://gist.github.com/a", true),
            ("https://notgithub.com/a", false),
            ("https://github.com.evil.example/a", false),
        ] {
            assert_eq!(listed(&list, &url(link)), yes, "{link}");
        }
        let from = url("https://github.com/a/b");
        assert_eq!(next_hop(&from, "/c", &list).unwrap().as_str(), "https://github.com/c");
        for bad in ["https://evil.example/", "http://github.com/", "http://10.0.0.1/", "file:///etc/passwd"] {
            assert!(next_hop(&from, bad, &list).is_err(), "{bad}");
        }
        remove_site(&app, "github.com").unwrap();
        assert!(remove_site(&app, "github.com").is_err());
        assert_eq!(sites(&app).unwrap(), ["youtu.be"]);
    }

    #[test]
    fn the_card_is_about_the_first_listed_link_that_is_not_a_mention() {
        let list = vec!["a.example".to_string()];
        let html = r#"<p><a href="https://a.example/@bob" class="mention">@bob</a> <a href="https://b.example/">b</a>
            <a href="https://a.example/x?p=1&amp;q=2#part" rel="nofollow">x</a> <a href="https://a.example/y">y</a></p>"#;
        assert_eq!(link_in(html, &list).unwrap().as_str(), "https://a.example/x?p=1&q=2");
        assert!(link_in(html, &[]).is_none());
        assert!(link_in("<p>https://a.example/ as text</p>", &list).is_none());
    }

    #[test]
    fn a_page_is_read_from_its_preview_tags_or_its_title() {
        let at = url("https://a.example/blog/post");
        let page = read_page(
            r#"<head><title>Plain</title><meta content="Tom &amp; Jerry&#39;s > &quot;x&quot;" property="og:title"><META NAME='description' CONTENT='From
               the page'><meta property=og:image content=/img/a.png></head>"#,
            &at,
        );
        assert_eq!(
            page,
            Some(Page { title: r#"Tom & Jerry's > "x""#.into(), description: "From the page".into(), image: "https://a.example/img/a.png".into() })
        );
        let page = read_page(r#"<title> Only a title </title><meta property="og:image" content="http://10.0.0.1/a.png">"#, &at).unwrap();
        assert_eq!((page.title.as_str(), page.image.as_str()), ("Only a title", ""));
        assert_eq!(read_page("<p>nothing</p>", &at), None);
        assert_eq!(line(&"é".repeat(400), 300).chars().count(), 301);
    }

    #[tokio::test]
    async fn a_card_waits_until_the_page_is_read_and_goes_when_its_site_does() {
        let (app, alice) = test_app();
        let (post, _) = app.publish(&alice, NewPost { text: "See https://a.example/x".into(), ..Default::default() }).await.unwrap();
        let show = || api::status_entity(&app, &post).unwrap();
        assert_eq!((&show()["card"], &show()["card_waiting"]), (&Value::Null, &json!(false)));

        add_site(&app, "a.example").unwrap();
        assert_eq!((&show()["card"], &show()["card_waiting"]), (&Value::Null, &json!(true)));

        let page = url("https://a.example/x");
        keep(&app, &page, Ok(Page { title: "X".into(), description: "About X".into(), image: "https://img.example/x.png".into() })).unwrap();
        assert_eq!((&show()["card"]["title"], &show()["card_waiting"]), (&json!("X"), &json!(false)));
        assert_eq!(show()["card"]["image"], "https://mini.test/proxy/media?u=https%3A%2F%2Fimg.example%2Fx.png");

        // Old enough to read again; a failure then keeps what there was.
        app.db.lock().unwrap().execute("UPDATE cards SET fetched_at = 0", []).unwrap();
        assert_eq!((&show()["card"]["title"], &show()["card_waiting"]), (&json!("X"), &json!(true)));
        keep(&app, &page, Err(anyhow::anyhow!("down"))).unwrap();
        assert_eq!((&show()["card"]["title"], &show()["card_waiting"]), (&json!("X"), &json!(false)));

        remove_site(&app, "a.example").unwrap();
        assert_eq!((&show()["card"], &show()["card_waiting"]), (&Value::Null, &json!(false)));
    }

    #[test]
    fn visitors_cannot_have_links_in_private_posts_read() {
        let (app, _) = test_app();
        for (uri, public) in [("https://far.example/open", 1), ("https://far.example/closed", 0)] {
            app.db
                .lock()
                .unwrap()
                .execute("INSERT INTO remote_posts (uri, actor, content, created_at, fetched_at, public) VALUES (?1, 'x', 'hi', '', 0, ?2)", params![uri, public])
                .unwrap();
        }
        assert!(readable(&app, "https://far.example/open", false).unwrap().is_some());
        assert!(readable(&app, "https://far.example/closed", false).unwrap().is_none());
        assert!(readable(&app, "https://far.example/closed", true).unwrap().is_some());
        assert!(readable(&app, "https://far.example/unknown", true).unwrap().is_none());
    }
}
