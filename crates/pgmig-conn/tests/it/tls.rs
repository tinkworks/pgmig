//! TLS against a real server. Skipped unless `PGMIG_TEST_TLS_DSN` is set (CI job `tls`):
//!
//! - `PGMIG_TEST_TLS_DSN`: key/value conninfo without `host` or ssl settings, e.g.
//!   `port=5433 user=postgres`. The server's certificate names `localhost` only.
//! - `PGMIG_TEST_TLS_ROOT`: PEM file of the CA that signed the server certificate.
//! - `PGMIG_TEST_TLS_WRONG_ROOT`: PEM file of an unrelated CA.

use std::sync::Arc;

use pgmig_conn::rustls::pki_types::CertificateDer;
use pgmig_conn::rustls::pki_types::pem::PemObject;
use pgmig_conn::{Conn, postgres, rustls};

struct Env {
    dsn: String,
    root: String,
    wrong_root: String,
}

fn env() -> Option<Env> {
    let var = |k| std::env::var(k).ok().filter(|s: &String| !s.is_empty());
    let dsn = var("PGMIG_TEST_TLS_DSN")?;
    Some(Env {
        dsn,
        root: var("PGMIG_TEST_TLS_ROOT").expect("PGMIG_TEST_TLS_ROOT"),
        wrong_root: var("PGMIG_TEST_TLS_WRONG_ROOT").expect("PGMIG_TEST_TLS_WRONG_ROOT"),
    })
}

fn ssl_in_use(conn: &mut Conn) -> String {
    let rows = conn.query("SELECT ssl::text FROM pg_stat_ssl WHERE pid = pg_backend_pid()").expect("query pg_stat_ssl");
    rows[0][0].clone().expect("ssl column")
}

#[test]
fn verify_full_with_the_right_root_connects_over_tls() {
    let Some(e) = env() else { return };
    let mut conn =
        Conn::connect(&format!("host=localhost {} sslmode=verify-full sslrootcert={}", e.dsn, e.root)).expect("verify-full connects");
    assert_eq!(ssl_in_use(&mut conn), "true");
}

#[test]
fn verify_full_url_form_connects() {
    let Some(e) = env() else { return };
    let port = e.dsn.split_whitespace().find_map(|kv| kv.strip_prefix("port=")).unwrap_or("5432");
    let mut conn = Conn::connect(&format!("postgres://postgres@localhost:{port}/postgres?sslmode=verify-full&sslrootcert={}", e.root))
        .expect("verify-full (URL) connects");
    assert_eq!(ssl_in_use(&mut conn), "true");
}

#[test]
fn verify_full_with_a_wrong_root_fails() {
    let Some(e) = env() else { return };
    let err = Conn::connect(&format!("host=localhost {} sslmode=verify-full sslrootcert={}", e.dsn, e.wrong_root))
        .err()
        .expect("a certificate from another CA is refused");
    assert!(err.message.contains("certificate"), "{err}");
}

#[test]
fn verify_full_with_the_bundled_roots_fails() {
    let Some(e) = env() else { return };
    assert!(Conn::connect(&format!("host=localhost {} sslmode=verify-full", e.dsn)).is_err());
}

#[test]
fn verify_full_checks_the_host_name_and_verify_ca_does_not() {
    let Some(e) = env() else { return };
    // The certificate names `localhost`, not 127.0.0.1.
    let ip = |mode: &str| Conn::connect(&format!("host=127.0.0.1 {} sslmode={mode} sslrootcert={}", e.dsn, e.root));
    assert!(ip("verify-full").is_err());
    let mut conn = ip("verify-ca").expect("verify-ca ignores the host name");
    assert_eq!(ssl_in_use(&mut conn), "true");
    assert!(Conn::connect(&format!("host=localhost {} sslmode=verify-ca sslrootcert={}", e.dsn, e.wrong_root)).is_err());
}

#[test]
fn require_and_prefer_encrypt_without_verifying() {
    let Some(e) = env() else { return };
    for mode in ["require", "prefer"] {
        let mut conn =
            Conn::connect(&format!("host=127.0.0.1 {} sslmode={mode}", e.dsn)).unwrap_or_else(|err| panic!("sslmode={mode}: {err}"));
        assert_eq!(ssl_in_use(&mut conn), "true", "sslmode={mode}");
    }
}

#[test]
fn disable_connects_in_plaintext() {
    let Some(e) = env() else { return };
    let mut conn = Conn::connect(&format!("host=localhost {} sslmode=disable", e.dsn)).expect("plaintext");
    assert_eq!(ssl_in_use(&mut conn), "false");
}

fn setting<'a>(e: &'a Env, key: &str) -> Option<&'a str> {
    e.dsn.split_whitespace().find_map(|kv| kv.strip_prefix(key).and_then(|v| v.strip_prefix('=')))
}

/// A caller-built config: host, port, user, dbname and ssl_mode in code, no conninfo parsing.
fn caller_config(e: &Env, ssl_mode: postgres::config::SslMode) -> postgres::Config {
    let port: u16 = setting(e, "port").unwrap_or("5432").parse().expect("port in PGMIG_TEST_TLS_DSN");
    let user = setting(e, "user").unwrap_or("postgres");
    let mut config = postgres::Config::new();
    config.host("localhost").port(port).user(user).dbname("postgres").ssl_mode(ssl_mode);
    config
}

/// A caller-built rustls config: bundled webpki roots plus a CA PEM, and the `postgresql` ALPN.
#[allow(
    deprecated,
    reason = "rustls 0.23.48 deprecates its ring provider in favor of post-quantum aws-lc, which this workspace does not build"
)]
fn caller_tls_config(root_pem: &str) -> rustls::ClientConfig {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    for cert in CertificateDer::pem_file_iter(root_pem).expect("open root CA") {
        roots.add(cert.expect("parse root CA")).expect("add root CA");
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("default TLS versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
    tls.alpn_protocols = vec![b"postgresql".to_vec()];
    tls
}

#[test]
fn caller_config_and_rustls_config_connect_over_tls() {
    let Some(e) = env() else { return };
    let config = caller_config(&e, postgres::config::SslMode::Require);
    let mut conn = Conn::connect_with_tls(&config, Some(caller_tls_config(&e.root))).expect("caller TLS config connects");
    assert_eq!(ssl_in_use(&mut conn), "true");
}

#[test]
fn caller_rustls_config_with_a_wrong_root_fails() {
    let Some(e) = env() else { return };
    let config = caller_config(&e, postgres::config::SslMode::Require);
    let err =
        Conn::connect_with_tls(&config, Some(caller_tls_config(&e.wrong_root))).err().expect("a certificate from another CA is refused");
    assert!(err.message.contains("certificate"), "{err}");
}

#[test]
fn caller_config_prefer_uses_tls_when_the_server_offers_it() {
    let Some(e) = env() else { return };
    let config = caller_config(&e, postgres::config::SslMode::Prefer);
    let mut conn = Conn::connect_with_tls(&config, Some(caller_tls_config(&e.root))).expect("prefer connects with TLS");
    assert_eq!(ssl_in_use(&mut conn), "true");
}

#[test]
fn caller_config_ssl_disable_connects_in_plaintext() {
    let Some(e) = env() else { return };
    let config = caller_config(&e, postgres::config::SslMode::Disable);
    let mut conn = Conn::connect_with_tls(&config, Some(caller_tls_config(&e.root))).expect("disable ignores the TLS config");
    assert_eq!(ssl_in_use(&mut conn), "false");
    let mut conn = Conn::connect_with_tls(&config, None).expect("disable without a TLS config");
    assert_eq!(ssl_in_use(&mut conn), "false");
}

#[test]
fn caller_config_without_a_tls_config_prefers_plaintext_and_requires_tls_fails() {
    let Some(e) = env() else { return };
    let prefer = caller_config(&e, postgres::config::SslMode::Prefer);
    let mut conn = Conn::connect_with_tls(&prefer, None).expect("prefer without TLS config connects in plaintext");
    assert_eq!(ssl_in_use(&mut conn), "false");
    let require = caller_config(&e, postgres::config::SslMode::Require);
    assert!(Conn::connect_with_tls(&require, None).is_err(), "require without a TLS config fails");
}
