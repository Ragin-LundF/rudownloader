use percent_encoding::percent_decode_str;
use rd_core::file_name::sanitize;
use url::Url;

const FALLBACK: &str = "download";

/// `Content-Disposition` header (RFC 6266).
pub(crate) struct Disposition {
    pub inline: bool,
    pub file_name: Option<String>,
}

impl Disposition {
    pub fn parse(value: &str) -> Self {
        let mut parts = split_params(value).into_iter();
        let inline = parts
            .next()
            .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("inline"));
        let (mut plain, mut extended) = (None, None);
        for part in parts {
            let Some((key, value)) = part.split_once('=') else {
                continue;
            };
            match key.trim().to_ascii_lowercase().as_str() {
                "filename*" => extended = decode_ext_value(value.trim()),
                "filename" => plain = Some(unquote(value.trim())),
                _ => {}
            }
        }
        Self {
            inline,
            file_name: extended.or(plain),
        }
    }
}

/// Splits at `;` outside quoted strings.
fn split_params(value: &str) -> Vec<String> {
    let mut parts = vec![String::new()];
    let (mut quoted, mut escaped) = (false, false);
    for c in value.chars() {
        if c == ';' && !quoted {
            parts.push(String::new());
            continue;
        }
        if c == '"' && !escaped {
            quoted = !quoted;
        }
        escaped = quoted && c == '\\' && !escaped;
        if let Some(part) = parts.last_mut() {
            part.push(c);
        }
    }
    parts
}

fn unquote(value: &str) -> String {
    let Some(inner) = value.strip_prefix('"').and_then(|v| v.strip_suffix('"')) else {
        return value.to_owned();
    };
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        out.push(if c == '\\' {
            chars.next().unwrap_or(c)
        } else {
            c
        });
    }
    out
}

/// RFC 5987 `charset'language'percent-encoded`.
fn decode_ext_value(value: &str) -> Option<String> {
    let mut fields = value.splitn(3, '\'');
    let (charset, _language, encoded) = (fields.next()?, fields.next()?, fields.next()?);
    let bytes: Vec<u8> = percent_decode_str(encoded).collect();
    if charset.eq_ignore_ascii_case("utf-8") {
        String::from_utf8(bytes).ok()
    } else if charset.eq_ignore_ascii_case("iso-8859-1") {
        Some(bytes.into_iter().map(char::from).collect())
    } else {
        None
    }
}

/// Safe file name for a download: `Content-Disposition` name, else the last URL path segment, else
/// `download`; an extension from the content type is added when the name has none.
pub(crate) fn file_name(
    from_header: Option<String>,
    url: &Url,
    content_type: Option<&str>,
) -> String {
    let mut name = from_header
        .filter(|name| !name.trim().is_empty())
        .or_else(|| last_path_segment(url))
        .unwrap_or_else(|| FALLBACK.to_owned());
    // `v1.2` has no extension; `mp3` and `7z` are.
    let has_extension = name.rsplit_once('.').is_some_and(|(stem, extension)| {
        !stem.is_empty()
            && extension.len() <= 5
            && extension.chars().all(|c| c.is_ascii_alphanumeric())
            && extension.chars().any(|c| c.is_ascii_alphabetic())
    });
    if let Some(extension) = content_type
        .and_then(extension_for)
        .filter(|_| !has_extension)
    {
        name = format!("{name}.{extension}");
    }
    sanitize(&name)
}

fn last_path_segment(url: &Url) -> Option<String> {
    let segment = url.path_segments()?.rev().find(|s| !s.is_empty())?;
    Some(percent_decode_str(segment).decode_utf8_lossy().into_owned())
}

fn extension_for(content_type: &str) -> Option<&'static str> {
    Some(match content_type {
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        "video/x-matroska" => "mkv",
        "audio/mpeg" => "mp3",
        "audio/mp4" => "m4a",
        "audio/ogg" => "ogg",
        "application/zip" => "zip",
        "application/vnd.rar" | "application/x-rar-compressed" => "rar",
        "application/x-7z-compressed" => "7z",
        "application/gzip" => "gz",
        "application/pdf" => "pdf",
        "image/jpeg" => "jpg",
        "image/png" => "png",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use rd_core::file_name::MAX_BYTES;

    use super::*;

    fn name_of(header: Option<&str>, url: &str, content_type: Option<&str>) -> String {
        let disposition = header.and_then(|h| Disposition::parse(h).file_name);
        file_name(disposition, &Url::parse(url).unwrap(), content_type)
    }

    #[test]
    fn name_comes_from_header_then_url_then_fallback() {
        let cases = [
            (
                Some(r#"attachment; filename="a b.zip""#),
                "http://h/x.bin",
                None,
                "a b.zip",
            ),
            (
                Some("attachment; filename=plain.txt"),
                "http://h/x.bin",
                None,
                "plain.txt",
            ),
            (
                Some(
                    r#"attachment; filename="fallback.zip"; filename*=UTF-8''%E2%82%AC%20rates.zip"#,
                ),
                "http://h/x",
                None,
                "€ rates.zip",
            ),
            (
                Some("attachment; filename*=iso-8859-1'de'f%FCr.txt"),
                "http://h/x",
                None,
                "für.txt",
            ),
            (
                Some(r#"attachment; filename="semi;colon \"q\".zip""#),
                "http://h/x",
                None,
                "semi;colon _q_.zip",
            ),
            (
                Some("attachment"),
                "http://h/dir/My%20File.tar.gz?x=1",
                None,
                "My File.tar.gz",
            ),
            (None, "http://h/dir/", None, "dir"),
            (None, "http://h/", None, "download"),
            (None, "http://h/video", Some("video/mp4"), "video.mp4"),
            (
                None,
                "http://h/Release%20v1.2",
                Some("video/mp4"),
                "Release v1.2.mp4",
            ),
            (None, "http://h/song.mp3", Some("audio/mpeg"), "song.mp3"),
            (None, "http://h/", Some("application/zip"), "download.zip"),
            (
                None,
                "http://h/a.zip",
                Some("application/octet-stream"),
                "a.zip",
            ),
        ];
        for (header, url, content_type, expected) in cases {
            assert_eq!(
                name_of(header, url, content_type),
                expected,
                "{header:?} {url}"
            );
        }
    }

    #[test]
    fn unsafe_names_are_sanitised() {
        let long = format!("{}.mp4", "é".repeat(150));
        let cases = [
            ("../../etc/passwd", "_.._etc_passwd"),
            ("..", "download"),
            ("C:\\Windows\\evil.exe", "C__Windows_evil.exe"),
            ("/abs/path.txt", "_abs_path.txt"),
            ("tab\there\u{0}.txt", "tab_here_.txt"),
            (".hidden. ", "hidden"),
            ("con.txt", "_con.txt"),
            ("LPT1", "_LPT1"),
            ("console.txt", "console.txt"),
            ("evil\u{202E}fdp.exe", "evil_fdp.exe"),
            ("a\u{200B}b\u{2066}c\u{FEFF}.txt", "a_b_c_.txt"),
        ];
        for (raw, expected) in cases {
            assert_eq!(sanitize(raw), expected, "{raw}");
        }
        let truncated = sanitize(&long);
        assert!(
            truncated.len() <= MAX_BYTES && truncated.ends_with("é.mp4"),
            "{truncated}"
        );
    }
}
