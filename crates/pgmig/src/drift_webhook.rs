//! `drift check --webhook`: post the report of a check that found drift to a URL, for cron or CI.
//!
//! The request is one `POST` of a JSON document. An answer other than 2xx is a failure, a redirect
//! included: the report is not sent anywhere but to the URL given. There is no retry.
//!
//! A webhook's URL is often itself the secret (a token in its path), so errors and `Debug` name
//! [`DriftWebhook::host`] only.

use std::fmt;

use serde::Serialize;

use crate::remote::{host_start, http};
use crate::{Error, Result};

/// Where drift reports go: an https URL, or plain http to this machine.
#[derive(Clone)]
pub struct DriftWebhook {
    /// Without the user and password, which are in `auth`.
    url: String,
    auth: Option<String>,
    host: String,
}

impl fmt::Debug for DriftWebhook {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DriftWebhook").field("host", &self.host).finish_non_exhaustive()
    }
}

impl DriftWebhook {
    /// Checks `url` without sending anything, so that a mistake in it shows before there is drift.
    /// `user:password@` (percent-encoded) in it is sent as basic authentication.
    pub fn parse(url: &str) -> Result<DriftWebhook> {
        let invalid = |reason: &str| Error::Options(format!("the drift webhook's URL is not usable: {reason}"));
        let (scheme, rest) = url.split_once("://").ok_or_else(|| invalid("it is not an https:// URL"))?;
        let (start, well_formed) = host_start(rest);
        if !well_formed {
            return Err(invalid("its host, port, user or password is not valid (percent-encode `/`, `?` and `#` in a password)"));
        }
        let host = rest[start..].split(['/', '?', '#']).next().unwrap_or_default();
        let url = url.split('#').next().unwrap_or_default();
        let (url, auth) = http::take_userinfo(url).map_err(|e| invalid(&e))?;
        let has_host = url.parse::<ureq::http::Uri>().is_ok_and(|u| u.host().is_some_and(|h| !h.is_empty()));
        if !has_host {
            return Err(invalid("it is not a valid URL"));
        }
        http::check_scheme(&url).map_err(|e| invalid(&e))?;
        Ok(DriftWebhook { host: format!("{scheme}://{host}"), url, auth })
    }

    /// The scheme, host and port: what is safe to print of the URL.
    pub fn host(&self) -> &str {
        &self.host
    }

    /// Posts `report` as JSON: a [`crate::DriftCheck`], or what holds one.
    pub fn send<T: Serialize>(&self, report: &T) -> Result<()> {
        let failed = |reason: String| Error::Webhook { host: self.host.clone(), reason };
        let body = serde_json::to_vec(report).map_err(|e| failed(e.to_string()))?;
        let status = http::Http::new(&self.url).and_then(|h| h.post_json(&self.url, &body, self.auth.as_deref())).map_err(failed)?;
        if !(200..300).contains(&status) {
            return Err(failed(format!("the server answered with status {status}")));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_host_is_printed() {
        for (url, host) in [
            ("https://hooks.example.com/services/s3cret?t=s3cret#s3cret", "https://hooks.example.com"),
            ("https://bob:s3cret@h:8443/x@y", "https://h:8443"),
            ("http://127.0.0.1:9/s3cret", "http://127.0.0.1:9"),
            ("http://[::1]:9/s3cret", "http://[::1]:9"),
        ] {
            let w = DriftWebhook::parse(url).expect(url);
            assert_eq!(w.host(), host);
            assert!(!format!("{w:?}").contains("s3cret"), "{w:?}");
        }
    }

    #[test]
    fn refused_without_repeating_the_url() {
        for url in [
            "",
            "s3cret",
            "https://",
            "https:///s3cret",
            "http://example.com/s3cret",
            "ftp://localhost/s3cret",
            "https://h/s3cret s3cret",
            "https://bob:s3/cret@h/",
            "https://bob:%zzs3cret@h/",
        ] {
            let e = DriftWebhook::parse(url).expect_err(url);
            assert!(matches!(e, Error::Options(_)) && !e.to_string().contains("s3"), "{url}: {e}");
        }
    }
}
