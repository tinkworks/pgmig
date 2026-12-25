//! An artifact in an OCI registry: its manifest, then its layers in order, each checked against its
//! digest. A layer is a tar archive (a directory pushed as one, or an image's), or a single file named
//! by its `org.opencontainers.image.title` annotation.
//!
//! A registry that asks for it gets a token for pulling, with the user and password `docker login` (or
//! a tool that writes the same file) stored in `$DOCKER_CONFIG/config.json`, by default
//! `~/.docker/config.json`. Credential helpers are not run.

use std::path::PathBuf;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::Value;
use sha2::{Digest as _, Sha256};

use super::http::{Http, Reply, basic, percent_encode};
use super::{Files, Remote, archive, is_migration_file};

const MANIFESTS: &str = "application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.v2+json, \
                         application/vnd.oci.image.index.v1+json, application/vnd.docker.distribution.manifest.list.v2+json";
const TITLE: &str = "org.opencontainers.image.title";

pub(super) fn fetch(remote: &Remote, files: &mut Files) -> Result<(), String> {
    let name = Name::parse(remote.url.strip_prefix("oci://").unwrap_or(&remote.url))?;
    let mut registry = Registry::new(&name)?;
    let manifest = registry.get(&format!("manifests/{}", name.reference), Some(MANIFESTS))?;
    if name.reference.contains(':') {
        check_digest(&manifest, &name.reference)?;
    }
    let manifest: Value = serde_json::from_slice(&manifest).map_err(|e| format!("the manifest is not JSON: {e}"))?;
    if manifest.get("manifests").is_some() {
        return Err("it is an index of several manifests: give the digest of one, as oci://registry/repository@sha256:...".into());
    }
    let layers = manifest.get("layers").and_then(Value::as_array).ok_or("the manifest has no layers")?;
    for layer in layers {
        read_layer(&mut registry, layer, files)?;
    }
    Ok(())
}

fn read_layer(registry: &mut Registry, layer: &Value, files: &mut Files) -> Result<(), String> {
    let digest = layer.get("digest").and_then(Value::as_str).filter(|d| is_digest(d)).ok_or("a layer has no sha256 digest")?;
    let media = layer.get("mediaType").and_then(Value::as_str).unwrap_or_default();
    let title = layer.get("annotations").and_then(|a| a.get(TITLE)).and_then(Value::as_str);
    let file = title.filter(|t| is_migration_file(t.rsplit('/').next().unwrap_or(t)));
    let wanted = file.map(|t| files.wants(t));
    // A titled file that is neither a migration nor an archive (a README) is not fetched.
    let skip = match (&wanted, title) {
        (Some(name), _) => name.is_none(),
        (None, Some(title)) => !media.contains("tar") && ![".tar", ".tar.gz", ".tgz"].iter().any(|e| title.ends_with(e)),
        (None, None) => false,
    };
    if skip {
        return Ok(());
    }
    let blob = registry.get(&format!("blobs/{digest}"), None)?;
    check_digest(&blob, digest)?;
    match wanted.flatten() {
        Some(name) => files.insert(name, blob),
        // Tools label any file a tar layer by default, so a titled one that is not an archive is no error.
        None if title.is_some() && !archive::is_archive(&blob) => {}
        None => archive::read(&blob, files).map_err(|e| format!("layer {digest}: {e}"))?,
    }
    Ok(())
}

fn is_digest(s: &str) -> bool {
    s.strip_prefix("sha256:").is_some_and(|h| h.len() == 64 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
}

fn check_digest(bytes: &[u8], digest: &str) -> Result<(), String> {
    let hex: String = Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect();
    if digest.strip_prefix("sha256:") == Some(&hex) {
        return Ok(());
    }
    Err(format!("the registry sent something else than {digest} (its digest is sha256:{hex})"))
}

/// `registry/repository`, with `:tag` or `@sha256:digest`.
#[derive(Debug, PartialEq, Eq)]
struct Name {
    host: String,
    repository: String,
    /// The tag, or the digest when there is one.
    reference: String,
}

impl Name {
    fn parse(s: &str) -> Result<Name, String> {
        let bad = || "not an artifact name: use oci://registry/repository:tag or oci://registry/repository@sha256:<digest>".to_owned();
        let (host, path) = s.split_once('/').ok_or_else(bad)?;
        if host.contains('@') {
            return Err("credentials do not go in an oci:// URL: log in to the registry (`docker login`)".into());
        }
        let (path, digest) = path.split_once('@').map_or((path, None), |(p, d)| (p, Some(d)));
        let (repository, tag) = path.split_once(':').unwrap_or((path, "latest"));
        let host_ok = !host.is_empty() && host.bytes().all(|b| b.is_ascii_alphanumeric() || b".-:[]".contains(&b));
        let segment = |s: &str| {
            s.starts_with(|c: char| c.is_ascii_alphanumeric())
                && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
        };
        let tag_ok = !tag.is_empty() && tag.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b));
        if !host_ok || !repository.split('/').all(segment) || !tag_ok || digest.is_some_and(|d| !is_digest(d)) {
            return Err(bad());
        }
        Ok(Name { host: host.to_owned(), repository: repository.to_owned(), reference: digest.unwrap_or(tag).to_owned() })
    }

    /// The host that answers for the registry, and the name its login is stored under.
    fn server(&self) -> (&str, &str) {
        if self.host == "docker.io" { ("registry-1.docker.io", "https://index.docker.io/v1/") } else { (&self.host, &self.host) }
    }
}

struct Registry {
    http: Http,
    /// `https://host/v2/repository`
    base: String,
    repository: String,
    login: Login,
    /// The `Authorization` header the registry asked for.
    auth: Option<String>,
}

impl Registry {
    fn new(name: &Name) -> Result<Registry, String> {
        let (host, login) = name.server();
        let plain = format!("http://{host}");
        let origin = if super::is_loopback(&plain) { plain } else { format!("https://{host}") };
        Ok(Registry {
            http: Http::new(&origin)?,
            base: format!("{origin}/v2/{}", name.repository),
            repository: name.repository.clone(),
            login: Login::read(login)?,
            auth: None,
        })
    }

    fn get(&mut self, path: &str, accept: Option<&str>) -> Result<Vec<u8>, String> {
        let url = format!("{}/{path}", self.base);
        let mut reply = self.http.get(&url, accept, self.auth.as_deref())?;
        if reply.status == 401 && self.auth.is_none() {
            self.auth = Some(self.authorize(&reply)?);
            reply = self.http.get(&url, accept, self.auth.as_deref())?;
        }
        match reply.status {
            200 => Ok(reply.body),
            401 | 403 => Err(self.denied(reply.status)),
            404 => Err(format!("the registry has no {path}")),
            status => Err(format!("the registry answered with status {status} for {path}")),
        }
    }

    /// The header that answers the challenge of `reply`: the login itself, or a token for pulling.
    fn authorize(&self, reply: &Reply) -> Result<String, String> {
        let user = self.login.user.as_ref().map(|(user, password)| basic(user, password));
        let challenges: Vec<Challenge> = reply.challenges.iter().map(|c| Challenge::parse(c)).collect();
        let Some(bearer) = challenges.iter().find(|c| c.scheme == "bearer") else {
            return user.ok_or_else(|| self.denied(reply.status));
        };
        let realm = bearer.get("realm").ok_or("the registry asks for a token but does not say where to get one")?;
        let mut url = format!("{realm}{}scope={}", if realm.contains('?') { '&' } else { '?' }, percent_encode(&self.scope()));
        if let Some(service) = bearer.get("service") {
            url.push_str(&format!("&service={}", percent_encode(service)));
        }
        let failed = |e: String| format!("getting a token for the registry: {e}");
        let token = Http::new(realm).and_then(|http| http.get(&url, None, user.as_deref())).map_err(failed)?;
        if token.status != 200 {
            return Err(self.denied(token.status));
        }
        let token: Value = serde_json::from_slice(&token.body).map_err(|_| failed("the answer is not JSON".into()))?;
        let token = ["token", "access_token"].iter().find_map(|k| token.get(k).and_then(Value::as_str));
        token.map(|t| format!("Bearer {t}")).ok_or_else(|| failed("the answer has no token".into()))
    }

    fn scope(&self) -> String {
        format!("repository:{}:pull", self.repository)
    }

    fn denied(&self, status: u16) -> String {
        let why = match &self.login {
            Login { user: Some(_), .. } => "with the login stored for it",
            Login { helper: true, .. } => {
                "and its login is in a credential helper, which pgmig does not run: store it with a plain `auths` entry"
            }
            _ => "and no login is stored for it",
        };
        format!("the registry refused access (status {status}) {why} in the Docker config file")
    }
}

/// A `WWW-Authenticate` header: `Bearer realm="...",service="..."`.
struct Challenge {
    scheme: String,
    params: Vec<(String, String)>,
}

impl Challenge {
    fn parse(header: &str) -> Challenge {
        let (scheme, mut rest) = header.trim().split_once(' ').unwrap_or((header.trim(), ""));
        let mut params = Vec::new();
        while let Some((key, tail)) = rest.split_once('=') {
            let (value, tail) = match tail.strip_prefix('"') {
                Some(quoted) => quoted.split_once('"').unwrap_or((quoted, "")),
                None => tail.split_at(tail.find(',').unwrap_or(tail.len())),
            };
            params.push((key.trim_matches([' ', ',']).to_ascii_lowercase(), value.to_owned()));
            rest = tail;
        }
        Challenge { scheme: scheme.to_ascii_lowercase(), params }
    }

    fn get(&self, key: &str) -> Option<&str> {
        self.params.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }
}

/// What the Docker config file holds for a registry.
#[derive(Debug, Default, PartialEq, Eq)]
struct Login {
    user: Option<(String, String)>,
    /// Its login is kept by a credential helper.
    helper: bool,
}

impl Login {
    fn read(server: &str) -> Result<Login, String> {
        let set = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
        let dir = set("DOCKER_CONFIG").or_else(|| set("HOME").or_else(|| set("USERPROFILE")).map(|home| home.join(".docker")));
        let Some(path) = dir.map(|d| d.join("config.json")) else { return Ok(Login::default()) };
        match std::fs::read(&path) {
            Ok(bytes) => Login::find(&bytes, server).ok_or_else(|| format!("{} is not a Docker config file", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Login::default()),
            Err(e) => Err(format!("reading {}: {e}", path.display())),
        }
    }

    fn find(config: &[u8], server: &str) -> Option<Login> {
        let config: Value = serde_json::from_slice(config).ok()?;
        let stored = config.get("auths").and_then(|a| a.get(server)).and_then(|a| a.get("auth")).and_then(Value::as_str);
        let user = match stored.filter(|s| !s.is_empty()) {
            Some(auth) => {
                let text = String::from_utf8(BASE64.decode(auth).ok()?).ok()?;
                let (user, password) = text.split_once(':')?;
                Some((user.to_owned(), password.to_owned()))
            }
            None => None,
        };
        let helper = config.get("credsStore").is_some() || config.get("credHelpers").is_some_and(|h| h.get(server).is_some());
        Some(Login { helper: helper && user.is_none(), user })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        let digest = format!("sha256:{}", "0".repeat(64));
        let parse = |s: &str| Name::parse(s).map(|n| (n.host, n.repository, n.reference));
        let name = |h: &str, r: &str, t: &str| Ok((h.to_owned(), r.to_owned(), t.to_owned()));
        assert_eq!(parse("ghcr.io/a/b:v1"), name("ghcr.io", "a/b", "v1"));
        assert_eq!(parse("localhost:5000/a"), name("localhost:5000", "a", "latest"));
        assert_eq!(parse(&format!("r.io/a:v1@{digest}")), name("r.io", "a", &digest));
        for s in ["a", "/a", "r.io/", "r.io/a:", "r.io/../a", "r.io/a//b", "r.io/A", "r.io/a@sha256:0", "u:p@r.io/a", "r.io/a?x"] {
            assert!(Name::parse(s).is_err(), "{s}");
        }
    }

    #[test]
    fn challenges() {
        let c = Challenge::parse(r#"Bearer realm="https://a/token",service="r.io", scope="repository:a:pull,push",x=1"#);
        assert_eq!(c.scheme, "bearer");
        assert_eq!((c.get("realm"), c.get("service")), (Some("https://a/token"), Some("r.io")));
        assert_eq!((c.get("scope"), c.get("x")), (Some("repository:a:pull,push"), Some("1")));
        assert_eq!(Challenge::parse("Basic").scheme, "basic");
    }

    #[test]
    fn logins() {
        let user = BASE64.encode("bob:a:b");
        let config = format!(r#"{{"auths":{{"r.io":{{"auth":"{user}"}},"h.io":{{}}}},"credHelpers":{{"h.io":"x"}}}}"#);
        let find = |server| Login::find(config.as_bytes(), server).expect("config");
        assert_eq!(find("r.io"), Login { user: Some(("bob".into(), "a:b".into())), helper: false });
        assert_eq!(find("h.io"), Login { user: None, helper: true });
        assert_eq!(find("other.io"), Login::default());
        assert_eq!(Login::find(b"nonsense", "r.io"), None);
    }
}
