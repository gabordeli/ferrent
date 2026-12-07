//! One-shot LAN discovery for the Add-server page.
//!
//! The daemon listens on a fixed gRPC port with a self-signed certificate, so
//! a plain TCP sweep finds the candidates and a verification-less TLS handshake
//! hands back the very certificate the client must pin. The user never copies a
//! PEM by hand: [`save_certificate`] writes it under the config directory.
//!
//! Verification is skipped here on purpose — the certificate is printed (its
//! SHA-256 fingerprint) and the pin dialog still asks before trusting it.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, SignatureScheme};
use tokio::net::TcpStream;

/// The daemon's gRPC port; the same value the installer and docs use.
pub const DEFAULT_PORT: u16 = 50051;
/// Hosts probed in the /24 around the local address.
const LAST_OCTET: u8 = 254;
const CONNECT_TIMEOUT: Duration = Duration::from_millis(300);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(3);

/// One reachable daemon and the certificate it presented.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub addr: SocketAddr,
    /// Colon-separated SHA-256 of the presented certificate.
    pub fingerprint: String,
    /// DER bytes of the presented certificate.
    pub der: Vec<u8>,
}

impl Hit {
    /// `https://<ip>:50051`, the form the profile's Server URL field wants.
    #[must_use]
    pub fn url(&self) -> String {
        format!("https://{}", self.addr)
    }

    /// A profile name the user can overwrite, e.g. `ferrent-192-168-2-27`.
    #[must_use]
    pub fn profile_name(&self) -> String {
        format!("ferrent-{}", self.addr.ip().to_string().replace('.', "-"))
    }
}

/// Sweeps the local /24 on the daemon port and returns what answered.
///
/// # Errors
///
/// Fails when the local IPv4 address cannot be determined, which is the one
/// fact the sweep needs and cannot guess.
pub async fn scan() -> Result<Vec<Hit>, String> {
    let local = local_ipv4()?;
    let octets = local.octets();
    let mut tasks = Vec::with_capacity(usize::from(LAST_OCTET));
    for host in 1..=LAST_OCTET {
        let ip = Ipv4Addr::new(octets[0], octets[1], octets[2], host);
        if ip == local || ip == octets_with(octets, 0) || ip == octets_with(octets, 255) {
            continue;
        }
        tasks.push(tokio::spawn(probe(ip)));
    }
    let mut hits = Vec::new();
    for task in tasks {
        if let Ok(Some(hit)) = task.await {
            hits.push(hit);
        }
    }
    hits.sort_by_key(|hit| match hit.addr.ip() {
        IpAddr::V4(ip) => ip.octets(),
        IpAddr::V6(_) => [0, 0, 0, 0],
    });
    Ok(hits)
}

fn octets_with(octets: [u8; 4], last: u8) -> Ipv4Addr {
    Ipv4Addr::new(octets[0], octets[1], octets[2], last)
}

async fn probe(ip: Ipv4Addr) -> Option<Hit> {
    let addr = SocketAddr::from((ip, DEFAULT_PORT));
    let stream = tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(addr))
        .await
        .ok()?
        .ok()?;
    let (fingerprint, der) = tokio::time::timeout(HANDSHAKE_TIMEOUT, presented_cert(ip, stream))
        .await
        .ok()?
        .ok()?;
    Some(Hit {
        addr,
        fingerprint,
        der,
    })
}

async fn presented_cert(ip: Ipv4Addr, stream: TcpStream) -> Result<(String, Vec<u8>), String> {
    let config = ClientConfig::builder()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AcceptAnyCertificate))
        .with_no_client_auth();
    let name = ServerName::IpAddress(IpAddr::V4(ip).into());
    let stream = tokio_rustls::TlsConnector::from(Arc::new(config))
        .connect(name, stream)
        .await
        .map_err(|error| error.to_string())?;
    let (_, session) = stream.get_ref();
    let certificates = session
        .peer_certificates()
        .ok_or_else(|| "no certificate presented".to_owned())?;
    let der = certificates
        .first()
        .ok_or_else(|| "empty certificate chain".to_owned())?
        .as_ref()
        .to_vec();
    Ok((ferrent_protocol::tls::fingerprint(&der), der))
}

/// The local IPv4 address of the default route: one UDP `connect` picks it
/// without sending a packet.
fn local_ipv4() -> Result<Ipv4Addr, String> {
    if let Ok(socket) = std::net::UdpSocket::bind("0.0.0.0:0") {
        for probe in ["8.8.8.8:53", "1.1.1.1:53"] {
            if socket.connect(probe).is_ok() {
                if let Ok(IpAddr::V4(ip)) = socket.local_addr().map(|addr| addr.ip()) {
                    return Ok(ip);
                }
            }
        }
    }
    #[cfg(target_os = "linux")]
    if let Some(ip) = local_ipv4_from_ip_command() {
        return Ok(ip);
    }
    Err("cannot determine the local network address".to_owned())
}

/// Fallback for hosts without a default route: ask `ip route`'s neighbour.
#[cfg(target_os = "linux")]
fn local_ipv4_from_ip_command() -> Option<Ipv4Addr> {
    let output = std::process::Command::new("ip")
        .args(["-4", "-o", "addr", "show", "scope", "global"])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    for line in text.lines() {
        if let Some(rest) = line.split(" inet ").nth(1) {
            let address = rest.split('/').next()?;
            if let Ok(ip) = address.parse() {
                return Some(ip);
            }
        }
    }
    None
}

/// Writes the presented certificate as the profile's CA file (PEM), creating
/// the directory when needed.
///
/// # Errors
///
/// Fails when the path has no parent, the directory cannot be created, or the
/// file cannot be written.
pub fn save_certificate(path: &Path, der: &[u8]) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|error| format!("cannot create {}: {error}", dir.display()))?;
    }
    let pem = pem::encode(&pem::Pem::new("CERTIFICATE", der));
    std::fs::write(path, pem).map_err(|error| format!("cannot write {}: {error}", path.display()))
}

/// The certificate path used by a scanned profile.
#[must_use]
pub fn certificate_path(name: &str) -> PathBuf {
    ferrent_platform::user_config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("certs")
        .join(format!("{name}.pem"))
}

/// Accepts whatever the server presents; the fingerprint is the trust decision.
#[derive(Debug)]
struct AcceptAnyCertificate;

impl ServerCertVerifier for AcceptAnyCertificate {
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
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        rustls::crypto::ring::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::{Hit, certificate_path};
    use std::net::{Ipv4Addr, SocketAddr};

    fn hit() -> Hit {
        Hit {
            addr: SocketAddr::from((Ipv4Addr::new(192, 168, 2, 27), 50051)),
            fingerprint: "ed:19".to_owned(),
            der: vec![1, 2, 3],
        }
    }

    #[test]
    fn the_url_is_the_form_the_profile_field_expects() {
        assert_eq!(hit().url(), "https://192.168.2.27:50051");
    }

    #[test]
    fn the_profile_name_is_filesystem_safe() {
        assert_eq!(hit().profile_name(), "ferrent-192-168-2-27");
        assert!(
            certificate_path(&hit().profile_name())
                .to_string_lossy()
                .ends_with("certs/ferrent-192-168-2-27.pem")
        );
    }

    /// Not part of the CI gate: it needs a daemon on the runner's LAN. Run it
    /// by hand after touching the scan (`--ignored --nocapture`).
    #[test]
    #[ignore = "needs a reachable ferrentd on the local network"]
    fn the_scan_finds_a_daemon_and_writes_a_usable_certificate() {
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let hits = runtime.block_on(super::scan()).expect("scan");
        for hit in &hits {
            println!("{} {}", hit.addr, hit.fingerprint);
        }
        let Some(hit) = hits.first() else {
            panic!("no daemon answered; is ferrentd listening on :50051?");
        };
        let path = std::env::temp_dir().join("ferrent-scan-test.pem");
        super::save_certificate(&path, &hit.der).expect("write certificate");
        let pem = std::fs::read_to_string(&path).expect("read it back");
        assert_eq!(
            ferrent_protocol::tls::fingerprint_from_pem(&pem).expect("valid PEM"),
            hit.fingerprint,
            "the saved certificate must be the one that was presented"
        );
        std::fs::remove_file(&path).ok();
    }
}
