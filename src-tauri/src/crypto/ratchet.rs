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
use crate::crypto::{encrypt_aes_gcm, decrypt_aes_gcm};

const MAX_SKIP: u32 = 100; // Max skipped messages to cache

/// Ratchet state for one DM conversation
/// This is persisted (encrypted) in local DB per session
#[derive(Serialize, Deserialize, Clone)]
pub struct RatchetState {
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
    /// Create a fresh ratchet state from pre-shared key material.
    ///
    /// Both parties call this with mirrored inputs (own private key + own
    /// public hex, the remote public hex, and the same root key). The initial
    /// send/receive chain keys are derived from the DH shared secret, which is
    /// symmetric in X25519, so both sides land on identical chains.
    pub fn new(
        dh_private: [u8; 32],
        dh_public_hex: &str,
        remote_dh_public_hex: &str,
        root_key: [u8; 32],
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
        let (new_root, chain_key) = kdf_rk(&root_key, shared.as_bytes())?;

        Ok(Self {
            // Canonical lowercase hex on both sides: header/remote comparisons
            // are plain string equality.
            dh_public: hex::encode(own_bytes),
            own_device_public: hex::encode(own_bytes),
            peer_device_public: hex::encode(remote_arr),
            dh_private: dh_private.to_vec(),
            remote_dh_public: hex::encode(remote_arr),
            root_key: new_root.to_vec(),
            chain_key_send: chain_key.to_vec(),
            chain_key_recv: chain_key.to_vec(),
            send_count: 0,
            recv_count: 0,
            prev_send_count: 0,
            skipped_keys: HashMap::new(),
        })
    }

    /// Encrypt a message — advances the send ratchet.
    /// Returns the message key too: callers cache it so the sender can decrypt
    /// its own message later without running it through the RECEIVING chain
    /// (doing that would advance `chain_key_recv` and desync every later
    /// incoming message).
    pub fn encrypt(
        &mut self,
        plaintext: &[u8],
    ) -> VeilResult<(MessageHeader, Vec<u8>, Vec<u8>, [u8; 32])> {
        let (msg_key, new_ck) = kdf_ck(&self.chain_key_send)?;
        self.chain_key_send = new_ck.to_vec();
        
        let header = MessageHeader {
            dh_public: self.dh_public.clone(),
            prev_chain_count: self.prev_send_count,
            message_count: self.send_count,
        };
        self.send_count += 1;
        
        let (ciphertext, nonce) = encrypt_aes_gcm(&msg_key, plaintext)?;
        Ok((header, ciphertext, nonce, msg_key))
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

    /// Decrypt a message — may perform DH ratchet step.
    /// Returns (plaintext, message_key) so callers can cache the key and
    /// re-read history without advancing the chains again.
    ///
    /// The whole attempt runs on a copy and only commits on success: a failed
    /// decrypt must never leave a half-advanced receive chain or a bogus DH
    /// ratchet behind, because that state is persisted and would lock the
    /// conversation even after the key material is fixed.
    pub fn decrypt(
        &mut self,
        header: &MessageHeader,
        ciphertext: &[u8],
        nonce: &[u8],
    ) -> VeilResult<(Vec<u8>, [u8; 32])> {
        let mut attempt = self.clone();
        let plaintext = attempt.decrypt_in_place(header, ciphertext, nonce)?;
        *self = attempt;
        Ok(plaintext)
    }

    fn decrypt_in_place(
        &mut self,
        header: &MessageHeader,
        ciphertext: &[u8],
        nonce: &[u8],
    ) -> VeilResult<(Vec<u8>, [u8; 32])> {
        // Check skipped keys first (consume on use for forward secrecy)
        let skip_key = skipped_key(&header.dh_public, header.message_count);
        if let Some(key) = self.skipped_keys.remove(&skip_key) {
            let key_arr: [u8; 32] = key.as_slice().try_into().map_err(|_| VeilError::DecryptionError)?;
            let plaintext = decrypt_aes_gcm(&key_arr, ciphertext, nonce)?;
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
        self.recv_count += 1;
        
        let plaintext = decrypt_aes_gcm(&msg_key, ciphertext, nonce)?;
        Ok((plaintext, msg_key))
    }
    
    fn skip_message_keys(&mut self, until: u32) -> VeilResult<()> {
        if until > self.recv_count + MAX_SKIP {
            return Err(VeilError::DecryptionError);
        }
        while self.recv_count < until {
            let (msg_key, new_ck) = kdf_ck(&self.chain_key_recv)?;
            self.chain_key_recv = new_ck.to_vec();
            self.skipped_keys.insert(
                skipped_key(&self.remote_dh_public, self.recv_count),
                msg_key.to_vec(),
            );
            self.recv_count += 1;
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

        // Sender re-reads through the cached keys only.
        assert_eq!(decrypt_aes_gcm(&k1, &ct1, &n1).unwrap(), b"one");
        assert_eq!(decrypt_aes_gcm(&k2, &ct2, &n2).unwrap(), b"two");

        // The receiving chain must still be at zero for the peer's first reply.
        let (h3, ct3, n3, _k3) = b.encrypt(b"reply").unwrap();
        assert_eq!(a.decrypt(&h3, &ct3, &n3).unwrap().0, b"reply");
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
