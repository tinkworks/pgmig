//! A synchronous connection to Postgres (or to pgmem, which speaks the same protocol).
//!
//! Queries use the simple protocol, so every value comes back in Postgres' text form: exactly what
//! the inspector compares.
//!
//! TLS follows the conninfo's `sslmode` and `sslrootcert` (the `tls` module lists the modes), on rustls,
//! when the `tls` feature (on by default) is built. A caller that builds its own [`postgres::Config`]
//! and [`rustls::ClientConfig`] (its own CA, roots, verifier, ALPN and `sslmode`) uses
//! [`Conn::connect_with_tls`]; one that builds its own [`postgres::Client`], with any
//! `MakeTlsConnect` (the connector its service already uses), uses [`Conn::from_client`]. Neither
//! path parses a conninfo. Without the `tls` feature the crate has no TLS stack of its own (no
//! rustls, no `ring`, no root store): [`Conn::connect`] connects in plaintext, or refuses a
//! conninfo that needs TLS, and [`Conn::from_client`] is how a caller brings its TLS.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(feature = "tls")]
mod provider;
#[cfg(feature = "tls")]
mod rustls_tls;
mod tls;

/// The `postgres` crate this connection wraps, re-exported so a caller building a client or a
/// config for [`Conn::from_client`] or [`Conn::connect_with_tls`] names the same `Client`/`Config`
/// version pgmig compiles against, instead of pinning a matching `postgres` version independently.
pub use postgres;
/// The `rustls` crate this connection builds on, re-exported so a caller supplying a
/// `ClientConfig` to [`Conn::connect_with_tls`] names the same `rustls` version pgmig compiles
/// against. Only with the `tls` feature.
#[cfg(feature = "tls")]
pub use rustls;

#[cfg(feature = "tls")]
pub use provider::ring_provider;

#[derive(Debug, thiserror::Error)]
pub struct Error {
    /// SQLSTATE, when the server reported one.
    pub code: Option<String>,
    pub message: String,
    /// The 1-based character position in the query the server reported the error at, if any.
    pub position: Option<u32>,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.code {
            Some(code) => write!(f, "{} (SQLSTATE {code})", self.message),
            None => f.write_str(&self.message),
        }
    }
}

impl From<postgres::Error> for Error {
    fn from(e: postgres::Error) -> Error {
        match e.as_db_error() {
            Some(db) => Error {
                code: Some(db.code().code().to_owned()),
                message: db.message().to_owned(),
                position: match db.position() {
                    Some(postgres::error::ErrorPosition::Original(n)) => Some(*n),
                    _ => None,
                },
            },
            None => Error { code: None, message: with_causes(&e), position: None },
        }
    }
}

/// `e` followed by each cause it does not already print, e.g. `error performing TLS handshake:
/// invalid peer certificate: UnknownIssuer`.
fn with_causes(e: &dyn std::error::Error) -> String {
    let mut message = e.to_string();
    let mut source = e.source();
    while let Some(cause) = source {
        let text = cause.to_string();
        if !message.contains(&text) {
            message.push_str(": ");
            message.push_str(&text);
        }
        source = cause.source();
    }
    message
}

pub type Result<T> = std::result::Result<T, Error>;

/// Connect with the settings taken out of a conninfo.
#[cfg(feature = "tls")]
fn connect_options(config: &mut postgres::Config, tls: &tls::TlsOptions) -> Result<postgres::Client> {
    rustls_tls::connect(config, tls.client_config()?)
}

/// Without the `tls` feature there is no TLS implementation to connect with: plaintext (`disable`,
/// and `prefer`, which uses TLS only when it can), or an error for a mode that needs TLS.
#[cfg(not(feature = "tls"))]
fn connect_options(config: &mut postgres::Config, tls: &tls::TlsOptions) -> Result<postgres::Client> {
    if tls.postgres_mode() == postgres::config::SslMode::Require {
        return Err(tls::config_error(
            "this sslmode needs TLS, but pgmig was built without its `tls` feature; \
             build the connection with your own TLS connector and pass it to Conn::from_client"
                .to_owned(),
        ));
    }
    tls::hosts_from_hostaddrs(config);
    Ok(config.connect(postgres::NoTls)?)
}

/// `127.0.0.0/8`, `::1`, or an IPv4-mapped `::ffff:127.x.y.z`.
pub fn is_loopback(ip: &std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => v4.is_loopback(),
        std::net::IpAddr::V6(v6) => v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback()),
    }
}

/// One row, each column in text form; `None` is SQL NULL.
pub type Row = Vec<Option<String>>;

pub struct Conn {
    client: postgres::Client,
    /// While set, the notices of a connection [`Conn::connect`] made are dropped, not logged.
    quiet: Arc<AtomicBool>,
}

/// What an [`Error`] of [`Conn::run_sensitive`] says instead of the server's message.
const MESSAGE_WITHHELD: &str = "the server's message is withheld, it may quote the sensitive statement";

/// Added for SQLSTATE 42883 without a position: an unknown function normally has one.
const NO_BINARY_OUTPUT: &str = "; if the statement returns rows, a column's type may have no binary output, which a sensitive statement needs: cast the column to text";
/// What [`Conn::query_sensitive`] says when the driver lost the server's error.
const CAUSE_LOST: &str = "the sensitive statement failed and its cause is unknown: the driver lost the server's error while it looked up the type of a result column";

/// The error of a sensitive statement, without the server's message.
fn withheld(e: postgres::Error) -> Error {
    let mut e = Error::from(e);
    if let Some(code) = &e.code {
        let hint = if code == "42883" && e.position.is_none() { NO_BINARY_OUTPUT } else { "" };
        e.message = format!("{MESSAGE_WITHHELD}{hint}");
    }
    e
}

/// A column of a sensitive query's result: `t` or `f` for a boolean, `?` for any other value.
struct Opaque(&'static str);

impl<'a> postgres::types::FromSql<'a> for Opaque {
    fn from_sql(ty: &postgres::types::Type, raw: &'a [u8]) -> std::result::Result<Self, Box<dyn std::error::Error + Sync + Send>> {
        Ok(Opaque(match (ty == &postgres::types::Type::BOOL, raw) {
            (true, [0]) => "f",
            (true, _) => "t",
            _ => "?",
        }))
    }

    fn accepts(_: &postgres::types::Type) -> bool {
        true
    }
}

impl Conn {
    /// `conninfo` is a URL (`postgres://...`) or key/value string (`host=... user=...`).
    /// `sslmode` (default `prefer`) and `sslrootcert` choose TLS and how the server is verified.
    pub fn connect(conninfo: &str) -> Result<Conn> {
        let (rest, tls) = tls::split_conninfo(conninfo)?;
        let mut config: postgres::Config = rest.parse()?;
        let tls = tls.with_parsed(config.get_ssl_mode())?;
        if tls.explicit {
            config.ssl_mode(tls.postgres_mode());
        }
        let quiet = Arc::new(AtomicBool::new(false));
        let muted = Arc::clone(&quiet);
        // The driver's own default, except while a sensitive statement runs.
        config.notice_callback(move |notice| {
            if !muted.load(Ordering::Relaxed) {
                log::info!("{}: {}", notice.severity(), notice.message());
            }
        });
        let client = connect_options(&mut config, &tls)?;
        Ok(Conn { client, quiet })
    }

    /// Connect with a caller-built [`postgres::Config`] and the caller's own rustls configuration,
    /// for a service that has already built its TLS setup (CA, roots, verifier, ALPN and
    /// `ssl_mode`). pgmig parses no conninfo and changes none of it: `tls`, when `Some`, is handed
    /// to the `postgres` crate verbatim, so roots, ALPN protocols and certificate verification are
    /// the caller's; pgmig adds no roots and installs no verifier.
    ///
    /// `config`'s `ssl_mode` is honored as the `postgres` crate and [`Conn::connect`] define it:
    /// - `SslMode::Disable` connects in plaintext, ignoring `tls`;
    /// - `SslMode::Prefer` uses TLS when the server offers it and, as in libpq, retries in
    ///   plaintext when the TLS handshake fails (a server error is not retried);
    /// - `SslMode::Require` requires TLS and fails when the server does not offer it or the
    ///   handshake fails.
    ///
    /// With `tls` as `None`, `Disable` and `Prefer` connect in plaintext, and `Require` fails (no
    /// TLS implementation). Build `tls` from the re-exported [`rustls`] (for example
    /// `pgmig::rustls`) so both sides use the same rustls version.
    ///
    /// The returned connection is one session, and pgmig relies on that: `migrate apply` holds its
    /// advisory lock on the session, and inspection sets and relies on the session's
    /// `search_path`. Use a direct connection, or one a pooler pins to a single server session
    /// (session mode); a transaction-mode pooler (for example Neon's, which wants its own direct
    /// URL for this) can run each transaction on another server connection, so the lock would not
    /// exclude other runs and an inspection could land on another `search_path`.
    ///
    /// This is synchronous. From async code, call it in `tokio::task::spawn_blocking`, moving
    /// cloned `Config` and `ClientConfig` values into the task; the `pgmig` README's "Library for
    /// services" section has a complete example.
    ///
    /// Only with the `tls` feature. A caller whose TLS is not a rustls `ClientConfig` (or that
    /// builds pgmig without the feature) connects with its own `MakeTlsConnect`:
    /// `config.connect(connector)`, then [`Conn::from_client`].
    #[cfg(feature = "tls")]
    pub fn connect_with_tls(config: &postgres::Config, tls: Option<rustls::ClientConfig>) -> Result<Conn> {
        let mut config = config.clone();
        let client = rustls_tls::connect(&mut config, tls)?;
        Ok(Conn::from_client(client))
    }

    /// Wrap a client the caller built itself: pgmig parses no conninfo, and the caller's TLS
    /// connector, CA bundle and `sslmode` are the ones in effect, exactly as the service configured
    /// them for the rest of its database access.
    ///
    /// The client is one session, and pgmig relies on that: `migrate apply` holds its advisory lock
    /// on the session, and a file without a transaction runs in it. Use a direct connection, or one
    /// a pooler pins to a single server session (session mode): a transaction-mode pooler (for
    /// example Neon's, which wants its own direct URL for this) can run each transaction on another
    /// server connection, so the lock would not exclude other runs.
    ///
    /// Take the client back with [`Conn::into_client`].
    pub fn from_client(client: postgres::Client) -> Conn {
        Conn { client, quiet: Arc::default() }
    }

    /// The client this connection wraps, as [`Conn::from_client`] was given it.
    pub fn into_client(self) -> postgres::Client {
        self.client
    }

    /// Whether `conninfo` names only servers on this machine: Unix sockets, `localhost` (or a name
    /// under `.localhost`) and loopback addresses, in `host` and `hostaddr`. No host at all is
    /// local (the default is a local socket or `localhost`).
    pub fn is_local_target(conninfo: &str) -> Result<bool> {
        let (rest, _) = tls::split_conninfo(conninfo)?;
        let config: postgres::Config = rest.parse()?;
        let host_local = |h: &postgres::config::Host| match h {
            postgres::config::Host::Tcp(name) => {
                let name = name.trim_end_matches('.').to_ascii_lowercase();
                name == "localhost"
                    || name.ends_with(".localhost")
                    || name.trim_start_matches('[').trim_end_matches(']').parse::<std::net::IpAddr>().is_ok_and(|ip| is_loopback(&ip))
            }
            #[cfg(unix)]
            postgres::config::Host::Unix(_) => true,
        };
        Ok(config.get_hosts().iter().all(host_local) && config.get_hostaddrs().iter().all(is_loopback))
    }

    /// Run one or more statements as a single simple-protocol batch (one implicit transaction).
    pub fn batch(&mut self, sql: &str) -> Result<()> {
        self.client.batch_execute(sql)?;
        Ok(())
    }

    /// Run one statement whose text must not be logged or echoed (`-- pgmig:sensitive`), ignoring any
    /// rows. An error the server reports keeps its SQLSTATE and position but not its message, which
    /// can quote the statement.
    ///
    /// It uses the extended protocol without a named statement, because the driver logs (`log` crate,
    /// debug level) the text of every simple-protocol and prepared statement. Notices the statement
    /// raises are dropped on a connection [`Conn::connect`] made; with [`Conn::connect_with_tls`] and
    /// [`Conn::from_client`] they go to the notice callback of the caller's config. What the server
    /// writes to its own log is the server's configuration.
    ///
    /// The driver asks for results in binary, so a statement that returns a column of a type without
    /// binary output (`aclitem`) fails with SQLSTATE 42883, though it works through [`Conn::batch`].
    pub fn run_sensitive(&mut self, sql: &str) -> Result<()> {
        // Not `query_typed`: that one looks up the result columns' types before it reads the outcome.
        self.muted(|client| client.execute_typed(sql, &[])).map(drop).map_err(withheld)
    }

    /// [`Conn::run_sensitive`] for a query whose rows matter: a boolean is `t` or `f`, NULL is `None`
    /// and any other value is `?`.
    ///
    /// When it fails in a transaction and returns a column of a type the driver has to look up (an
    /// enum, a domain), the driver loses the server's error: this one then says so, without a SQLSTATE.
    pub fn query_sensitive(&mut self, sql: &str) -> Result<Vec<Row>> {
        let rows = self.muted(|client| client.query_typed(sql, &[])).map_err(|e| {
            let e = withheld(e);
            // The type lookup's error in the transaction the query has just aborted, not the query's.
            if e.code.as_deref() == Some("25P02") { Error { code: None, message: CAUSE_LOST.to_owned(), position: None } } else { e }
        })?;
        let mut out = Vec::new();
        for r in rows {
            let row: Result<Row> =
                (0..r.len()).map(|i| Ok(r.try_get::<_, Option<Opaque>>(i).map_err(withheld)?.map(|v| v.0.to_owned()))).collect();
            out.push(row?);
        }
        Ok(out)
    }

    /// Run `f` with the connection's notices dropped.
    fn muted<T>(&mut self, f: impl FnOnce(&mut postgres::Client) -> T) -> T {
        self.quiet.store(true, Ordering::Relaxed);
        let res = f(&mut self.client);
        self.quiet.store(false, Ordering::Relaxed);
        res
    }

    /// Run a query and return its rows as text.
    pub fn query(&mut self, sql: &str) -> Result<Vec<Row>> {
        let mut rows = Vec::new();
        for msg in self.client.simple_query(sql)? {
            if let postgres::SimpleQueryMessage::Row(r) = msg {
                rows.push((0..r.len()).map(|i| r.get(i).map(str::to_owned)).collect());
            }
        }
        Ok(rows)
    }
}

#[cfg(test)]
mod tests {
    use super::Conn;

    #[test]
    fn local_targets() {
        for t in [
            "host=localhost user=x",
            "host=127.0.0.1",
            "host=::1",
            "host=/tmp",
            "host=db.localhost",
            "host=LOCALHOST.",
            "user=x",
            "postgres://u@localhost:5433/db",
            "postgres://u@[::1]/db",
            "postgres:///db?host=/var/run/postgresql",
            "host=localhost,127.0.0.2",
            "host=localhost hostaddr=127.0.0.1",
        ] {
            assert!(Conn::is_local_target(t).expect(t), "{t}");
        }
        for t in [
            "host=db.example.com",
            "host=10.0.0.5",
            "postgres://u@prod.internal/db",
            "host=localhost,db.example.com",
            "host=localhost hostaddr=10.0.0.5",
            "host=localhostx",
        ] {
            assert!(!Conn::is_local_target(t).expect(t), "{t}");
        }
    }

    /// Without the `tls` feature there is no TLS stack, so a conninfo that needs TLS is refused
    /// before any connection is tried (nothing listens on the port).
    #[cfg(not(feature = "tls"))]
    #[test]
    fn tls_modes_are_refused_without_the_tls_feature() {
        for mode in ["require", "verify-ca", "verify-full"] {
            let err = Conn::connect(&format!("host=127.0.0.1 port=1 user=x sslmode={mode}")).err().expect(mode);
            assert!(err.code.is_none() && err.message.contains("without its `tls` feature"), "{mode}: {err}");
        }
        // `prefer` and `disable` are plaintext, so they get as far as the refused connection.
        for mode in ["prefer", "disable"] {
            let err = Conn::connect(&format!("host=127.0.0.1 port=1 user=x sslmode={mode}")).err().expect(mode);
            assert!(!err.message.contains("`tls` feature"), "{mode}: {err}");
        }
    }
}
