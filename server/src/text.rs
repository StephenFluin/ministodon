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

/// Makes HTML from another server safe to show: a short list of harmless tags, no attributes
/// except links to http(s) addresses, and nothing from inside script or style.
pub fn sanitize(html: &str) -> String {
    const KEEP: &[&str] = &["p", "br", "a", "span", "strong", "b", "em", "i", "u", "s", "del", "code", "pre", "blockquote", "ul", "ol", "li"];
    static HREF: OnceLock<Regex> = OnceLock::new();
    let href = HREF.get_or_init(|| Regex::new(r#"(?is)\shref\s*=\s*(?:"([^"]*)"|'([^']*)')"#).unwrap());
    let mut out = String::new();
    // Open tags: what the source called it, and what was written for it.
    let mut open: Vec<(String, &str)> = Vec::new();
    let mut rest = html;
    while let Some(at) = rest.find('<') {
        out.push_str(&rest[..at].replace('>', "&gt;"));
        rest = &rest[at..];
        // A lone "<" in running text is just a character.
        if !rest[1..].starts_with(|c: char| c.is_ascii_alphabetic() || c == '/' || c == '!') {
            out.push_str("&lt;");
            rest = &rest[1..];
            continue;
        }
        let Some(end) = rest.find('>') else {
            out.push_str(&escape_html(rest));
            rest = "";
            break;
        };
        let tag = &rest[1..end];
        rest = &rest[end + 1..];
        let closing = tag.starts_with('/');
        let name: String = tag.trim_start_matches('/').chars().take_while(|c| c.is_ascii_alphanumeric()).collect::<String>().to_lowercase();
        if name == "script" || name == "style" {
            if !closing {
                let close = format!("</{name}");
                rest = match rest.to_ascii_lowercase().find(&close) {
                    Some(i) => rest[i..].find('>').map(|j| &rest[i + j + 1..]).unwrap_or(""),
                    None => "",
                };
            }
            continue;
        }
        if closing {
            if let Some(depth) = open.iter().rposition(|(source, _)| *source == name) {
                for (_, written) in open.drain(depth..).rev() {
                    out.push_str(&format!("</{written}>"));
                }
            }
            continue;
        }
        let Some(kept) = KEEP.iter().find(|k| **k == name) else { continue };
        match *kept {
            "br" => out.push_str("<br>"),
            "a" => {
                let target = href.captures(tag).and_then(|c| c.get(1).or(c.get(2))).map(|m| m.as_str().trim().replace("&amp;", "&"));
                match target.filter(|t| t.starts_with("https://") || t.starts_with("http://")) {
                    Some(target) => {
                        out.push_str(&format!(r#"<a href="{}" rel="nofollow noopener noreferrer" target="_blank">"#, escape_html(&target)));
                        open.push((name, "a"));
                    }
                    None => {
                        out.push_str("<span>");
                        open.push((name, "span"));
                    }
                }
            }
            kept => {
                out.push_str(&format!("<{kept}>"));
                open.push((name, kept));
            }
        }
    }
    out.push_str(&rest.replace('>', "&gt;"));
    for (_, written) in open.into_iter().rev() {
        out.push_str(&format!("</{written}>"));
    }
    out
}

#[cfg(test)]
mod sanitize_tests {
    use super::sanitize;

    #[test]
    fn other_servers_html_keeps_its_shape_and_loses_anything_that_runs() {
        assert_eq!(
            sanitize(r#"<p>Hi <a href="https://a.example/x?a=1&amp;b=2" class="mention" onclick="x()">there</a><br/>ok</p>"#),
            r#"<p>Hi <a href="https://a.example/x?a=1&amp;b=2" rel="nofollow noopener noreferrer" target="_blank">there</a><br>ok</p>"#
        );
        assert_eq!(sanitize(r#"<p>a<script>alert(1)</script>b<STYLE>p{}</STYLE>c</p>"#), "<p>abc</p>");
        assert_eq!(sanitize(r#"<a href="javascript:alert(1)">x</a><img src=x onerror=y><iframe src="https://e.example">"#), "<span>x</span>");
        assert_eq!(sanitize("<p><b>unclosed <i>tags"), "<p><b>unclosed <i>tags</i></b></p>");
        assert_eq!(sanitize("1 < 2 and <p>x</b></p></p>"), "1 &lt; 2 and <p>x</p>");
        assert_eq!(sanitize(r#"<a href='https://e.example/"><svg onload=x>'>y</a>"#).matches('<').count(), 2);
    }
}
