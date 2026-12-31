//! TLS to the Hue bridge, pinned to the certificate seen at pairing.
//!
//! Never run against a real bridge; the tests below shake hands with a TLS
//! server of their own.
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
#[derive(Clone)]
pub enum TlsMode {
    /// Accept only the certificate with this SHA-256 (recorded at pairing).
    Pin([u8; 32]),
    /// Pairing: accept any end certificate and record its SHA-256 here, for
    /// the caller to store with the key. Signatures are still checked.
    Remember(Arc<Mutex<Option<[u8; 32]>>>),
}

impl std::fmt::Debug for TlsMode {
    /// The pinned hash shows as `<redacted>`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TlsMode::Pin(_) => f.write_str("Pin(<redacted>)"),
            TlsMode::Remember(_) => f.write_str("Remember(..)"),
        }
    }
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

/// An agent that speaks HTTPS only, with the bridge `mode` allows only, and
/// follows no redirect.
pub fn agent(mode: TlsMode) -> Result<ureq::Agent, rustls::Error> {
    agent_with(mode, TIMEOUT)
}

/// The longest a request may take: a bridge that accepts and goes silent
/// can't hold the polling thread.
const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

pub(crate) fn agent_with(mode: TlsMode, timeout: std::time::Duration) -> Result<ureq::Agent, rustls::Error> {
    let provider = Arc::new(ring());
    let verifier = PinVerifier { mode, algs: provider.signature_verification_algorithms };
    let config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(ALL_VERSIONS)?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    let connector = ().chain(TcpConnector::default()).chain(PinnedTls { config: Arc::new(config) });
    // A redirect would take the key along, to any address and unencrypted.
    // No proxy, whatever the environment says: the bridge is on this network.
    // (ureq's default takes one from the environment, config.rs:1097, and
    // run.rs:439 would then send the request through it.)
    let config = ureq::config::Config::builder()
        .https_only(true)
        .max_redirects(0)
        .timeout_global(Some(timeout))
        .proxy(None)
        .build();
    Ok(ureq::Agent::with_parts(config, connector, DefaultResolver::default()))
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
            // The first certificate this agent sees, and only that one.
            TlsMode::Remember(slot) => {
                let seen = cert_sha256(end_entity);
                match slot.lock().unwrap_or_else(|p| p.into_inner()).get_or_insert(seen) {
                    first if *first == seen => Ok(ServerCertVerified::assertion()),
                    _ => Err(rustls::Error::InvalidCertificate(CertificateError::Other(OtherError(Arc::new(
                        BridgeChanged,
                    ))))),
                }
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
    fn one_pairing_attempt_takes_one_certificate_only() {
        let slot = Arc::new(Mutex::new(None));
        let v = verifier(TlsMode::Remember(slot.clone()));
        assert!(check(&v, CERT).is_ok());
        assert!(check(&v, CERT).is_ok(), "the same again");

        let e = check(&v, b"another certificate").unwrap_err();

        assert!(is_pin_mismatch(&e), "{e:?}");
        assert_eq!(*slot.lock().unwrap(), Some(cert_sha256(CERT)), "the first one stays");
    }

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

/// The agent against a TLS server in the same process. The two certificates
/// and keys were made for this test and are used nowhere else.
#[cfg(test)]
mod real_handshake {
    use super::*;
    use std::net::TcpListener;
    static A: (&[u8], &[u8]) = (include_bytes!("testdata/a.crt.der"), include_bytes!("testdata/a.key.der"));
    static B: (&[u8], &[u8]) = (include_bytes!("testdata/b.crt.der"), include_bytes!("testdata/b.key.der"));

    /// Answers each connection with the next reply; returns what it was sent.
    fn bridge(
        cert: &'static [u8],
        key: &'static [u8],
        versions: &'static [&'static rustls::SupportedProtocolVersion],
        replies: Vec<String>,
    ) -> (u16, std::thread::JoinHandle<Vec<String>>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let t = std::thread::spawn(move || {
            let key = rustls::pki_types::PrivatePkcs8KeyDer::from(key.to_vec()).into();
            let provider = Arc::new(ring());
            let signer = provider.key_provider.load_private_key(key).unwrap();
            let certified =
                Arc::new(rustls::sign::CertifiedKey::new(vec![CertificateDer::from(cert.to_vec())], signer));
            let cfg = rustls::ServerConfig::builder_with_provider(provider)
                .with_protocol_versions(versions)
                .unwrap()
                .with_no_client_auth()
                .with_cert_resolver(Arc::new(rustls::sign::SingleCertAndKey::from(certified)));
            let cfg = Arc::new(cfg);
            let mut seen = vec![];
            for r in replies {
                let (sock, _) = l.accept().unwrap();
                sock.set_read_timeout(Some(std::time::Duration::from_secs(3))).unwrap();
                let mut s = StreamOwned::new(rustls::ServerConnection::new(cfg.clone()).unwrap(), sock);
                seen.push(read_request(&mut s));
                let _ = s.write_all(r.as_bytes());
                s.conn.send_close_notify();
                let _ = s.flush();
            }
            seen
        });
        (port, t)
    }
    /// The whole request: headers, then as many bytes as Content-Length says
    /// (a POST's body may come in a record of its own).
    fn read_request(s: &mut impl Read) -> String {
        let (mut got, mut buf) = (Vec::new(), [0; 4096]);
        loop {
            let text = String::from_utf8_lossy(&got).into_owned();
            if let Some(end) = text.find("\r\n\r\n") {
                let len = text[..end]
                    .lines()
                    .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().to_string()))
                    .and_then(|v| v.parse::<usize>().ok())
                    .unwrap_or(0);
                if got.len() >= end + 4 + len {
                    return text;
                }
            }
            match s.read(&mut buf) {
                Ok(0) | Err(_) => return String::from_utf8_lossy(&got).into_owned(),
                Ok(n) => got.extend_from_slice(&buf[..n]),
            }
        }
    }

    fn ok(body: &str) -> String {
        format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len())
    }

    #[test]
    fn remember_then_pin_over_both_versions() {
        for v in [&[&rustls::version::TLS12][..], &[&rustls::version::TLS13][..]] {
            let big = "x".repeat(300_000);
            let (port, t) = bridge(A.0, A.1, Box::leak(v.to_vec().into_boxed_slice()), vec![ok("hi"), ok(&big)]);
            let slot = Arc::new(Mutex::new(None));
            let url = format!("https://127.0.0.1:{port}/x");
            let mut r = agent(TlsMode::Remember(slot.clone())).unwrap().get(&url).call().unwrap();
            assert_eq!(r.body_mut().read_to_string().unwrap(), "hi");
            let pin = slot.lock().unwrap().unwrap();
            let mut r = agent(TlsMode::Pin(pin)).unwrap().get(&url).header("hue-application-key", "k").call().unwrap();
            assert_eq!(r.body_mut().read_to_string().unwrap().len(), big.len());
            assert!(t.join().unwrap()[1].contains("hue-application-key"));
        }
    }
    #[test]
    fn another_certificate_gets_nothing() {
        let (port, t) = bridge(B.0, B.1, ALL_VERSIONS, vec![ok("hi")]);
        let e = agent(TlsMode::Pin(cert_sha256(A.0)))
            .unwrap()
            .get(format!("https://127.0.0.1:{port}/x"))
            .header("hue-application-key", "k")
            .call()
            .unwrap_err();
        assert!(is_bridge_changed(&e), "{e:?}");
        assert_eq!(t.join().unwrap(), [""]);
    }
    #[test]
    fn a_copied_certificate_without_its_key_is_refused() {
        for v in [&[&rustls::version::TLS12][..], &[&rustls::version::TLS13][..]] {
            let (port, t) = bridge(A.0, B.1, Box::leak(v.to_vec().into_boxed_slice()), vec![ok("hi")]);
            let e = agent(TlsMode::Pin(cert_sha256(A.0)))
                .unwrap()
                .get(format!("https://127.0.0.1:{port}/x"))
                .call()
                .unwrap_err();
            let refused = ureq::Error::Rustls(rustls::Error::InvalidCertificate(CertificateError::BadSignature));
            assert_eq!(e.to_string(), refused.to_string());
            assert_eq!(t.join().unwrap(), [""]);
        }
    }
    #[test]
    fn a_bridge_that_goes_silent_lets_go() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let hold = std::thread::spawn(move || l.accept().map(|(s, _)| s)); // accepts, says nothing
        let started = std::time::Instant::now();

        let r = agent_with(TlsMode::Pin(cert_sha256(A.0)), std::time::Duration::from_millis(300))
            .unwrap()
            .get(format!("https://127.0.0.1:{port}/x"))
            .call();

        assert!(r.is_err());
        assert!(started.elapsed() < std::time::Duration::from_secs(3), "{:?}", started.elapsed());
        drop(hold.join());
    }

    #[test]
    fn pairing_gives_the_key_and_the_certificate_it_came_over() {
        let config =
            r#"{"bridgeid":"001788FFFE000000","swversion":"1968096020","apiversion":"1.68.0","modelid":"BSB002"}"#;
        let key = r#"[{"success":{"username":"made-up-key"}}]"#;
        let (port, t) = bridge(A.0, A.1, ALL_VERSIONS, vec![ok(config), ok(key)]);

        let (got, pin) = crate::smart::hue::pair_at(&format!("https://127.0.0.1:{port}"), "pc").unwrap();

        assert_eq!(got.expose(), "made-up-key");
        assert_eq!(pin, cert_sha256(A.0));
        drop(t.join());
    }

    #[test]
    fn a_pairing_whose_handshake_fails_stores_nothing() {
        // The certificate without its key: the handshake's signature fails.
        let (port, t) = bridge(A.0, B.1, ALL_VERSIONS, vec![ok("{}")]);

        let r = crate::smart::hue::pair_at(&format!("https://127.0.0.1:{port}"), "pc");

        assert!(r.is_err(), "no key, and so no certificate to keep");
        drop(t.join());
    }

    #[test]
    fn a_redirect_to_plain_http_does_not_carry_the_key() {
        let plain = TcpListener::bind("127.0.0.1:0").unwrap();
        plain.set_nonblocking(true).unwrap();
        let to = format!(
            "HTTP/1.1 302 Found\r\nlocation: http://127.0.0.1:{}/y\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
            plain.local_addr().unwrap().port()
        );
        let (port, t) = bridge(A.0, A.1, ALL_VERSIONS, vec![to]);
        let a = agent(TlsMode::Pin(cert_sha256(A.0))).unwrap();
        let c = std::thread::spawn(move || {
            let _ = a
                .get(format!("https://127.0.0.1:{port}/x"))
                .header("hue-application-key", "SECRET")
                .config()
                .timeout_global(Some(std::time::Duration::from_secs(2)))
                .build()
                .call();
        });
        t.join().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(500));
        let got = plain.accept().ok().map(|(mut s, _)| {
            s.set_nonblocking(false).unwrap();
            s.set_read_timeout(Some(std::time::Duration::from_secs(1))).unwrap();
            let mut b = [0; 2048];
            let n = s.read(&mut b).unwrap_or(0);
            String::from_utf8_lossy(&b[..n]).into_owned()
        });
        c.join().unwrap();
        assert_eq!(got, None, "it asked the other address");
    }
}
