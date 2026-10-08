use base::constants::OCID;
use utils::impl_newtype_string;

impl_newtype_string!(MatrixUserId, serde::Serialize, serde::Deserialize);

impl MatrixUserId {
    pub fn from_ocid(ocid: &OCID, domain: impl AsRef<str>) -> Self {
        Self(format!(
            "@{}:{}",
            escape_localpart(ocid.as_str()),
            domain.as_ref()
        ))
    }
}

/// Escape an arbitrary identifier into a Matrix user ID localpart.
///
/// Implements the escaping algorithm suggested by the Matrix spec appendix:
/// lowercase letters, digits and `.` stay as-is, uppercase letters are
/// prefixed with `_` and downcased, a literal `_` is doubled, and every other
/// byte is `=XX` hex-encoded. OCIDs are alphanumeric only, so in practice only
/// the uppercase rule fires, but the full algorithm keeps the mapping
/// lossless for any input.
pub fn escape_localpart(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            'a'..='z' | '0'..='9' | '.' => out.push(c),
            'A'..='Z' => {
                out.push('_');
                out.push(c.to_ascii_lowercase());
            }
            '_' => out.push_str("__"),
            _ => {
                let mut buf = [0u8; 4];
                for b in c.encode_utf8(&mut buf).as_bytes() {
                    out.push_str(&format!("={b:02x}"));
                }
            }
        }
    }
    out
}

/// Reverse [`escape_localpart`].
///
/// Returns `None` on malformed escape sequences instead of failing loudly:
/// login identifiers are attacker-controlled input and a rejection maps
/// naturally to `M_FORBIDDEN`.
pub fn unescape_localpart(s: &str) -> Option<String> {
    fn hex_val(c: char) -> Option<u8> {
        match c {
            '0'..='9' => Some(c as u8 - b'0'),
            'a'..='f' => Some(c as u8 - b'a' + 10),
            'A'..='F' => Some(c as u8 - b'A' + 10),
            _ => None,
        }
    }

    let mut bytes: Vec<u8> = Vec::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match c {
            '_' => match chars.next() {
                Some('_') => bytes.push(b'_'),
                Some(x @ 'a'..='z') => bytes.push(x.to_ascii_uppercase() as u8),
                _ => return None,
            },
            '=' => {
                let high = hex_val(chars.next()?)?;
                let low = hex_val(chars.next()?)?;
                bytes.push((high << 4) | low);
            }
            _ => {
                let mut buf = [0u8; 4];
                bytes.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            }
        }
    }
    String::from_utf8(bytes).ok()
}

/// Resolve the `user` field of a Matrix login request to an OCID.
///
/// Accepts a bare OCID (possibly escaped as a localpart), an escaped localpart
/// or a fully qualified MXID `@localpart:domain`; `None` means the identifier
/// cannot map to a local user (wrong domain or malformed escapes).
pub fn ocid_from_login_user(user: &str, domain: &str) -> Option<String> {
    let localpart = if let Some(rest) = user.strip_prefix('@') {
        let (localpart, server) = rest.split_once(':')?;
        if !server.eq_ignore_ascii_case(domain) {
            return None;
        }
        localpart
    } else {
        user
    };
    unescape_localpart(localpart)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ocid(s: &str) -> OCID {
        OCID(s.to_owned())
    }

    #[test]
    fn lowercase_ocid_maps_directly() {
        assert_eq!(
            MatrixUserId::from_ocid(&ocid("limuy"), "example.org").0,
            "@limuy:example.org"
        );
    }

    #[test]
    fn uppercase_is_escaped() {
        assert_eq!(escape_localpart("aBc123"), "a_bc123");
        assert_eq!(
            MatrixUserId::from_ocid(&ocid("aBc123"), "d.org").0,
            "@a_bc123:d.org"
        );
    }

    #[test]
    fn escaping_round_trips() {
        for s in ["limuy", "aBc123", "Zz_9", "x=y", "中文"] {
            assert_eq!(unescape_localpart(&escape_localpart(s)).as_deref(), Some(s));
        }
    }

    #[test]
    fn login_user_resolution() {
        assert_eq!(
            ocid_from_login_user("aBc123", "d.org").as_deref(),
            Some("aBc123")
        );
        assert_eq!(
            ocid_from_login_user("a_bc123", "d.org").as_deref(),
            Some("aBc123")
        );
        assert_eq!(
            ocid_from_login_user("@a_bc123:d.org", "d.org").as_deref(),
            Some("aBc123")
        );
        // full MXID on another server is rejected
        assert_eq!(ocid_from_login_user("@a_bc123:other.org", "d.org"), None);
        // malformed escape
        assert_eq!(ocid_from_login_user("=zz", "d.org"), None);
    }
}
