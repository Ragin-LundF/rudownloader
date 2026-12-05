use std::collections::HashSet;

use linkify::{LinkFinder, LinkKind};
use url::Url;

use crate::normalized;

/// All http(s) URLs in pasted text or HTML, in order of appearance, each once (02 B5).
/// Bare `www.` hosts count as `http://`; `href`/`src` values are found like any other text.
pub fn extract_urls(text: &str) -> Vec<Url> {
    let text = decode_entities(text);
    let mut finder = LinkFinder::new();
    finder.kinds(&[LinkKind::Url]).url_must_have_scheme(false);
    let mut seen = HashSet::new();
    finder
        .links(&text)
        .filter_map(|link| http_url(link.as_str()))
        .filter(|url| seen.insert(normalized(url)))
        .collect()
}

fn http_url(candidate: &str) -> Option<Url> {
    let lower = candidate.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        Url::parse(candidate).ok()
    } else if lower.starts_with("www.") {
        Url::parse(&format!("http://{candidate}")).ok()
    } else {
        None
    }
}

/// shortcut: only the entities that show up in and around URLs; add a full table if pages need more.
fn decode_entities(text: &str) -> String {
    text.replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&#38;", "&")
        .replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_urls_in_text_and_html() {
        let cases: [(&str, &str, &[&str]); 9] = [
            (
                "plain",
                "see https://a.example/file.zip and http://b.example/x?y=1 here",
                &["https://a.example/file.zip", "http://b.example/x?y=1"],
            ),
            (
                "one per line",
                "https://a.example/1\r\nhttps://a.example/2\n",
                &["https://a.example/1", "https://a.example/2"],
            ),
            (
                "trailing punctuation",
                "Get https://a.example/f.zip. Or (https://a.example/g.zip), \"https://a.example/h.zip\"!",
                &[
                    "https://a.example/f.zip",
                    "https://a.example/g.zip",
                    "https://a.example/h.zip",
                ],
            ),
            (
                "balanced parentheses stay",
                "https://en.example/wiki/Rust_(language);",
                &["https://en.example/wiki/Rust_(language)"],
            ),
            (
                "duplicates",
                "https://a.example/x https://A.EXAMPLE/x https://a.example/x#top https://a.example/y",
                &["https://a.example/x", "https://a.example/y"],
            ),
            (
                "bare www host",
                "visit www.example.com/dl now",
                &["http://www.example.com/dl"],
            ),
            (
                "html attributes and entities",
                r#"<a href="https://a.example/d?id=1&amp;k=2">x</a><img src='https://a.example/i.png'>"#,
                &["https://a.example/d?id=1&k=2", "https://a.example/i.png"],
            ),
            (
                "other schemes and bare domains are ignored",
                "ftp://a.example/f mailto:me@a.example example.com/x file:///etc/passwd",
                &[],
            ),
            ("no urls", "nothing to see", &[]),
        ];

        for (name, text, expected) in cases {
            let found: Vec<String> = extract_urls(text).iter().map(Url::to_string).collect();
            assert_eq!(found, expected, "{name}");
        }
    }
}
