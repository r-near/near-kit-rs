//! The main Near client.

use std::future::Future;
use std::sync::Arc;

use crate::MaybeSend;
use crate::error::RpcError;
use serde::de::DeserializeOwned;

use crate::View;
use crate::types::{AccountId, AccountIdRef, BlockReference, ChainId, ViewFunctionResult};

use super::endpoint::RpcEndpoint;
use super::nonce_manager::GenesisHash;
use super::query::{AccountExistsQuery, BalanceQuery, TransactionStatusQuery};
use super::rpc::{RetryConfig, RpcClient};
use super::signing::SigningNear;
use super::transaction::SignedTransactionSend;
use super::transport::{self, RpcTransport};
use crate::types::Signer;

/// Nonce retries a new client allows unless configured otherwise.
const DEFAULT_MAX_NONCE_RETRIES: u32 = 3;

/// The read-only client for NEAR Protocol.
///
/// `Near` holds the RPC connection and network configuration. It reads chain
/// state and submits pre-signed transactions, but it never holds a signer:
/// attach one with [`with_signer`](Near::with_signer) to get a
/// [`SigningNear`] that can send transactions. Every `SigningNear` derived
/// from one `Near` shares its `Arc<RpcClient>`.
///
/// # Example
///
/// ```rust,no_run
/// use near_kit::*;
/// use near_kit::signer::InMemorySigner;
/// use near_kit::protocol::Action;
///
/// #[tokio::main]
/// async fn main() -> Result<(), near_kit::Error> {
///     let near = Near::testnet().build();
///     let balance = near.balance(account!("alice.testnet")).await?;
///     println!("Balance: {}", balance);
///
///     let alice = near.with_signer(InMemorySigner::new(account!("alice.testnet"), "ed25519:...".parse()?));
///     alice
///         .transaction(account!("bob.testnet"))
///         .add_action(Action::transfer(NearToken::from_near(1)))
///         .await?.result()?;
///
///     Ok(())
/// }
/// ```
#[derive(Clone)]
pub struct Near {
    pub(super) rpc: Arc<RpcClient>,
    chain_id: ChainId,
    pub(super) max_nonce_retries: u32,
    /// The node's genesis hash, which keys cached nonces; fetched on the first
    /// nonce draw and shared by clones.
    pub(super) genesis: Arc<GenesisHash>,
}

impl Near {
    /// Create a builder for mainnet.
    pub fn mainnet() -> NearBuilder {
        NearBuilder::new("https://free.rpc.fastnear.com", ChainId::mainnet())
    }

    /// Create a builder for testnet.
    pub fn testnet() -> NearBuilder {
        NearBuilder::new("https://test.rpc.fastnear.com", ChainId::testnet())
    }

    /// Create a builder with a custom RPC endpoint and chain ID.
    ///
    /// `rpc` is a URL or an [`RpcEndpoint`] with headers of its own, such as
    /// a provider's API key; add more endpoints with
    /// [`NearBuilder::fallback`].
    ///
    /// Signing clients cache nonces per chain, account and key, and tell
    /// chains apart by the genesis hash their node reports: each client asks
    /// for it (`status`) before the first nonce it draws, and keeps it. So
    /// clients for one network share a sequence whatever their RPC URLs or
    /// chain IDs, and two networks with one chain ID (two local sandboxes)
    /// don't. A backend that can't report its genesis hash (no `status`
    /// method) shares nonces by chain ID, so still pass the network's real
    /// chain ID; that sequence is separate from the genesis-keyed one, so
    /// don't use one key through both kinds of backend at once. Any other
    /// `status` failure fails that send or signature, and the next one asks
    /// again.
    ///
    /// # Example
    ///
    /// ```rust
    /// use near_kit::Near;
    ///
    /// // Private mainnet RPC
    /// let near = Near::custom("https://my-private-rpc.example.com", "mainnet").build();
    ///
    /// // Custom network
    /// let near = Near::custom("https://rpc.pinet.near.org", "pinet").build();
    ///
    /// // A provider that wants an API key
    /// use near_kit::rpc::RpcEndpoint;
    /// let near = Near::custom(
    ///     RpcEndpoint::new("https://rpc.mainnet.example.com").bearer("my-api-key"),
    ///     "mainnet",
    /// )
    /// .build();
    /// ```
    pub fn custom(rpc: impl Into<RpcEndpoint>, chain_id: impl Into<ChainId>) -> NearBuilder {
        NearBuilder::new(rpc, chain_id.into())
    }

    /// Get the underlying RPC client.
    pub fn rpc(&self) -> &RpcClient {
        &self.rpc
    }

    /// Get the chain ID this client is connected to.
    pub fn chain_id(&self) -> &ChainId {
        &self.chain_id
    }

    /// Attach a signer, giving a [`SigningNear`] that sends transactions as
    /// the signer's account.
    ///
    /// The RPC connection is shared (via `Arc`), so deriving one signing
    /// client per account costs nothing. The result waits for
    /// [`Final`](crate::transaction::Final), the level reads default to; pick
    /// another level once with
    /// [`SigningNear::wait_until`](SigningNear::wait_until).
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// # use near_kit::*;
    /// # use near_kit::signer::InMemorySigner;
    /// # fn example() -> Result<(), Error> {
    /// let near = Near::testnet().build();
    ///
    /// let alice = near.with_signer(InMemorySigner::new(account!("alice.testnet"), "ed25519:...".parse()?));
    /// let bob = near.with_signer(InMemorySigner::new(account!("bob.testnet"), "ed25519:...".parse()?));
    /// assert_eq!(alice.account_id().as_str(), "alice.testnet");
    /// # Ok(())
    /// # }
    /// ```
    pub fn with_signer(&self, signer: impl Signer + 'static) -> SigningNear {
        SigningNear::new(self.clone(), Arc::new(signer))
    }

    //
    // Only reads that add something to the matching `RpcClient` method live
    // here; for everything else use `near.rpc()` (e.g.
    // `near.rpc().view_account(&id, block)`).

    /// Get an account's balance: total, available, locked and the amount
    /// reserved for storage.
    ///
    /// Assembles an [`AccountBalance`](crate::rpc::AccountBalance) from the
    /// account view and the storage cost. Reads at the final block unless
    /// [`at`](BalanceQuery::at) picks another.
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// # use near_kit::*;
    /// # use near_kit::rpc::Finality;
    /// # async fn example() -> Result<(), near_kit::Error> {
    /// let near = Near::testnet().build();
    ///
    /// let balance = near.balance(account!("alice.testnet")).await?;
    /// println!("Available: {}", balance.available);
    ///
    /// // At a block height (a recent one: the default endpoints aren't
    /// // archival), or with another finality
    /// let height = near.rpc().block(Finality::Final).await?.header.height;
    /// let balance = near.balance(account!("alice.testnet")).at(height).await?;
    /// let balance = near.balance(account!("alice.testnet")).at(Finality::Optimistic).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn balance(&self, account_id: impl Into<AccountId>) -> BalanceQuery {
        BalanceQuery::new(self.rpc.clone(), account_id.into())
    }

    /// Check whether an account exists.
    ///
    /// Maps [`RpcError::AccountNotFound`] to `false`. For the account itself,
    /// use `near.rpc().view_account(&id, block)`.
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// # use near_kit::*;
    /// # async fn example() -> Result<(), near_kit::Error> {
    /// let near = Near::testnet().build();
    /// if near.account_exists(account!("alice.testnet")).await? {
    ///     println!("Account exists!");
    /// }
    /// # Ok(())
    /// # }
    /// ```
    pub fn account_exists(&self, account_id: impl Into<AccountId>) -> AccountExistsQuery {
        AccountExistsQuery::new(self.rpc.clone(), account_id.into())
    }

    /// Call a view function and decode its JSON result.
    ///
    /// Returns the same [`View`] a `#[near_kit::contract]` client returns:
    /// set arguments with [`args`](View::args) (JSON),
    /// [`args_borsh`](View::args_borsh) or [`args_raw`](View::args_raw), pick
    /// a block with [`at`](View::at), and `.await` it. Until one of those sets
    /// arguments it sends `{}`, as a `#[near_kit::contract]` view without
    /// arguments does. For a Borsh-encoded result, build the view with
    /// [`View::borsh`] instead.
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// # use near_kit::*;
    /// # use near_kit::View;
    /// # async fn example() -> Result<(), near_kit::Error> {
    /// let near = Near::testnet().build();
    ///
    /// let count: u64 = near.view(account!("counter.testnet"), "get_count").await?;
    ///
    /// let messages: Vec<String> = near
    ///     .view(account!("guestbook.testnet"), "get_messages")
    ///     .args(serde_json::json!({ "limit": 10 }))
    ///     .await?;
    ///
    /// #[derive(borsh::BorshDeserialize)]
    /// struct State { count: u64 }
    /// let state: State = View::borsh(near.clone(), account!("counter.testnet"), "get_state").await?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn view<T: DeserializeOwned>(
        &self,
        contract_id: impl Into<AccountId>,
        method: impl Into<String>,
    ) -> View<'static, Near, T> {
        View::json(self.clone(), contract_id, method)
    }

    /// Send a pre-signed transaction.
    ///
    /// Use this with transactions signed via
    /// [`SigningNear::sign`](SigningNear::sign) (or offline with
    /// [`Transaction::sign`](crate::protocol::Transaction::sign)) to inspect
    /// them or send them later. There is no nonce retry here: the signature
    /// fixes the nonce.
    ///
    /// It also takes a [`SignedTransactionV1`](crate::protocol::SignedTransactionV1),
    /// the form a gas key signs. The builder keeps a copy of the transaction.
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// # use near_kit::*;
    /// # use near_kit::protocol::Action;
    /// # use near_kit::rpc::FinalExecutionOutcome;
    /// # async fn example(alice: SigningNear) -> Result<(), near_kit::Error> {
    /// let signed = alice
    ///     .sign(account!("bob.testnet"), vec![Action::transfer(NearToken::from_near(1))])
    ///     .await?;
    ///
    /// // Send later. Like a `Tx`, it waits for `Final` unless you pick
    /// // another level with `.wait_until::<W>()`.
    /// let outcome: FinalExecutionOutcome = alice.near().send_signed(&signed).await?;
    /// outcome.result()?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn send_signed<'tx, T>(&self, signed_tx: &'tx T) -> SignedTransactionSend<'tx>
    where
        T: Clone + Into<crate::types::SignedTransactionV1>,
    {
        SignedTransactionSend::new(self.rpc.clone(), signed_tx.clone().into())
    }

    /// Send an external call ([NEP-667], nearcore 2.15+) and wait for the
    /// outcome of the copy that answers it.
    ///
    /// No signer is needed: the contract authorizes the call in its
    /// `__external_call` method and pays for it. Awaiting the returned
    /// [`ExternalCallSend`](crate::transaction::ExternalCallSend) waits for
    /// [`Final`](crate::transaction::Final); chain `.wait_until::<W>()` for
    /// another executed level, and `.search_until(height)` to search for a
    /// copy when the send fails. The call is sent once; its docs describe
    /// the recovery, and what to check before sending it again.
    ///
    /// Dry-run the call first with
    /// [`view_external_call`](Self::view_external_call): a call the contract
    /// refuses is usually never included, so its send only times out.
    ///
    #[cfg_attr(feature = "contracts", doc = "```rust,no_run")]
    #[cfg_attr(not(feature = "contracts"), doc = "```rust,ignore")]
    /// use near_kit::*;
    /// use near_kit::protocol::ExternalCall;
    ///
    /// # async fn example(near: Near, payload: Vec<u8>, expiry: u64) -> Result<(), Error> {
    /// let call = ExternalCall::new(account!("wallet.near"), payload);
    /// near.view_external_call(&call).await?;
    /// let outcome = near.send_external_call(&call).search_until(expiry).await?;
    /// println!("copy {} logged {:?}", outcome.transaction_hash(), outcome.logs().collect::<Vec<_>>());
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// [NEP-667]: https://github.com/near/NEPs/pull/667
    pub fn send_external_call<'a>(
        &self,
        call: &'a crate::types::ExternalCall,
    ) -> crate::transaction::ExternalCallSend<'a> {
        crate::transaction::ExternalCallSend::new(self.rpc.clone(), call)
    }

    /// Dry-run an external call: run the contract's `__external_call` as a
    /// chunk producer would, without writing anything. See
    /// [`ExternalCallDryRun`](crate::rpc::ExternalCallDryRun).
    pub fn view_external_call<'a>(
        &self,
        call: &'a crate::types::ExternalCall,
    ) -> crate::rpc::ExternalCallDryRun<'a> {
        crate::rpc::ExternalCallDryRun::new(self.rpc.clone(), call)
    }

    /// Find a copy of an external call included at one of `heights`.
    ///
    /// Probes `tx_status` for the call's
    /// [`unique_id`](crate::protocol::ExternalCall::unique_id) at each
    /// height, with the contract as the sender, once the height is final, so
    /// a miss means there is no copy there. It waits, reading the final head
    /// every 500 ms, until the final head reaches `heights.end()`; a
    /// payload's expiry bounds the search.
    ///
    /// Returns the first copy the contract accepted, or if it accepted none,
    /// the earliest refused one, as the node reports it (wait on it with
    /// [`tx_status`](Self::tx_status)); `None` if there is no copy. A refused
    /// copy's outcome has a failed transaction outcome. A node that does not
    /// track the contract's shard cannot answer: that is
    /// [`RpcError::ShardNotTracked`](crate::rpc::RpcError::ShardNotTracked).
    /// Use it after a send that failed, with heights from just above the
    /// final head before the send.
    ///
    /// Each request goes to whichever endpoint answers it, so with
    /// [fallbacks](NearBuilder::fallback) the final head can come from a
    /// fallback that is ahead of a lagging primary, and the primary's miss at
    /// that height is taken as final. Search with one endpoint when a miss
    /// must be certain.
    pub async fn find_external_call(
        &self,
        call: &crate::types::ExternalCall,
        heights: std::ops::RangeInclusive<u64>,
    ) -> Result<Option<crate::types::FinalExecutionOutcome>, crate::Error> {
        super::external_call::find(&self.rpc, call, heights).await
    }

    /// Query transaction status and receipt progress.
    ///
    /// Uses `EXPERIMENTAL_tx_status` under the hood and returns an awaitable
    /// [`TransactionStatusQuery`]. Awaiting it directly uses
    /// [`Submitted`](crate::transaction::Submitted), so it returns the node's current
    /// progress without waiting for a new milestone. Chain
    /// [`.wait_until::<W>()`](TransactionStatusQuery::wait_until) to wait for a
    /// specific level.
    ///
    /// - Executed levels ([`ExecutedOptimistic`](crate::transaction::ExecutedOptimistic),
    ///   [`Executed`](crate::transaction::Executed), [`Final`](crate::transaction::Final))
    ///   → [`FinalExecutionOutcome`](crate::rpc::FinalExecutionOutcome)
    ///   (with `receipts` populated)
    /// - Non-executed levels ([`Submitted`](crate::transaction::Submitted),
    ///   [`Included`](crate::transaction::Included), [`IncludedFinal`](crate::transaction::IncludedFinal))
    ///   → [`SendTxResponse`](crate::rpc::SendTxResponse), whose
    ///   [`outcome`](crate::rpc::SendTxResponse::outcome) carries the *partial*
    ///   execution outcome as soon as the node has it, with `receipts` filled in
    ///   (`send_tx` leaves them out). A frontend can poll here to drive a
    ///   progressive UI without blocking for finality.
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// # use near_kit::*;
    /// # use near_kit::transaction::Final;
    /// # async fn example(near: &Near, tx_hash: CryptoHash) -> Result<(), Error> {
    /// let outcome = near
    ///     .tx_status(&tx_hash, account!("alice.testnet"))
    ///     .wait_until::<Final>()
    ///     .await?;
    /// println!("Gas used: {}", outcome.total_gas_used());
    /// println!("Receipts: {}", outcome.receipts.len());
    ///
    /// // Poll current progress without blocking:
    /// let status = near.tx_status(&tx_hash, account!("alice.testnet")).await?;
    /// if let Some(partial) = &status.outcome {
    ///     println!("Receipts so far: {}", partial.receipts_outcome.len());
    /// }
    /// # Ok(())
    /// # }
    /// ```
    pub fn tx_status(
        &self,
        tx_hash: &crate::types::CryptoHash,
        sender_id: impl Into<AccountId>,
    ) -> TransactionStatusQuery {
        TransactionStatusQuery::new(self.rpc.clone(), *tx_hash, sender_id.into())
    }

    /// Create a typed contract client backed by this `Near`.
    ///
    /// `T` is the marker type `#[near_kit::contract]` generates for a trait;
    /// the result is its generated `<Name>Client<Near>`. View methods return
    /// a [`View`](crate::View) and `#[call]` methods a
    /// [`Call`](crate::Call); both are `.await`ed directly.
    ///
    /// A `Near`-backed client can only view; for `#[call]` methods, use
    /// [`SigningNear::contract`](crate::SigningNear::contract).
    ///
    /// # Example
    ///
    #[cfg_attr(feature = "contracts", doc = "```rust,no_run")]
    #[cfg_attr(not(feature = "contracts"), doc = "```rust,ignore")]
    /// use near_kit::*;
    ///
    /// #[near_kit::contract]
    /// pub trait Counter {
    ///     fn get_count(&self) -> u64;
    /// }
    ///
    /// async fn example(near: &Near) -> Result<(), near_kit::Error> {
    ///     let counter = near.contract::<Counter>(account!("counter.testnet"));
    ///     let count = counter.get_count().await?;
    ///     let block = near.rpc().block(near_kit::rpc::Finality::Final).await?;
    ///     let earlier = counter.get_count().at(block.header.prev_hash).await?;
    ///     Ok(())
    /// }
    /// ```
    ///
    /// Takes an already-validated account ID (an [`AccountId`], `&AccountId`,
    /// or `&AccountIdRef`), so creating the client cannot fail. Use
    /// [`account!`](crate::account) for a literal.
    pub fn contract<T: crate::Contract>(
        &self,
        contract_id: impl Into<AccountId>,
    ) -> T::Client<Near> {
        T::client(self.clone(), contract_id.into())
    }
}

/// Lets read helpers take `impl AsRef<Near>` and accept a `Near` or a
/// [`SigningNear`](crate::SigningNear).
impl AsRef<Near> for Near {
    fn as_ref(&self) -> &Near {
        self
    }
}

/// Clones the client, so a type that keeps its own `Near` can take
/// `impl Into<Near>` and accept a `Near`, a `&Near` or a
/// [`&SigningNear`](crate::SigningNear). The clone shares the RPC connection.
impl From<&Near> for Near {
    fn from(near: &Near) -> Self {
        near.clone()
    }
}

impl crate::Viewer for Near {
    type ViewError = RpcError;

    fn view_function(
        &self,
        contract_id: &AccountIdRef,
        method: &str,
        args: &[u8],
        block: BlockReference,
    ) -> impl Future<Output = Result<ViewFunctionResult, RpcError>> + MaybeSend {
        self.rpc.view_function(contract_id, method, args, block)
    }
}

impl std::fmt::Debug for Near {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Near")
            .field("rpc", &self.rpc)
            .field("chain_id", &self.chain_id)
            .finish()
    }
}

/// Builder for creating a [`Near`] client.
///
/// # Example
///
/// ```rust
/// use near_kit::Near;
///
/// let near = Near::testnet()
///     .max_nonce_retries(10)
///     .build();
/// ```
pub struct NearBuilder {
    endpoint: RpcEndpoint,
    /// Tried in order after `endpoint`.
    fallbacks: Vec<RpcEndpoint>,
    /// `None` until [`NearBuilder::build`] — resolved lazily so that injecting
    /// a transport never constructs the target's default. On WASI without
    /// `wasi-http`, that default reports a non-retryable transport error.
    transport: Option<Arc<dyn RpcTransport>>,
    retry_config: RetryConfig,
    chain_id: ChainId,
    max_nonce_retries: u32,
}

impl NearBuilder {
    /// Create a new builder for the given primary endpoint.
    fn new(rpc: impl Into<RpcEndpoint>, chain_id: ChainId) -> Self {
        Self {
            endpoint: rpc.into(),
            fallbacks: Vec::new(),
            transport: None,
            retry_config: RetryConfig::default(),
            chain_id,
            max_nonce_retries: DEFAULT_MAX_NONCE_RETRIES,
        }
    }

    /// Override the chain ID the builder was created with, such as a
    /// `mainnet()` or `testnet()` preset's. Only `SigningNear::from_env` does
    /// this, for `NEAR_CHAIN_ID`; everyone else passes the chain ID to
    /// [`Near::custom`].
    pub(crate) fn chain_id(mut self, chain_id: impl Into<ChainId>) -> Self {
        self.chain_id = chain_id.into();
        self
    }

    /// Add `endpoint` as a fallback, tried after the endpoints before it when
    /// they fail with a retryable error.
    ///
    /// Every call starts at the primary endpoint (the preset's, or the one
    /// passed to [`Near::custom`]). A retryable error moves on to the next
    /// endpoint at once; once every endpoint has failed, the client waits the
    /// [`retry_config`](Self::retry_config) delay and starts another round
    /// from the primary. Any other error is returned at once. See
    /// [`RpcClient::fallback`].
    ///
    /// Give each endpoint its own key with [`RpcEndpoint::bearer`] or
    /// [`RpcEndpoint::header`]; default headers on a shared `reqwest::Client`
    /// would reach every endpoint. All endpoints should serve the same
    /// network: nonces and the chain's genesis hash are read from whichever
    /// one answers.
    ///
    /// # Example
    ///
    /// ```rust
    /// use near_kit::Near;
    /// use near_kit::rpc::RpcEndpoint;
    ///
    /// let near = Near::custom(
    ///     RpcEndpoint::new("https://rpc.mainnet.example.com").bearer("my-api-key"),
    ///     "mainnet",
    /// )
    /// .fallback("https://free.rpc.fastnear.com")
    /// .build();
    /// ```
    #[must_use]
    pub fn fallback(mut self, endpoint: impl Into<RpcEndpoint>) -> Self {
        self.fallbacks.push(endpoint.into());
        self
    }

    /// Set the retry configuration for RPC calls.
    ///
    /// Controls how the underlying [`RpcClient`] retries transient failures
    /// (transport errors, timeouts, 5xx). Defaults to
    /// [`RetryConfig::default()`]. This is separate from
    /// [`NearBuilder::max_nonce_retries`], which governs how many times a
    /// *transaction* is re-signed and re-sent after an `InvalidNonce`
    /// rejection.
    ///
    /// Callers that own their retry policy (CLIs with a "retry?" prompt,
    /// relayers with their own backoff) can pass [`RetryConfig::none()`] so
    /// near-kit fails fast and leaves the decision to them.
    pub fn retry_config(mut self, config: RetryConfig) -> Self {
        self.retry_config = config;
        self
    }

    /// Replace the HTTP transport entirely with a custom [`RpcTransport`].
    ///
    /// This is the injection point for platforms whose HTTP stack near-kit
    /// doesn't know about — e.g. a runtime that proxies RPC traffic through a
    /// host call instead of exposing raw HTTP. On WASI builds without the
    /// `wasi-http` feature it is the *only* way to reach the network — the
    /// default there only returns a typed transport error. To configure the
    /// default reqwest transport (proxies, TLS, timeouts), pass
    /// `ReqwestTransport::with_client(client)`. API keys belong on each
    /// [`RpcEndpoint`] rather than in that client's default headers, which
    /// every endpoint receives.
    pub fn transport(mut self, transport: impl RpcTransport + 'static) -> Self {
        self.transport = Some(Arc::new(transport));
        self
    }

    /// Set the maximum number of transaction send attempts on `InvalidNonce` errors.
    ///
    /// When a transaction fails with `InvalidNonce`, the client automatically
    /// retries with the corrected nonce from the error response. `Expired` and
    /// `NonceTooLarge` rejections are retried the same way, from a fresh view
    /// of the access key.
    ///
    /// `0` means no retries (send once), `1` means one retry, etc. Defaults to `3`.
    /// For high-contention relayer scenarios, consider setting
    /// this higher (e.g., `u32::MAX`) and wrapping sends in `tokio::timeout`.
    pub fn max_nonce_retries(mut self, retries: u32) -> Self {
        self.max_nonce_retries = retries;
        self
    }

    /// Build the client.
    ///
    /// On WASI without the `wasi-http` feature, a client built without an
    /// injected transport returns a non-retryable
    /// [`RpcError::Network`](crate::error::RpcError::Network) from RPC calls.
    /// Use [`NearBuilder::transport`] to make that client operational.
    pub fn build(self) -> Near {
        let transport = self.transport.unwrap_or_else(transport::default_transport);
        let rpc = self.fallbacks.into_iter().fold(
            RpcClient::with_transport_and_retry_config(self.endpoint, transport, self.retry_config),
            RpcClient::fallback,
        );
        Near {
            rpc: Arc::new(rpc),
            chain_id: self.chain_id,
            max_nonce_retries: self.max_nonce_retries,
            genesis: Arc::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::account;
    use crate::types::InMemorySigner;

    const ALICE_KEY: &str = "ed25519:3tgdk2wPraJzT4nsTuf86UX41xgPNk3MHnq8epARMdBNs29AFEztAuaQ7iHddDfXG9F2RzV1XNQYgJyAyoW51UBB";

    #[test]
    fn test_near_mainnet_and_testnet_builders() {
        assert!(Near::mainnet().build().chain_id().is_mainnet());
        assert!(Near::testnet().build().chain_id().is_testnet());
    }

    #[test]
    fn test_near_custom_builder() {
        let near = Near::custom("https://custom-rpc.example.com", "mainnet").build();
        assert_eq!(near.rpc().url(), "https://custom-rpc.example.com");
        assert!(near.chain_id().is_mainnet());
    }

    #[test]
    fn test_near_custom_builder_with_chain_id_type() {
        let near = Near::custom("https://rpc.example.com", ChainId::testnet()).build();
        assert!(near.chain_id().is_testnet());
    }

    #[test]
    fn test_near_with_signer_derived() {
        let near = Near::testnet().build();
        let signer = InMemorySigner::new(account!("alice.testnet"), ALICE_KEY.parse().unwrap());

        let alice = near.with_signer(signer);
        assert_eq!(alice.account_id().as_str(), "alice.testnet");
        assert_eq!(alice.near().rpc().url(), near.rpc().url()); // Same transport
        assert!(Arc::ptr_eq(&alice.near().rpc, &near.rpc));
    }

    #[test]
    fn test_near_with_signer_multiple_accounts() {
        let near = Near::testnet().build();

        let alice = near.with_signer(InMemorySigner::new(
            account!("alice.testnet"),
            ALICE_KEY.parse().unwrap(),
        ));
        let bob = near.with_signer(InMemorySigner::new(
            account!("bob.testnet"),
            ALICE_KEY.parse().unwrap(),
        ));

        assert_eq!(alice.account_id().as_str(), "alice.testnet");
        assert_eq!(bob.account_id().as_str(), "bob.testnet");
        assert!(Arc::ptr_eq(&alice.near().rpc, &bob.near().rpc)); // Shared transport
    }

    #[test]
    fn test_near_max_nonce_retries() {
        let near = Near::testnet().build();
        assert_eq!(near.max_nonce_retries, 3);

        let near = Near::testnet().max_nonce_retries(10).build();
        assert_eq!(near.max_nonce_retries, 10);

        // 0 means no retries (send once)
        let near = Near::testnet().max_nonce_retries(0).build();
        assert_eq!(near.max_nonce_retries, 0);

        // A signing client takes the setting of the Near it came from.
        let signer = InMemorySigner::new(account!("alice.testnet"), ALICE_KEY.parse().unwrap());
        assert_eq!(near.with_signer(signer).near().max_nonce_retries, 0);
    }
}
