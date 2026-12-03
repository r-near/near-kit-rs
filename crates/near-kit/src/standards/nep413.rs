//! NEP-413: Off-chain message signing for authentication.
//!
//! [NEP-413](https://github.com/near/NEPs/blob/master/neps/nep-0413.md) lets a
//! user sign a message, rather than a transaction, to log in or to prove that
//! an account holds a key. Nothing goes on chain and no gas is spent.
//!
//! The message types, [`generate_nonce()`] and the offline
//! [`verify_signature()`] are re-exported from `near-kit-primitives`.
//! `verify()` (feature `rpc`) also checks over RPC that the key is a
//! full-access key of the account.
//!
//! # Example
//!
#![cfg_attr(feature = "rpc", doc = "```rust,no_run")]
#![cfg_attr(not(feature = "rpc"), doc = "```rust,ignore")]
//! use near_kit::{Near, account};
//! use near_kit::signer::{InMemorySigner, Signer};
//! use near_kit::standards::nep413;
//!
//! # async fn example() -> Result<(), near_kit::Error> {
//! let signer = InMemorySigner::new(
//!     account!("alice.testnet"),
//!     "ed25519:...".parse()?,
//! );
//!
//! // Sign a message. A `SigningNear` signs the same way through
//! // `alice.signer().key()` and `alice.account_id()`.
//! let params = nep413::SignMessageParams {
//!     message: "Login to MyApp".to_string(),
//!     recipient: "myapp.com".to_string(),
//!     nonce: nep413::generate_nonce(),
//!     callback_url: None,
//!     state: None,
//! };
//!
//! let signed = signer.key().sign_nep413(signer.account_id(), &params).await?;
//!
//! // The signature, the nonce's age, and that the key is alice's full-access key.
//! let near = Near::testnet().build();
//! let is_valid = nep413::verify(&signed, &params, &near, nep413::DEFAULT_MAX_AGE).await?;
//! # Ok(())
//! # }
//! ```
//!
#![cfg_attr(
    feature = "rpc",
    doc = "The [offline signing chapter](crate::guide::offline_signing#logging-in-on-a-backend)"
)]
#![cfg_attr(feature = "rpc", doc = "has a backend login built on [`verify()`].")]
//!
//! # Nonces
//!
//! NEP-413 calls the nonce an opaque 32-byte value. [`generate_nonce()`]
//! follows an ecosystem convention on top of it: an 8-byte big-endian
//! millisecond timestamp, then 24 random bytes. [`verify_signature()`] and
//! `verify()` read that timestamp back and reject a nonce older than
//! `max_age`, or more than 30 seconds in the future (room for a client clock
//! running fast). `Duration::MAX` skips the nonce, for apps that issue opaque
//! nonces and track them themselves; a zero `max_age` rejects every signature.
//!
//! The timestamp only bounds how long a signature is accepted. Within
//! `max_age` the same signature verifies again, so to make a login one-time,
//! remember the nonces you have accepted until they expire and reject
//! repeats.

#[doc(inline)]
pub use near_kit_primitives::standards::nep413::{
    DEFAULT_MAX_AGE, SignMessageParams, SignedMessage, hash_message, verify_signature,
};
// Needs a clock and randomness: not on `wasm32-unknown-unknown` without `js`.
#[cfg(any(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    feature = "js"
))]
#[doc(inline)]
pub use near_kit_primitives::standards::nep413::generate_nonce;

#[cfg(feature = "rpc")]
use std::time::Duration;

#[cfg(feature = "rpc")]
use crate::Near;
#[cfg(feature = "rpc")]
use crate::error::{Error, RpcError};
#[cfg(feature = "rpc")]
use crate::types::{AccessKeyPermissionView, BlockReference, Finality};

/// Verify a NEP-413 message and that its key is a full-access key of
/// `signed.account_id`.
///
/// First [`verify_signature()`] with `max_age`, offline; then the key is
/// looked up with [`view_access_key`](crate::rpc::RpcClient::view_access_key)
/// at optimistic finality.
///
/// Returns `Ok(false)` when the signature or nonce fails, the account or key
/// doesn't exist (including a funded account with no keys yet), or the key is
/// a function-call key, a gas key, or a permission this version of near-kit
/// doesn't know. Any other RPC failure is an `Err`, so an unreachable node is
/// never read as an invalid signature.
///
/// Build `params` from the message, recipient and nonce your app asked for,
/// not from the request.
#[cfg(feature = "rpc")]
pub async fn verify(
    signed: &SignedMessage,
    params: &SignMessageParams,
    near: &Near,
    max_age: Duration,
) -> Result<bool, Error> {
    if !verify_signature(signed, params, max_age) {
        return Ok(false);
    }
    let key = near
        .rpc()
        .view_access_key(
            &signed.account_id,
            &signed.public_key,
            BlockReference::Finality(Finality::Optimistic),
        )
        .await;
    match key {
        Ok(key) => Ok(matches!(
            key.permission,
            AccessKeyPermissionView::FullAccess
        )),
        Err(error) if is_missing_key(&error) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// Whether `error` says the account or the key doesn't exist.
#[cfg(feature = "rpc")]
fn is_missing_key(error: &RpcError) -> bool {
    match error {
        RpcError::AccessKeyNotFound { .. }
        | RpcError::AccountNotFound { .. }
        | RpcError::UninitializedAccount { .. } => true,
        // The node named the cause, but without the key or account the typed
        // variant carries (`UNKNOWN_ACCESS_KEY` with no `public_key`, say).
        RpcError::Rpc {
            cause: Some(cause), ..
        } => matches!(
            cause.as_str(),
            "UNKNOWN_ACCESS_KEY" | "UNKNOWN_ACCOUNT" | "UNINITIALIZED_ACCOUNT"
        ),
        _ => false,
    }
}

#[cfg(all(test, feature = "rpc"))]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use serde_json::json;

    use super::*;
    use crate::account;
    use crate::client::test_rpc::{rpc_error, rpc_result};
    use crate::client::{BoxFuture, RpcTransport, TransportResponse};
    use crate::rpc::RetryConfig;
    use crate::types::{InMemorySigner, SecretKey, Signer};

    /// Answers every `EXPERIMENTAL_view_access_key` with `status` and `body`,
    /// and counts calls.
    struct AccessKeyTransport {
        status: u16,
        body: Vec<u8>,
        calls: AtomicUsize,
    }

    impl RpcTransport for AccessKeyTransport {
        fn post_json(
            &self,
            _url: &str,
            _headers: &[(String, String)],
            body: Vec<u8>,
        ) -> BoxFuture<'_, Result<TransportResponse, RpcError>> {
            let request: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(request["method"], "EXPERIMENTAL_view_access_key");
            assert_eq!(request["params"]["finality"], "optimistic");
            self.calls.fetch_add(1, Ordering::Relaxed);
            let response = TransportResponse::new(self.status, self.body.clone());
            Box::pin(async move { Ok(response) })
        }
    }

    fn access_key(permission: serde_json::Value) -> Vec<u8> {
        rpc_result(json!({
            "nonce": 1u64,
            "permission": permission,
            "block_height": 1u64,
            "block_hash": "11111111111111111111111111111111",
        }))
    }

    async fn signed_message() -> (SignedMessage, SignMessageParams) {
        let signer = InMemorySigner::new(account!("alice.testnet"), SecretKey::generate_ed25519());
        let params = SignMessageParams {
            message: "Login to MyApp".to_string(),
            recipient: "myapp.com".to_string(),
            nonce: generate_nonce(),
            callback_url: None,
            state: None,
        };
        let signed = signer
            .key()
            .sign_nep413(signer.account_id(), &params)
            .await
            .unwrap();
        (signed, params)
    }

    /// `verify` with the key view answered by `status` and `body`, and the
    /// number of views.
    async fn verify_with(
        signed: &SignedMessage,
        params: &SignMessageParams,
        status: u16,
        body: Vec<u8>,
    ) -> (Result<bool, Error>, usize) {
        let transport = Arc::new(AccessKeyTransport {
            status,
            body,
            calls: AtomicUsize::new(0),
        });
        let near = Near::custom("https://example.com", "test")
            .transport(transport.clone())
            .retry_config(RetryConfig::none())
            .build();
        let result = verify(signed, params, &near, DEFAULT_MAX_AGE).await;
        (result, transport.calls.load(Ordering::Relaxed))
    }

    #[tokio::test]
    async fn a_full_access_key_verifies() {
        let (signed, params) = signed_message().await;
        let (result, calls) =
            verify_with(&signed, &params, 200, access_key(json!("FullAccess"))).await;
        assert!(result.unwrap());
        assert_eq!(calls, 1);
    }

    #[tokio::test]
    async fn a_missing_or_limited_key_is_rejected() {
        let (signed, params) = signed_message().await;
        let key = signed.public_key.to_string();
        let cases = [
            (
                "missing key",
                rpc_error(
                    Some("UNKNOWN_ACCESS_KEY"),
                    json!({ "public_key": key }),
                    json!("access key does not exist while viewing"),
                ),
            ),
            (
                "missing key, no public_key in the error",
                rpc_error(Some("UNKNOWN_ACCESS_KEY"), json!({}), json!(null)),
            ),
            (
                "missing account",
                rpc_error(
                    Some("UNKNOWN_ACCOUNT"),
                    json!({ "requested_account_id": "alice.testnet" }),
                    json!("account alice.testnet does not exist while viewing"),
                ),
            ),
            (
                "uninitialized account",
                rpc_error(
                    Some("UNINITIALIZED_ACCOUNT"),
                    json!({ "requested_account_id": "alice.testnet" }),
                    json!("account alice.testnet exists but is not initialized"),
                ),
            ),
            (
                "function-call key",
                access_key(json!({
                    "FunctionCall": {
                        "allowance": null,
                        "receiver_id": "myapp.com",
                        "method_names": []
                    }
                })),
            ),
            (
                "gas key",
                access_key(json!({
                    "GasKeyFullAccess": { "balance": "0", "num_nonces": 1 }
                })),
            ),
            (
                "unknown permission",
                access_key(json!({ "SomeNewKind": { "x": 1 } })),
            ),
        ];
        for (case, body) in cases {
            let (result, calls) = verify_with(&signed, &params, 200, body).await;
            assert!(
                matches!(result, Ok(false)),
                "{case}: expected Ok(false), got {result:?}"
            );
            assert_eq!(calls, 1, "{case}");
        }
    }

    #[tokio::test]
    async fn an_unavailable_node_is_an_error() {
        let (signed, params) = signed_message().await;
        let (result, calls) =
            verify_with(&signed, &params, 503, b"Service Unavailable".to_vec()).await;
        assert!(
            matches!(
                &result,
                Err(Error::Rpc(error)) if matches!(
                    **error,
                    RpcError::Network { status_code: Some(503), .. }
                )
            ),
            "got {result:?}"
        );
        assert_eq!(calls, 1);
    }

    #[tokio::test]
    async fn a_bad_signature_or_stale_nonce_makes_no_rpc_call() {
        let (signed, params) = signed_message().await;
        let other_app = SignMessageParams {
            recipient: "other.app".to_string(),
            ..params.clone()
        };
        let (result, calls) =
            verify_with(&signed, &other_app, 200, access_key(json!("FullAccess"))).await;
        assert!(matches!(result, Ok(false)));
        assert_eq!(calls, 0);

        let signer = InMemorySigner::new(account!("alice.testnet"), SecretKey::generate_ed25519());
        let stale = SignMessageParams {
            nonce: [0; 32],
            ..params
        };
        let signed = signer
            .key()
            .sign_nep413(signer.account_id(), &stale)
            .await
            .unwrap();
        let (result, calls) =
            verify_with(&signed, &stale, 200, access_key(json!("FullAccess"))).await;
        assert!(matches!(result, Ok(false)));
        assert_eq!(calls, 0);
    }
}
