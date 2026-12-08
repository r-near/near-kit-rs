//! The `Signer` trait, [`SigningKey`] and the in-memory signers.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::error::SignerError;
use crate::types::nep413::{self, SignMessageParams, SignedMessage};
use crate::types::{
    AccountId, CryptoHash, DelegateAction, KeyType, PublicKey, SecretKey, Signature, Transaction,
    UniversalStateInit, UniversalStateInitV1,
};

/// Trait for signing transactions: an account and the keys it signs with.
///
/// # Example Implementation
///
/// ```rust
/// use near_kit_primitives::AccountId;
/// use near_kit_primitives::signer::{PublicKey, SecretKey, Signer, SigningKey};
///
/// struct MyCustomSigner {
///     account_id: AccountId,
///     secret_key: SecretKey,
/// }
///
/// impl Signer for MyCustomSigner {
///     fn account_id(&self) -> &AccountId {
///         &self.account_id
///     }
///
///     fn key(&self) -> SigningKey {
///         SigningKey::new(self.secret_key.clone())
///     }
///
///     fn public_key(&self) -> PublicKey {
///         self.secret_key.public_key()
///     }
/// }
/// ```
pub trait Signer: Send + Sync {
    /// The account this signer signs for.
    fn account_id(&self) -> &AccountId;

    /// Get a key for signing.
    ///
    /// Returns a [`SigningKey`] that contains both the public key and the
    /// capability to sign with the corresponding private key.
    ///
    /// For single-key signers, this always returns the same key.
    /// For rotating signers, this atomically claims the next key in rotation.
    fn key(&self) -> SigningKey;

    /// Get the public key that the next call to [`key()`](Self::key) would claim.
    ///
    /// This method must be side-effect-free: it must not claim a key, advance
    /// rotation, prompt the user, or perform network I/O.
    fn public_key(&self) -> PublicKey;
}

/// Forwards to `T`; covers `Arc<dyn Signer>` and `Arc<InMemorySigner>` alike.
impl<T: Signer + ?Sized> Signer for Arc<T> {
    fn account_id(&self) -> &AccountId {
        (**self).account_id()
    }

    fn key(&self) -> SigningKey {
        (**self).key()
    }

    fn public_key(&self) -> PublicKey {
        (**self).public_key()
    }
}

/// A key that can sign messages.
///
/// This bundles together a public key and the ability to sign with the
/// corresponding private key. For in-memory keys, signing is instant.
/// For hardware wallets or KMS, signing may involve async operations.
///
/// # Example
///
/// ```rust
/// use near_kit_primitives::account;
/// use near_kit_primitives::signer::{InMemorySigner, Signer};
///
/// # async fn example() -> Result<(), near_kit_primitives::signer::SignerError> {
/// let signer = InMemorySigner::new(account!("alice.testnet"), "ed25519:...".parse()?);
///
/// let key = signer.key();
/// println!("Public key: {}", key.public_key());
///
/// let signature = key.sign(b"message").await?;
/// # Ok(())
/// # }
/// ```
#[derive(Clone)]
pub struct SigningKey {
    public_key: PublicKey,
    backend: Arc<dyn ErasedSigningBackend>,
}

impl SigningKey {
    /// Create a new signing key from a secret key.
    pub fn new(secret_key: SecretKey) -> Self {
        let public_key = secret_key.public_key();
        Self::from_backend(public_key, SecretKeyBackend(secret_key))
    }

    /// Create a signing key backed by a custom asynchronous signer.
    ///
    /// `public_key` is the key claimed by this handle. `backend` must produce
    /// signatures for that same key. This supports external signers such as
    /// hardware wallets, HSMs, and cloud KMS services without exposing a
    /// private key to near-kit.
    ///
    /// # Example
    ///
    /// ```rust
    /// use near_kit_primitives::signer::{
    ///     SecretKey, Signature, SignerError, SigningBackend, SigningKey,
    /// };
    ///
    /// struct CustomBackend(SecretKey);
    ///
    /// impl SigningBackend for CustomBackend {
    ///     async fn sign(
    ///         &self,
    ///         message: &[u8],
    ///     ) -> Result<Signature, SignerError> {
    ///         Ok(self.0.sign(message))
    ///     }
    /// }
    ///
    /// let secret_key = SecretKey::generate_ed25519();
    /// let public_key = secret_key.public_key();
    /// let key = SigningKey::from_backend(public_key.clone(), CustomBackend(secret_key));
    /// assert_eq!(key.public_key(), &public_key);
    /// ```
    pub fn from_backend<B>(public_key: PublicKey, backend: B) -> Self
    where
        B: SigningBackend + 'static,
    {
        Self {
            public_key,
            backend: Arc::new(BackendAdapter(backend)),
        }
    }

    /// Get the public key.
    pub fn public_key(&self) -> &PublicKey {
        &self.public_key
    }

    /// Sign a message.
    ///
    /// The bytes are signed as nearcore expects: Ed25519 and ML-DSA-65 sign
    /// them as-is, while Secp256k1 treats them as a 32-byte digest and signs
    /// it without hashing again (see [`SecretKey::sign`]). An in-memory
    /// Secp256k1 key returns [`SignerError::SigningFailed`] for any other
    /// length.
    pub async fn sign(&self, message: &[u8]) -> Result<Signature, SignerError> {
        self.backend.sign(message).await
    }

    /// Sign a transaction, a delegate action or a NEP-413 message, handing
    /// the backend the whole payload rather than its hash.
    ///
    /// This is how near-kit signs everything it sends. An in-memory key,
    /// and any backend that doesn't override
    /// [`SigningBackend::sign_request`], signs [`SignRequest::hash`]; a
    /// hardware wallet gets the payload so it can show it before signing.
    ///
    /// ```rust
    /// use near_kit_primitives::protocol::{Action, Transaction};
    /// use near_kit_primitives::signer::{SecretKey, SignRequest, SigningKey};
    /// use near_kit_primitives::{CryptoHash, NearToken, account};
    ///
    /// # async fn example() -> Result<(), near_kit_primitives::signer::SignerError> {
    /// let secret = SecretKey::generate_ed25519();
    /// let key = SigningKey::new(secret.clone());
    /// let tx = Transaction::new(
    ///     account!("alice.near"),
    ///     secret.public_key(),
    ///     1,
    ///     account!("bob.near"),
    ///     CryptoHash::ZERO,
    ///     vec![Action::transfer(NearToken::from_near(1))],
    /// );
    /// let signature = key.sign_request(SignRequest::Transaction(&tx)).await?;
    /// let signed = tx.into_signed(signature);
    /// # let _ = signed;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn sign_request(&self, request: SignRequest<'_>) -> Result<Signature, SignerError> {
        self.backend.sign_request(request).await
    }

    /// Sign a NEP-413 message for off-chain authentication (see
    /// [`nep413`](crate::standards::nep413) for an example).
    ///
    /// To sign as a `SigningNear`'s account, take the key from its signer:
    /// `alice.signer().key().sign_nep413(alice.account_id(), &params)`. On
    /// a rotating signer, `key()` claims the next key, the same as a send.
    #[doc(alias = "sign_message")]
    pub async fn sign_nep413(
        &self,
        account_id: &AccountId,
        params: &SignMessageParams,
    ) -> Result<SignedMessage, SignerError> {
        let signature = self.sign_request(SignRequest::Nep413(params)).await?;

        Ok(SignedMessage {
            account_id: account_id.clone(),
            public_key: self.public_key.clone(),
            signature,
            state: params.state.clone(),
        })
    }
}

impl std::fmt::Debug for SigningKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SigningKey")
            .field("public_key", &self.public_key)
            .finish()
    }
}

/// What a [`SigningKey`] is asked to sign, passed whole to
/// [`SigningBackend::sign_request`].
///
/// Each payload has the hash an ordinary key signs ([`hash`](Self::hash)).
/// A backend that must see what it signs, such as a hardware wallet that
/// shows the transaction on its screen, reads the payload instead. New
/// kinds of payload may be added, so a backend that matches on it signs the
/// [`hash`](Self::hash) of any kind it doesn't handle.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub enum SignRequest<'a> {
    /// An unsigned (V0) transaction. Signed over
    /// [`Transaction::get_hash`], the SHA-256 of its borsh bytes.
    Transaction(&'a Transaction),
    /// A NEP-366 delegate action for a meta-transaction. Signed over
    /// [`DelegateAction::get_hash`], under the NEP-461 prefix.
    DelegateAction(&'a DelegateAction),
    /// A NEP-413 message. Signed over [`nep413::hash_message`].
    Nep413(&'a SignMessageParams),
}

impl SignRequest<'_> {
    /// The 32-byte hash an ordinary key signs for this payload.
    pub fn hash(&self) -> CryptoHash {
        match self {
            Self::Transaction(tx) => tx.get_hash(),
            Self::DelegateAction(action) => action.get_hash(),
            Self::Nep413(params) => nep413::hash_message(params),
        }
    }
}

/// Asynchronous backend for a [`SigningKey`].
///
/// Implement this trait to integrate a hardware wallet, HSM, cloud KMS, or
/// another service that signs asynchronously. Pass the implementation and its
/// corresponding public key to [`SigningKey::from_backend`].
///
/// near-kit signs transactions, delegate actions and NEP-413 messages
/// through [`sign_request`](Self::sign_request), which by default signs the
/// payload's [hash](SignRequest::hash) with [`sign`](Self::sign). Override
/// it when the signer needs the payload itself, as a hardware wallet that
/// shows it to the user does.
pub trait SigningBackend: crate::platform::MaybeSend + crate::platform::MaybeSync {
    /// Sign `message` with the private key corresponding to the public key
    /// supplied to [`SigningKey::from_backend`].
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    fn sign<'a>(
        &'a self,
        message: &'a [u8],
    ) -> impl Future<Output = Result<Signature, SignerError>> + Send + 'a;

    /// Sign `message` with the private key corresponding to the public key
    /// supplied to [`SigningKey::from_backend`].
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    fn sign<'a>(
        &'a self,
        message: &'a [u8],
    ) -> impl Future<Output = Result<Signature, SignerError>> + 'a;

    /// Sign a transaction, delegate action or NEP-413 message. The default
    /// signs [`request.hash()`](SignRequest::hash) with
    /// [`sign`](Self::sign).
    ///
    /// [`SignRequest`] is `#[non_exhaustive]`: an override must handle
    /// kinds it doesn't know by falling back to
    /// `self.sign(request.hash().as_bytes())`, as the default does, so that
    /// a new kind of payload keeps signing.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    fn sign_request<'a>(
        &'a self,
        request: SignRequest<'a>,
    ) -> impl Future<Output = Result<Signature, SignerError>> + Send + 'a {
        async move { self.sign(request.hash().as_bytes()).await }
    }

    /// Sign a transaction, delegate action or NEP-413 message. The default
    /// signs [`request.hash()`](SignRequest::hash) with
    /// [`sign`](Self::sign).
    ///
    /// [`SignRequest`] is `#[non_exhaustive]`: an override must handle
    /// kinds it doesn't know by falling back to
    /// `self.sign(request.hash().as_bytes())`, as the default does, so that
    /// a new kind of payload keeps signing.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    fn sign_request<'a>(
        &'a self,
        request: SignRequest<'a>,
    ) -> impl Future<Output = Result<Signature, SignerError>> + 'a {
        async move { self.sign(request.hash().as_bytes()).await }
    }
}

/// Object-safe adapter kept private so public backends can use `async fn`
/// without exposing a boxed-future type in the API.
trait ErasedSigningBackend: crate::platform::MaybeSend + crate::platform::MaybeSync {
    fn sign<'a>(
        &'a self,
        message: &'a [u8],
    ) -> crate::platform::BoxFuture<'a, Result<Signature, SignerError>>;

    fn sign_request<'a>(
        &'a self,
        request: SignRequest<'a>,
    ) -> crate::platform::BoxFuture<'a, Result<Signature, SignerError>>;
}

struct BackendAdapter<B>(B);

impl<B: SigningBackend> ErasedSigningBackend for BackendAdapter<B> {
    fn sign<'a>(
        &'a self,
        message: &'a [u8],
    ) -> crate::platform::BoxFuture<'a, Result<Signature, SignerError>> {
        Box::pin(self.0.sign(message))
    }

    fn sign_request<'a>(
        &'a self,
        request: SignRequest<'a>,
    ) -> crate::platform::BoxFuture<'a, Result<Signature, SignerError>> {
        Box::pin(self.0.sign_request(request))
    }
}

struct SecretKeyBackend(SecretKey);

impl SigningBackend for SecretKeyBackend {
    async fn sign(&self, message: &[u8]) -> Result<Signature, SignerError> {
        // `SecretKey::sign` panics on this (as nearcore does); surface it as an
        // error instead since the caller already expects a `Result`.
        if self.0.key_type() == KeyType::Secp256k1 && message.len() != 32 {
            return Err(SignerError::SigningFailed(format!(
                "secp256k1 signing expects a 32-byte digest, got {} bytes",
                message.len()
            )));
        }
        Ok(self.0.sign(message))
    }
}

/// A signer with a single key stored in memory.
///
/// This is the simplest signer implementation, suitable for scripts,
/// bots, and testing.
///
/// # Example
///
/// ```rust
/// use near_kit_primitives::account;
/// use near_kit_primitives::signer::InMemorySigner;
///
/// let signer = InMemorySigner::new(
///     account!("alice.testnet"),
///     "ed25519:3D4YudUahN1nawWogh8pAKSj92sUNMdbZGjn7kERKzYoTy8tnFQuwoGUC51DowKqorvkr2pytJSnwuSbsNVfqygr".parse()?,
/// );
/// # Ok::<(), near_kit_primitives::signer::ParseKeyError>(())
/// ```
#[derive(Clone)]
pub struct InMemorySigner {
    account_id: AccountId,
    secret_key: SecretKey,
    public_key: PublicKey,
}

impl InMemorySigner {
    /// A signer for `account_id` with `secret_key`.
    ///
    /// Parse a key string with `"ed25519:...".parse::<SecretKey>()?`, and
    #[cfg_attr(
        feature = "mnemonic",
        doc = "derive one from a seed phrase with [`SecretKey::from_seed_phrase`]."
    )]
    #[cfg_attr(
        not(feature = "mnemonic"),
        doc = "derive one from a seed phrase with `SecretKey::from_seed_phrase` (`mnemonic` feature)."
    )]
    ///
    /// # Example
    ///
    /// ```rust
    /// use near_kit_primitives::account;
    /// use near_kit_primitives::signer::{InMemorySigner, SecretKey, Signer};
    ///
    /// let account_id = account!("alice.testnet");
    /// let signer = InMemorySigner::new(&account_id, SecretKey::generate_ed25519());
    /// assert_eq!(signer.account_id(), &account_id);
    /// ```
    pub fn new(account_id: impl Into<AccountId>, secret_key: SecretKey) -> Self {
        let public_key = secret_key.public_key();
        Self {
            account_id: account_id.into(),
            secret_key,
            public_key,
        }
    }

    /// A signer for the implicit account of an Ed25519 `secret_key`.
    ///
    /// The account ID is the hex-encoded Ed25519 public key bytes (64 characters).
    ///
    /// # Errors
    ///
    /// Returns [`SignerError::ImplicitAccountRequiresEd25519`] if the secret
    /// key is not Ed25519. Any key has a universal account:
    /// [`InMemorySigner::universal`].
    ///
    /// # Example
    ///
    /// ```rust
    /// use near_kit_primitives::signer::{InMemorySigner, SecretKey, Signer};
    ///
    /// let signer = InMemorySigner::implicit(SecretKey::generate_ed25519())?;
    /// assert_eq!(signer.account_id().as_str().len(), 64);
    /// # Ok::<(), near_kit_primitives::signer::SignerError>(())
    /// ```
    pub fn implicit(secret_key: SecretKey) -> Result<Self, SignerError> {
        let account_id: AccountId = secret_key
            .public_key()
            .as_ed25519_bytes()
            .map(hex::encode)
            .ok_or(SignerError::ImplicitAccountRequiresEd25519)?
            .parse()
            .expect("hex-encoded Ed25519 public key is a valid account ID");
        Ok(Self::new(account_id, secret_key))
    }

    /// A signer for the key-only universal (`0u`) account of `secret_key`
    /// ([NEP-655]).
    ///
    /// The account ID is derived from a [`UniversalStateInit`] that holds this
    /// key and nothing else: no code, no storage. Any key type works,
    /// including ML-DSA-65, which has no implicit account. An Ed25519 key has
    /// both; [`InMemorySigner::implicit`] gives its hex one.
    ///
    /// The account signs nothing until that state init has run. Whoever funds
    /// it can send [`Action::universal_state_init`] with it, or the account
    /// can send it to itself after a transfer has funded it, signed by this
    /// signer. Both rebuild the state init from the key:
    ///
    /// ```rust
    /// use near_kit_primitives::protocol::{UniversalStateInit, UniversalStateInitV1};
    /// use near_kit_primitives::signer::{InMemorySigner, SecretKey, Signer};
    ///
    /// let key = SecretKey::generate_ml_dsa65();
    /// let state_init: UniversalStateInit =
    ///     UniversalStateInitV1::default().with_access_key(key.public_key()).into();
    ///
    /// let signer = InMemorySigner::universal(key);
    /// assert_eq!(signer.account_id(), &state_init.derive_account_id());
    /// ```
    ///
    /// [NEP-655]: https://github.com/near/NEPs/pull/655
    /// [`Action::universal_state_init`]: crate::protocol::Action::universal_state_init
    pub fn universal(secret_key: SecretKey) -> Self {
        let state_init: UniversalStateInit = UniversalStateInitV1::default()
            .with_access_key(secret_key.public_key())
            .into();
        Self::new(state_init.derive_account_id(), secret_key)
    }
}

impl std::fmt::Debug for InMemorySigner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InMemorySigner")
            .field("account_id", &self.account_id)
            .field("public_key", &self.public_key)
            .finish()
    }
}

impl Signer for InMemorySigner {
    fn account_id(&self) -> &AccountId {
        &self.account_id
    }

    fn key(&self) -> SigningKey {
        SigningKey::new(self.secret_key.clone())
    }

    fn public_key(&self) -> PublicKey {
        self.public_key.clone()
    }
}

/// A signer that rotates through several keys for one account.
///
/// NEAR nonces are per key, so concurrent sends from one key collide. Each
/// [`key()`](Signer::key) call claims the next key, round-robin. Load keys
/// from other sources with [`from_signers`](Self::from_signers), or split them
/// into per-key signers for sequential send queues with
/// [`into_per_key_signers`](Self::into_per_key_signers) (see the
/// [`sequential_sends` example](https://github.com/r-near/near-kit-rs/blob/main/crates/near-kit-sandbox/examples/sequential_sends.rs)).
///
/// ```rust
/// use near_kit_primitives::account;
/// use near_kit_primitives::signer::{RotatingSigner, SecretKey, Signer};
///
/// let keys = vec![SecretKey::generate_ed25519(), SecretKey::generate_ed25519()];
/// let first = keys[0].public_key();
/// let signer = RotatingSigner::new(account!("bot.testnet"), keys)?;
/// assert_eq!(signer.key().public_key(), &first);
/// assert_ne!(signer.key().public_key(), &first);
/// assert_eq!(signer.key().public_key(), &first); // wraps around
/// # Ok::<(), near_kit_primitives::signer::SignerError>(())
/// ```
pub struct RotatingSigner {
    account_id: AccountId,
    keys: Vec<SecretKey>,
    counter: AtomicUsize,
}

impl RotatingSigner {
    /// Create a rotating signer with multiple keys.
    ///
    /// # Errors
    ///
    /// [`SignerError::NoKeys`] if `keys` is empty.
    pub fn new(
        account_id: impl Into<AccountId>,
        keys: Vec<SecretKey>,
    ) -> Result<Self, SignerError> {
        if keys.is_empty() {
            return Err(SignerError::NoKeys);
        }
        Ok(Self {
            account_id: account_id.into(),
            keys,
            counter: AtomicUsize::new(0),
        })
    }

    /// Create a rotating signer from [`InMemorySigner`] instances.
    ///
    /// This accepts signers loaded from any source (near-kit's
    /// `signer::from_credentials_file`, `read_keyring`, ...). All
    /// signers must share the same account ID.
    ///
    /// # Example
    ///
    /// ```rust
    /// use near_kit_primitives::account;
    /// use near_kit_primitives::signer::{InMemorySigner, RotatingSigner, SecretKey};
    ///
    /// // Keys for the same account, loaded from wherever you keep them
    /// let signers = vec![
    ///     InMemorySigner::new(account!("bot.testnet"), SecretKey::generate_ed25519()),
    ///     InMemorySigner::new(account!("bot.testnet"), SecretKey::generate_ed25519()),
    /// ];
    /// let rotating = RotatingSigner::from_signers(signers)?;
    /// # Ok::<(), near_kit_primitives::signer::SignerError>(())
    /// ```
    pub fn from_signers(signers: Vec<InMemorySigner>) -> Result<Self, SignerError> {
        let account_id = signers
            .first()
            .ok_or(SignerError::NoKeys)?
            .account_id
            .clone();
        if let Some(s) = signers.iter().find(|s| s.account_id != account_id) {
            return Err(SignerError::MixedAccounts {
                expected: account_id,
                found: s.account_id.clone(),
            });
        }
        Self::new(
            account_id,
            signers.into_iter().map(|s| s.secret_key).collect(),
        )
    }

    /// Get all public keys.
    pub fn public_keys(&self) -> Vec<PublicKey> {
        self.keys.iter().map(|sk| sk.public_key()).collect()
    }

    /// Split into per-key [`InMemorySigner`] instances.
    ///
    /// Each signer uses a single key from the rotation pool, allowing
    /// independent send ordering per key. The global nonce manager
    /// automatically tracks nonces per `(account_id, public_key)`,
    /// so per-key signers coordinate correctly without extra setup.
    ///
    /// # Example
    ///
    /// ```rust
    /// use near_kit_primitives::account;
    /// use near_kit_primitives::signer::{RotatingSigner, SecretKey};
    ///
    /// let keys = vec![SecretKey::generate_ed25519(), SecretKey::generate_ed25519()];
    /// let rotating = RotatingSigner::new(account!("bot.testnet"), keys).unwrap();
    ///
    /// // Create per-key signers for sequential queue workers
    /// let per_key: Vec<_> = rotating.into_per_key_signers();
    /// assert_eq!(per_key.len(), 2);
    /// ```
    pub fn into_per_key_signers(self) -> Vec<InMemorySigner> {
        let account_id = self.account_id;
        self.keys
            .into_iter()
            .map(|sk| InMemorySigner::new(account_id.clone(), sk))
            .collect()
    }
}

impl std::fmt::Debug for RotatingSigner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RotatingSigner")
            .field("account_id", &self.account_id)
            .field("key_count", &self.keys.len())
            .field("counter", &self.counter.load(Ordering::Relaxed))
            .finish()
    }
}

impl Signer for RotatingSigner {
    fn account_id(&self) -> &AccountId {
        &self.account_id
    }

    fn key(&self) -> SigningKey {
        let idx = self.counter.fetch_add(1, Ordering::Relaxed) % self.keys.len();
        SigningKey::new(self.keys[idx].clone())
    }

    fn public_key(&self) -> PublicKey {
        let idx = self.counter.load(Ordering::Relaxed) % self.keys.len();
        self.keys[idx].public_key()
    }
}

#[cfg(test)]
mod tests {
    use futures::executor::block_on;

    use super::*;
    use crate::account;

    const KEY: &str = "ed25519:3D4YudUahN1nawWogh8pAKSj92sUNMdbZGjn7kERKzYoTy8tnFQuwoGUC51DowKqorvkr2pytJSnwuSbsNVfqygr";

    #[test]
    fn test_in_memory_signer() {
        let signer = InMemorySigner::new(account!("alice.testnet"), KEY.parse().unwrap());

        assert_eq!(signer.account_id().as_str(), "alice.testnet");

        let key = signer.key();
        let message = b"test message";
        let signature = block_on(key.sign(message)).unwrap();
        assert_eq!(key.public_key(), &signer.public_key());
        assert!(signature.verify(message, &signer.public_key()));
    }

    #[test]
    fn test_rotating_signer_atomic_key_claiming() {
        let keys = vec![SecretKey::generate_ed25519(), SecretKey::generate_ed25519()];
        let signer = RotatingSigner::new(account!("bot.testnet"), keys.clone()).unwrap();
        let message = b"test";
        for key in &keys {
            let claimed = signer.key();
            assert_eq!(claimed.public_key(), &key.public_key());
            assert_eq!(block_on(claimed.sign(message)).unwrap(), key.sign(message));
        }
    }

    #[test]
    fn test_rotating_signer_empty_keys() {
        assert!(matches!(
            RotatingSigner::new(account!("bot.testnet"), vec![]),
            Err(SignerError::NoKeys)
        ));
    }

    #[test]
    fn test_implicit() {
        let secret_key = SecretKey::generate_ed25519();
        let expected_pk = secret_key.public_key();
        let signer = InMemorySigner::implicit(secret_key).unwrap();

        let pk_bytes = expected_pk.as_ed25519_bytes().unwrap();
        assert_eq!(signer.account_id().as_str(), hex::encode(pk_bytes));
        assert_eq!(signer.public_key(), expected_pk);
    }

    #[test]
    fn test_implicit_rejects_non_ed25519_keys() {
        for secret_key in [
            SecretKey::generate_secp256k1(),
            SecretKey::generate_ml_dsa65(),
        ] {
            assert!(matches!(
                InMemorySigner::implicit(secret_key),
                Err(SignerError::ImplicitAccountRequiresEd25519)
            ));
        }
    }

    #[test]
    fn universal_signs_for_the_key_only_account_of_any_key() {
        for secret_key in [
            SecretKey::generate_ed25519(),
            SecretKey::generate_secp256k1(),
            SecretKey::generate_ml_dsa65(),
        ] {
            let public_key = secret_key.public_key();
            let state_init: UniversalStateInit = UniversalStateInitV1::default()
                .with_access_key(public_key.clone())
                .into();
            let signer = InMemorySigner::universal(secret_key);

            assert_eq!(signer.account_id(), &state_init.derive_account_id());
            assert!(signer.account_id().as_str().starts_with("0u"));
            assert_eq!(signer.public_key(), public_key);
        }
    }

    /// The seeded key of `ml_dsa_key_address_vector`, whose id nearcore
    /// derives too (`tests/nearcore-wire`).
    #[test]
    fn universal_matches_the_ml_dsa_vector() {
        let key = SecretKey::ml_dsa65_from_seed(std::array::from_fn(|i| i as u8));
        assert_eq!(
            InMemorySigner::universal(key).account_id().as_str(),
            "0urq0hqghxb3dj03kaw9wxsy1erz4qssvx25yf2vnssehky9w89qwg"
        );
    }

    #[test]
    fn test_in_memory_signer_debug_hides_secret() {
        let signer = InMemorySigner::new(account!("alice.testnet"), KEY.parse().unwrap());

        let debug_str = format!("{:?}", signer);

        assert!(debug_str.contains("alice.testnet"));
        assert!(debug_str.contains("public_key"));
        assert!(!debug_str.contains("secret_key"));
        assert!(!debug_str.contains("3D4YudUahN1nawWogh"));
    }

    #[test]
    fn test_rotating_signer_from_signers() {
        let keys = vec![SecretKey::generate_ed25519(), SecretKey::generate_ed25519()];
        let expected_public_keys: Vec<_> = keys.iter().map(|k| k.public_key()).collect();

        let signers: Vec<InMemorySigner> = keys
            .into_iter()
            .map(|sk| InMemorySigner::new(account!("bot.testnet"), sk))
            .collect();

        let rotating = RotatingSigner::from_signers(signers).unwrap();
        assert_eq!(rotating.public_keys(), expected_public_keys);
    }

    #[test]
    fn test_rotating_signer_from_signers_mismatched_accounts() {
        let signers = vec![
            InMemorySigner::new(account!("alice.testnet"), SecretKey::generate_ed25519()),
            InMemorySigner::new(account!("bob.testnet"), SecretKey::generate_ed25519()),
        ];

        assert!(matches!(
            RotatingSigner::from_signers(signers),
            Err(SignerError::MixedAccounts { .. })
        ));
    }

    #[test]
    fn test_secp256k1_signing_key_rejects_non_digest_input() {
        let signer =
            InMemorySigner::new(account!("alice.testnet"), SecretKey::generate_secp256k1());
        let key = signer.key();
        assert!(matches!(
            block_on(key.sign(b"not a digest")),
            Err(SignerError::SigningFailed(m)) if m == "secp256k1 signing expects a 32-byte digest, got 12 bytes"
        ));
        assert!(block_on(key.sign(&[7; 32])).is_ok());
    }

    #[test]
    fn test_rotating_signer_from_no_signers() {
        assert!(matches!(
            RotatingSigner::from_signers(vec![]),
            Err(SignerError::NoKeys)
        ));
    }

    #[test]
    fn test_rotating_signer_into_per_key_signers() {
        let keys = vec![SecretKey::generate_ed25519(), SecretKey::generate_ed25519()];
        let expected_public_keys: Vec<_> = keys.iter().map(|k| k.public_key()).collect();

        let signer = RotatingSigner::new(account!("bot.testnet"), keys).unwrap();
        let per_key = signer.into_per_key_signers();

        assert_eq!(per_key.len(), 2);
        for (ims, expected_pk) in per_key.iter().zip(&expected_public_keys) {
            assert_eq!(ims.account_id().as_str(), "bot.testnet");
            assert_eq!(&ims.public_key(), expected_pk);
        }
    }

    #[test]
    fn test_rotating_signer_public_key_no_side_effect() {
        let keys = vec![
            SecretKey::generate_ed25519(),
            SecretKey::generate_ed25519(),
            SecretKey::generate_ed25519(),
        ];
        let pks: Vec<_> = keys.iter().map(|k| k.public_key()).collect();

        let signer = RotatingSigner::new(account!("bot.testnet"), keys).unwrap();

        assert_eq!(signer.public_key(), pks[0]);
        assert_eq!(signer.public_key(), pks[0]);
        assert_eq!(signer.public_key(), pks[0]);

        let claimed = signer.key();
        assert_eq!(claimed.public_key(), &pks[0]);

        assert_eq!(signer.public_key(), pks[1]);

        let claimed = signer.key();
        assert_eq!(claimed.public_key(), &pks[1]);
        assert_eq!(signer.public_key(), pks[2]);

        let claimed = signer.key();
        assert_eq!(claimed.public_key(), &pks[2]);
        assert_eq!(signer.public_key(), pks[0]);
    }
}
