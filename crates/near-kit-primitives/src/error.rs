//! Error types for the client-free parts of near-kit.
//!
//! Each error here converts into `near_kit::Error` with `?` (the `From`
//! impls live in `near-kit`, next to that type), so code that uses both crates
//! can mix them freely.

use thiserror::Error;

use crate::types::{AccountId, ActionError, CryptoHash, FinalExecutionStatus, InvalidTxError};

/// Error parsing an account ID ([`near_account_id::ParseAccountError`]).
pub type ParseAccountIdError = near_account_id::ParseAccountError;

/// Error parsing a public or secret key.
#[derive(Debug, Clone, Error, PartialEq, Eq)]
#[non_exhaustive]
pub enum ParseKeyError {
    /// The string has no `<key type>:` prefix.
    #[error("Invalid key format: expected 'ed25519:...', 'secp256k1:...', or 'ml-dsa-65:...'")]
    InvalidFormat,

    /// The key type prefix isn't one near-kit knows. Holds the prefix.
    #[error("Unknown key type: '{0}'")]
    UnknownKeyType(String),

    /// The key data after the prefix is not valid base58.
    #[error("Invalid base58 encoding: {0}")]
    InvalidBase58(String),

    /// The key data has the wrong length for its key type.
    #[error("Invalid key length: expected {expected} bytes, got {actual}")]
    InvalidLength {
        /// The length this key type requires, in bytes.
        expected: usize,
        /// The length found, in bytes.
        actual: usize,
    },

    /// The public key bytes are not a point on the key type's curve.
    #[error("Invalid curve point: key bytes do not represent a valid point on the curve")]
    InvalidCurvePoint,

    /// The secp256k1 secret key bytes are zero or not below the curve order.
    #[error("Invalid scalar: secret key bytes are not a valid scalar for this curve")]
    InvalidScalar,

    /// A secret key that carries its public key (the 64-byte ed25519 and
    /// 96-byte secp256k1 keypair forms) or derived values (the 4032-byte
    /// expanded ML-DSA-65 form) whose parts don't belong to the same key.
    #[error("secret key and public key don't match")]
    KeyPairMismatch,

    /// The string is an `ml-dsa-65-hash:` handle, the SHA3-256 digest that
    /// view RPCs return for an ML-DSA-65 access key, not a public key. Parse
    /// it as a [`PublicKeyHandle`](crate::signer::PublicKeyHandle); to sign
    /// or build a transaction, supply the full `ml-dsa-65:` key.
    #[error(
        "'ml-dsa-65-hash:' is the on-chain handle (hash) of an ML-DSA-65 key, not a public key; \
         supply the full 'ml-dsa-65:' key, or parse it as a PublicKeyHandle"
    )]
    MlDsa65HashHandle,
}

/// Error parsing a crypto hash.
#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum ParseHashError {
    /// The string is not valid base58.
    #[error("Invalid base58 encoding: {0}")]
    InvalidBase58(String),

    /// The decoded hash is not 32 bytes. Holds the length found.
    #[error("Invalid hash length: expected 32 bytes, got {0}")]
    InvalidLength(usize),
}

/// Error converting an RPC view back into a wire type
/// (`TryFrom<ActionView> for Action`, and the access key views into
/// `AccessKey` and `AccessKeyPermission`): the few views that can't become
/// what the chain would accept.
#[derive(Debug, Clone, Error, PartialEq, Eq)]
#[non_exhaustive]
pub enum ActionViewConversionError {
    /// A deploy action view contains only the code hash, not the contract code
    /// required to construct a wire action.
    #[error(
        "Cannot convert deploy action view: the node returned only code hash {code_hash}, not the contract code"
    )]
    DeployCodeUnavailable {
        /// Hash of the contract code omitted from the view.
        code_hash: CryptoHash,
    },

    /// A `Delegate` / `DelegateV2` view contained a nested delegate action,
    /// which the protocol forbids.
    #[error("A delegate action must not contain a nested delegate action")]
    NestedDelegate,

    /// An access key permission of a kind this version of near-kit doesn't
    /// know (`AccessKeyPermissionView::Unknown`), from a newer node.
    #[error("Unknown access key permission {name}: upgrade near-kit to convert it")]
    UnknownPermission {
        /// The permission kind's name, as the node sent it.
        name: String,
    },
}

/// Why bytes are not a valid universal account state init, re-exported from
/// [`near-global-contracts`](https://crates.io/crates/near-global-contracts).
///
/// About `0u` universal state init ([`RawStateInit`](crate::protocol::RawStateInit)),
/// not the NEP-616 [`StateInit`](crate::protocol::StateInit). Returned by
/// `RawStateInit::validate_canonical` and `RawStateInit::try_derive_account_id`.
pub use near_global_contracts::StateInitError;

/// Error building a signer or signing with it.
#[derive(Debug, Clone, Error, PartialEq, Eq)]
#[non_exhaustive]
pub enum SignerError {
    /// The seed phrase is not a valid BIP-39 mnemonic.
    #[error("Invalid seed phrase")]
    InvalidSeedPhrase,

    /// The signing backend could not produce a signature. Holds its
    /// explanation.
    #[error("Signing failed: {0}")]
    SigningFailed(String),

    /// Deriving a key from a seed phrase failed: an invalid HD path, a key
    /// type that can't be derived, or a failure generating the phrase.
    #[error("Key derivation failed: {0}")]
    KeyDerivationFailed(String),

    /// An implicit account ID is derived from an Ed25519 public key, and the
    /// key given was another type. `InMemorySigner::universal` takes any key.
    #[error("Implicit accounts require an Ed25519 secret key")]
    ImplicitAccountRequiresEd25519,

    /// A secret key did not parse.
    #[error(transparent)]
    InvalidKey(#[from] ParseKeyError),

    /// A rotating signer was given no keys.
    #[error("RotatingSigner requires at least one key")]
    NoKeys,

    /// A rotating signer was given signers for different accounts.
    #[error("All signers must share the same account ID, got {expected} and {found}")]
    MixedAccounts {
        /// The account of the first signer.
        expected: AccountId,
        /// A different account found among the others.
        found: AccountId,
    },
}

/// Error encoding contract arguments or decoding a contract's return value.
///
/// [`FunctionCall`](crate::transaction::FunctionCall) keeps the first
/// argument-encoding failure and returns it when the call is converted into
/// an action. Contract clients also return it, inside
/// [`ContractError::Codec`](crate::ContractError::Codec), when
/// a view result fails to decode.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum CodecError {
    /// JSON serialization or deserialization failed.
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    /// Borsh serialization or deserialization failed.
    #[error("Borsh error: {0}")]
    Borsh(#[source] std::io::Error),
}

/// Lets infallible conversions (an [`Action`](crate::protocol::Action) into
/// itself) go wherever a fallible action conversion is accepted.
impl From<std::convert::Infallible> for CodecError {
    fn from(value: std::convert::Infallible) -> Self {
        match value {}
    }
}

/// Error decoding a value from its base64 or Borsh encoding: a signed
/// transaction, a signed delegate action or an external call
/// (`from_base64`, `from_bytes`).
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum DecodeError {
    /// The input is not valid base64. Holds the decoder's message.
    #[error("Invalid base64: {0}")]
    Base64(String),

    /// The bytes are not the Borsh encoding of the value.
    #[error("Invalid borsh: {0}")]
    Borsh(#[source] std::io::Error),
}

/// Error reading the result of a transaction from its outcome.
///
/// Returned by
/// [`FinalExecutionOutcome::result`](crate::rpc::FinalExecutionOutcome::result),
/// [`FinalExecutionOutcome::checked`](crate::rpc::FinalExecutionOutcome::checked)
/// and [`FinalExecutionOutcome::json`](crate::rpc::FinalExecutionOutcome::json),
/// and by the wait levels when the RPC response has no usable outcome.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum OutcomeError {
    /// The transaction was rejected before execution.
    #[error("Invalid transaction: {0}")]
    InvalidTx(Box<InvalidTxError>),

    /// An action failed during execution. Displays as the action error, the
    /// same text as
    /// [`FinalExecutionOutcome::failure_message`](crate::rpc::FinalExecutionOutcome::failure_message).
    #[error("{0}")]
    ActionFailed(Box<ActionError>),

    /// The transaction has not finished with a return value.
    #[error("Transaction status is {0:?}, expected SuccessValue")]
    NotSuccess(Box<FinalExecutionStatus>),

    /// The return value is not valid base64.
    #[error("Failed to decode base64 SuccessValue: {0}")]
    InvalidBase64(String),

    /// The return value is not the expected JSON.
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    /// The RPC response carried no execution outcome at an executed wait level.
    #[error(
        "RPC returned no execution outcome for transaction {transaction_hash} at wait level {wait_level}"
    )]
    MissingOutcome {
        /// The transaction whose outcome is missing.
        transaction_hash: CryptoHash,
        /// The wait level requested, such as `Final`.
        wait_level: &'static str,
    },
}
