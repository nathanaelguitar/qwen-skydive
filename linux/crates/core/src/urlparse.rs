//! A tiny URL splitter, just enough for the endpoint rules (no extra dependency).

/// The parts of an `scheme://[user@]host[:port]/path?query#fragment` address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedUrl {
    /// Lower-cased scheme.
    pub scheme: String,
    /// True when the authority holds a username and/or password.
    pub has_userinfo: bool,
    /// Host without brackets, if non-empty.
    pub host: Option<String>,
    /// Port, if given and numeric.
    pub port: Option<u16>,
    /// `host[:port]` as written (userinfo removed).
    pub hostport: String,
    /// Path including the leading `/` (may be empty).
    pub path: String,
    pub query: Option<String>,
    pub fragment: Option<String>,
}

/// Parses `s` like Foundation's `URL(string:)` would for the cases the app cares about.
/// Returns `None` for text that is not a URL with a `scheme://` (including a non-numeric port).
pub fn parse(s: &str) -> Option<ParsedUrl> {
    if s.is_empty() || s.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let (scheme, rest) = s.split_once("://")?;
    let mut sc = scheme.chars();
    if !sc.next().is_some_and(|c| c.is_ascii_alphabetic())
        || !scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
    {
        return None;
    }
    let (rest, fragment) = match rest.split_once('#') {
        Some((a, f)) => (a, Some(f.to_string())),
        None => (rest, None),
    };
    let (rest, query) = match rest.split_once('?') {
        Some((a, q)) => (a, Some(q.to_string())),
        None => (rest, None),
    };
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], rest[i..].to_string()),
        None => (rest, String::new()),
    };
    let (has_userinfo, hostport) = match authority.rfind('@') {
        Some(i) => (true, &authority[i + 1..]),
        None => (false, authority),
    };
    let (host, port): (String, Option<u16>) = if let Some(stripped) = hostport.strip_prefix('[') {
        let end = stripped.find(']')?;
        let host = stripped[..end].to_string();
        let after = &stripped[end + 1..];
        let port = match after.strip_prefix(':') {
            Some(p) if !p.is_empty() => Some(p.parse().ok()?),
            Some(_) => None,
            None if after.is_empty() => None,
            None => return None,
        };
        (host, port)
    } else {
        match hostport.rfind(':') {
            Some(i) => {
                let p = &hostport[i + 1..];
                let port = if p.is_empty() { None } else { Some(p.parse::<u16>().ok()?) };
                (hostport[..i].to_string(), port)
            }
            None => (hostport.to_string(), None),
        }
    };
    Some(ParsedUrl {
        scheme: scheme.to_ascii_lowercase(),
        has_userinfo,
        host: if host.is_empty() { None } else { Some(host) },
        port,
        hostport: hostport.to_string(),
        path,
        query,
        fragment,
    })
}

impl ParsedUrl {
    /// `scheme://host:port` (port empty when absent), lower-cased. Same-origin / key scoping unit.
    pub fn origin(&self) -> String {
        format!(
            "{}://{}:{}",
            self.scheme,
            self.host.as_deref().unwrap_or("").to_ascii_lowercase(),
            self.port.map(|p| p.to_string()).unwrap_or_default()
        )
    }
}

/// The origin of any address, or an empty string when it cannot be parsed.
pub fn origin_of(url: &str) -> String {
    parse(url).map(|p| p.origin()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_full() {
        let p = parse("http://100.80.87.25:8081/v1/chat/completions").unwrap();
        assert_eq!(p.scheme, "http");
        assert_eq!(p.host.as_deref(), Some("100.80.87.25"));
        assert_eq!(p.port, Some(8081));
        assert_eq!(p.path, "/v1/chat/completions");
        assert!(!p.has_userinfo);
        assert_eq!(p.origin(), "http://100.80.87.25:8081");
    }
    #[test]
    fn credentials_and_halfs() {
        assert!(parse("https://user:pw@h/v1/chat/completions").unwrap().has_userinfo);
        assert!(parse("https://user:secret").is_none());
        let p = parse("https://alice:1234").unwrap();
        assert_eq!(p.host.as_deref(), Some("alice"));
        assert!(p.path.is_empty());
        assert!(parse("not a url").is_none());
        assert!(parse("host:80/x").is_none());
    }
    #[test]
    fn query_fragment_ipv6() {
        let p = parse("http://[::1]:9/a/chat/completions?k=v#f").unwrap();
        assert_eq!(p.host.as_deref(), Some("::1"));
        assert_eq!(p.query.as_deref(), Some("k=v"));
        assert_eq!(p.fragment.as_deref(), Some("f"));
        assert_eq!(p.path, "/a/chat/completions");
    }
    #[test]
    fn origin_default_port_empty() {
        assert_eq!(origin_of("HTTPS://Example.COM/x"), "https://example.com:");
        assert_eq!(origin_of("garbage"), "");
    }
}
