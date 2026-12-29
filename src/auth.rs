use rand::{rngs::OsRng, RngCore};

/// Entropy size in bytes (32 bytes = 256 bits).
pub const TOKEN_BYTES: usize = 32;

/// Cryptographically random 256-bit session token encoded as 64 lowercase hex characters.
#[derive(Clone, Debug)]
pub struct SessionToken {
    value: String,
}

impl SessionToken {
    /// Generates a fresh 256-bit random session token using the OS CSPRNG.
    pub fn generate() -> Self {
        let mut bytes = [0u8; TOKEN_BYTES];
        OsRng.fill_bytes(&mut bytes);
        let mut hex = String::with_capacity(TOKEN_BYTES * 2);
        for b in bytes {
            use std::fmt::Write as _;
            let _ = write!(&mut hex, "{b:02x}");
        }
        Self { value: hex }
    }

    /// Creates a `SessionToken` from an explicit string (primarily for tests).
    #[cfg(test)]
    pub fn from_raw(value: impl Into<String>) -> Self {
        Self {
            value: value.into(),
        }
    }

    /// Returns the hex token value.
    pub fn as_str(&self) -> &str {
        &self.value
    }

    /// Verifies a candidate token using constant-time byte comparison.
    pub fn verify(&self, candidate: &str) -> bool {
        constant_time_eq(self.value.as_bytes(), candidate.as_bytes())
    }
}

/// Constant-time comparison for equal-length byte slices.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Extracts the `token` parameter from a raw URL query string (`a=1&token=abc&b=2`).
pub fn extract_token_from_query(query: Option<&str>) -> Option<&str> {
    let query = query?;
    for pair in query.split('&') {
        if let Some((key, val)) = pair.split_once('=') {
            if key == "token" && !val.is_empty() {
                return Some(val);
            }
        }
    }
    None
}

/// Extracts a bearer token from an HTTP `Authorization` header value (`Bearer <token>`).
pub fn extract_token_from_auth_header(header_value: Option<&str>) -> Option<&str> {
    let value = header_value?.trim();
    let (scheme, token) = value.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let token = token.trim();
    if token.is_empty() {
        None
    } else {
        Some(token)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_64_char_lowercase_hex_tokens() {
        let t1 = SessionToken::generate();
        let t2 = SessionToken::generate();

        assert_eq!(t1.as_str().len(), 64);
        assert_eq!(t2.as_str().len(), 64);
        assert!(t1
            .as_str()
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
        assert_ne!(t1.as_str(), t2.as_str());
    }

    #[test]
    fn verifies_tokens_in_constant_time() {
        let token = SessionToken::generate();
        assert!(token.verify(token.as_str()));

        let mut tampered = token.as_str().to_string();
        let replacement = if tampered.ends_with('0') { '1' } else { '0' };
        tampered.pop();
        tampered.push(replacement);

        assert!(!token.verify(&tampered));
        assert!(!token.verify(""));
        assert!(!token.verify("short"));
    }

    #[test]
    fn extracts_token_from_query_string() {
        assert_eq!(
            extract_token_from_query(Some("token=abc123")),
            Some("abc123")
        );
        assert_eq!(
            extract_token_from_query(Some("foo=1&token=deadbeef&bar=2")),
            Some("deadbeef")
        );
        assert_eq!(extract_token_from_query(Some("token=")), None);
        assert_eq!(extract_token_from_query(Some("other=1")), None);
        assert_eq!(extract_token_from_query(None), None);
    }

    #[test]
    fn extracts_token_from_bearer_header() {
        assert_eq!(
            extract_token_from_auth_header(Some("Bearer secret123")),
            Some("secret123")
        );
        assert_eq!(
            extract_token_from_auth_header(Some("bearer   secret123  ")),
            Some("secret123")
        );
        assert_eq!(extract_token_from_auth_header(Some("Basic abc")), None);
        assert_eq!(extract_token_from_auth_header(Some("Bearer ")), None);
        assert_eq!(extract_token_from_auth_header(None), None);
    }
}
