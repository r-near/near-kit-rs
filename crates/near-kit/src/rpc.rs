//! Low-level RPC access, transports, query builders, and response types.
//!
//! `RpcClient` includes the generic `RpcClient::request` escape hatch in
//! addition to typed NEAR RPC methods. The response and view types are
//! re-exported from `near-kit-primitives`.
//!
//! # Views as JSON
//!
//! The views of accounts, access keys, contract code and state, view call
//! results, execution outcomes, receipts and the errors inside them, blocks,
//! gas prices and node status serialize to the RPC JSON of nearcore 2.15
//! (checked against responses from a 2.15.0-rc.1 sandbox), so a tool can
//! print what it got in the node's own format. The JSON is what near-kit
//! holds, not a copy of what the node sent:
//!
//! - [`RpcTransactionResponse::transaction_hash`] is not in the node's JSON
//!   and isn't written; read back, it is all zeros.
//! - Fields near-kit doesn't model are left out.
//! - A [`FinalExecutionOutcome`]'s `receipts` are left out when empty, as
//!   in `send_tx`'s answer.
//! - Fields nearcore always writes but near-kit holds as an `Option`,
//!   because older nodes leave them out (such as a block header's
//!   `rent_paid` and an outcome's `metadata`), are left out when `None`.
//! - A response from an older node comes out in the current shape: a
//!   transaction gains the `kind` nearcore 2.15 writes, and an older
//!   encoding, such as a pre-2.12 global contract identifier, is written in
//!   the current one.
//! - A [`ViewFunctionResult`] with raw bytes writes the node's byte array;
//!   a decoded `ViewFunctionResult<T>` writes `T` as its `result`.
//! - An access key permission of a kind near-kit doesn't know
//!   ([`AccessKeyPermissionView::Unknown`], from a newer node) writes the
//!   JSON the node sent.
//! - The validators view doesn't serialize.
//!
//! The views are `#[non_exhaustive]`, and a field a new nearcore adds can
//! appear in their JSON in a patch release.
//!
//! # Polling a transaction's progress
//!
//! Send at an early wait level, then poll `tx_status` for the partial outcome
//! carried by [`SendTxResponse`]:
//!
#![cfg_attr(feature = "rpc", doc = "```rust,no_run")]
#![cfg_attr(not(feature = "rpc"), doc = "```rust,ignore")]
//! # use near_kit::*;
//! # use near_kit::protocol::Action;
//! # use near_kit::transaction::Included;
//! # async fn example(alice: &SigningNear) -> Result<(), Error> {
//! let response = alice
//!     .wait_until::<Included>()
//!     .transaction(account!("bob.testnet"))
//!     .add_action(Action::transfer(NearToken::from_near(1)))
//!     .await?;
//!
//! // Later, poll for progress without waiting for finality. At early wait
//! // levels EXPERIMENTAL_tx_status still returns per-receipt data:
//! let status = alice
//!     .near()
//!     .tx_status(&response.transaction_hash, &response.sender_id)
//!     .wait_until::<Included>()
//!     .await?;
//! if let Some(outcome) = &status.outcome {
//!     for receipt_outcome in &outcome.receipts_outcome {
//!         // drive a progressive UI from each receipt's status
//!     }
//! }
//! # Ok(())
//! # }
//! ```
//!
//! # Failing on a failed action, keeping the outcome
//!
//! A failed action still arrives as `Ok(outcome)`.
//! [`FinalExecutionOutcome::checked`] turns it into an `Err` with the same
//! check and error as [`FinalExecutionOutcome::result`], and on success hands
//! back the outcome as a [`CheckedOutcome`], so its logs and receipts are
//! still there to read (unlike the outcome a send returns, a
//! `CheckedOutcome` isn't `#[must_use]`):
//!
#![cfg_attr(feature = "rpc", doc = "```rust,no_run")]
#![cfg_attr(not(feature = "rpc"), doc = "```rust,ignore")]
//! # use near_kit::*;
//! # use near_kit::transaction::FunctionCall;
//! # async fn example(alice: &SigningNear) -> Result<(), Error> {
//! let outcome = alice
//!     .transaction(account!("counter.testnet"))
//!     .add_action(FunctionCall::new("increment").gas(Gas::from_tgas(10)))
//!     .await?
//!     .checked()?;
//! for log in outcome.logs() {
//!     println!("{log}");
//! }
//! println!("{} receipts", outcome.receipts_outcome.len());
//! # Ok(())
//! # }
//! ```
//!
//! Like `result()`, it reads the transaction's top-level status only: a
//! relayed transaction whose inner actions failed, or a token `transfer_call`
//! whose receiver failed and was refunded, is still `Ok`. Check
//! [`FinalExecutionOutcome::receipt_failures`] for those, and the amount a
//! `transfer_call` returns (see
#![cfg_attr(
    feature = "rpc",
    doc = "[`FungibleTokenClient::transfer_call`](crate::standards::FungibleTokenClient::transfer_call))."
)]
#![cfg_attr(
    not(feature = "rpc"),
    doc = "the token clients' `transfer_call` docs)."
)]

pub use crate::error::{ReceiptToTxError, RpcError, TimeoutCause};
#[doc(inline)]
pub use near_kit_primitives::rpc::CheckedOutcome;
#[doc(inline)]
pub use near_kit_primitives::rpc::OutcomeError;
#[doc(inline)]
pub use near_kit_primitives::rpc::{
    AccessKeyDetails, AccessKeyInfoView, AccessKeyListView, AccessKeyPermissionView, AccessKeyView,
    AccountBalance, AccountContractView, AccountState, AccountView, ActionReceiptData, ActionView,
    AuthorizationContext, BandwidthRequest, BandwidthRequestBitmap, BandwidthRequests,
    BandwidthRequestsV1, BlockHeaderView, BlockReference, BlockView, ChunkHeaderView,
    CongestionInfoView, ContractCodeView, CurrentEpochValidatorInfo, DataReceiptData,
    DataReceiverView, DelegateActionV2View, DelegateActionView, EpochValidatorInfo,
    ExecutionMetadata, ExecutionOutcome, ExecutionOutcomeWithId, ExecutionStatus,
    ExternalCallResponse, ExternalCallView, FinalExecutionOutcome, FinalExecutionStatus, Finality,
    GasKeyNoncesView, GasPrice, GasProfileEntry, GlobalContractIdentifierView, MerkleDirection,
    MerklePathItem, NextEpochValidatorInfo, NodeVersion, Receipt, ReceiptContent,
    ReceiptToTxResponse, RpcTransactionResponse, STORAGE_AMOUNT_PER_BYTE, SendTxResponse,
    SlashedValidator, StateItem, StatusResponse, SyncCheckpoint, SyncInfo, TransactionEnvelopeView,
    TransactionNonceView, TransactionView, TrieSplit, TxExecutionStatus, ValidatorInfo,
    ValidatorKickoutReason, ValidatorKickoutView, ValidatorStakeView,
    VersionedDelegateActionPayloadView, ViewFunctionResult, ViewStateAllResult, ViewStateResult,
};

#[cfg(all(feature = "rpc", not(all(target_arch = "wasm32", target_os = "wasi"))))]
pub use crate::client::ReqwestTransport;
#[cfg(all(
    feature = "wasi-http",
    target_arch = "wasm32",
    target_os = "wasi",
    target_env = "p2"
))]
pub use crate::client::WasiHttpTransport;
#[cfg(feature = "rpc")]
pub use crate::client::{
    AccountExistsQuery, BalanceQuery, BoxFuture, ExternalCallDryRun, RetryConfig, RpcClient,
    RpcEndpoint, RpcTransport, TransactionStatusQuery, TransportResponse,
};
