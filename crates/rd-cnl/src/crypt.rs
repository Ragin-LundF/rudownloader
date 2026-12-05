use std::sync::LazyLock;

use aes::Aes128;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use cbc::cipher::block_padding::NoPadding;
use cbc::cipher::{BlockModeDecrypt, KeyIvInit};
use regex::Regex;

use crate::handler::RequestError;

/// Only the plain `function f(){ return '<32 hex>'; }` form; the JavaScript is never run.
static JK_FUNCTION: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r#"^\s*function\s*[\w$]*\s*\(\s*\)\s*\{\s*return\s*(?:'([0-9A-Fa-f]{32})'|"([0-9A-Fa-f]{32})")\s*;?\s*\}\s*;?\s*$"#,
    )
    .ok()
});

pub(crate) fn key_from_jk(jk: &str) -> Result<[u8; 16], RequestError> {
    let captures = JK_FUNCTION
        .as_ref()
        .and_then(|regex| regex.captures(jk))
        .ok_or(RequestError::UnsupportedKey)?;
    let hex = captures
        .get(1)
        .or_else(|| captures.get(2))
        .ok_or(RequestError::UnsupportedKey)?
        .as_str();
    let mut key = [0u8; 16];
    for (index, byte) in key.iter_mut().enumerate() {
        let pair = hex
            .get(index * 2..index * 2 + 2)
            .ok_or(RequestError::UnsupportedKey)?;
        *byte = u8::from_str_radix(pair, 16).map_err(|_| RequestError::UnsupportedKey)?;
    }
    Ok(key)
}

/// AES-128-CBC with IV = key and zero padding, as CNL2 clients send it.
pub(crate) fn decrypt(crypted: &str, key: [u8; 16]) -> Result<String, RequestError> {
    // Unencoded form posts turn `+` into a space.
    let base64: String = crypted
        .replace(' ', "+")
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .collect();
    let mut data = STANDARD
        .decode(base64)
        .map_err(|_| RequestError::InvalidCrypted)?;
    let plain = cbc::Decryptor::<Aes128>::new(&key.into(), &key.into())
        .decrypt_padded::<NoPadding>(&mut data)
        .map_err(|_| RequestError::InvalidCrypted)?;
    let end = plain.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
    Ok(String::from_utf8_lossy(&plain[..end]).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_key_from_common_jk_forms() {
        let expected = *b"1234567890abcdef";
        for jk in [
            "function f(){ return '31323334353637383930616263646566';}",
            "function () {return \"31323334353637383930616263646566\"}",
            "\nfunction f() {\n  return '31323334353637383930616263646566';\n}\n",
        ] {
            assert_eq!(key_from_jk(jk).ok(), Some(expected), "{jk}");
        }
    }

    #[test]
    fn rejects_every_other_jk() {
        for jk in [
            "",
            "31323334353637383930616263646566",
            "function f(){ return '3132333435363738393061626364656'; }",
            "function f(){ return '31323334353637383930616263646566\"; }",
            "function f(){ var k='31323334353637383930616263646566'; return k; }",
            "function f(){ return '31323334353637383930616263646566'; } alert(1)",
            "function f(){ return 'zz323334353637383930616263646566'; }",
        ] {
            assert!(
                matches!(key_from_jk(jk), Err(RequestError::UnsupportedKey)),
                "{jk}"
            );
        }
    }

    #[test]
    fn rejects_crypted_that_is_not_whole_blocks() {
        let crypted = STANDARD.encode([1u8; 17]);
        assert!(matches!(
            decrypt(&crypted, [0; 16]),
            Err(RequestError::InvalidCrypted)
        ));
    }
}
