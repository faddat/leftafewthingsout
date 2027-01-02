//! Signed, versioned gateway discovery manifest builder and verifier.

use crate::{is_private_control_alpn, PUBLIC_ALPN_STR};
use iroh::{PublicKey, SecretKey, Signature};
use iroh_tickets::endpoint::EndpointTicket;
use std::fmt;

/// Protocol fee default in basis points (10% = 1000 bps), credited to `@faddat`.
pub const DEFAULT_FEE_BPS: u16 = 1000;
/// Protocol fee recipient handle.
pub const FEE_RECIPIENT: &str = "@faddat";
/// Current manifest schema version.
pub const MANIFEST_SCHEMA_VERSION: u32 = 1;
/// Public contributor HTTP protocol identifier.
pub const PROTOCOL_VERSION: &str = "leftafewthingsout-public-node-v1";
/// Default minimum client version derived from crate version.
pub const DEFAULT_MIN_CLIENT_VERSION: &str = env!("CARGO_PKG_VERSION");

const SIGNING_DOMAIN: &str = "lafto-gateway-manifest-v1";

/// Errors produced when building, parsing, or verifying a [`GatewayManifest`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ManifestError {
    InvalidTicket(&'static str),
    EndpointKeyMismatch,
    UnsupportedSchemaVersion(u32),
    UnsupportedProtocolVersion(String),
    InvalidAlpn(String),
    InvalidFeeBps(u16),
    InvalidFeeRecipient(String),
    InvalidSemver(String),
    ClientVersionTooOld {
        client: String,
        min_required: String,
    },
    InvalidTicketHash,
    TicketHashMismatch,
    InvalidEndpointId,
    InvalidSignatureEncoding,
    InvalidSignature,
    InvalidJson(String),
}

impl fmt::Display for ManifestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidTicket(msg) => write!(f, "invalid endpoint ticket: {msg}"),
            Self::EndpointKeyMismatch => {
                write!(f, "ticket endpoint id does not match signing key")
            }
            Self::UnsupportedSchemaVersion(v) => {
                write!(f, "unsupported manifest schema version: {v}")
            }
            Self::UnsupportedProtocolVersion(p) => {
                write!(f, "unsupported protocol version: {p}")
            }
            Self::InvalidAlpn(a) => write!(f, "invalid or forbidden manifest ALPN: {a}"),
            Self::InvalidFeeBps(bps) => write!(f, "invalid fee_bps: {bps}"),
            Self::InvalidFeeRecipient(r) => write!(f, "invalid fee_recipient: {r}"),
            Self::InvalidSemver(v) => write!(f, "invalid semantic version: {v}"),
            Self::ClientVersionTooOld {
                client,
                min_required,
            } => write!(
                f,
                "client version {client} is older than min_client_version {min_required}"
            ),
            Self::InvalidTicketHash => write!(f, "invalid ticket_sha256 format"),
            Self::TicketHashMismatch => write!(f, "ticket_sha256 does not match ticket"),
            Self::InvalidEndpointId => write!(f, "invalid endpoint_id public key"),
            Self::InvalidSignatureEncoding => write!(f, "invalid hex signature encoding"),
            Self::InvalidSignature => write!(f, "manifest Ed25519 signature verification failed"),
            Self::InvalidJson(msg) => write!(f, "invalid manifest JSON: {msg}"),
        }
    }
}

impl std::error::Error for ManifestError {}

/// Signed, versioned public gateway discovery manifest.
///
/// The manifest commits to the gateway's Ed25519 identity, protocol version,
/// minimum supported client version, public ALPN (`lafto/public/v1`), protocol
/// fee (`fee_bps = 1000` to `@faddat`), and the SHA-256 digest of the ticket
/// (`ticket_sha256`) without embedding the raw ticket itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GatewayManifest {
    pub schema_version: u32,
    pub protocol_version: String,
    pub min_client_version: String,
    pub alpn: String,
    pub fee_bps: u16,
    pub fee_recipient: String,
    pub endpoint_id: String,
    pub ticket_sha256: String,
    pub issued_at_unix: u64,
    pub signature_hex: String,
}

impl GatewayManifest {
    /// Build and sign a versioned discovery manifest bound to `key` and `ticket`.
    pub fn build_signed(
        key: &SecretKey,
        ticket: &str,
        min_client_version: impl Into<String>,
        issued_at_unix: u64,
    ) -> Result<Self, ManifestError> {
        let trimmed = ticket.trim();
        if trimmed.is_empty() || trimmed.len() > 16384 {
            return Err(ManifestError::InvalidTicket("empty or oversize ticket"));
        }
        let parsed: EndpointTicket = trimmed
            .parse()
            .map_err(|_| ManifestError::InvalidTicket("malformed endpoint ticket"))?;
        let expected_id = key.public();
        if parsed.endpoint_addr().id != expected_id {
            return Err(ManifestError::EndpointKeyMismatch);
        }

        let min_ver = min_client_version.into();
        parse_semver(&min_ver)?;

        let mut manifest = Self {
            schema_version: MANIFEST_SCHEMA_VERSION,
            protocol_version: PROTOCOL_VERSION.to_owned(),
            min_client_version: min_ver,
            alpn: PUBLIC_ALPN_STR.to_owned(),
            fee_bps: DEFAULT_FEE_BPS,
            fee_recipient: FEE_RECIPIENT.to_owned(),
            endpoint_id: expected_id.to_string(),
            ticket_sha256: sha256_hex(trimmed.as_bytes()),
            issued_at_unix,
            signature_hex: String::new(),
        };

        let payload = manifest.canonical_signing_bytes();
        let signature = key.sign(&payload);
        manifest.signature_hex = data_encoding::HEXLOWER.encode(&signature.to_bytes());
        Ok(manifest)
    }

    /// Deterministic domain-separated bytes signed by the gateway's Ed25519 key.
    pub fn canonical_signing_bytes(&self) -> Vec<u8> {
        format!(
            "{SIGNING_DOMAIN}\n\
             schema_version={}\n\
             protocol_version={}\n\
             min_client_version={}\n\
             alpn={}\n\
             fee_bps={}\n\
             fee_recipient={}\n\
             endpoint_id={}\n\
             ticket_sha256={}\n\
             issued_at_unix={}\n",
            self.schema_version,
            self.protocol_version,
            self.min_client_version,
            self.alpn,
            self.fee_bps,
            self.fee_recipient,
            self.endpoint_id,
            self.ticket_sha256,
            self.issued_at_unix,
        )
        .into_bytes()
    }

    /// Verify manifest schema, protocol version, ALPN separation, fee policy,
    /// optional ticket SHA-256 binding, optional client semver compatibility,
    /// and Ed25519 signature over the canonical payload.
    pub fn verify(
        &self,
        expected_ticket: Option<&str>,
        client_version: Option<&str>,
    ) -> Result<(), ManifestError> {
        if self.schema_version != MANIFEST_SCHEMA_VERSION {
            return Err(ManifestError::UnsupportedSchemaVersion(self.schema_version));
        }
        if self.protocol_version != PROTOCOL_VERSION {
            return Err(ManifestError::UnsupportedProtocolVersion(
                self.protocol_version.clone(),
            ));
        }
        if self.alpn != PUBLIC_ALPN_STR || is_private_control_alpn(self.alpn.as_bytes()) {
            return Err(ManifestError::InvalidAlpn(self.alpn.clone()));
        }
        if self.fee_bps > 10_000 {
            return Err(ManifestError::InvalidFeeBps(self.fee_bps));
        }
        if self.fee_recipient != FEE_RECIPIENT {
            return Err(ManifestError::InvalidFeeRecipient(
                self.fee_recipient.clone(),
            ));
        }

        let min_semver = parse_semver(&self.min_client_version)?;
        if let Some(cv) = client_version {
            let client_semver = parse_semver(cv)?;
            if client_semver < min_semver {
                return Err(ManifestError::ClientVersionTooOld {
                    client: cv.to_owned(),
                    min_required: self.min_client_version.clone(),
                });
            }
        }

        if !is_sha256_hex(&self.ticket_sha256) {
            return Err(ManifestError::InvalidTicketHash);
        }
        if let Some(ticket) = expected_ticket {
            let actual = sha256_hex(ticket.trim().as_bytes());
            if !constant_time_eq(actual.as_bytes(), self.ticket_sha256.as_bytes()) {
                return Err(ManifestError::TicketHashMismatch);
            }
        }

        let public_key: PublicKey = self
            .endpoint_id
            .parse()
            .map_err(|_| ManifestError::InvalidEndpointId)?;
        let sig_bytes = data_encoding::HEXLOWER
            .decode(self.signature_hex.as_bytes())
            .map_err(|_| ManifestError::InvalidSignatureEncoding)?;
        let signature = Signature::try_from(sig_bytes.as_slice())
            .map_err(|_| ManifestError::InvalidSignatureEncoding)?;

        public_key
            .verify(&self.canonical_signing_bytes(), &signature)
            .map_err(|_| ManifestError::InvalidSignature)?;

        Ok(())
    }

    /// Render the manifest as a `serde_json::Value`.
    pub fn to_json_value(&self) -> serde_json::Value {
        serde_json::json!({
            "schema_version": self.schema_version,
            "protocol_version": self.protocol_version,
            "min_client_version": self.min_client_version,
            "alpn": self.alpn,
            "fee_bps": self.fee_bps,
            "fee_recipient": self.fee_recipient,
            "endpoint_id": self.endpoint_id,
            "ticket_sha256": self.ticket_sha256,
            "issued_at_unix": self.issued_at_unix,
            "signature_hex": self.signature_hex,
        })
    }

    /// Serialize the manifest as pretty-printed JSON.
    pub fn to_json_string(&self) -> Result<String, ManifestError> {
        serde_json::to_string_pretty(&self.to_json_value())
            .map_err(|e| ManifestError::InvalidJson(e.to_string()))
    }

    /// Parse a manifest from JSON text. Call [`Self::verify`] before trusting fields.
    pub fn from_json_str(raw: &str) -> Result<Self, ManifestError> {
        let value: serde_json::Value = serde_json::from_str(raw)
            .map_err(|e| ManifestError::InvalidJson(e.to_string()))?;
        let obj = value
            .as_object()
            .ok_or_else(|| ManifestError::InvalidJson("manifest root must be an object".into()))?;

        let schema_u64 = obj
            .get("schema_version")
            .and_then(serde_json::Value::as_u64)
            .ok_or_else(|| ManifestError::InvalidJson("missing schema_version".into()))?;
        let schema_version = u32::try_from(schema_u64)
            .map_err(|_| ManifestError::InvalidJson("schema_version out of range".into()))?;

        let fee_u64 = obj
            .get("fee_bps")
            .and_then(serde_json::Value::as_u64)
            .ok_or_else(|| ManifestError::InvalidJson("missing fee_bps".into()))?;
        let fee_bps = u16::try_from(fee_u64)
            .map_err(|_| ManifestError::InvalidJson("fee_bps out of range".into()))?;

        let issued_at_unix = obj
            .get("issued_at_unix")
            .and_then(serde_json::Value::as_u64)
            .ok_or_else(|| ManifestError::InvalidJson("missing issued_at_unix".into()))?;

        Ok(Self {
            schema_version,
            protocol_version: get_required_str(obj, "protocol_version")?,
            min_client_version: get_required_str(obj, "min_client_version")?,
            alpn: get_required_str(obj, "alpn")?,
            fee_bps,
            fee_recipient: get_required_str(obj, "fee_recipient")?,
            endpoint_id: get_required_str(obj, "endpoint_id")?,
            ticket_sha256: get_required_str(obj, "ticket_sha256")?,
            issued_at_unix,
            signature_hex: get_required_str(obj, "signature_hex")?,
        })
    }
}

fn get_required_str(
    obj: &serde_json::Map<String, serde_json::Value>,
    field: &str,
) -> Result<String, ManifestError> {
    obj.get(field)
        .and_then(serde_json::Value::as_str)
        .map(ToOwned::to_owned)
        .ok_or_else(|| ManifestError::InvalidJson(format!("missing or non-string {field}")))
}

/// Parse a `MAJOR.MINOR.PATCH` semantic version string into a comparable tuple.
pub fn parse_semver(version: &str) -> Result<(u64, u64, u64), ManifestError> {
    let trimmed = version.trim();
    let core = trimmed.split(['-', '+']).next().unwrap_or("");
    let mut parts = core.split('.');
    let major = parts
        .next()
        .and_then(|s| s.parse::<u64>().ok())
        .ok_or_else(|| ManifestError::InvalidSemver(version.to_owned()))?;
    let minor = parts
        .next()
        .and_then(|s| s.parse::<u64>().ok())
        .ok_or_else(|| ManifestError::InvalidSemver(version.to_owned()))?;
    let patch = parts
        .next()
        .and_then(|s| s.parse::<u64>().ok())
        .ok_or_else(|| ManifestError::InvalidSemver(version.to_owned()))?;
    if parts.next().is_some() {
        return Err(ManifestError::InvalidSemver(version.to_owned()));
    }
    Ok((major, minor, patch))
}

fn is_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Compute a lowercase hex-encoded FIPS 180-4 SHA-256 digest without external crates.
pub fn sha256_hex(input: &[u8]) -> String {
    let digest = sha256_bytes(input);
    data_encoding::HEXLOWER.encode(&digest)
}

/// Compute a raw 32-byte FIPS 180-4 SHA-256 digest.
pub fn sha256_bytes(input: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (input.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity((input.len() + 9).div_ceil(64) * 64);
    padded.extend_from_slice(input);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for offset in (0..padded.len()).step_by(64) {
        let chunk = &padded[offset..offset + 64];
        let mut w = [0u32; 64];
        for (i, slot) in w.iter_mut().enumerate().take(16) {
            let j = i * 4;
            *slot = u32::from_be_bytes([chunk[j], chunk[j + 1], chunk[j + 2], chunk[j + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..(i + 1) * 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_ticket(key: &SecretKey) -> String {
        let addr = iroh::EndpointAddr::new(key.public())
            .with_relay_url("https://relay.example.org".parse().expect("valid url"));
        EndpointTicket::new(addr).to_string()
    }

    #[test]
    fn sha256_matches_nist_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn manifest_build_roundtrip_and_verify() {
        let key = SecretKey::generate();
        let ticket = sample_ticket(&key);
        let manifest =
            GatewayManifest::build_signed(&key, &ticket, "0.1.0", 1_750_000_000).expect("build");

        assert_eq!(manifest.schema_version, 1);
        assert_eq!(manifest.protocol_version, PROTOCOL_VERSION);
        assert_eq!(manifest.fee_bps, DEFAULT_FEE_BPS);
        assert_eq!(manifest.fee_bps, 1000);
        assert_eq!(manifest.fee_recipient, "@faddat");
        assert_eq!(manifest.alpn, "lafto/public/v1");
        assert_eq!(manifest.ticket_sha256, sha256_hex(ticket.as_bytes()));

        let json = manifest.to_json_string().expect("serialize");
        let parsed = GatewayManifest::from_json_str(&json).expect("deserialize");
        assert_eq!(parsed, manifest);
        assert!(parsed.verify(Some(&ticket), Some("0.1.0")).is_ok());
        assert!(parsed.verify(Some(&ticket), Some("0.2.0")).is_ok());
        assert!(parsed.verify(None, None).is_ok());
    }

    #[test]
    fn manifest_rejects_tampering_wrong_ticket_and_old_client() {
        let key = SecretKey::generate();
        let ticket = sample_ticket(&key);
        let manifest =
            GatewayManifest::build_signed(&key, &ticket, "0.2.0", 1_750_000_000).expect("build");

        // Client too old
        assert_eq!(
            manifest.verify(Some(&ticket), Some("0.1.9")),
            Err(ManifestError::ClientVersionTooOld {
                client: "0.1.9".into(),
                min_required: "0.2.0".into(),
            })
        );

        // Wrong ticket
        let other_ticket = sample_ticket(&SecretKey::generate());
        assert_eq!(
            manifest.verify(Some(&other_ticket), Some("0.2.0")),
            Err(ManifestError::TicketHashMismatch)
        );

        // Tampered fee_bps breaks signature
        let mut tampered_fee = manifest.clone();
        tampered_fee.fee_bps = 0;
        assert_eq!(
            tampered_fee.verify(Some(&ticket), Some("0.2.0")),
            Err(ManifestError::InvalidSignature)
        );

        // Tampered ALPN rejected before/at ALPN check
        let mut tampered_alpn = manifest.clone();
        tampered_alpn.alpn = "lafto/control/v1".into();
        assert!(matches!(
            tampered_alpn.verify(Some(&ticket), Some("0.2.0")),
            Err(ManifestError::InvalidAlpn(_))
        ));

        // Mismatched signing key rejected at build time
        let other_key = SecretKey::generate();
        assert_eq!(
            GatewayManifest::build_signed(&other_key, &ticket, "0.1.0", 1_750_000_000),
            Err(ManifestError::EndpointKeyMismatch)
        );
    }
}
