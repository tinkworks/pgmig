//! HTTPS requests: rustls on the `ring` provider, with the bundled roots or those of
//! `SSL_CERT_FILE`, through the proxy of the usual environment variables.

use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use ureq::tls::{PemItem, RootCerts, TlsConfig, TlsProvider};

/// The most a posted request may take, from connecting to the status of the answer.
const POST_TIMEOUT: Duration = Duration::from_secs(60);

/// The most one response may hold.
const MAX_BODY: u64 = 256 << 20;

pub(crate) struct Http {
    agent: ureq::Agent,
}

pub(super) struct Reply {
    pub status: u16,
    /// The `WWW-Authenticate` headers.
    pub challenges: Vec<String>,
    pub body: Vec<u8>,
}

impl Http {
    /// For requests to the host of `url`: https, or plain http to this machine.
    #[allow(deprecated, reason = "rustls deprecates its ring provider in favor of aws-lc, which this workspace does not build")]
    pub(crate) fn new(url: &str) -> Result<Http, String> {
        check_scheme(url)?;
        let plain = url.starts_with("http://");
        let tls = TlsConfig::builder()
            .provider(TlsProvider::Rustls)
            .unversioned_rustls_crypto_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .root_certs(roots()?)
            .build();
        let mut config = ureq::Agent::config_builder()
            .tls_config(tls)
            .https_only(!plain)
            .http_status_as_error(false)
            .user_agent(concat!("pgmig/", env!("CARGO_PKG_VERSION")))
            .timeout_connect(Some(Duration::from_secs(30)))
            .timeout_recv_response(Some(Duration::from_secs(60)))
            .timeout_per_read(Some(Duration::from_secs(60)));
        if plain {
            // Nothing leaves this machine in the clear: no proxy, and no redirect elsewhere.
            config = config.proxy(None).max_redirects(0);
        }
        Ok(Http { agent: config.build().new_agent() })
    }

    /// `auth` is sent to `url`'s host only, not to one it redirects to.
    pub(super) fn get(&self, url: &str, accept: Option<&str>, auth: Option<&str>) -> Result<Reply, String> {
        let mut request = self.agent.get(url);
        if let Some(accept) = accept {
            request = request.header("Accept", accept);
        }
        if let Some(auth) = auth {
            request = request.header("Authorization", auth);
        }
        let mut response = request.call().map_err(|e| reason(&e))?;
        let challenges = response.headers().get_all("www-authenticate").iter().filter_map(|v| v.to_str().ok()).map(str::to_owned).collect();
        let body = response.body_mut().with_config().limit(MAX_BODY).read_to_vec().map_err(|e| reason(&e))?;
        Ok(Reply { status: response.status().as_u16(), challenges, body })
    }

    /// Posts `json` and returns the status of the answer, whose body is not read. A redirect is not
    /// followed: its status is returned.
    pub(crate) fn post_json(&self, url: &str, json: &[u8], auth: Option<&str>) -> Result<u16, String> {
        let mut request = self.agent.post(url).header("Content-Type", "application/json");
        if let Some(auth) = auth {
            request = request.header("Authorization", auth);
        }
        let request = request.config().max_redirects(0).timeout_global(Some(POST_TIMEOUT)).build();
        let response = request.send(json).map_err(|e| reason(&e))?;
        Ok(response.status().as_u16())
    }
}

/// Whether `url` may be requested: https, or plain http to this machine.
pub(crate) fn check_scheme(url: &str) -> Result<(), String> {
    if url.starts_with("https://") || (url.starts_with("http://") && super::is_loopback(url)) {
        return Ok(());
    }
    Err("plain http is refused: use https".into())
}

/// What went wrong, without the URL some of these errors hold: a redirect's may be signed.
fn reason(e: &ureq::Error) -> String {
    match e {
        ureq::Error::BadUri(_) => "the URL is not valid".into(),
        ureq::Error::RequireHttpsOnly(_) => "it redirects to a URL that is not https".into(),
        e => e.to_string(),
    }
}

/// The certificates of `SSL_CERT_FILE` when it is set (a private registry's CA), else the bundled ones.
fn roots() -> Result<RootCerts, String> {
    let Some(path) = std::env::var_os("SSL_CERT_FILE").filter(|p| !p.is_empty()) else { return Ok(RootCerts::WebPki) };
    let failed = |e: String| format!("reading SSL_CERT_FILE: {e}");
    let pem = std::fs::read(path).map_err(|e| failed(e.to_string()))?;
    let mut certs = Vec::new();
    for item in ureq::tls::parse_pem(&pem) {
        if let PemItem::Certificate(c) = item.map_err(|e| failed(e.to_string()))? {
            certs.push(c);
        }
    }
    if certs.is_empty() {
        return Err(failed("it holds no certificate".into()));
    }
    Ok(RootCerts::new_with_certs(&certs))
}

pub(super) fn basic(user: &str, password: &str) -> String {
    format!("Basic {}", BASE64.encode(format!("{user}:{password}")))
}

/// `url` without its `user:password@`, and the header that sends them.
pub(crate) fn take_userinfo(url: &str) -> Result<(String, Option<String>), String> {
    let Some((scheme, rest)) = url.split_once("://") else { return Ok((url.to_owned(), None)) };
    let end = rest.find(['/', '?']).unwrap_or(rest.len());
    let Some((userinfo, _)) = rest[..end].rsplit_once('@') else { return Ok((url.to_owned(), None)) };
    let (user, password) = userinfo.split_once(':').unwrap_or((userinfo, ""));
    let decode = |s: &str| percent_decode(s).ok_or_else(|| "the user or password in the URL is not percent-encoded UTF-8".to_owned());
    let auth = basic(&decode(user)?, &decode(password)?);
    Ok((format!("{scheme}://{}", &rest[userinfo.len() + 1..]), Some(auth)))
}

pub(super) fn percent_decode(s: &str) -> Option<String> {
    let mut out = Vec::with_capacity(s.len());
    let mut rest = s.as_bytes();
    while let Some((&b, tail)) = rest.split_first() {
        rest = tail;
        if b != b'%' {
            out.push(b);
            continue;
        }
        let hex = rest.get(..2).filter(|h| h.iter().all(u8::is_ascii_hexdigit))?;
        out.push(u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok()?);
        rest = &rest[2..];
    }
    String::from_utf8(out).ok()
}

pub(super) fn percent_encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => char::from(b).to_string(),
            b => format!("%{b:02X}"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credentials_leave_the_url() {
        let (url, auth) = take_userinfo("https://bob:p%40ss@h:1/a@b?x=1").expect("url");
        assert_eq!((url.as_str(), auth), ("https://h:1/a@b?x=1", Some(basic("bob", "p@ss"))));
        assert_eq!(take_userinfo("https://h/a@b").expect("url"), ("https://h/a@b".into(), None));
        assert!(take_userinfo("https://bob:%zz@h/").is_err());
    }

    #[test]
    fn encoded_for_a_query() {
        assert_eq!(percent_encode("repository:a/b:pull"), "repository%3Aa%2Fb%3Apull");
        assert_eq!(percent_decode("%c3%a9").as_deref(), Some("é"));
    }

    #[test]
    fn plain_http_only_to_this_machine() {
        assert!(Http::new("http://example.com/").is_err());
        assert!(Http::new("ftp://localhost/").is_err());
    }
}
