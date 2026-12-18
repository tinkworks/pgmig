//! pgmig's own TLS on rustls (the `ring` provider): the connector for the settings a conninfo
//! names ([`TlsOptions`]) and the `postgres` crate's TLS hook over a caller's [`ClientConfig`].
//! Built with the `tls` feature; a build without it brings no TLS stack, and a caller supplies its
//! own through [`crate::Conn::from_client`].

use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};

use postgres::tls::{ChannelBinding, MakeTlsConnect, TlsConnect, TlsStream};
use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, WebPkiSupportedAlgorithms};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{CertificateError, ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

use crate::Error;
use crate::tls::{Roots, TlsOptions, Verification, config_error, hosts_from_hostaddrs, retry_without_tls};

impl TlsOptions {
    /// The rustls configuration, or `None` when TLS is off.
    // rustls 0.23.48 deprecates its ring default provider in favor of post-quantum aws-lc, which
    // this workspace does not build (Cargo.toml: ring provider only); the ring provider still works.
    #[allow(deprecated)]
    pub(crate) fn client_config(&self) -> Result<Option<ClientConfig>, Error> {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let Some(verifier) = self.verifier(provider.clone())? else { return Ok(None) };
        let mut config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| config_error(format!("TLS configuration: {e}")))?
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_no_client_auth();
        // Postgres connections advertise the `postgresql` ALPN protocol, as the sibling tinkworks
        // services' clients do; endpoints that negotiate it see the same offer from pgmig.
        config.alpn_protocols = vec![b"postgresql".to_vec()];
        Ok(Some(config))
    }

    fn verifier(&self, provider: Arc<CryptoProvider>) -> Result<Option<Arc<dyn ServerCertVerifier>>, Error> {
        let Some(verification) = self.verification() else { return Ok(None) };
        Ok(Some(match verification {
            Verification::AcceptAnyCertificate => {
                Arc::new(AcceptAnyServerCertificate { algorithms: provider.signature_verification_algorithms })
            }
            Verification::Chain => Arc::new(VerifyChainOnly { inner: self.webpki_verifier(provider)? }),
            Verification::ChainAndHostName => self.webpki_verifier(provider)?,
        }))
    }

    fn webpki_verifier(&self, provider: Arc<CryptoProvider>) -> Result<Arc<WebPkiServerVerifier>, Error> {
        let mut roots = RootCertStore::empty();
        match &self.roots {
            Roots::Bundled | Roots::System => {
                roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            }
            Roots::File(path) => {
                let read_error =
                    |e: &dyn std::fmt::Display| config_error(format!("could not read root certificate file \"{}\": {e}", path.display()));
                for cert in CertificateDer::pem_file_iter(path).map_err(|e| read_error(&e))? {
                    let cert = cert.map_err(|e| read_error(&e))?;
                    roots.add(cert).map_err(|e| read_error(&e))?;
                }
                if roots.is_empty() {
                    return Err(read_error(&"no certificates found"));
                }
            }
        }
        WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider)
            .build()
            .map_err(|e| config_error(format!("TLS configuration: {e}")))
    }
}

/// Connects with the caller's [`postgres::Config`] (its `ssl_mode` decides TLS) and, when given,
/// the caller's rustls configuration used verbatim. A `Config` given only `hostaddr`s gets each
/// address as its TLS server name, as in [`Conn::connect`](crate::Conn::connect).
pub(crate) fn connect(config: &mut postgres::Config, rustls: Option<ClientConfig>) -> Result<postgres::Client, Error> {
    hosts_from_hostaddrs(config);
    let Some(rustls) = rustls else {
        return Ok(config.connect(postgres::NoTls)?);
    };
    let make = MakeRustls::new(rustls);
    match config.connect(make.clone()) {
        Ok(client) => Ok(client),
        Err(e) if retry_without_tls(config.get_ssl_mode(), make.handshake_failed(), e.as_db_error().is_some()) => {
            config.ssl_mode(postgres::config::SslMode::Disable);
            Ok(config.connect(postgres::NoTls)?)
        }
        Err(e) => Err(e.into()),
    }
}

/// `sslmode=require` (and `prefer`) without a root certificate: encrypt, but trust whatever
/// certificate the server presents. The handshake signature is still checked, so the server must
/// hold the key of the certificate it sent.
#[derive(Debug)]
struct AcceptAnyServerCertificate {
    algorithms: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for AcceptAnyServerCertificate {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

/// `sslmode=verify-ca`: the full WebPKI check, except that a certificate for another name passes.
#[derive(Debug)]
struct VerifyChainOnly {
    inner: Arc<WebPkiServerVerifier>,
}

impl ServerCertVerifier for VerifyChainOnly {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        match self.inner.verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now) {
            Err(rustls::Error::InvalidCertificate(CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. })) => {
                Ok(ServerCertVerified::assertion())
            }
            other => other,
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

/// The `postgres` crate's TLS hook, backed by rustls.
#[derive(Clone)]
pub(crate) struct MakeRustls {
    config: Arc<ClientConfig>,
    handshake_failed: Arc<AtomicBool>,
}

impl MakeRustls {
    pub(crate) fn new(config: ClientConfig) -> MakeRustls {
        MakeRustls { config: Arc::new(config), handshake_failed: Arc::new(AtomicBool::new(false)) }
    }

    /// Whether a TLS handshake started by this connector failed.
    pub(crate) fn handshake_failed(&self) -> bool {
        self.handshake_failed.load(Ordering::Relaxed)
    }
}

impl<S> MakeTlsConnect<S> for MakeRustls
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    type Stream = RustlsStream<S>;
    type TlsConnect = RustlsConnect;
    type Error = io::Error;

    fn make_tls_connect(&mut self, domain: &str) -> Result<RustlsConnect, io::Error> {
        Ok(RustlsConnect {
            connector: tokio_rustls::TlsConnector::from(self.config.clone()),
            domain: domain.to_owned(),
            failed: self.handshake_failed.clone(),
        })
    }
}

pub(crate) struct RustlsConnect {
    connector: tokio_rustls::TlsConnector,
    domain: String,
    failed: Arc<AtomicBool>,
}

impl<S> TlsConnect<S> for RustlsConnect
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    type Stream = RustlsStream<S>;
    type Error = io::Error;
    type Future = RustlsConnectFuture<S>;

    fn connect(self, stream: S) -> RustlsConnectFuture<S> {
        // The name is only parsed here: Unix-socket connections never reach the handshake.
        match ServerName::try_from(self.domain) {
            Ok(name) => RustlsConnectFuture::Connect(Box::new(self.connector.connect(name, stream)), self.failed),
            Err(e) => {
                self.failed.store(true, Ordering::Relaxed);
                RustlsConnectFuture::Failed(Some(io::Error::new(io::ErrorKind::InvalidInput, e)))
            }
        }
    }
}

pub(crate) enum RustlsConnectFuture<S> {
    Connect(Box<tokio_rustls::Connect<S>>, Arc<AtomicBool>),
    Failed(Option<io::Error>),
}

impl<S> Future for RustlsConnectFuture<S>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    type Output = io::Result<RustlsStream<S>>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        match self.get_mut() {
            RustlsConnectFuture::Connect(connect, failed) => match Pin::new(connect.as_mut()).poll(cx) {
                Poll::Ready(Err(e)) => {
                    failed.store(true, Ordering::Relaxed);
                    Poll::Ready(Err(e))
                }
                other => other.map_ok(|s| RustlsStream(Box::new(s))),
            },
            RustlsConnectFuture::Failed(error) => {
                Poll::Ready(Err(error.take().unwrap_or_else(|| io::Error::other("TLS connect polled after completion"))))
            }
        }
    }
}

pub(crate) struct RustlsStream<S>(Box<tokio_rustls::client::TlsStream<S>>);

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncRead for RustlsStream<S> {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut *self.get_mut().0).poll_read(cx, buf)
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncWrite for RustlsStream<S> {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut *self.get_mut().0).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut *self.get_mut().0).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut *self.get_mut().0).poll_shutdown(cx)
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> TlsStream for RustlsStream<S> {
    /// No `tls-server-end-point` binding: SCRAM runs without channel binding over TLS
    /// (`channel_binding=require` is refused).
    fn channel_binding(&self) -> ChannelBinding {
        ChannelBinding::none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tls::SslMode;

    fn opts(mode: SslMode, roots: Roots) -> TlsOptions {
        TlsOptions { mode, roots, explicit: true }
    }

    #[test]
    fn client_configs_build() {
        assert!(opts(SslMode::Disable, Roots::Bundled).client_config().expect("ok").is_none());
        for m in [SslMode::Prefer, SslMode::Require, SslMode::VerifyCa, SslMode::VerifyFull] {
            let config = opts(m, Roots::Bundled).client_config().expect("config").expect("tls");
            assert_eq!(config.alpn_protocols, [b"postgresql".to_vec()], "{m:?}");
        }
    }

    #[test]
    fn missing_root_file_is_an_error() {
        let err = opts(SslMode::VerifyFull, Roots::File("/nonexistent/ca.pem".into())).client_config().expect_err("missing file");
        assert!(err.message.starts_with("could not read root certificate file"), "{}", err.message);
    }

    #[test]
    fn handshake_failure_is_recorded() {
        let make = MakeRustls::new(opts(SslMode::Require, Roots::Bundled).client_config().expect("ok").expect("tls"));
        assert!(!make.handshake_failed());
        let mut m = make.clone();
        let connect = <MakeRustls as MakeTlsConnect<tokio::io::DuplexStream>>::make_tls_connect(&mut m, "").expect("connector");
        let (client, _server) = tokio::io::duplex(64);
        drop(TlsConnect::connect(connect, client));
        assert!(make.handshake_failed(), "an unusable server name fails the handshake");
    }

    fn tls_server_names(conninfo: &str) -> Vec<ServerName<'static>> {
        let mut config: postgres::Config = conninfo.parse().expect("parses");
        hosts_from_hostaddrs(&mut config);
        config
            .get_hosts()
            .iter()
            .map(|h| match h {
                postgres::config::Host::Tcp(name) => ServerName::try_from(name.clone()).expect("server name"),
                #[cfg(unix)]
                postgres::config::Host::Unix(_) => panic!("unix socket"),
            })
            .collect()
    }

    #[test]
    fn tls_server_name_selection() {
        use std::net::IpAddr;
        let ip = |s: &str| ServerName::IpAddress(s.parse::<IpAddr>().expect("ip").into());
        assert_eq!(tls_server_names("hostaddr=127.0.0.1 user=me"), vec![ip("127.0.0.1")]);
        assert_eq!(tls_server_names("hostaddr=::1,10.0.0.2 user=me"), vec![ip("::1"), ip("10.0.0.2")]);
        assert_eq!(tls_server_names("host=db.example hostaddr=10.0.0.1 user=me"), vec![ServerName::try_from("db.example").expect("dns")]);
        assert_eq!(tls_server_names("host=10.0.0.3 user=me"), vec![ip("10.0.0.3")]);
        let mut config: postgres::Config = "hostaddr=10.0.0.1 user=me".parse().expect("parses");
        hosts_from_hostaddrs(&mut config);
        assert_eq!(config.get_hostaddrs(), ["10.0.0.1".parse::<IpAddr>().expect("ip")], "the connection still goes to hostaddr");
    }
}
