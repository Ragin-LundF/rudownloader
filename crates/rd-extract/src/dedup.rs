use std::collections::HashSet;

use url::Url;

/// The form two URLs are compared in: parsing already unifies scheme/host case, default ports and dot
/// segments. The fragment never reaches the server, so it is dropped, except for single-page-app routes
/// (`#/v/1`, `#!/v/1`), which name different content.
pub fn normalized(url: &Url) -> Url {
    let mut url = url.clone();
    if !url
        .fragment()
        .is_some_and(|fragment| fragment.starts_with(['/', '!']))
    {
        url.set_fragment(None);
    }
    url
}

/// Splits `urls` into `(new, duplicates)` (R14). A URL is a duplicate when `known` (Add links page and
/// Downloads) has it or it came earlier in `urls`.
pub fn split_duplicates(urls: Vec<Url>, known: &HashSet<Url>) -> (Vec<Url>, Vec<Url>) {
    let mut seen: HashSet<Url> = known.iter().map(normalized).collect();
    urls.into_iter()
        .partition(|url| seen.insert(normalized(url)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(text: &str) -> Url {
        Url::parse(text).unwrap()
    }

    #[test]
    fn known_and_repeated_urls_are_duplicates() {
        let known = HashSet::from([url("https://a.example/x#part")]);
        let urls = vec![
            url("HTTPS://A.example:443/x"),
            url("https://b.example/y"),
            url("https://b.example/y#t=10"),
            url("https://c.example/z"),
            url("https://app.example/#/v/1"),
            url("https://app.example/#/v/2"),
            url("https://app.example/#!/v/2"),
            url("https://app.example/#/v/1"),
        ];

        let (new, duplicates) = split_duplicates(urls, &known);

        assert_eq!(
            new,
            [
                url("https://b.example/y"),
                url("https://c.example/z"),
                url("https://app.example/#/v/1"),
                url("https://app.example/#/v/2"),
                url("https://app.example/#!/v/2"),
            ]
        );
        assert_eq!(
            duplicates,
            [
                url("https://a.example/x"),
                url("https://b.example/y#t=10"),
                url("https://app.example/#/v/1"),
            ]
        );
    }
}
