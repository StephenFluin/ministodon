//! Turns the plain text of a post into the HTML that federates: paragraphs, links,
//! hashtags and mentions, in the markup Mastodon itself produces.

use regex::Regex;
use std::collections::HashMap;
use std::sync::OnceLock;

pub fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn pattern() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r#"(?P<url>https?://[^\s<>"]+)|(?P<mention>@[A-Za-z0-9_]+@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)+)|(?P<tag>#[\p{L}\p{N}_]+)"#,
        )
        .unwrap()
    })
}

/// A mention or hashtag only counts at the start of a word, so `a@b@c.d` and `x#y` stay text.
fn starts_word(text: &str, at: usize) -> bool {
    text[..at].chars().next_back().is_none_or(|c| !(c.is_alphanumeric() || c == '_' || c == '/' || c == '@' || c == '#'))
}

/// `(user, domain)` for every `@user@domain` in the text, lowercased, without duplicates.
pub fn find_mentions(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for m in pattern().captures_iter(text).filter_map(|c| c.name("mention")) {
        if !starts_word(text, m.start()) {
            continue;
        }
        let (user, domain) = m.as_str()[1..].split_once('@').unwrap();
        let pair = (user.to_lowercase(), domain.trim_end_matches('.').to_lowercase());
        if !out.contains(&pair) {
            out.push(pair);
        }
    }
    out
}

pub struct Formatted {
    pub html: String,
    pub hashtags: Vec<String>,
}

/// `mentions` maps `user@domain` (lowercase) to that account's profile address. A mention that
/// is not in the map could not be found, and is left as plain text.
pub fn format(text: &str, base: &str, mentions: &HashMap<String, String>) -> Formatted {
    let mut hashtags = Vec::new();
    let mut html = String::new();
    for paragraph in text.replace("\r\n", "\n").split("\n\n").map(str::trim).filter(|p| !p.is_empty()) {
        html.push_str("<p>");
        let mut last = 0;
        for caps in pattern().captures_iter(paragraph) {
            let m = caps.get(0).unwrap();
            let mut end = m.end();
            let replacement = if caps.name("url").is_some() {
                // Sentence punctuation after a link is not part of it.
                let mut url = m.as_str();
                while let Some(c) = url.chars().next_back() {
                    let unbalanced = c == ')' && url.matches('(').count() < url.matches(')').count();
                    if matches!(c, '.' | ',' | ';' | ':' | '!' | '?' | '\'') || unbalanced {
                        url = &url[..url.len() - c.len_utf8()];
                    } else {
                        break;
                    }
                }
                end = m.start() + url.len();
                let shown = url.split_once("://").map_or(url, |(_, rest)| rest);
                Some(format!(
                    r#"<a href="{}" target="_blank" rel="nofollow noopener noreferrer">{}</a>"#,
                    escape_html(url),
                    escape_html(shown)
                ))
            } else if !starts_word(paragraph, m.start()) {
                None
            } else if caps.name("mention").is_some() {
                let handle = m.as_str()[1..].trim_end_matches('.').to_lowercase();
                end = m.start() + 1 + handle.len();
                mentions.get(&handle).map(|href| {
                    let user = handle.split('@').next().unwrap();
                    format!(r#"<span class="h-card"><a href="{}" class="u-url mention">@<span>{user}</span></a></span>"#, escape_html(href))
                })
            } else {
                let tag = &m.as_str()[1..];
                // A bare number such as "#1" is not a hashtag.
                (!tag.chars().all(|c| c.is_numeric())).then(|| {
                    if !hashtags.iter().any(|t: &String| t.eq_ignore_ascii_case(tag)) {
                        hashtags.push(tag.to_string());
                    }
                    format!(r#"<a href="{base}/tags/{}" class="mention hashtag" rel="tag">#<span>{tag}</span></a>"#, tag.to_lowercase())
                })
            };
            if let Some(replacement) = replacement {
                html.push_str(&escape_html(&paragraph[last..m.start()]).replace('\n', "<br>"));
                html.push_str(&replacement);
                last = end;
            }
        }
        html.push_str(&escape_html(&paragraph[last..]).replace('\n', "<br>"));
        html.push_str("</p>");
    }
    Formatted { html, hashtags }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(text: &str) -> Formatted {
        format(text, "https://x.test", &HashMap::new())
    }

    #[test]
    fn paragraphs_breaks_and_escaping() {
        assert_eq!(plain("a <b>\nc\n\nd & e").html, "<p>a &lt;b&gt;<br>c</p><p>d &amp; e</p>");
    }

    #[test]
    fn links_drop_trailing_punctuation() {
        let f = plain("See https://example.com/a_(b)?q=1. Also (https://example.com/x).");
        assert!(f.html.contains(r#"href="https://example.com/a_(b)?q=1""#), "{}", f.html);
        assert!(f.html.contains(r#">example.com/x</a>)."#), "{}", f.html);
    }

    #[test]
    fn hashtags_link_and_are_listed_once() {
        let f = plain("#Angular is #1 at #angular, see page#top");
        assert_eq!(f.hashtags, vec!["Angular"]);
        assert!(f.html.contains(r#"<a href="https://x.test/tags/angular" class="mention hashtag" rel="tag">#<span>Angular</span></a>"#));
        assert!(f.html.contains("is #1 at"));
        assert!(f.html.contains("page#top"));
    }

    #[test]
    fn known_mentions_link_and_unknown_ones_stay_text() {
        assert_eq!(find_mentions("hi @Bob@Example.com. and @bob@example.com, not a@b@c.d"), vec![("bob".into(), "example.com".into())]);
        let known = HashMap::from([("bob@example.com".to_string(), "https://example.com/@bob".to_string())]);
        let f = format("hi @Bob@example.com. and @eve@nowhere.test", "https://x.test", &known);
        assert!(f.html.contains(r#"<a href="https://example.com/@bob" class="u-url mention">@<span>bob</span></a></span>."#), "{}", f.html);
        assert!(f.html.contains("and @eve@nowhere.test"));
    }
}
