//! TLS to the Hue bridge, pinned to the certificate seen at pairing.
//!
//! The TLS handshake path was never run against a real bridge or in tests.
//! The tests below cover only the two decisions on bytes: whether the end
//! certificate matches the pin, and what Remember mode records.
//!
//! The bridge's certificate chains to a private root and names no IP, so the
//! usual checks can't pass. [`PinVerifier`] does exactly two things instead:
//! the end certificate's SHA-256 must equal the pin (in [`TlsMode::Remember`]
//! any end certificate is taken and its hash recorded), and the handshake
//! signatures are checked by rustls's own functions with ring's algorithms.
//! There is no certificate parsing here, no expiry and no name check.
//!
//! This is the only file that uses ureq's `unversioned` transport API, which
//! may change in a minor release (hence `ureq = "~3.6"`). It leans on these
//! lines of ureq 3.6.1:
//! - `Agent::with_parts`, src/agent.rs:130;
//! - `Connector` and `chain`, src/unversioned/transport/mod.rs:121-153;
//! - `ConnectionDetails` (`uri`, `config`, `timeout`, `current_time`) and
//!   `needs_tls`, mod.rs:184-260; `Transport`, mod.rs:289-357;
//! - `TransportAdapter::new` and `set_timeout`, io.rs:32 and io.rs:50;
//! - `LazyBuffers::new`, buf.rs:65 and buf.rs:79;
//! - `Either`, chain.rs:62; `DefaultResolver`, resolver.rs:69;
//! - modelled on `RustlsConnector::connect`, src/tls/rustls.rs:34-91, and
//!   `RustlsTransport`, rustls.rs:246-283. Two differences: the timeout is
//!   set with the public `set_timeout` (measured from now, not from
//!   `details.now`), and since `check_write` is crate-private a write is
//!   followed by `flush`, which reports a deferred write error.

use std::fmt;
use std::io::{Read, Write};
use std::sync::{Arc, Mutex};

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{verify_tls12_signature, verify_tls13_signature, WebPkiSupportedAlgorithms};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{CertificateError, ClientConfig, ClientConnection, DigitallySignedStruct, OtherError, SignatureScheme};
use rustls::{StreamOwned, ALL_VERSIONS};
use ureq::unversioned::resolver::DefaultResolver;
use ureq::unversioned::transport::{
    Buffers, ConnectionDetails, Connector, Either, LazyBuffers, NextTimeout, TcpConnector, Transport, TransportAdapter,
};

use super::hue::{cert_sha256, pin_matches};

/// How the bridge's certificate is judged. There are exactly these two.
#[derive(Debug, Clone)]
pub enum TlsMode {
    /// Accept only the certificate with this SHA-256 (recorded at pairing).
    Pin([u8; 32]),
    /// Pairing: accept any end certificate and record its SHA-256 here, for
    /// the caller to store with the key. Signatures are still checked.
    Remember(Arc<Mutex<Option<[u8; 32]>>>),
}

/// The end certificate isn't the pinned one: the bridge changed (or
/// something stands in between). Pair again; never retried or repaired here.
#[derive(Debug)]
pub struct BridgeChanged;

impl fmt::Display for BridgeChanged {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the bridge changed, pair again")
    }
}

impl std::error::Error for BridgeChanged {}

/// Whether a ureq error is a pin mismatch ([`BridgeChanged`]).
pub fn is_bridge_changed(e: &ureq::Error) -> bool {
    match e {
        ureq::Error::Rustls(r) => is_pin_mismatch(r),
        ureq::Error::Io(io) => {
            io.get_ref().and_then(|i| i.downcast_ref::<rustls::Error>()).is_some_and(is_pin_mismatch)
        }
        _ => false,
    }
}

fn is_pin_mismatch(e: &rustls::Error) -> bool {
    matches!(e, rustls::Error::InvalidCertificate(CertificateError::Other(o)) if o.0.is::<BridgeChanged>())
}

/// An agent that speaks HTTPS only with the bridge `mode` allows (plain
/// http passes through untouched).
pub fn agent(mode: TlsMode) -> Result<ureq::Agent, rustls::Error> {
    let provider = Arc::new(ring());
    let verifier = PinVerifier { mode, algs: provider.signature_verification_algorithms };
    let config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(ALL_VERSIONS)?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    let connector = ().chain(TcpConnector::default()).chain(PinnedTls { config: Arc::new(config) });
    Ok(ureq::Agent::with_parts(ureq::config::Config::default(), connector, DefaultResolver::default()))
}

/// rustls's ring provider. Deprecated only for lacking post-quantum key
/// exchange, which a bridge on the home network doesn't offer anyway.
#[allow(deprecated)]
fn ring() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}

/// The certificate verifier: the pin (or Remember) plus rustls's own
/// signature checks. No other way through.
#[derive(Debug)]
struct PinVerifier {
    mode: TlsMode,
    algs: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for PinVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        match &self.mode {
            TlsMode::Pin(pin) if pin_matches(end_entity, pin) => Ok(ServerCertVerified::assertion()),
            TlsMode::Pin(_) => {
                Err(rustls::Error::InvalidCertificate(CertificateError::Other(OtherError(Arc::new(BridgeChanged)))))
            }
            TlsMode::Remember(slot) => {
                *slot.lock().unwrap_or_else(|p| p.into_inner()) = Some(cert_sha256(end_entity));
                Ok(ServerCertVerified::assertion())
            }
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(message, cert, dss, &self.algs)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, cert, dss, &self.algs)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algs.supported_schemes()
    }
}

/// Connector that wraps the TCP transport in TLS for `https` URLs.
#[derive(Debug)]
struct PinnedTls {
    config: Arc<ClientConfig>,
}

impl<In: Transport> Connector<In> for PinnedTls {
    type Out = Either<In, PinnedTransport>;

    fn connect(&self, details: &ConnectionDetails, chained: Option<In>) -> Result<Option<Self::Out>, ureq::Error> {
        let Some(transport) = chained else {
            return Err(ureq::Error::Tls("no TCP connection to wrap in TLS"));
        };
        if !details.needs_tls() || transport.is_tls() {
            return Ok(Some(Either::A(transport)));
        }
        let host = details.uri.host().ok_or(ureq::Error::Tls("no host in the bridge address"))?;
        let host = host.trim_start_matches('[').trim_end_matches(']').to_string();
        let name = ServerName::try_from(host).map_err(|_| ureq::Error::Tls("not a valid bridge address"))?;

        let mut conn = ClientConnection::new(self.config.clone(), name)?;
        let mut sock = TransportAdapter::new(transport.boxed(), details.current_time.clone());
        sock.set_timeout(details.timeout);
        conn.complete_io(&mut sock).map_err(tls_error)?;
        let buffers = LazyBuffers::new(details.config.input_buffer_size(), details.config.output_buffer_size());
        Ok(Some(Either::B(PinnedTransport { buffers, stream: StreamOwned { conn, sock } })))
    }
}

/// A rustls error inside an io error comes out as `ureq::Error::Rustls`, so
/// a pin mismatch is easy to recognise.
fn tls_error(e: std::io::Error) -> ureq::Error {
    match e.get_ref().and_then(|i| i.downcast_ref::<rustls::Error>()) {
        Some(r) => ureq::Error::Rustls(r.clone()),
        None => ureq::Error::from(e),
    }
}

/// HTTP over the pinned TLS connection.
struct PinnedTransport {
    buffers: LazyBuffers,
    stream: StreamOwned<ClientConnection, TransportAdapter>,
}

impl fmt::Debug for PinnedTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PinnedTransport")
    }
}

impl Transport for PinnedTransport {
    fn buffers(&mut self) -> &mut dyn Buffers {
        &mut self.buffers
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), ureq::Error> {
        self.stream.get_mut().set_timeout(timeout);
        let output = &self.buffers.output()[..amount];
        self.stream.write_all(output).map_err(tls_error)?;
        self.stream.flush().map_err(tls_error)
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, ureq::Error> {
        self.stream.get_mut().set_timeout(timeout);
        let input = self.buffers.input_append_buf();
        let amount = self.stream.read(input).map_err(tls_error)?;
        self.buffers.input_appended(amount);
        Ok(amount > 0)
    }

    fn is_open(&mut self) -> bool {
        self.stream.get_mut().get_mut().is_open()
    }

    fn is_tls(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CERT: &[u8] = b"stand-in bytes for the bridge's DER certificate";

    fn verifier(mode: TlsMode) -> PinVerifier {
        PinVerifier { mode, algs: ring().signature_verification_algorithms }
    }

    fn check(v: &PinVerifier, cert: &[u8]) -> Result<ServerCertVerified, rustls::Error> {
        let name = ServerName::try_from("192.168.1.2").unwrap();
        v.verify_server_cert(&CertificateDer::from(cert), &[], &name, &[], UnixTime::now())
    }

    #[test]
    fn the_pinned_certificate_is_accepted() {
        assert!(check(&verifier(TlsMode::Pin(cert_sha256(CERT))), CERT).is_ok());
    }

    #[test]
    fn another_certificate_means_the_bridge_changed() {
        let err = check(&verifier(TlsMode::Pin(cert_sha256(b"the one from pairing"))), CERT).unwrap_err();
        assert!(is_pin_mismatch(&err));
        assert!(is_bridge_changed(&ureq::Error::Rustls(err.clone())));
        let io = std::io::Error::new(std::io::ErrorKind::InvalidData, err);
        assert!(is_bridge_changed(&ureq::Error::Io(io)));
        assert!(!is_bridge_changed(&ureq::Error::Rustls(rustls::Error::InvalidCertificate(
            CertificateError::UnknownIssuer
        ))));
    }

    #[test]
    fn remember_mode_records_the_hash() {
        let slot = Arc::new(Mutex::new(None));
        assert!(check(&verifier(TlsMode::Remember(slot.clone())), CERT).is_ok());
        assert_eq!(*slot.lock().unwrap(), Some(cert_sha256(CERT)));
    }

    // The two signature methods can't be called here: rustls offers no
    // public way to build a `DigitallySignedStruct` outside a handshake.
    // What can be checked is that the schemes come from ring's provider.
    #[test]
    fn signature_schemes_are_ring_s() {
        let ring = ring().signature_verification_algorithms.supported_schemes();
        assert_eq!(verifier(TlsMode::Pin([0; 32])).supported_verify_schemes(), ring);
        assert_eq!(verifier(TlsMode::Remember(Arc::default())).supported_verify_schemes(), ring);
    }

    #[test]
    fn an_agent_can_be_built_in_both_modes() {
        assert!(agent(TlsMode::Pin([0; 32])).is_ok());
        assert!(agent(TlsMode::Remember(Arc::default())).is_ok());
    }
}
