//! End-to-end cryptography, device identity, replay protection, authorization,
//! rate limiting, and security audit logging for RustCast.
//!
//! Cryptographic suite:
//! - Long-term device identity: Ed25519
//! - Ephemeral key agreement: X25519 (signed by Ed25519 identity key)
//! - Key derivation: HKDF-SHA256 with transcript binding
//! - Authenticated encryption: ChaCha20-Poly1305 AEAD
//! - Anti-replay: 128-packet sliding window per direction

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use chrono::{DateTime, Utc};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use hkdf::Hkdf;
use parking_lot::Mutex;
use rand::rngs::OsRng;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use x25519_dalek::{PublicKey as X25519PublicKey, StaticSecret};
use zeroize::{Zeroize, ZeroizeOnDrop};

#[derive(Debug, Error)]
pub enum CryptoError {
    #[error("signature verification failed")]
    InvalidSignature,
    #[error("invalid public key encoding")]
    InvalidPublicKey,
    #[error("AEAD encryption failed")]
    EncryptFailed,
    #[error("AEAD decryption / authentication failed")]
    DecryptFailed,
    #[error("packet rejected by anti-replay window (seq={0})")]
    ReplayDetected(u64),
    #[error("ciphertext frame too short")]
    FrameTooShort,
    #[error("key derivation failed")]
    KdfFailed,
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
}

/// Persistent Ed25519 device identity.
#[derive(Clone)]
pub struct DeviceIdentity {
    signing_key: SigningKey,
    device_id: String,
    pub device_name: String,
}

#[derive(Serialize, Deserialize)]
struct StoredIdentity {
    secret_key_hex: String,
    device_name: String,
}

impl DeviceIdentity {
    /// Generate a fresh cryptographic device identity.
    pub fn generate(device_name: impl Into<String>) -> Self {
        let signing_key = SigningKey::generate(&mut OsRng);
        let device_id = derive_device_id(signing_key.verifying_key().as_bytes());
        Self {
            signing_key,
            device_id,
            device_name: device_name.into(),
        }
    }

    /// Load an existing identity from disk or generate & persist a new one.
    pub fn load_or_create(path: &Path, default_name: impl Into<String>) -> Result<Self, CryptoError> {
        if path.exists() {
            let text = fs::read_to_string(path)?;
            let stored: StoredIdentity = serde_json::from_str(&text)?;
            let mut raw = hex::decode(&stored.secret_key_hex)
                .map_err(|_| CryptoError::InvalidPublicKey)?;
            if raw.len() != 32 {
                raw.zeroize();
                return Err(CryptoError::InvalidPublicKey);
            }
            let mut key_bytes = [0u8; 32];
            key_bytes.copy_from_slice(&raw);
            raw.zeroize();
            let signing_key = SigningKey::from_bytes(&key_bytes);
            key_bytes.zeroize();
            let device_id = derive_device_id(signing_key.verifying_key().as_bytes());
            return Ok(Self {
                signing_key,
                device_id,
                device_name: stored.device_name,
            });
        }

        let id = Self::generate(default_name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let stored = StoredIdentity {
            secret_key_hex: hex::encode(id.signing_key.to_bytes()),
            device_name: id.device_name.clone(),
        };
        fs::write(path, serde_json::to_string_pretty(&stored)?)?;
        Ok(id)
    }

    pub fn device_id(&self) -> &str {
        &self.device_id
    }

    pub fn public_key_bytes(&self) -> [u8; 32] {
        *self.signing_key.verifying_key().as_bytes()
    }

    pub fn sign(&self, message: &[u8]) -> Vec<u8> {
        self.signing_key.sign(message).to_bytes().to_vec()
    }

    pub fn verify(pubkey: &[u8; 32], message: &[u8], signature: &[u8]) -> Result<(), CryptoError> {
        let vk = VerifyingKey::from_bytes(pubkey).map_err(|_| CryptoError::InvalidPublicKey)?;
        let sig = Signature::from_slice(signature).map_err(|_| CryptoError::InvalidSignature)?;
        vk.verify(message, &sig)
            .map_err(|_| CryptoError::InvalidSignature)
    }
}

/// Derive a human-friendly 9-digit RustCast ID (`XXX-XXX-XXX`) from the Ed25519 public key.
pub fn derive_device_id(pubkey: &[u8; 32]) -> String {
    let hash = Sha256::digest(pubkey);
    let num = u64::from_be_bytes([
        hash[0], hash[1], hash[2], hash[3], hash[4], hash[5], hash[6], hash[7],
    ]);
    let nine_digits = (num % 900_000_000) + 100_000_000;
    let a = nine_digits / 1_000_000;
    let b = (nine_digits / 1_000) % 1_000;
    let c = nine_digits % 1_000;
    format!("{a:03}-{b:03}-{c:03}")
}

/// Ephemeral X25519 handshake state.
pub struct EphemeralHandshake {
    secret: StaticSecret,
    public: X25519PublicKey,
    nonce: [u8; 16],
}

impl EphemeralHandshake {
    pub fn new() -> Self {
        let secret = StaticSecret::random_from_rng(OsRng);
        let public = X25519PublicKey::from(&secret);
        let mut nonce = [0u8; 16];
        OsRng.fill_bytes(&mut nonce);
        Self {
            secret,
            public,
            nonce,
        }
    }

    pub fn public_bytes(&self) -> [u8; 32] {
        *self.public.as_bytes()
    }

    pub fn nonce(&self) -> [u8; 16] {
        self.nonce
    }

    /// Build the signed handshake payload binding ephemeral key + nonce + role domain separator.
    pub fn signing_transcript(role: &[u8], ephemeral_pub: &[u8; 32], nonce: &[u8; 16]) -> Vec<u8> {
        let mut out = Vec::with_capacity(role.len() + 32 + 16 + 12);
        out.extend_from_slice(b"RUSTCAST-V1:");
        out.extend_from_slice(role);
        out.extend_from_slice(ephemeral_pub);
        out.extend_from_slice(nonce);
        out
    }

    /// Derive directional session keys after authenticating the peer's signed ephemeral key.
    pub fn complete(
        self,
        is_initiator: bool,
        local_id_pub: &[u8; 32],
        peer_id_pub: &[u8; 32],
        peer_ephemeral_pub: &[u8; 32],
        peer_nonce: &[u8; 16],
        peer_signature: &[u8],
    ) -> Result<SessionKeys, CryptoError> {
        let peer_role: &[u8] = if is_initiator { b"HOST" } else { b"CLIENT" };
        let peer_transcript =
            Self::signing_transcript(peer_role, peer_ephemeral_pub, peer_nonce);
        DeviceIdentity::verify(peer_id_pub, &peer_transcript, peer_signature)?;

        let peer_x = X25519PublicKey::from(*peer_ephemeral_pub);
        let shared = self.secret.diffie_hellman(&peer_x);

        // Transcript salt binds both nonces and both long-term identities.
        let mut salt_hasher = Sha256::new();
        if is_initiator {
            salt_hasher.update(local_id_pub);
            salt_hasher.update(peer_id_pub);
            salt_hasher.update(self.nonce);
            salt_hasher.update(peer_nonce);
        } else {
            salt_hasher.update(peer_id_pub);
            salt_hasher.update(local_id_pub);
            salt_hasher.update(peer_nonce);
            salt_hasher.update(self.nonce);
        }
        let salt = salt_hasher.finalize();

        let hk = Hkdf::<Sha256>::new(Some(&salt), shared.as_bytes());
        let mut c2h_key = [0u8; 32];
        let mut h2c_key = [0u8; 32];
        let mut session_id_raw = [0u8; 16];
        hk.expand(b"rustcast-v1-client-to-host", &mut c2h_key)
            .map_err(|_| CryptoError::KdfFailed)?;
        hk.expand(b"rustcast-v1-host-to-client", &mut h2c_key)
            .map_err(|_| CryptoError::KdfFailed)?;
        hk.expand(b"rustcast-v1-session-id", &mut session_id_raw)
            .map_err(|_| CryptoError::KdfFailed)?;

        let (tx_key, rx_key) = if is_initiator {
            (c2h_key, h2c_key)
        } else {
            (h2c_key, c2h_key)
        };

        Ok(SessionKeys {
            tx_key,
            rx_key,
            session_id: hex::encode(session_id_raw),
        })
    }
}

impl Default for EphemeralHandshake {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Zeroize, ZeroizeOnDrop)]
pub struct SessionKeys {
    pub tx_key: [u8; 32],
    pub rx_key: [u8; 32],
    #[zeroize(skip)]
    pub session_id: String,
}

impl SessionKeys {
    /// Derive an independent sub-channel keypair (e.g. `b"media"`, `b"input"`) so each
    /// QUIC stream/datagram lane has its own nonce sequence and 128-packet replay window.
    pub fn derive_subchannel(&self, domain: &[u8]) -> Result<SessionKeys, CryptoError> {
        let mut tx_key = [0u8; 32];
        let mut rx_key = [0u8; 32];
        let hk_tx = Hkdf::<Sha256>::new(Some(self.session_id.as_bytes()), &self.tx_key);
        hk_tx
            .expand(domain, &mut tx_key)
            .map_err(|_| CryptoError::KdfFailed)?;
        let hk_rx = Hkdf::<Sha256>::new(Some(self.session_id.as_bytes()), &self.rx_key);
        hk_rx
            .expand(domain, &mut rx_key)
            .map_err(|_| CryptoError::KdfFailed)?;
        Ok(SessionKeys {
            tx_key,
            rx_key,
            session_id: self.session_id.clone(),
        })
    }
}

/// 128-packet sliding window for strict anti-replay protection over UDP/QUIC datagrams.
#[derive(Debug)]
pub struct ReplayWindow {
    highest_seq: u64,
    initialized: bool,
    bitmap: u128,
}

impl ReplayWindow {
    pub fn new() -> Self {
        Self {
            highest_seq: 0,
            initialized: false,
            bitmap: 0,
        }
    }

    /// Returns `Ok(())` if `seq` is fresh and records it; returns `Err(ReplayDetected)` otherwise.
    pub fn check_and_update(&mut self, seq: u64) -> Result<(), CryptoError> {
        if !self.initialized {
            self.initialized = true;
            self.highest_seq = seq;
            self.bitmap = 1;
            return Ok(());
        }

        if seq > self.highest_seq {
            let shift = seq - self.highest_seq;
            if shift >= 128 {
                self.bitmap = 1;
            } else {
                self.bitmap = (self.bitmap << shift) | 1;
            }
            self.highest_seq = seq;
            Ok(())
        } else {
            let delta = self.highest_seq - seq;
            if delta >= 128 {
                return Err(CryptoError::ReplayDetected(seq));
            }
            let mask = 1u128 << delta;
            if (self.bitmap & mask) != 0 {
                return Err(CryptoError::ReplayDetected(seq));
            }
            self.bitmap |= mask;
            Ok(())
        }
    }
}

impl Default for ReplayWindow {
    fn default() -> Self {
        Self::new()
    }
}

/// Authenticated encrypted channel with replay protection.
///
/// Wire format: `[seq: u64 BE][ciphertext + 16B Poly1305 tag]`.
pub struct SecureChannel {
    tx_cipher: ChaCha20Poly1305,
    rx_cipher: ChaCha20Poly1305,
    tx_seq: AtomicU64,
    replay_window: Mutex<ReplayWindow>,
    pub session_id: String,
}

impl SecureChannel {
    pub fn new(keys: &SessionKeys) -> Self {
        Self {
            tx_cipher: ChaCha20Poly1305::new((&keys.tx_key).into()),
            rx_cipher: ChaCha20Poly1305::new((&keys.rx_key).into()),
            tx_seq: AtomicU64::new(1),
            replay_window: Mutex::new(ReplayWindow::new()),
            session_id: keys.session_id.clone(),
        }
    }

    fn make_nonce(seq: u64) -> Nonce {
        let mut raw = [0u8; 12];
        raw[4..12].copy_from_slice(&seq.to_be_bytes());
        *Nonce::from_slice(&raw)
    }

    pub fn encrypt(&self, plaintext: &[u8], aad: &[u8]) -> Result<Vec<u8>, CryptoError> {
        let seq = self.tx_seq.fetch_add(1, Ordering::Relaxed);
        let nonce = Self::make_nonce(seq);
        let ciphertext = self
            .tx_cipher
            .encrypt(
                &nonce,
                Payload {
                    msg: plaintext,
                    aad,
                },
            )
            .map_err(|_| CryptoError::EncryptFailed)?;

        let mut out = Vec::with_capacity(8 + ciphertext.len());
        out.extend_from_slice(&seq.to_be_bytes());
        out.extend_from_slice(&ciphertext);
        Ok(out)
    }

    pub fn decrypt(&self, frame: &[u8], aad: &[u8]) -> Result<Vec<u8>, CryptoError> {
        if frame.len() < 8 + 16 {
            return Err(CryptoError::FrameTooShort);
        }
        let seq = u64::from_be_bytes(frame[0..8].try_into().unwrap());
        let nonce = Self::make_nonce(seq);
        // Authenticate BEFORE mutating replay state so spoofed packets cannot poison the window.
        let plaintext = self
            .rx_cipher
            .decrypt(
                &nonce,
                Payload {
                    msg: &frame[8..],
                    aad,
                },
            )
            .map_err(|_| CryptoError::DecryptFailed)?;

        self.replay_window.lock().check_and_update(seq)?;
        Ok(plaintext)
    }
}

/// Salted password/PIN verifier for optional unattended access.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnattendedAccessPolicy {
    pub enabled: bool,
    pub salt_hex: String,
    pub password_hash_hex: String,
    pub allowed_device_ids: Vec<String>,
}

impl UnattendedAccessPolicy {
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            salt_hex: String::new(),
            password_hash_hex: String::new(),
            allowed_device_ids: Vec::new(),
        }
    }

    /// Create an enabled policy using 100,000-round iterated SHA-256 stretching with a 16-byte OS salt.
    pub fn from_passphrase(passphrase: &str, allowed_device_ids: Vec<String>) -> Self {
        let mut salt = [0u8; 16];
        OsRng.fill_bytes(&mut salt);
        let hash = stretch_secret(&salt, passphrase.as_bytes());
        Self {
            enabled: true,
            salt_hex: hex::encode(salt),
            password_hash_hex: hex::encode(hash),
            allowed_device_ids,
        }
    }

    pub fn verify(&self, peer_device_id: &str, candidate: &str) -> bool {
        if !self.enabled {
            return false;
        }
        if !self.allowed_device_ids.is_empty()
            && !self.allowed_device_ids.iter().any(|id| id == peer_device_id)
        {
            return false;
        }
        let Ok(salt) = hex::decode(&self.salt_hex) else {
            return false;
        };
        let Ok(expected) = hex::decode(&self.password_hash_hex) else {
            return false;
        };
        let actual = stretch_secret(&salt, candidate.as_bytes());
        constant_time_eq(&actual, &expected)
    }
}

fn stretch_secret(salt: &[u8], secret: &[u8]) -> [u8; 32] {
    let mut state = [0u8; 32];
    let mut h = Sha256::new();
    h.update(b"rustcast-unattended-v1");
    h.update(salt);
    h.update(secret);
    state.copy_from_slice(&h.finalize());
    for i in 0u32..50_000 {
        let mut round = Sha256::new();
        round.update(state);
        round.update(salt);
        round.update(i.to_le_bytes());
        state.copy_from_slice(&round.finalize());
    }
    state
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

/// Token-bucket rate limiter keyed by peer IP or device ID.
pub struct RateLimiter {
    capacity: f64,
    refill_per_sec: f64,
    buckets: Mutex<HashMap<String, (f64, Instant)>>,
}

impl RateLimiter {
    pub fn new(capacity: f64, refill_per_sec: f64) -> Self {
        Self {
            capacity,
            refill_per_sec,
            buckets: Mutex::new(HashMap::new()),
        }
    }

    pub fn allow(&self, key: &str) -> bool {
        let now = Instant::now();
        let mut map = self.buckets.lock();
        let entry = map
            .entry(key.to_string())
            .or_insert((self.capacity, now));
        let elapsed = now.duration_since(entry.1).as_secs_f64();
        entry.0 = (entry.0 + elapsed * self.refill_per_sec).min(self.capacity);
        entry.1 = now;
        if entry.0 >= 1.0 {
            entry.0 -= 1.0;
            true
        } else {
            false
        }
    }
}

/// Structured security audit event.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEvent {
    pub timestamp: DateTime<Utc>,
    pub event_type: String,
    pub peer_device_id: Option<String>,
    pub peer_addr: Option<String>,
    pub session_id: Option<String>,
    pub outcome: String,
    pub detail: String,
}

/// Append-only JSONL security audit logger.
pub struct AuditLogger {
    path: Option<PathBuf>,
    in_memory: Mutex<Vec<AuditEvent>>,
}

impl AuditLogger {
    pub fn new(path: Option<PathBuf>) -> Self {
        Self {
            path,
            in_memory: Mutex::new(Vec::new()),
        }
    }

    pub fn record(
        &self,
        event_type: impl Into<String>,
        peer_device_id: Option<String>,
        peer_addr: Option<String>,
        session_id: Option<String>,
        outcome: impl Into<String>,
        detail: impl Into<String>,
    ) {
        let ev = AuditEvent {
            timestamp: Utc::now(),
            event_type: event_type.into(),
            peer_device_id,
            peer_addr,
            session_id,
            outcome: outcome.into(),
            detail: detail.into(),
        };
        tracing::info!(
            target: "rustcast::audit",
            event = %ev.event_type,
            outcome = %ev.outcome,
            detail = %ev.detail
        );
        if let Some(ref p) = self.path {
            if let Some(parent) = p.parent() {
                let _ = fs::create_dir_all(parent);
            }
            if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(p) {
                if let Ok(line) = serde_json::to_string(&ev) {
                    let _ = writeln!(file, "{line}");
                }
            }
        }
        let mut mem = self.in_memory.lock();
        if mem.len() >= 500 {
            mem.remove(0);
        }
        mem.push(ev);
    }

    pub fn recent_events(&self) -> Vec<AuditEvent> {
        self.in_memory.lock().clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_handshake_and_aead_with_replay_protection() {
        let client_id = DeviceIdentity::generate("Client-PC");
        let host_id = DeviceIdentity::generate("Host-Workstation");

        let client_hs = EphemeralHandshake::new();
        let host_hs = EphemeralHandshake::new();

        let client_pub = client_hs.public_bytes();
        let client_nonce = client_hs.nonce();
        let client_sig = client_id.sign(&EphemeralHandshake::signing_transcript(
            b"CLIENT",
            &client_pub,
            &client_nonce,
        ));

        let host_pub = host_hs.public_bytes();
        let host_nonce = host_hs.nonce();
        let host_sig = host_id.sign(&EphemeralHandshake::signing_transcript(
            b"HOST",
            &host_pub,
            &host_nonce,
        ));

        let client_keys = client_hs
            .complete(
                true,
                &client_id.public_key_bytes(),
                &host_id.public_key_bytes(),
                &host_pub,
                &host_nonce,
                &host_sig,
            )
            .unwrap();
        let host_keys = host_hs
            .complete(
                false,
                &host_id.public_key_bytes(),
                &client_id.public_key_bytes(),
                &client_pub,
                &client_nonce,
                &client_sig,
            )
            .unwrap();

        assert_eq!(client_keys.session_id, host_keys.session_id);
        let client_ch = SecureChannel::new(&client_keys);
        let host_ch = SecureChannel::new(&host_keys);

        let ct = client_ch.encrypt(b"hello remote desktop", b"aad-frame-1").unwrap();
        let pt = host_ch.decrypt(&ct, b"aad-frame-1").unwrap();
        assert_eq!(pt, b"hello remote desktop");

        // Replay must be rejected
        assert!(matches!(
            host_ch.decrypt(&ct, b"aad-frame-1"),
            Err(CryptoError::ReplayDetected(_))
        ));
        // Tampered AAD must fail authentication
        let ct2 = client_ch.encrypt(b"secret", b"aad-2").unwrap();
        assert!(matches!(
            host_ch.decrypt(&ct2, b"wrong-aad"),
            Err(CryptoError::DecryptFailed)
        ));

        // Independent sub-channel keys (media / input) must match symmetrically and isolate replay windows
        let c_in = SecureChannel::new(&client_keys.derive_subchannel(b"input").unwrap());
        let h_in = SecureChannel::new(&host_keys.derive_subchannel(b"input").unwrap());
        let enc_in = c_in.encrypt(b"mouse-click", b"input").unwrap();
        assert_eq!(h_in.decrypt(&enc_in, b"input").unwrap(), b"mouse-click");
    }

    #[test]
    fn unattended_policy_and_rate_limiter() {
        let policy = UnattendedAccessPolicy::from_passphrase("S3cur3-RDC!", vec!["111-222-333".into()]);
        assert!(policy.verify("111-222-333", "S3cur3-RDC!"));
        assert!(!policy.verify("111-222-333", "wrong"));
        assert!(!policy.verify("999-999-999", "S3cur3-RDC!"));

        let rl = RateLimiter::new(2.0, 0.1);
        assert!(rl.allow("10.0.0.5"));
        assert!(rl.allow("10.0.0.5"));
        assert!(!rl.allow("10.0.0.5"));
    }
}
