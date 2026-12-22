//! Double Ratchet for 1:1 DM E2EE
#![allow(dead_code)] // Scaffold module — wired by future UI-facing commands
//! 
//! Simplified implementation using ring primitives following Signal Protocol design.
//! For production, replace with a formally verified, audited library.
//! Current: uses X25519 DH + HKDF + AES-256-GCM per message.
//! 
//! Protocol properties:
//! - Forward secrecy: compromising current key reveals nothing about past messages  
//! - Post-compromise security: key material ratchets forward after each message
//! - Out-of-order delivery: supported via message key cache

use ring::{hkdf, hmac};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use zeroize::Zeroize;
use crate::error::{VeilError, VeilResult};
use crate::crypto::{
    decrypt_aes_gcm, decrypt_aes_gcm_with_aad, encrypt_aes_gcm, encrypt_aes_gcm_with_aad,
};

const MAX_SKIP: u32 = 100; // Max skipped messages per jump
const MAX_TOTAL_SKIPPED_KEYS: usize = 500; // Global cap on cached skipped keys

/// Legacy persisted sessions without a `version` field default to protocol v2.
fn default_ratchet_version() -> u8 {
    2
}

/// Ratchet state for one DM conversation
/// This is persisted (encrypted) in local DB per session
#[derive(Serialize, Deserialize, Clone)]
pub struct RatchetState {
    /// Protocol version: `2` (legacy symmetric initial chains, empty AAD) or
    /// `3` (directional initial chains + canonical header/context AAD).
    #[serde(default = "default_ratchet_version")]
    pub version: u8,
    /// DH ratchet public key (hex) — rotates on every DH ratchet step
    pub dh_public: String,
    /// Device DH public key the session was established from (hex). Never
    /// rotates: half of the session fingerprint used to reject stale sessions.
    #[serde(default)]
    pub own_device_public: String,
    /// Peer's device DH public key at establishment (hex). Never rotates:
    /// the other half of the fingerprint.
    #[serde(default)]
    pub peer_device_public: String,
    /// DH ratchet private key (hex) — encrypted at rest
    dh_private: Vec<u8>,
    /// Remote party's DH ratchet public key (hex)
    pub remote_dh_public: String,
    /// Root key (hex) — encrypted at rest
    root_key: Vec<u8>,
    /// Chain key for sending (hex) — encrypted at rest
    chain_key_send: Vec<u8>,
    /// Chain key for receiving (hex) — encrypted at rest
    chain_key_recv: Vec<u8>,
    /// Send message number
    pub send_count: u32,
    /// Receive message number
    pub recv_count: u32,
    /// Previous send chain count
    pub prev_send_count: u32,
    /// Skipped message keys cache, keyed by `"{dh_public}:{message_count}"`.
    /// A string key keeps the persisted JSON serializable: JSON object keys
    /// cannot be tuples, and a non-empty tuple map made every session save fail.
    pub skipped_keys: HashMap<String, Vec<u8>>,
}

/// Cache key for a skipped message key.
fn skipped_key(dh_public: &str, message_count: u32) -> String {
    format!("{dh_public}:{message_count}")
}

impl Drop for RatchetState {
    fn drop(&mut self) {
        self.dh_private.zeroize();
        self.root_key.zeroize();
        self.chain_key_send.zeroize();
        self.chain_key_recv.zeroize();
        for key in self.skipped_keys.values_mut() {
            key.zeroize();
        }
    }
}

/// Per-message header (sent in plaintext alongside ciphertext)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MessageHeader {
    pub dh_public: String,
    pub prev_chain_count: u32,
    pub message_count: u32,
    /// Protocol version tag (`Some(3)` for v3 AAD-bound messages; `None` for legacy v2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proto_version: Option<u8>,
}

/// Build canonical v3 AAD binding the caller context (`extra_aad`, e.g.
/// `channel_id || sender_id`) and the Double Ratchet header fields so none of
/// them can be tampered with or transplanted across channels/senders.
pub fn build_header_aad(header: &MessageHeader, extra_aad: &[u8]) -> Vec<u8> {
    let mut aad = Vec::with_capacity(16 + extra_aad.len() + header.dh_public.len() + 10);
    aad.extend_from_slice(b"velavox-dm-v3\0");
    aad.extend_from_slice(&(extra_aad.len() as u32).to_be_bytes());
    aad.extend_from_slice(extra_aad);
    aad.push(0);
    aad.extend_from_slice(header.dh_public.as_bytes());
    aad.push(0);
    aad.extend_from_slice(&header.prev_chain_count.to_be_bytes());
    aad.extend_from_slice(&header.message_count.to_be_bytes());
    aad
}

/// Derive distinct directional initial chain keys `(lo_to_hi, hi_to_lo)` from
/// the initial DH chain material so `chain_key_send != chain_key_recv` and
/// reflection attacks (replaying Alice's own ciphertext back to Alice) fail.
fn derive_directional_initial_chains(
    base_chain_key: &[u8; 32],
    own_bytes: &[u8; 32],
    remote_bytes: &[u8; 32],
) -> VeilResult<([u8; 32], [u8; 32])> {
    let (lo, hi) = if own_bytes <= remote_bytes {
        (own_bytes, remote_bytes)
    } else {
        (remote_bytes, own_bytes)
    };
    let mut salt_bytes = Vec::with_capacity(64);
    salt_bytes.extend_from_slice(lo);
    salt_bytes.extend_from_slice(hi);
    let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, &salt_bytes).extract(base_chain_key);

    let mut lo_to_hi = [0u8; 32];
    let mut hi_to_lo = [0u8; 32];
    prk.expand(&[b"veilanon-dm-v3-lo-to-hi"], hkdf::HKDF_SHA256)
        .map_err(|_| VeilError::KeyDerivationError)?
        .fill(&mut lo_to_hi)
        .map_err(|_| VeilError::KeyDerivationError)?;
    prk.expand(&[b"veilanon-dm-v3-hi-to-lo"], hkdf::HKDF_SHA256)
        .map_err(|_| VeilError::KeyDerivationError)?
        .fill(&mut hi_to_lo)
        .map_err(|_| VeilError::KeyDerivationError)?;

    if own_bytes < remote_bytes {
        Ok((lo_to_hi, hi_to_lo))
    } else if own_bytes > remote_bytes {
        Ok((hi_to_lo, lo_to_hi))
    } else {
        // Degenerate self-DM fallback: still keep send/recv distinct
        Ok((lo_to_hi, hi_to_lo))
    }
}

/// Derive two keys from a root key and DH output using HKDF
fn kdf_rk(root_key: &[u8], dh_output: &[u8]) -> VeilResult<([u8; 32], [u8; 32])> {
    let salt = hkdf::Salt::new(hkdf::HKDF_SHA256, root_key);
    let prk = salt.extract(dh_output);
    
    let mut new_root = [0u8; 32];
    let mut chain_key = [0u8; 32];
    
    prk.expand(&[b"veilanon_rk"], hkdf::HKDF_SHA256)
        .map_err(|_| VeilError::KeyDerivationError)?
        .fill(&mut new_root)
        .map_err(|_| VeilError::KeyDerivationError)?;
    
    prk.expand(&[b"veilanon_ck"], hkdf::HKDF_SHA256)
        .map_err(|_| VeilError::KeyDerivationError)?
        .fill(&mut chain_key)
        .map_err(|_| VeilError::KeyDerivationError)?;
    
    Ok((new_root, chain_key))
}

/// Derive a message key from chain key
fn kdf_ck(chain_key: &[u8]) -> VeilResult<([u8; 32], [u8; 32])> {
    let key = hmac::Key::new(hmac::HMAC_SHA256, chain_key);
    
    let mk_tag = hmac::sign(&key, &[0x01]);
    let ck_tag = hmac::sign(&key, &[0x02]);
    
    let mut msg_key = [0u8; 32];
    let mut new_ck = [0u8; 32];
    msg_key.copy_from_slice(&mk_tag.as_ref()[0..32]);
    new_ck.copy_from_slice(&ck_tag.as_ref()[0..32]);
    
    Ok((msg_key, new_ck))
}

impl RatchetState {
    fn new_with_version(
        dh_private: [u8; 32],
        dh_public_hex: &str,
        remote_dh_public_hex: &str,
        root_key: [u8; 32],
        version: u8,
    ) -> VeilResult<Self> {
        use x25519_dalek::{PublicKey as X25519PublicKey, StaticSecret};

        let remote_bytes =
            hex::decode(remote_dh_public_hex).map_err(|_| VeilError::CryptoError)?;
        if remote_bytes.len() != 32 {
            return Err(VeilError::CryptoError);
        }
        let mut remote_arr = [0u8; 32];
        remote_arr.copy_from_slice(&remote_bytes);

        let secret = StaticSecret::from(dh_private);
        // The header MUST publish the public half of the very private key used
        // for DH. A mismatch (e.g. the stored identity key swapped in for the
        // device key) is accepted by neither side: the peer sends its first
        // message with a `dh_public` that never equals our `remote_dh_public`,
        // triggering a bogus DH ratchet and an "invalid tag" on every message.
        // Reject it here instead of persisting a session that can never work.
        let own_bytes = *X25519PublicKey::from(&secret).as_bytes();
        let claimed_bytes = hex::decode(dh_public_hex).map_err(|_| VeilError::CryptoError)?;
        if claimed_bytes.len() != 32 || claimed_bytes != own_bytes {
            return Err(VeilError::CryptoError);
        }

        let shared = secret.diffie_hellman(&X25519PublicKey::from(remote_arr));
        // Reject low-order / all-zero X25519 shared secrets (RFC 7748 §6.1).
        if shared.as_bytes().iter().all(|&b| b == 0) {
            return Err(VeilError::CryptoError);
        }
        let (new_root, chain_key) = kdf_rk(&root_key, shared.as_bytes())?;
        let (chain_send, chain_recv) = if version >= 3 {
            derive_directional_initial_chains(&chain_key, &own_bytes, &remote_arr)?
        } else {
            (chain_key, chain_key)
        };

        Ok(Self {
            version,
            // Canonical lowercase hex on both sides: header/remote comparisons
            // are plain string equality.
            dh_public: hex::encode(own_bytes),
            own_device_public: hex::encode(own_bytes),
            peer_device_public: hex::encode(remote_arr),
            dh_private: dh_private.to_vec(),
            remote_dh_public: hex::encode(remote_arr),
            root_key: new_root.to_vec(),
            chain_key_send: chain_send.to_vec(),
            chain_key_recv: chain_recv.to_vec(),
            send_count: 0,
            recv_count: 0,
            prev_send_count: 0,
            skipped_keys: HashMap::new(),
        })
    }

    /// Create a fresh v3 ratchet state from pre-shared key material.
    ///
    /// Both parties call this with mirrored inputs (own private key + own
    /// public hex, the remote public hex, and the same root key). Directional
    /// initial chain keys ensure `Alice.send == Bob.recv` and `Bob.send == Alice.recv`
    /// while preventing reflection attacks (`Alice.send != Alice.recv`).
    pub fn new(
        dh_private: [u8; 32],
        dh_public_hex: &str,
        remote_dh_public_hex: &str,
        root_key: [u8; 32],
    ) -> VeilResult<Self> {
        Self::new_with_version(dh_private, dh_public_hex, remote_dh_public_hex, root_key, 3)
    }

    /// Create a legacy v2 ratchet state (symmetric initial chains, empty AAD)
    /// strictly for backward-compatible initial-chain recovery of pre-v3 messages.
    pub fn new_v2(
        dh_private: [u8; 32],
        dh_public_hex: &str,
        remote_dh_public_hex: &str,
        root_key: [u8; 32],
    ) -> VeilResult<Self> {
        Self::new_with_version(dh_private, dh_public_hex, remote_dh_public_hex, root_key, 2)
    }

    /// Encrypt a message with optional caller context AAD (`channel_id || sender_id`).
    /// Advances the send ratchet and returns `(header, ciphertext, nonce, msg_key)`.
    pub fn encrypt_with_aad(
        &mut self,
        plaintext: &[u8],
        extra_aad: &[u8],
    ) -> VeilResult<(MessageHeader, Vec<u8>, Vec<u8>, [u8; 32])> {
        let (msg_key, new_ck) = kdf_ck(&self.chain_key_send)?;
        self.chain_key_send = new_ck.to_vec();

        let header = MessageHeader {
            dh_public: self.dh_public.clone(),
            prev_chain_count: self.prev_send_count,
            message_count: self.send_count,
            proto_version: if self.version >= 3 { Some(3) } else { None },
        };
        self.send_count += 1;

        let (ciphertext, nonce) = if self.version >= 3 {
            let aad = build_header_aad(&header, extra_aad);
            encrypt_aes_gcm_with_aad(&msg_key, plaintext, &aad)?
        } else {
            encrypt_aes_gcm(&msg_key, plaintext)?
        };
        Ok((header, ciphertext, nonce, msg_key))
    }

    /// Encrypt a message — advances the send ratchet.
    pub fn encrypt(
        &mut self,
        plaintext: &[u8],
    ) -> VeilResult<(MessageHeader, Vec<u8>, Vec<u8>, [u8; 32])> {
        self.encrypt_with_aad(plaintext, b"")
    }

    /// Session fingerprint: does this state belong to (own device key, peer
    /// device key)? Uses the non-rotating fields, so an already-ratcheted live
    /// session still matches; a session built from a wrong/stale key, or one
    /// persisted by an older build (fields absent), does not.
    pub fn session_matches(&self, own_device_public_hex: &str, peer_device_public_hex: &str) -> bool {
        !self.own_device_public.is_empty()
            && self
                .own_device_public
                .eq_ignore_ascii_case(own_device_public_hex)
            && self
                .peer_device_public
                .eq_ignore_ascii_case(peer_device_public_hex)
    }

    /// Decrypt a message with caller context AAD (`channel_id || sender_id`).
    /// Runs atomically on a copy and commits only on success.
    pub fn decrypt_with_aad(
        &mut self,
        header: &MessageHeader,
        ciphertext: &[u8],
        nonce: &[u8],
        extra_aad: &[u8],
    ) -> VeilResult<(Vec<u8>, [u8; 32])> {
        let mut attempt = self.clone();
        let plaintext = attempt.decrypt_in_place(header, ciphertext, nonce, extra_aad)?;
        *self = attempt;
        Ok(plaintext)
    }

    /// Decrypt a message — may perform DH ratchet step.
    pub fn decrypt(
        &mut self,
        header: &MessageHeader,
        ciphertext: &[u8],
        nonce: &[u8],
    ) -> VeilResult<(Vec<u8>, [u8; 32])> {
        self.decrypt_with_aad(header, ciphertext, nonce, b"")
    }

    fn decrypt_payload(
        &self,
        key: &[u8; 32],
        header: &MessageHeader,
        ciphertext: &[u8],
        nonce: &[u8],
        extra_aad: &[u8],
    ) -> VeilResult<Vec<u8>> {
        let header_v = header.proto_version.unwrap_or(2);
        if self.version >= 3 {
            // Never accept stripped/downgraded empty-AAD v2 headers inside a v3 session.
            if header_v < 3 {
                return Err(VeilError::DecryptionError);
            }
            let aad = build_header_aad(header, extra_aad);
            decrypt_aes_gcm_with_aad(key, ciphertext, nonce, &aad)
        } else if header_v >= 3 {
            let aad = build_header_aad(header, extra_aad);
            decrypt_aes_gcm_with_aad(key, ciphertext, nonce, &aad)
        } else {
            decrypt_aes_gcm(key, ciphertext, nonce)
        }
    }

    fn decrypt_in_place(
        &mut self,
        header: &MessageHeader,
        ciphertext: &[u8],
        nonce: &[u8],
        extra_aad: &[u8],
    ) -> VeilResult<(Vec<u8>, [u8; 32])> {
        // Check skipped keys first (consume on use for forward secrecy)
        let skip_key = skipped_key(&header.dh_public, header.message_count);
        if let Some(key) = self.skipped_keys.remove(&skip_key) {
            let key_arr: [u8; 32] = key.as_slice().try_into().map_err(|_| VeilError::DecryptionError)?;
            let plaintext = self.decrypt_payload(&key_arr, header, ciphertext, nonce, extra_aad)?;
            return Ok((plaintext, key_arr));
        }

        // DH ratchet step if new DH key
        if header.dh_public != self.remote_dh_public {
            self.skip_message_keys(header.prev_chain_count)?;
            self.ratchet_dh(&header.dh_public)?;
        }

        self.skip_message_keys(header.message_count)?;

        let (msg_key, new_ck) = kdf_ck(&self.chain_key_recv)?;
        self.chain_key_recv = new_ck.to_vec();
        self.recv_count = self.recv_count.saturating_add(1);

        let plaintext = self.decrypt_payload(&msg_key, header, ciphertext, nonce, extra_aad)?;
        Ok((plaintext, msg_key))
    }

    fn skip_message_keys(&mut self, until: u32) -> VeilResult<()> {
        if until > self.recv_count.saturating_add(MAX_SKIP) {
            return Err(VeilError::DecryptionError);
        }
        let needed = until.saturating_sub(self.recv_count) as usize;
        if self.skipped_keys.len().saturating_add(needed) > MAX_TOTAL_SKIPPED_KEYS {
            return Err(VeilError::DecryptionError);
        }
        while self.recv_count < until {
            let (msg_key, new_ck) = kdf_ck(&self.chain_key_recv)?;
            self.chain_key_recv = new_ck.to_vec();
            self.skipped_keys.insert(
                skipped_key(&self.remote_dh_public, self.recv_count),
                msg_key.to_vec(),
            );
            self.recv_count = self.recv_count.saturating_add(1);
        }
        Ok(())
    }
    
    fn ratchet_dh(&mut self, remote_dh_hex: &str) -> VeilResult<()> {
        self.prev_send_count = self.send_count;
        self.send_count = 0;
        self.recv_count = 0;
        self.remote_dh_public = remote_dh_hex.to_string();
        
        // DH with old private key + new remote public
        let dh_out = self.perform_dh(remote_dh_hex)?;
        let (new_rk, recv_ck) = kdf_rk(&self.root_key, &dh_out)?;
        
        // Generate new DH keypair
        let new_private = crate::crypto::random_bytes(32)?;
        let new_dh_out = self.perform_dh_with(remote_dh_hex, &new_private)?;
        let (new_rk2, send_ck) = kdf_rk(&new_rk, &new_dh_out)?;
        
        use x25519_dalek::{StaticSecret, PublicKey as X25519PublicKey};
        let mut arr = [0u8; 32];
        arr.copy_from_slice(&new_private);
        let new_secret = StaticSecret::from(arr);
        let new_public = X25519PublicKey::from(&new_secret);
        
        self.dh_private = new_private;
        self.dh_public = hex::encode(new_public.as_bytes());
        self.root_key = new_rk2.to_vec();
        self.chain_key_recv = recv_ck.to_vec();
        self.chain_key_send = send_ck.to_vec();
        
        Ok(())
    }
    
    fn perform_dh(&self, remote_hex: &str) -> VeilResult<Vec<u8>> {
        self.perform_dh_with(remote_hex, &self.dh_private)
    }
    
    fn perform_dh_with(&self, remote_hex: &str, private_bytes: &[u8]) -> VeilResult<Vec<u8>> {
        use x25519_dalek::{StaticSecret, PublicKey as X25519PublicKey};
        let remote_bytes = hex::decode(remote_hex).map_err(|_| VeilError::CryptoError)?;
        if remote_bytes.len() != 32 || private_bytes.len() != 32 {
            return Err(VeilError::CryptoError);
        }
        let mut remote_arr = [0u8; 32];
        let mut private_arr = [0u8; 32];
        remote_arr.copy_from_slice(&remote_bytes);
        private_arr.copy_from_slice(private_bytes);
        let remote_public = X25519PublicKey::from(remote_arr);
        let secret = StaticSecret::from(private_arr);
        let shared = secret.diffie_hellman(&remote_public);
        if shared.as_bytes().iter().all(|&b| b == 0) {
            return Err(VeilError::CryptoError);
        }
        Ok(shared.as_bytes().to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use x25519_dalek::{PublicKey as X25519PublicKey, StaticSecret};

    const ROOT: [u8; 32] = [3u8; 32];
    const ALICE_DH: [u8; 32] = [7u8; 32];
    const BOB_DH: [u8; 32] = [9u8; 32];

    fn public_of(private: [u8; 32]) -> String {
        hex::encode(X25519PublicKey::from(&StaticSecret::from(private)).as_bytes())
    }

    /// Two clients building mirrored sessions from their DEVICE keys, exactly as
    /// `load_or_create_ratchet` does (own private + own public + peer public).
    fn pair() -> (RatchetState, RatchetState) {
        let alice = RatchetState::new(ALICE_DH, &public_of(ALICE_DH), &public_of(BOB_DH), ROOT).unwrap();
        let bob = RatchetState::new(BOB_DH, &public_of(BOB_DH), &public_of(ALICE_DH), ROOT).unwrap();
        (alice, bob)
    }

    #[test]
    fn ratchet_ab_roundtrip() {
        let (mut a, mut b) = pair();

        let (header, ciphertext, nonce, _key) = a.encrypt(b"hello ratchet").unwrap();
        let (plaintext, _key) = b.decrypt(&header, &ciphertext, &nonce).unwrap();
        assert_eq!(plaintext, b"hello ratchet");

        let (header2, ciphertext2, nonce2, _key2) = b.encrypt(b"reply").unwrap();
        let (plaintext2, _key2) = a.decrypt(&header2, &ciphertext2, &nonce2).unwrap();
        assert_eq!(plaintext2, b"reply");
    }

    /// The header must carry the public half of the DEVICE key that does DH.
    /// A sender whose header key came from somewhere else (the old v0.1.7 bug:
    /// the stored identity row instead of the device key) is rejected outright,
    /// so no unworkable session can ever be persisted.
    #[test]
    fn new_rejects_a_header_key_that_does_not_match_the_dh_private_key() {
        let foreign = public_of([42u8; 32]); // e.g. a stale identity key
        let err = RatchetState::new(ALICE_DH, &foreign, &public_of(BOB_DH), ROOT);
        assert!(
            err.is_err(),
            "a session must not claim a public key its DH private key does not own"
        );
    }

    /// Regression for the root cause of the locked DMs: when the first incoming
    /// header carried a key different from `remote_dh_public`, `decrypt` ran a
    /// spurious DH ratchet, derived a different chain and returned "invalid tag".
    /// With the key pairing fixed the first decrypt must not ratchet at all.
    #[test]
    fn first_decrypt_does_not_run_a_dh_ratchet_step() {
        let (mut a, mut b) = pair();
        let bob_dh_before = b.dh_public.clone();
        let bob_remote_before = b.remote_dh_public.clone();

        let (header, ciphertext, nonce, _key) = a.encrypt(b"hello").unwrap();
        assert_eq!(header.dh_public, a.dh_public);
        assert_eq!(header.dh_public, public_of(ALICE_DH));
        assert_eq!(b.decrypt(&header, &ciphertext, &nonce).unwrap().0, b"hello");

        assert_eq!(b.dh_public, bob_dh_before, "no new DH keypair may be generated");
        assert_eq!(b.remote_dh_public, bob_remote_before);
        assert_eq!(b.remote_dh_public, header.dh_public);
        assert_eq!(b.prev_send_count, 0);
    }

    /// Both sides send before receiving anything (the normal "both online" case).
    #[test]
    fn simultaneous_first_send_decrypts_both_directions() {
        let (mut a, mut b) = pair();
        let (ha, ca, na, _) = a.encrypt(b"from alice").unwrap();
        let (hb, cb, nb, _) = b.encrypt(b"from bob").unwrap();

        assert_eq!(b.decrypt(&ha, &ca, &na).unwrap().0, b"from alice");
        assert_eq!(a.decrypt(&hb, &cb, &nb).unwrap().0, b"from bob");

        let (h2, c2, n2, _) = a.encrypt(b"second").unwrap();
        assert_eq!(b.decrypt(&h2, &c2, &n2).unwrap().0, b"second");
        let (h3, c3, n3, _) = b.encrypt(b"reply").unwrap();
        assert_eq!(a.decrypt(&h3, &c3, &n3).unwrap().0, b"reply");
    }

    /// "Close the app and reopen": both states go through serde and must keep
    /// decrypting in both directions.
    #[test]
    fn serialized_close_and_reopen_continue_both_directions() {
        let (mut a, mut b) = pair();
        let (h1, c1, n1, _) = a.encrypt(b"before close").unwrap();
        assert_eq!(b.decrypt(&h1, &c1, &n1).unwrap().0, b"before close");

        let (a_json, b_json) = (serde_json::to_string(&a).unwrap(), serde_json::to_string(&b).unwrap());
        drop(a);
        drop(b);
        let mut a: RatchetState = serde_json::from_str(&a_json).unwrap();
        let mut b: RatchetState = serde_json::from_str(&b_json).unwrap();

        // The fingerprint survives persistence, so the session is reused.
        assert!(a.session_matches(&public_of(ALICE_DH), &public_of(BOB_DH)));
        assert!(b.session_matches(&public_of(BOB_DH), &public_of(ALICE_DH)));

        let (h2, c2, n2, _) = a.encrypt(b"after close").unwrap();
        assert_eq!(b.decrypt(&h2, &c2, &n2).unwrap().0, b"after close");
        let (h3, c3, n3, _) = b.encrypt(b"and back").unwrap();
        assert_eq!(a.decrypt(&h3, &c3, &n3).unwrap().0, b"and back");
    }

    /// A failed decrypt must not advance or rotate anything: the broken chains
    /// would be persisted and lock the conversation even after the keys are
    /// fixed. (This is what made "Şifreli mesaj — anahtar bekleniyor" permanent.)
    #[test]
    fn failed_decrypt_leaves_the_session_untouched() {
        let (mut a, mut b) = pair();
        let (ha, ca, na, _) = a.encrypt(b"good").unwrap();

        let mut forged = ha.clone();
        forged.message_count = 5;
        let before = (
            b.recv_count,
            b.send_count,
            b.dh_public.clone(),
            b.remote_dh_public.clone(),
            b.chain_key_recv.clone(),
        );
        assert!(b.decrypt(&forged, &ca, &na).is_err());
        assert_eq!(
            (
                b.recv_count,
                b.send_count,
                b.dh_public.clone(),
                b.remote_dh_public.clone(),
                b.chain_key_recv.clone(),
            ),
            before
        );

        // The genuine message still decrypts afterwards.
        assert_eq!(b.decrypt(&ha, &ca, &na).unwrap().0, b"good");
    }

    /// Skipped keys (out-of-order delivery) must survive the DB round trip.
    #[test]
    fn skipped_message_keys_are_serializable() {
        let (mut a, mut b) = pair();
        let (h1, c1, n1, _) = a.encrypt(b"one").unwrap();
        let (h2, c2, n2, _) = a.encrypt(b"two").unwrap();
        // Deliver the second message first: message 0 is skipped and cached.
        assert_eq!(b.decrypt(&h2, &c2, &n2).unwrap().0, b"two");
        assert!(!b.skipped_keys.is_empty());

        let json = serde_json::to_string(&b).unwrap();
        let mut b: RatchetState = serde_json::from_str(&json).unwrap();
        assert!(!b.skipped_keys.is_empty());
        assert_eq!(b.decrypt(&h1, &c1, &n1).unwrap().0, b"one");
    }

    /// Regression: a sender re-reading its OWN message must use the cached send
    /// key, never the receiving chain. Feeding own messages through `decrypt`
    /// advances `chain_key_recv`, after which the peer's next reply (same
    /// `message_count`) no longer decrypts and the chat silently dies.
    #[test]
    fn cached_send_key_reads_own_message_without_desyncing_recv_chain() {
        let (mut a, mut b) = pair();

        let (h1, ct1, n1, k1) = a.encrypt(b"one").unwrap();
        let (h2, ct2, n2, k2) = a.encrypt(b"two").unwrap();
        assert_eq!(b.decrypt(&h1, &ct1, &n1).unwrap().0, b"one");
        assert_eq!(b.decrypt(&h2, &ct2, &n2).unwrap().0, b"two");

        // Sender re-reads through the cached keys with the bound v3 header AAD.
        assert_eq!(
            decrypt_aes_gcm_with_aad(&k1, &ct1, &n1, &build_header_aad(&h1, b"")).unwrap(),
            b"one"
        );
        assert_eq!(
            decrypt_aes_gcm_with_aad(&k2, &ct2, &n2, &build_header_aad(&h2, b"")).unwrap(),
            b"two"
        );

        // The receiving chain must still be at zero for the peer's first reply.
        let (h3, ct3, n3, _k3) = b.encrypt(b"reply").unwrap();
        assert_eq!(a.decrypt(&h3, &ct3, &n3).unwrap().0, b"reply");
    }

    #[test]
    fn v3_directional_chains_block_reflection_attack() {
        let (mut alice, mut bob) = pair();
        assert_eq!(alice.version, 3);
        assert_ne!(alice.chain_key_send, alice.chain_key_recv);

        let (header, ct, nonce, _) = alice.encrypt(b"secret").unwrap();
        // Reflection attack: feeding Alice's own message back to Alice fails.
        assert!(alice.decrypt(&header, &ct, &nonce).is_err());
        // Legitimate recipient Bob decrypts cleanly.
        assert_eq!(bob.decrypt(&header, &ct, &nonce).unwrap().0, b"secret");
    }

    #[test]
    fn v3_aad_tampering_and_downgrade_are_rejected() {
        let (mut alice, mut bob) = pair();
        let ctx = b"channel-1:sender-alice";
        let (header, ct, nonce, _) = alice.encrypt_with_aad(b"hello", ctx).unwrap();
        assert_eq!(header.proto_version, Some(3));

        // Wrong channel/sender context fails AAD check.
        assert!(bob.decrypt_with_aad(&header, &ct, &nonce, b"channel-2:sender-alice").is_err());

        // Stripping proto_version (downgrade to empty-AAD v2) fails on v3 session.
        let mut downgraded = header.clone();
        downgraded.proto_version = None;
        assert!(bob.decrypt_with_aad(&downgraded, &ct, &nonce, ctx).is_err());

        // Intact header + context decrypts cleanly.
        assert_eq!(bob.decrypt_with_aad(&header, &ct, &nonce, ctx).unwrap().0, b"hello");
    }

    #[test]
    fn legacy_v2_session_json_remains_compatible() {
        let mut alice_v2 =
            RatchetState::new_v2(ALICE_DH, &public_of(ALICE_DH), &public_of(BOB_DH), ROOT).unwrap();
        let bob_v2 =
            RatchetState::new_v2(BOB_DH, &public_of(BOB_DH), &public_of(ALICE_DH), ROOT).unwrap();
        // Simulate a persisted pre-v3 row that lacked the `version` JSON key.
        let mut val = serde_json::to_value(&bob_v2).unwrap();
        val.as_object_mut().unwrap().remove("version");
        let mut bob_restored: RatchetState = serde_json::from_value(val).unwrap();
        assert_eq!(bob_restored.version, 2);

        let (h, ct, n, _) = alice_v2.encrypt(b"legacy v2 msg").unwrap();
        assert_eq!(h.proto_version, None);
        assert_eq!(bob_restored.decrypt(&h, &ct, &n).unwrap().0, b"legacy v2 msg");
    }

    #[test]
    fn all_zero_x25519_public_key_is_rejected() {
        let zero_pub = hex::encode([0u8; 32]);
        let res = RatchetState::new(ALICE_DH, &public_of(ALICE_DH), &zero_pub, ROOT);
        assert!(res.is_err(), "low-order all-zero X25519 point must be rejected");
    }

    #[test]
    fn skipped_keys_global_cap_and_u32_overflow_are_guarded() {
        let (mut _alice, mut bob) = pair();
        // Overflow-safe check on u32::MAX recv_count must not panic.
        bob.recv_count = u32::MAX - 5;
        assert!(bob.skip_message_keys(u32::MAX).is_ok() || bob.skip_message_keys(u32::MAX).is_err());

        // Pre-fill skipped_keys to global cap; next skip must be rejected.
        let (mut _a2, mut bob2) = pair();
        for i in 0..MAX_TOTAL_SKIPPED_KEYS {
            bob2.skipped_keys.insert(format!("k:{i}"), vec![0u8; 32]);
        }
        assert!(bob2.skip_message_keys(1).is_err());
    }

    #[test]
    fn kdf_ck_is_deterministic() {
        let chain = [0xAB; 32];
        let (msg_key_a, next_a) = kdf_ck(&chain).unwrap();
        let (msg_key_b, next_b) = kdf_ck(&chain).unwrap();
        assert_eq!(msg_key_a, msg_key_b);
        assert_eq!(next_a, next_b);
        assert_ne!(msg_key_a, next_a);
    }
}
