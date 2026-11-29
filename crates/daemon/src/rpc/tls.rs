//! Self-signed TLS material for the daemon.

use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::Path;

use rcgen::generate_simple_self_signed;
use sha2::{Digest, Sha256};

/// PEM certificate/key pair plus the SHA-256 certificate fingerprint.
#[derive(Clone, Debug)]
pub struct TlsMaterial {
    pub cert_pem: String,
    pub key_pem: String,
    pub fingerprint: String,
}

impl TlsMaterial {
    /// Generates a fresh self-signed certificate for the local names.
    pub fn generate() -> io::Result<Self> {
        Self::generate_named(&[])
    }

    /// Generates a fresh self-signed certificate for the local names plus
    /// `extra`. A non-loopback bind needs its address here: the clients check
    /// the host (or IP) they dial against the subject alternative names.
    pub fn generate_named(extra: &[String]) -> io::Result<Self> {
        let mut subjects = vec!["localhost".to_owned(), "ferrent.local".to_owned()];
        for name in extra {
            let name = name.trim();
            if !name.is_empty() && !subjects.iter().any(|known| known == name) {
                subjects.push(name.to_owned());
            }
        }
        let certified = generate_simple_self_signed(subjects)
            .map_err(|error| io::Error::other(error.to_string()))?;

        let cert_pem = certified.cert.pem();
        let key_pem = certified.signing_key.serialize_pem();
        let fingerprint = fingerprint(certified.cert.der().as_ref());

        Ok(Self {
            cert_pem,
            key_pem,
            fingerprint,
        })
    }

    /// Loads the certificate/key from `dir`, generating and persisting a pair on
    /// first use. An existing certificate is reused as it is; delete it to pick
    /// up a new subject set (and expect the fingerprint to change).
    pub fn load_or_generate(dir: &Path) -> io::Result<Self> {
        Self::load_or_generate_named(dir, &[])
    }

    /// Like [`Self::load_or_generate`], with `extra` subject names for a
    /// certificate generated on this run.
    pub fn load_or_generate_named(dir: &Path, extra: &[String]) -> io::Result<Self> {
        let cert_path = dir.join("tls-cert.pem");
        let key_path = dir.join("tls-key.pem");
        let fingerprint_path = dir.join("tls-fingerprint.txt");

        if cert_path.exists() && key_path.exists() {
            let cert_pem = fs::read_to_string(&cert_path)?;
            let key_pem = fs::read_to_string(&key_path)?;
            let fingerprint = if fingerprint_path.exists() {
                fs::read_to_string(&fingerprint_path)?.trim().to_owned()
            } else {
                fingerprint_from_pem(&cert_pem)?
            };
            return Ok(Self {
                cert_pem,
                key_pem,
                fingerprint,
            });
        }

        let material = Self::generate_named(extra)?;
        fs::create_dir_all(dir)?;
        fs::write(&cert_path, &material.cert_pem)?;
        ferrent_platform::write_secret(&key_path, material.key_pem.as_bytes())?;
        fs::write(&fingerprint_path, &material.fingerprint)?;
        Ok(material)
    }
}

/// The subject names a certificate needs for `bind`: its host part when that
/// is a concrete address. Loopback and wildcard binds are covered by the
/// default `localhost`, so they add nothing.
#[must_use]
pub fn bind_subjects(bind: &str) -> Vec<String> {
    let host = match bind.rsplit_once(':') {
        Some((host, _)) => host,
        None => bind,
    };
    let host = host.trim().trim_matches(['[', ']']);
    match host {
        "" | "127.0.0.1" | "::1" | "0.0.0.0" | "::" => Vec::new(),
        other => vec![other.to_owned()],
    }
}

fn fingerprint_from_pem(cert_pem: &str) -> io::Result<String> {
    let mut reader = cert_pem.as_bytes();
    let certificate = rustls_pemfile::certs(&mut reader)
        .next()
        .transpose()?
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "no certificate in PEM"))?;
    Ok(fingerprint(certificate.as_ref()))
}

fn fingerprint(der: &[u8]) -> String {
    let digest = Sha256::digest(der);
    let mut output = String::with_capacity(digest.len() * 3);
    for (index, byte) in digest.iter().enumerate() {
        if index > 0 {
            output.push(':');
        }
        write!(output, "{byte:02x}").expect("write to String");
    }
    output
}

#[cfg(test)]
mod tests {
    use super::bind_subjects;

    #[test]
    fn loopback_and_wildcard_binds_need_no_extra_subject() {
        for bind in [
            "127.0.0.1:50051",
            "[::1]:50051",
            "0.0.0.0:50051",
            "[::]:50051",
        ] {
            assert!(bind_subjects(bind).is_empty(), "{bind}");
        }
    }

    #[test]
    fn a_concrete_address_lands_in_the_certificate() {
        assert_eq!(
            bind_subjects("192.168.2.27:50051"),
            vec!["192.168.2.27".to_owned()]
        );
        assert_eq!(bind_subjects("[fd00::1]:50051"), vec!["fd00::1".to_owned()]);
    }
}
