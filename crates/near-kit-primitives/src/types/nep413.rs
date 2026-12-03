//! NEP-413: Off-chain message signing for authentication.
//!
//! [NEP-413](https://github.com/near/NEPs/blob/master/neps/nep-0413.md) lets a
//! user sign a message, rather than a transaction, to log in or to prove that
//! an account holds a key. Nothing goes on chain and no gas is spent.
//!
//! # Example
//!
//! ```rust
//! use near_kit_primitives::signer::{InMemorySigner, SecretKey, Signer};
//! use near_kit_primitives::standards::nep413;
//!
//! # async fn example() -> Result<(), near_kit_primitives::signer::SignerError> {
//! let signer = InMemorySigner::implicit(SecretKey::generate_ed25519())?;
//!
//! let params = nep413::SignMessageParams {
//!     message: "Login to MyApp".to_string(),
//!     recipient: "myapp.com".to_string(),
//!     nonce: nep413::generate_nonce(),
//!     callback_url: None,
//!     state: None,
//! };
//! let signed = signer.key().sign_nep413(signer.account_id(), &params).await?;
//!
//! // Offline: the signature, and that the nonce is under 5 minutes old.
//! assert!(nep413::verify_signature(&signed, &params, nep413::DEFAULT_MAX_AGE));
//! # Ok(())
//! # }
//! ```
//!
//! [`verify_signature()`] does not check that the public key belongs to the
//! account the message names: anyone can sign a message claiming to be
//! `alice.near` with a key of their own. near-kit's `nep413::verify` adds
//! that check, looking the key up over RPC.
//!
//! # Nonces
//!
//! NEP-413 calls the nonce an opaque 32-byte value. [`generate_nonce()`]
//! follows an ecosystem convention on top of it: an 8-byte big-endian
//! millisecond timestamp, then 24 random bytes. [`verify_signature()`]
//! reads that timestamp back and rejects a nonce older than `max_age`, or
//! more than 30 seconds in the future (room for a client clock running
//! fast). [`DEFAULT_MAX_AGE`] is 5 minutes. `Duration::MAX` skips the nonce,
//! for apps that issue opaque nonces and track them themselves; a zero
//! `max_age` (`Duration::default()`) rejects every signature.
//!
//! The timestamp only bounds how long a signature is accepted. Within
//! `max_age` the same signature verifies again, so to make a login one-time,
//! remember the nonces you have accepted until they expire and reject
//! repeats.

use std::time::Duration;

use base64::prelude::*;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::types::{AccountId, CryptoHash, PublicKey, Signature};

/// NEP-413 tag prefix.
///
/// This prefix ensures that signed messages cannot be confused with valid transactions.
/// The tag makes the message too long to be a valid signer account ID.
pub(crate) const NEP413_TAG: u32 = (1 << 31) + 413;

/// The usual maximum age of a nonce from [`generate_nonce()`]: 5 minutes.
pub const DEFAULT_MAX_AGE: Duration = Duration::from_secs(5 * 60);

/// How far in the future a nonce's timestamp may be, for a client clock that
/// runs fast.
const MAX_CLOCK_SKEW: Duration = Duration::from_secs(30);

/// Parameters for signing a NEP-413 message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignMessageParams {
    /// The message to sign.
    pub message: String,

    /// The recipient identifier (e.g., "alice.near" or "myapp.com").
    pub recipient: String,

    /// A 32-byte nonce for replay protection; see [Nonces](self#nonces).
    pub nonce: [u8; 32],

    /// Optional callback URL for web wallets.
    pub callback_url: Option<String>,

    /// Optional state parameter for CSRF protection.
    pub state: Option<String>,
}

/// A signed NEP-413 message, as a wallet returns it
/// (`{"accountId", "publicKey", "signature"}`, camelCase).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignedMessage {
    /// The account that signed the message.
    pub account_id: AccountId,

    /// The public key used to sign.
    pub public_key: PublicKey,

    /// The signature (base64 encoded in JSON).
    #[serde(
        serialize_with = "serialize_signature_base64",
        deserialize_with = "deserialize_signature_flexible"
    )]
    pub signature: Signature,

    /// Optional state parameter for CSRF protection.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
}

/// Current time in milliseconds since the Unix epoch.
///
/// `std::time::SystemTime::now()` panics on `wasm32-unknown-unknown` (there's no OS
/// clock without a JS shim), so that target uses `js_sys::Date::now()` instead,
/// and only with the `js` feature. WASI targets have a real clock and take the
/// `SystemTime` path.
#[cfg(any(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    feature = "js"
))]
fn clock_millis() -> u64 {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("Time went backwards")
            .as_millis() as u64
    }

    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        js_sys::Date::now() as u64
    }
}

/// The current time in milliseconds, or `None` where there is no clock:
/// `wasm32-unknown-unknown` without `js`, such as a contract.
fn now_millis() -> Option<u64> {
    #[cfg(any(
        not(all(target_arch = "wasm32", target_os = "unknown")),
        feature = "js"
    ))]
    {
        Some(clock_millis())
    }

    #[cfg(not(any(
        not(all(target_arch = "wasm32", target_os = "unknown")),
        feature = "js"
    )))]
    {
        None
    }
}

/// Generate a 32-byte nonce: a big-endian millisecond timestamp, then 24
/// random bytes (see [Nonces](self#nonces)).
///
/// It needs a clock and randomness, so it isn't there on
/// `wasm32-unknown-unknown` without the `js` feature.
#[cfg(any(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    feature = "js"
))]
pub fn generate_nonce() -> [u8; 32] {
    let mut nonce = [0u8; 32];
    nonce[..8].copy_from_slice(&clock_millis().to_be_bytes());
    super::csprng::fill_random(&mut nonce[8..]);
    nonce
}

/// The millisecond timestamp in the first 8 bytes of a nonce.
fn nonce_timestamp(nonce: &[u8; 32]) -> u64 {
    let mut timestamp = [0u8; 8];
    timestamp.copy_from_slice(&nonce[..8]);
    u64::from_be_bytes(timestamp)
}

/// Whether a nonce's timestamp is at most `max_age` old and at most
/// [`MAX_CLOCK_SKEW`] ahead of `now_ms`.
fn nonce_is_fresh(nonce: &[u8; 32], max_age: Duration, now_ms: u64) -> bool {
    let timestamp_ms = nonce_timestamp(nonce);
    // The nonce comes from the request: compare without overflowing.
    let latest_ms = u128::from(now_ms) + MAX_CLOCK_SKEW.as_millis();
    let age_ms = now_ms.saturating_sub(timestamp_ms);
    u128::from(timestamp_ms) <= latest_ms && u128::from(age_ms) <= max_age.as_millis()
}

/// Whether `nonce` passes the `max_age` check, at `now_ms` (`None` when there
/// is no clock). A zero `max_age` never passes and `Duration::MAX` always does;
/// any other `max_age` fails without a clock.
fn nonce_passes(nonce: &[u8; 32], max_age: Duration, now_ms: Option<u64>) -> bool {
    if max_age.is_zero() {
        return false;
    }
    if max_age == Duration::MAX {
        return true;
    }
    now_ms.is_some_and(|now_ms| nonce_is_fresh(nonce, max_age, now_ms))
}

/// Hash a NEP-413 message, ready for signing: SHA-256 of the borsh tag
/// 2^31 + 413 (u32 LE) then borsh `{message, nonce, recipient, callback_url}`.
pub fn hash_message(p: &SignMessageParams) -> CryptoHash {
    let payload = (
        NEP413_TAG,
        &p.message,
        &p.nonce,
        &p.recipient,
        &p.callback_url,
    );
    CryptoHash::hash(&borsh::to_vec(&payload).expect("borsh to Vec cannot fail"))
}

/// Verify a NEP-413 signature offline.
///
/// Checks that `signed.signature` is `signed.public_key`'s signature over
/// `params`. Build `params` from the message, recipient and nonce your app
/// asked for, never from the request, so that a signature made for another
/// app fails.
///
/// The nonce must also carry a timestamp, as [`generate_nonce()`] makes, no
/// older than `max_age` and no more than 30 seconds in the future.
/// `Duration::MAX` skips the nonce check (see [Nonces](self#nonces)), and a
/// zero `max_age` (`Duration::default()`) rejects every signature. On
/// `wasm32-unknown-unknown` without the `js` feature there is no clock, so
/// any `max_age` but `Duration::MAX` rejects every signature too.
///
/// This doesn't check that the key belongs to `signed.account_id`.
pub fn verify_signature(
    signed: &SignedMessage,
    params: &SignMessageParams,
    max_age: Duration,
) -> bool {
    if !nonce_passes(&params.nonce, max_age, now_millis()) {
        return false;
    }
    let hash = hash_message(params);
    signed.signature.verify(hash.as_bytes(), &signed.public_key)
}

/// Serialize a Signature as base64 (NEP-413 spec requirement).
fn serialize_signature_base64<S>(signature: &Signature, serializer: S) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    serializer.serialize_str(&BASE64_STANDARD.encode(signature.as_bytes()))
}

/// Deserialize a Signature from the formats clients send:
/// - Prefixed base58 (`ed25519:...`, `secp256k1:...` or `ml-dsa-65:...`, as
///   near-cli-rs `sign-nep413` prints it)
/// - Base64 (NEP-413 spec)
/// - Plain base58
///
/// Unprefixed payloads pick the key type from the decoded length: 64 bytes is
/// Ed25519, 65 Secp256k1 and 3309 ML-DSA-65.
fn deserialize_signature_flexible<'de, D>(deserializer: D) -> Result<Signature, D::Error>
where
    D: Deserializer<'de>,
{
    use serde::de::Error;

    let s: String = String::deserialize(deserializer)?;

    // Base64 and base58 never contain ':', so a colon means a key-type prefix.
    if s.contains(':') {
        return s
            .parse::<Signature>()
            .map_err(|e| D::Error::custom(format!("Invalid signature: {e}")));
    }

    // Base64 first (NEP-413 spec), then plain base58.
    let decoded = [
        BASE64_STANDARD.decode(&s).ok(),
        bs58::decode(&s).into_vec().ok(),
    ];
    for bytes in decoded.into_iter().flatten() {
        if let Some(signature) = signature_from_unprefixed_bytes(&bytes) {
            return Ok(signature);
        }
    }

    Err(D::Error::custom(
        "Invalid signature format. Expected base64, <key-type>:base58, or plain base58 \
         of a 64-byte (ed25519), 65-byte (secp256k1) or 3309-byte (ml-dsa-65) signature",
    ))
}

/// Build a signature from raw bytes, choosing the key type by length.
fn signature_from_unprefixed_bytes(bytes: &[u8]) -> Option<Signature> {
    use crate::types::key::ML_DSA_65_SIGNATURE_LENGTH;

    match bytes.len() {
        64 => bytes.try_into().ok().map(Signature::Ed25519),
        65 => bytes.try_into().ok().map(Signature::Secp256k1),
        ML_DSA_65_SIGNATURE_LENGTH => bytes
            .try_into()
            .ok()
            .map(|b| Signature::MlDsa65(Box::new(b))),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::SecretKey;

    fn sign(secret: &SecretKey, params: &SignMessageParams) -> SignedMessage {
        SignedMessage {
            account_id: "alice.near".parse().unwrap(),
            public_key: secret.public_key(),
            signature: secret.sign(hash_message(params).as_bytes()),
            state: params.state.clone(),
        }
    }

    fn params_with_nonce(nonce: [u8; 32]) -> SignMessageParams {
        SignMessageParams {
            message: "Log in to example.app".to_string(),
            recipient: "example.app".to_string(),
            nonce,
            callback_url: None,
            state: None,
        }
    }

    /// A nonce in `generate_nonce`'s layout, timestamped `offset_ms` from now.
    fn nonce_at(offset_ms: i64) -> [u8; 32] {
        let mut nonce = generate_nonce();
        let timestamp = clock_millis().saturating_add_signed(offset_ms);
        nonce[..8].copy_from_slice(&timestamp.to_be_bytes());
        nonce
    }

    /// Whether a signature over a nonce timestamped `offset_ms` from now
    /// verifies with `max_age`.
    fn verifies_at(offset_ms: i64, max_age: Duration) -> bool {
        let secret = SecretKey::generate_ed25519();
        let params = params_with_nonce(nonce_at(offset_ms));
        verify_signature(&sign(&secret, &params), &params, max_age)
    }

    #[test]
    fn generate_nonce_is_a_timestamp_then_random_bytes() {
        let before = clock_millis();
        let nonce1 = generate_nonce();
        let nonce2 = generate_nonce();
        let after = clock_millis();

        assert_ne!(nonce1[8..], nonce2[8..]);
        for nonce in [nonce1, nonce2] {
            let timestamp = nonce_timestamp(&nonce);
            assert!((before..=after).contains(&timestamp));
        }
    }

    #[test]
    fn a_fresh_nonce_verifies() {
        assert!(verifies_at(0, DEFAULT_MAX_AGE));
    }

    #[test]
    fn a_nonce_older_than_max_age_fails() {
        assert!(!verifies_at(-10 * 60 * 1000, DEFAULT_MAX_AGE));
        assert!(verifies_at(-10 * 60 * 1000, Duration::from_secs(15 * 60)));
    }

    #[test]
    fn a_nonce_up_to_30_seconds_ahead_verifies() {
        assert!(verifies_at(10_000, DEFAULT_MAX_AGE));
        assert!(!verifies_at(60_000, DEFAULT_MAX_AGE));
    }

    #[test]
    fn clock_skew_bound_is_inclusive_and_does_not_overflow() {
        let now = 1_000_000;
        let at = |timestamp: u64| {
            let mut nonce = [0; 32];
            nonce[..8].copy_from_slice(&timestamp.to_be_bytes());
            nonce
        };
        assert!(nonce_is_fresh(&at(now + 30_000), DEFAULT_MAX_AGE, now));
        assert!(!nonce_is_fresh(&at(now + 30_001), DEFAULT_MAX_AGE, now));
        assert!(nonce_is_fresh(&at(now - 300_000), DEFAULT_MAX_AGE, now));
        assert!(!nonce_is_fresh(&at(now - 300_001), DEFAULT_MAX_AGE, now));
        // Extreme values from a request neither overflow nor pass.
        assert!(!nonce_is_fresh(&at(u64::MAX), Duration::MAX, now));
        assert!(nonce_is_fresh(
            &at(u64::MAX),
            DEFAULT_MAX_AGE,
            u64::MAX - 30_000
        ));
        assert!(nonce_is_fresh(&at(0), Duration::MAX, u64::MAX));
        assert!(!nonce_is_fresh(&at(0), DEFAULT_MAX_AGE, u64::MAX));
    }

    #[test]
    fn duration_max_skips_the_nonce() {
        // Random bytes: as a timestamp, far from now.
        let secret = SecretKey::generate_ed25519();
        let mut nonce = [0; 32];
        super::super::csprng::fill_random(&mut nonce);
        nonce[0] |= 0x80;
        let params = params_with_nonce(nonce);
        let signed = sign(&secret, &params);
        assert!(verify_signature(&signed, &params, Duration::MAX));
        assert!(!verify_signature(&signed, &params, DEFAULT_MAX_AGE));
    }

    #[test]
    fn without_a_clock_only_duration_max_passes() {
        // `wasm32-unknown-unknown` without `js`: `now_millis()` is `None`.
        let now: u64 = 1_000_000;
        let mut nonce = [0; 32];
        nonce[..8].copy_from_slice(&now.to_be_bytes());
        assert!(nonce_passes(&nonce, DEFAULT_MAX_AGE, Some(now)));
        assert!(!nonce_passes(&nonce, DEFAULT_MAX_AGE, None));
        assert!(!nonce_passes(&nonce, Duration::from_secs(u64::MAX), None));
        assert!(nonce_passes(&nonce, Duration::MAX, None));
        assert!(!nonce_passes(&nonce, Duration::ZERO, None));
    }

    #[test]
    fn a_zero_max_age_rejects_every_signature() {
        // `Duration::default()`, which an old `Default::default()` argument
        // now produces: fail closed rather than skip expiry.
        assert!(!verifies_at(0, Duration::default()));
        assert!(verifies_at(0, DEFAULT_MAX_AGE));
    }

    #[test]
    fn a_signature_over_other_params_fails() {
        let secret = SecretKey::generate_ed25519();
        let params = params_with_nonce(generate_nonce());
        let signed = sign(&secret, &params);

        let other_app = SignMessageParams {
            recipient: "other.app".to_string(),
            ..params.clone()
        };
        let other_message = SignMessageParams {
            message: "Something else".to_string(),
            ..params.clone()
        };
        for max_age in [DEFAULT_MAX_AGE, Duration::MAX] {
            assert!(verify_signature(&signed, &params, max_age));
            assert!(!verify_signature(&signed, &other_app, max_age));
            assert!(!verify_signature(&signed, &other_message, max_age));
        }

        let other_key = SignedMessage {
            public_key: SecretKey::generate_ed25519().public_key(),
            ..signed
        };
        assert!(!verify_signature(&other_key, &params, Duration::MAX));
    }

    /// Test interoperability with TypeScript near-kit implementation.
    /// These test vectors were verified against real wallet implementations
    /// (Meteor Wallet, MyNearWallet) in near-api-rs.
    #[test]
    fn test_typescript_interoperability() {
        // Seed phrase "fatal edge jacket cash hard pass gallery fabric whisper size
        // rain biology" at m/44'/397'/0'; Meteor wallet signs without a
        // callback_url, MyNearWallet with one.
        let public_key: crate::types::PublicKey =
            "ed25519:2RM3EotCzEiVobm6aMjaup43k8cFffR4KHFtrqbZ79Qy"
                .parse()
                .unwrap();
        let nonce = BASE64_STANDARD
            .decode("KNV0cOpvJ50D5vfF9pqWom8wo2sliQ4W+Wa7uZ3Uk6Y=")
            .unwrap()
            .try_into()
            .unwrap();
        for (callback_url, signature) in [
            (
                None,
                "NnJgPU1Ql7ccRTITIoOVsIfElmvH1RV7QAT4a9Vh6ShCOnjIzRwxqX54JzoQ/nK02p7VBMI2vJn48rpImIJwAw==",
            ),
            (
                Some("http://localhost:3000"),
                "zzZQ/GwAjrZVrTIFlvmmQbDQHllfzrr8urVWHaRt5cPfcXaCSZo35c5LDpPpTKivR6BxLyb3lcPM0FfCW5lcBQ==",
            ),
        ] {
            let params = SignMessageParams {
                message: "Hello NEAR!".to_string(),
                recipient: "example.near".to_string(),
                nonce,
                callback_url: callback_url.map(String::from),
                state: None,
            };
            let signature = crate::types::Signature::Ed25519(
                BASE64_STANDARD
                    .decode(signature)
                    .unwrap()
                    .try_into()
                    .unwrap(),
            );
            assert!(
                signature.verify(hash_message(&params).as_bytes(), &public_key),
                "callback_url {callback_url:?}: hash differs from the wallets'"
            );
        }
    }

    /// One key of each type, with a signed message for fixed params.
    fn signed_by_every_key_type() -> Vec<(SignedMessage, SignMessageParams)> {
        let params = SignMessageParams {
            message: "Login".to_string(),
            recipient: "myapp.com".to_string(),
            nonce: [1; 32],
            callback_url: None,
            state: Some("csrf_token".to_string()),
        };
        let keys = [
            SecretKey::ed25519_from_bytes([7; 32]),
            SecretKey::secp256k1_from_bytes([2; 32]).unwrap(),
            SecretKey::ml_dsa65_from_seed([3; 32]),
        ];
        keys.iter()
            .map(|secret| (sign(secret, &params), params.clone()))
            .collect()
    }

    #[test]
    fn signed_message_json_roundtrips_for_every_key_type() {
        for (signed, params) in signed_by_every_key_type() {
            let key_type = signed.public_key.key_type();
            let json = serde_json::to_string(&signed).unwrap();
            let back: SignedMessage = serde_json::from_str(&json)
                .unwrap_or_else(|e| panic!("{key_type:?} SignedMessage round-trip: {e}"));
            assert_eq!(back, signed);
            assert!(verify_signature(&back, &params, Duration::MAX));
        }
    }

    /// near-cli-rs `sign-nep413` prints `{accountId, publicKey, signature}`
    /// with the signature as `<key-type>:<base58>`.
    #[test]
    fn near_cli_rs_signed_message_parses_for_every_key_type() {
        for (signed, params) in signed_by_every_key_type() {
            let key_type = signed.public_key.key_type();
            let json = serde_json::json!({
                "accountId": signed.account_id.as_str(),
                "publicKey": signed.public_key.to_string(),
                "signature": signed.signature.to_string(),
            });
            let back: SignedMessage = serde_json::from_value(json)
                .unwrap_or_else(|e| panic!("{key_type:?} near-cli-rs JSON: {e}"));
            assert_eq!(
                back,
                SignedMessage {
                    state: None,
                    ..signed
                }
            );
            assert!(verify_signature(&back, &params, Duration::MAX));
        }
    }

    #[test]
    fn unprefixed_base58_signature_parses_for_every_key_type() {
        for (signed, _) in signed_by_every_key_type() {
            let key_type = signed.public_key.key_type();
            let json = serde_json::json!({
                "accountId": signed.account_id.as_str(),
                "publicKey": signed.public_key.to_string(),
                "signature": bs58::encode(signed.signature.as_bytes()).into_string(),
            });
            let back: SignedMessage = serde_json::from_value(json)
                .unwrap_or_else(|e| panic!("{key_type:?} plain base58: {e}"));
            assert_eq!(back.signature, signed.signature);
        }
    }

    #[test]
    fn signature_of_unknown_length_is_rejected() {
        // 0xFF bytes base64-encode to '/', which is not base58, so neither
        // encoding can be misread as the other.
        for bytes in [vec![0xFF; 63], vec![0xFF; 66], vec![0xFF; 3308]] {
            for encoded in [
                BASE64_STANDARD.encode(&bytes),
                bs58::encode(&bytes).into_string(),
            ] {
                let json = serde_json::json!({
                    "accountId": "alice.near",
                    "publicKey": "ed25519:DcA2MzgpJbrUATQLLceocVckhhAqrkingax4oJ9kZ847",
                    "signature": encoded,
                });
                assert!(serde_json::from_value::<SignedMessage>(json).is_err());
            }
        }
        let json = serde_json::json!({
            "accountId": "alice.near",
            "publicKey": "ed25519:DcA2MzgpJbrUATQLLceocVckhhAqrkingax4oJ9kZ847",
            "signature": format!("secp256k1:{}", bs58::encode([0u8; 64]).into_string()),
        });
        assert!(serde_json::from_value::<SignedMessage>(json).is_err());
    }
}
