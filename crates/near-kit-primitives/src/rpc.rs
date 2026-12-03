//! JSON-RPC request and response types: block references, finality, and the
//! views a NEAR node returns.
//!
//! This crate has no RPC client. These are the types `near-kit`'s client
//! sends and receives (re-exported there as `near_kit::rpc`), and they
//! deserialize from any NEAR RPC response you fetch some other way.
//!
//! The views of accounts, access keys, contract code and state, view call
//! results, execution outcomes, receipts and the errors inside them, blocks,
//! gas prices and node status also serialize, to the RPC JSON of nearcore
//! 2.15 (checked against responses from a 2.15.0-rc.1 sandbox): its field
//! names and encodings, with amounts as decimal strings, gas as numbers and
//! bytes as base64. A tool can print what it got in the node's own format:
//!
//! ```rust
//! use near_kit_primitives::rpc::AccountView;
//!
//! let json = serde_json::json!({
//!     "amount": "1000000000000000000000000",
//!     "locked": "0",
//!     "code_hash": "11111111111111111111111111111111",
//!     "storage_usage": 182,
//!     "storage_paid_at": 0,
//!     "block_height": 100,
//!     "block_hash": "11111111111111111111111111111111"
//! });
//! let view: AccountView = serde_json::from_value(json.clone())?;
//! assert_eq!(serde_json::to_value(&view)?, json);
//! # Ok::<(), serde_json::Error>(())
//! ```
//!
//! The JSON is what near-kit holds, not a copy of what the node sent:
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

pub use crate::error::OutcomeError;
pub use crate::types::CheckedOutcome;
pub use crate::types::{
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
