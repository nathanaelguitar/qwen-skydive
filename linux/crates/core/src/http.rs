//! Blocking HTTP helper that only ever follows redirects within the original origin
//! (scheme, host and port), like the Swift `SameOriginRedirects`.
use crate::urlparse;
use std::io::Read;
use std::time::Duration;

/// Sends one request. Returns `(status, body)` for any HTTP status, or an error text for
/// transport failures and refused redirects.
pub(crate) fn request(
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: Option<&[u8]>,
    read_timeout: Duration,
    total_timeout: Duration,
) -> Result<(u16, Vec<u8>), String> {
    let agent = ureq::AgentBuilder::new()
        .redirects(0)
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(read_timeout)
        .timeout(total_timeout)
        .build();
    let origin = urlparse::origin_of(url);
    let mut current = url.to_string();
    for _ in 0..6 {
        let mut req = agent.request(method, &current);
        for (k, v) in headers {
            req = req.set(k, v);
        }
        let result = match body {
            Some(b) => req.send_bytes(b),
            None => req.call(),
        };
        let resp = match result {
            Ok(r) => r,
            Err(ureq::Error::Status(_, r)) => r,
            Err(ureq::Error::Transport(t)) => return Err(t.to_string()),
        };
        let status = resp.status();
        if (300..400).contains(&status) {
            if let Some(loc) = resp.header("location") {
                let next = if loc.contains("://") {
                    loc.to_string()
                } else if loc.starts_with('/') {
                    match urlparse::parse(&current) {
                        Some(p) => format!("{}://{}{}", p.scheme, p.hostport, loc),
                        None => return Err("bad redirect".into()),
                    }
                } else {
                    return Err("redirect refused".into());
                };
                if urlparse::origin_of(&next) != origin {
                    return Err("redirect to another server refused".into());
                }
                current = next;
                continue;
            }
        }
        let mut buf = Vec::new();
        resp.into_reader().take(64 * 1024 * 1024).read_to_end(&mut buf).map_err(|e| e.to_string())?;
        return Ok((status, buf));
    }
    Err("too many redirects".into())
}
