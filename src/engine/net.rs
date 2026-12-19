//! HTTP to the CDN: one client per server group, pinned to an IP while keeping the real host
//! name for TLS (SNI and certificate check), like `curl --resolve`.

use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

/// An honest User-Agent naming the tool.
pub const USER_AGENT: &str = concat!(
    "AE-Booster/",
    env!("CARGO_PKG_VERSION"),
    " (unofficial download helper)"
);

/// Scheme, host and port of a URL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Origin {
    pub scheme: String,
    pub host: String,
    pub port: u16,
}

pub fn origin(url: &str) -> Option<Origin> {
    let u = reqwest::Url::parse(url).ok()?;
    Some(Origin {
        scheme: u.scheme().to_string(),
        host: u.host_str()?.to_string(),
        port: u.port_or_known_default()?,
    })
}

/// A client that connects to `ip` for `host` (or uses the system's DNS when `ip` is `None`).
/// No proxy: the game connects directly too.
pub fn client(host: &str, ip: Option<IpAddr>, port: u16, http1: bool) -> Result<reqwest::Client, String> {
    let mut b = reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .no_proxy()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(60))
        .pool_idle_timeout(Duration::from_secs(30))
        .tcp_nodelay(true);
    if let Some(ip) = ip {
        b = b.resolve(host, SocketAddr::new(ip, port));
    }
    if http1 {
        b = b.http1_only();
    }
    b.build().map_err(|e| e.to_string())
}

#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    /// 2xx: the CDN served it (and has it cached now).
    Ok { ttfb: Duration, bytes: u64 },
    /// Another HTTP status.
    Status { code: u16 },
    Timeout,
    /// No connection (refused, unreachable, TLS refused the certificate...).
    Connect(String),
    /// The connection broke during the transfer.
    Broken(String),
}

/// Asks for `url` (only its headers with `head`) and throws the body away. `ttfb` is the time
/// until the response headers.
pub async fn fetch(client: &reqwest::Client, url: &str, head: bool) -> Outcome {
    let start = Instant::now();
    let request = if head { client.head(url) } else { client.get(url) };
    let resp = match request.send().await {
        Ok(r) => r,
        Err(e) => return classify(e),
    };
    let ttfb = start.elapsed();
    let code = resp.status().as_u16();
    let mut resp = resp;
    let mut bytes = 0u64;
    loop {
        match resp.chunk().await {
            Ok(Some(c)) => bytes += c.len() as u64,
            Ok(None) => break,
            Err(e) if e.is_timeout() => return Outcome::Timeout,
            Err(e) => return Outcome::Broken(chain(&e)),
        }
    }
    if (200..300).contains(&code) {
        Outcome::Ok { ttfb, bytes }
    } else {
        Outcome::Status { code }
    }
}

fn classify(e: reqwest::Error) -> Outcome {
    if e.is_timeout() {
        Outcome::Timeout
    } else if e.is_connect() {
        Outcome::Connect(chain(&e))
    } else {
        Outcome::Broken(chain(&e))
    }
}

/// The error with its causes ("error sending request: ...: invalid peer certificate").
fn chain(e: &dyn std::error::Error) -> String {
    let mut s = e.to_string();
    let mut cur = e.source();
    while let Some(c) = cur {
        let t = c.to_string();
        if !s.contains(&t) {
            s.push_str(": ");
            s.push_str(&t);
        }
        cur = c.source();
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origins() {
        let o = origin("https://cdn.example.net/us/abc/contents/x").unwrap();
        assert_eq!(o.host, "cdn.example.net");
        assert_eq!(o.port, 443);
        assert_eq!(origin("http://cdn.test:8123/us/x").unwrap().port, 8123);
    }
}
