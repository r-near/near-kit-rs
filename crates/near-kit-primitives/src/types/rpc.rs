//! RPC response types.
//!
//! The node views here also implement [`Serialize`](serde::Serialize), to
//! nearcore 2.15's RPC JSON. What that promises, and where the JSON differs
//! from the node's, is in the `rpc` facade's module docs.

use std::collections::BTreeMap;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, PickFirst, base64::Base64, serde_as};

use crate::error::OutcomeError;

use super::action::{
    AccessKey, AccessKeyPermission, Action, AddKeyAction, CreateAccountAction, DelegateAction,
    DelegateActionV2, DeleteAccountAction, DeleteKeyAction, DeterministicStateInitAction,
    FunctionCallAction, FunctionCallPermission, GasKeyInfo, GlobalContractId, NonDelegateAction,
    SignedDelegateAction, StakeAction, StateInit, StateInitV1, TransferAction,
    TransferToGasKeyAction, UniversalStateInitAction, UseGlobalContractAction,
    VersionedDelegateActionPayload, VersionedSignedDelegateAction, WithdrawFromGasKeyAction,
    gas_as_number,
};
use super::block_reference::TxExecutionStatus;
use super::error::{ActionError, ActionErrorKind, InvalidTxError, TxExecutionError};
use super::transaction::{NonceMode, TransactionNonce};
use super::{
    AccountId, AccountIdRef, CryptoHash, Gas, NearToken, Nonce, PublicKey, PublicKeyHandle,
    Signature,
};
use crate::error::ActionViewConversionError;
use crate::events::Event;

/// Cost per byte of storage (10^19 yoctoNEAR, 0.00001 NEAR), a protocol
/// constant used for the available balance. See
/// <https://docs.near.org/concepts/storage/storage-staking>.
pub const STORAGE_AMOUNT_PER_BYTE: NearToken =
    NearToken::from_yoctonear(10_000_000_000_000_000_000);

/// Accounts using at most this many bytes need no storage stake: NEP-448's
/// zero-balance accounts (nearcore's `ZERO_BALANCE_ACCOUNT_STORAGE_LIMIT`).
const ZERO_BALANCE_ACCOUNT_STORAGE_LIMIT: u64 = 770;

/// Account information from view_account RPC.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[non_exhaustive]
pub struct AccountView {
    /// Liquid balance: everything except `locked` (staked), including the
    /// part reserved for storage, so `available + storage_cost`.
    pub amount: NearToken,
    /// Locked balance (staked).
    pub locked: NearToken,
    /// Hash of deployed contract code (or zeros if none).
    pub code_hash: CryptoHash,
    /// Storage used in bytes.
    pub storage_usage: u64,
    /// Storage paid at block height (deprecated, always 0).
    #[serde(default)]
    pub storage_paid_at: u64,
    /// Global contract code hash (if using a global contract).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub global_contract_hash: Option<CryptoHash>,
    /// Global contract account ID (if using a global contract by account).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub global_contract_account_id: Option<AccountId>,
    /// Whether the account's state is installed (see [`AccountState`]).
    #[serde(default, skip_serializing_if = "is_initialized")]
    pub state: AccountState,
    /// Last used nonce of an uninitialized universal account (`None` once
    /// initialized). The state init transaction must use `bootstrap_nonce + 1`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bootstrap_nonce: Option<u64>,
    /// Block height of the query.
    pub block_height: u64,
    /// Block hash of the query.
    pub block_hash: CryptoHash,
}

/// Whether an account's state is installed (nearcore 2.14). Only `0u`
/// universal accounts can be [`Uninitialized`](Self::Uninitialized): funded,
/// but with no keys, code, or data until `UniversalStateInit` is applied.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum AccountState {
    /// The account's state is installed.
    #[default]
    Initialized,
    /// A universal account whose state init hasn't been applied yet.
    Uninitialized,
}

/// nearcore leaves `state` out of an initialized account's view.
fn is_initialized(state: &AccountState) -> bool {
    *state == AccountState::Initialized
}

impl AccountView {
    /// Get available (spendable) balance: `amount` minus
    /// [`storage_cost`](Self::storage_cost). Staked tokens count toward the
    /// storage requirement, so if `locked` covers it all of `amount` is
    /// available.
    pub fn available(&self) -> NearToken {
        self.amount.saturating_sub(self.storage_cost())
    }

    /// Get the amount of NEAR reserved for storage costs:
    /// `max(0, storage_usage * STORAGE_AMOUNT_PER_BYTE - locked)`, or zero for
    /// an account of at most 770 bytes, which needs no storage stake
    /// ([NEP-448](https://github.com/near/NEPs/blob/master/neps/nep-0448.md)).
    pub fn storage_cost(&self) -> NearToken {
        if self.storage_usage <= ZERO_BALANCE_ACCOUNT_STORAGE_LIMIT {
            return NearToken::ZERO;
        }
        STORAGE_AMOUNT_PER_BYTE
            .saturating_mul(u128::from(self.storage_usage))
            .saturating_sub(self.locked)
    }

    /// Check if this account has a contract: its own code, or a global
    /// contract it uses by hash or by publisher account. For a global
    /// contract the node reports a zero [`code_hash`](Self::code_hash) and
    /// sets [`global_contract_hash`](Self::global_contract_hash) or
    /// [`global_contract_account_id`](Self::global_contract_account_id).
    pub fn has_contract(&self) -> bool {
        !self.code_hash.is_zero()
            || self.global_contract_hash.is_some()
            || self.global_contract_account_id.is_some()
    }
}

/// Simplified balance info.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct AccountBalance {
    /// The account's [`amount`](AccountView::amount): its liquid balance,
    /// `available + storage_cost`. Excludes `locked`.
    pub total: NearToken,
    /// Available balance (spendable, accounting for storage).
    pub available: NearToken,
    /// Locked balance (staked).
    pub locked: NearToken,
    /// Amount reserved for storage costs.
    pub storage_cost: NearToken,
    /// Storage used in bytes.
    pub storage_usage: u64,
}

impl std::fmt::Display for AccountBalance {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.available)
    }
}

impl From<AccountView> for AccountBalance {
    fn from(view: AccountView) -> Self {
        Self {
            total: view.amount,
            available: view.available(),
            locked: view.locked,
            storage_cost: view.storage_cost(),
            storage_usage: view.storage_usage,
        }
    }
}

/// Access key information from view_access_key RPC.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[non_exhaustive]
pub struct AccessKeyView {
    /// Nonce for replay protection.
    pub nonce: u64,
    /// Permission level.
    pub permission: AccessKeyPermissionView,
    /// Block height of the query.
    pub block_height: u64,
    /// Block hash of the query.
    pub block_hash: CryptoHash,
}

/// Access key details (without block info, used in lists).
#[derive(Debug, Clone, Deserialize, Serialize)]
#[non_exhaustive]
pub struct AccessKeyDetails {
    /// Nonce for replay protection.
    pub nonce: u64,
    /// Permission level.
    pub permission: AccessKeyPermissionView,
}

/// Access key permission from RPC.
///
/// nearcore writes a kind without fields as a bare string (`"FullAccess"`)
/// and the others as an object with one key (`{"FunctionCall": {...}}`). A
/// kind this version of near-kit doesn't know decodes as
/// [`Unknown`](Self::Unknown), so one such key doesn't fail a whole key
/// list; a known kind with a malformed body is still a decode error.
#[derive(Debug, Clone, Serialize)]
#[non_exhaustive]
pub enum AccessKeyPermissionView {
    /// Full access.
    FullAccess,
    /// Function call access with restrictions.
    #[non_exhaustive]
    FunctionCall {
        /// Maximum amount this key can spend.
        allowance: Option<NearToken>,
        /// Contract that can be called.
        receiver_id: AccountId,
        /// Methods that can be called (empty = all).
        method_names: Vec<String>,
    },
    /// Gas key with function call access.
    #[non_exhaustive]
    GasKeyFunctionCall {
        /// Gas key balance.
        balance: NearToken,
        /// Number of nonces.
        num_nonces: u16,
        /// Maximum amount this key can spend.
        allowance: Option<NearToken>,
        /// Contract that can be called.
        receiver_id: AccountId,
        /// Methods that can be called (empty = all).
        method_names: Vec<String>,
    },
    /// Gas key with full access.
    #[non_exhaustive]
    GasKeyFullAccess {
        /// Gas key balance.
        balance: NearToken,
        /// Number of nonces.
        num_nonces: u16,
    },
    /// A permission kind this version of near-kit doesn't know, from a node
    /// newer than it. Upgrading near-kit decodes it as its typed variant.
    ///
    /// near-kit treats such a key as unusable: it isn't full access, it
    /// doesn't convert to an [`AccessKeyPermission`] (the conversion fails
    /// with [`ActionViewConversionError::UnknownPermission`]), and near-kit's
    /// client won't sign a transaction or delegate action with it.
    #[non_exhaustive]
    #[serde(untagged, serialize_with = "serialize_raw_permission")]
    Unknown {
        /// The kind's name: the bare string, or the object's one key.
        name: String,
        /// The permission's JSON as the node sent it, which is also what it
        /// serializes to.
        raw: serde_json::Value,
    },
}

/// Writes an [`AccessKeyPermissionView::Unknown`] as the node sent it.
fn serialize_raw_permission<S: serde::Serializer>(
    _name: &String,
    raw: &serde_json::Value,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    raw.serialize(serializer)
}

impl<'de> Deserialize<'de> for AccessKeyPermissionView {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error as _;

        /// The kinds this version knows, in the shape serde can derive.
        #[derive(Deserialize)]
        enum Known {
            FullAccess,
            FunctionCall {
                allowance: Option<NearToken>,
                receiver_id: AccountId,
                method_names: Vec<String>,
            },
            GasKeyFunctionCall {
                balance: NearToken,
                num_nonces: u16,
                allowance: Option<NearToken>,
                receiver_id: AccountId,
                method_names: Vec<String>,
            },
            GasKeyFullAccess {
                balance: NearToken,
                num_nonces: u16,
            },
        }
        const KNOWN: [&str; 4] = [
            "FullAccess",
            "FunctionCall",
            "GasKeyFunctionCall",
            "GasKeyFullAccess",
        ];

        let raw = serde_json::Value::deserialize(deserializer)?;
        let name = match &raw {
            serde_json::Value::String(name) => name.clone(),
            serde_json::Value::Object(map) if map.len() == 1 => {
                map.keys().next().cloned().unwrap_or_default()
            }
            _ => {
                return Err(D::Error::custom(format!(
                    "expected an access key permission name or a one-key object, got {raw}"
                )));
            }
        };
        if !KNOWN.contains(&name.as_str()) {
            crate::trace::warn!(%raw, "unrecognized access key permission from RPC, falling back to Unknown");
            return Ok(Self::Unknown { name, raw });
        }
        Ok(match Known::deserialize(raw).map_err(D::Error::custom)? {
            Known::FullAccess => Self::FullAccess,
            Known::FunctionCall {
                allowance,
                receiver_id,
                method_names,
            } => Self::FunctionCall {
                allowance,
                receiver_id,
                method_names,
            },
            Known::GasKeyFunctionCall {
                balance,
                num_nonces,
                allowance,
                receiver_id,
                method_names,
            } => Self::GasKeyFunctionCall {
                balance,
                num_nonces,
                allowance,
                receiver_id,
                method_names,
            },
            Known::GasKeyFullAccess {
                balance,
                num_nonces,
            } => Self::GasKeyFullAccess {
                balance,
                num_nonces,
            },
        })
    }
}

/// Access key list from view_access_key_list RPC.
///
/// One page of an account's access keys. The node caps how many keys a single
/// response carries (100 by default), so a listing can be truncated:
/// [`last_key`](Self::last_key) is then the continuation cursor. The fetch-all
/// helper (`RpcClient::view_access_key_list`) follows that
/// cursor for you and always returns `last_key: None`; only
/// `RpcClient::view_access_key_list_page` hands it back for manual paging.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[non_exhaustive]
pub struct AccessKeyListView {
    /// List of access keys.
    pub keys: Vec<AccessKeyInfoView>,
    /// Pagination cursor. `Some` means this page was truncated: pass it as
    /// `after_key` to fetch the keys after it. `None` means this was the last
    /// page (or the full list).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_key: Option<PublicKeyHandle>,
    /// Block height of the query.
    pub block_height: u64,
    /// Block hash of the query.
    pub block_hash: CryptoHash,
}

/// Single access key info in list.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[non_exhaustive]
pub struct AccessKeyInfoView {
    /// How the chain identifies the key: the full public key for
    /// ed25519/secp256k1, or the `ml-dsa-65-hash:` digest for ML-DSA-65 (the
    /// full key is not stored on-chain). Use
    /// [`as_full()`](PublicKeyHandle::as_full) to get a usable
    /// [`PublicKey`], or [`refers_to()`](PublicKeyHandle::refers_to) to check
    /// it against one.
    pub public_key: PublicKeyHandle,
    /// Access key details.
    pub access_key: AccessKeyDetails,
}

/// Parallel nonces assigned to a gas key by `view_gas_key_nonces`.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[non_exhaustive]
pub struct GasKeyNoncesView {
    /// Nonces indexed in the same order as the gas key's nonce slots.
    pub nonces: Vec<Nonce>,
    /// Block height of the query.
    pub block_height: u64,
    /// Block hash of the query.
    pub block_hash: CryptoHash,
}

/// A single contract state entry (key/value), as returned by `view_state`.
///
/// `key` and `value` are raw bytes; they are base64-encoded on the wire.
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[non_exhaustive]
pub struct StateItem {
    /// Raw state key bytes.
    #[serde_as(as = "Base64")]
    pub key: Vec<u8>,
    /// Raw state value bytes.
    #[serde_as(as = "Base64")]
    pub value: Vec<u8>,
}

/// Result of a `view_state` query (one page).
///
/// When the trie holds more entries than `limit`, [`ViewStateResult::last_key`]
/// is the continuation cursor: pass it back as `after_key` to fetch the next
/// page. It is `None` on the last page.
///
/// Like every `query` view, it carries the block the page was read at.
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[non_exhaustive]
pub struct ViewStateResult {
    /// The contract state entries in this page.
    pub values: Vec<StateItem>,
    /// Continuation cursor (raw key bytes). Absent on the last page.
    #[serde_as(as = "Option<Base64>")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_key: Option<Vec<u8>>,
    /// Block height of the query.
    pub block_height: u64,
    /// Block hash of the query.
    pub block_hash: CryptoHash,
}

/// A contract's full state as collected by `view_state_all`.
///
/// `values` holds every matching [`StateItem`] across all pages. Like every
/// `query` view it carries the block the state was read at: `block_height` and
/// `block_hash` come from the first page, and every subsequent page was
/// requested against that same `block_hash`, so the whole result is a
/// consistent snapshot of one block.
///
/// It iterates over its entries, so `for item in &result` and
/// `for item in result` work directly; `result.values` is the `Vec` itself.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ViewStateAllResult {
    /// Every contract state entry matching the prefix, in trie order.
    pub values: Vec<StateItem>,
    /// Block height the state was read at (taken from the first page).
    pub block_height: u64,
    /// Block hash the state was read at (taken from the first page); every
    /// page was read against this hash.
    pub block_hash: CryptoHash,
}

impl ViewStateAllResult {
    /// Collect `values` read at `block_height`/`block_hash`, for a client
    /// that pages through `view_state` itself or a test fixture.
    pub fn new(values: Vec<StateItem>, block_height: u64, block_hash: CryptoHash) -> Self {
        Self {
            values,
            block_height,
            block_hash,
        }
    }
}

impl IntoIterator for ViewStateAllResult {
    type Item = StateItem;
    type IntoIter = std::vec::IntoIter<StateItem>;

    fn into_iter(self) -> Self::IntoIter {
        self.values.into_iter()
    }
}

impl<'a> IntoIterator for &'a ViewStateAllResult {
    type Item = &'a StateItem;
    type IntoIter = std::slice::Iter<'a, StateItem>;

    fn into_iter(self) -> Self::IntoIter {
        self.values.iter()
    }
}

/// A contract's WASM code and its hash, as returned by `view_code` and
/// `view_global_contract_code` queries.
///
/// `code` is raw WASM bytes; it is base64-encoded on the wire. `hash` is the
/// SHA-256 hash of the code. Like every `query` view, it carries the block the
/// code was read at.
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[non_exhaustive]
pub struct ContractCodeView {
    /// Raw WASM bytes of the contract.
    #[serde(rename = "code_base64")]
    #[serde_as(as = "Base64")]
    pub code: Vec<u8>,
    /// SHA-256 hash of the code.
    pub hash: CryptoHash,
    /// Block height of the query.
    pub block_height: u64,
    /// Block hash of the query.
    pub block_hash: CryptoHash,
}

/// Block information from block RPC.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[non_exhaustive]
pub struct BlockView {
    /// Block author (validator account ID).
    pub author: AccountId,
    /// Block header.
    pub header: BlockHeaderView,
    /// List of chunks in the block.
    pub chunks: Vec<ChunkHeaderView>,
}

/// Block header with full details.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[non_exhaustive]
pub struct BlockHeaderView {
    /// Block height.
    pub height: u64,
    /// Previous block height (may be None for genesis).
    pub prev_height: Option<u64>,
    /// Block hash.
    pub hash: CryptoHash,
    /// Previous block hash.
    pub prev_hash: CryptoHash,
    /// Previous state root.
    pub prev_state_root: CryptoHash,
    /// Chunk receipts root.
    pub chunk_receipts_root: CryptoHash,
    /// Chunk headers root.
    pub chunk_headers_root: CryptoHash,
    /// Chunk transaction root.
    pub chunk_tx_root: CryptoHash,
    /// Outcome root.
    pub outcome_root: CryptoHash,
    /// Number of chunks included.
    pub chunks_included: u64,
    /// Challenges root.
    pub challenges_root: CryptoHash,
    /// Timestamp in nanoseconds (as u64).
    pub timestamp: u64,
    /// Timestamp in nanoseconds (as string for precision).
    pub timestamp_nanosec: String,
    /// Random value for the block.
    pub random_value: CryptoHash,
    /// Validator proposals.
    #[serde(default)]
    pub validator_proposals: Vec<ValidatorStakeView>,
    /// Chunk mask (which shards have chunks).
    #[serde(default)]
    pub chunk_mask: Vec<bool>,
    /// Gas price for this block.
    pub gas_price: NearToken,
    /// Block ordinal (may be None).
    pub block_ordinal: Option<u64>,
    /// Total supply of NEAR tokens.
    pub total_supply: NearToken,
    /// Challenges result.
    #[serde(default)]
    pub challenges_result: Vec<SlashedValidator>,
    /// Last final block hash.
    pub last_final_block: CryptoHash,
    /// Last DS final block hash.
    pub last_ds_final_block: CryptoHash,
    /// Epoch ID.
    pub epoch_id: CryptoHash,
    /// Next epoch ID.
    pub next_epoch_id: CryptoHash,
    /// Next block producer hash.
    pub next_bp_hash: CryptoHash,
    /// Block merkle root.
    pub block_merkle_root: CryptoHash,
    /// Epoch sync data hash (optional).
    pub epoch_sync_data_hash: Option<CryptoHash>,
    /// Block body hash (optional, added in later protocol versions).
    pub block_body_hash: Option<CryptoHash>,
    /// Block approvals (nullable signatures).
    #[serde(default)]
    pub approvals: Vec<Option<Signature>>,
    /// Block signature.
    pub signature: Signature,
    /// Latest protocol version.
    pub latest_protocol_version: u32,
    /// Rent paid (deprecated; when present, always 0).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rent_paid: Option<NearToken>,
    /// Validator reward (deprecated; when present, always 0).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub validator_reward: Option<NearToken>,
    /// Chunk endorsements (optional).
    pub chunk_endorsements: Option<Vec<Vec<u8>>>,
    /// Shard split info (optional).
    pub shard_split: Option<(u64, AccountId)>,
}

/// Validator stake, as listed in validator proposals in block and chunk
/// headers.
#[derive(Debug, Clone, Deserialize)]
#[non_exhaustive]
pub struct ValidatorStakeView {
    /// Validator account ID.
    pub account_id: AccountId,
    /// Public key.
    pub public_key: PublicKey,
    /// Stake amount.
    pub stake: NearToken,
}

/// Writes nearcore's `"validator_stake_struct_version": "V1"` tag, which
/// deserializing ignores.
impl Serialize for ValidatorStakeView {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        #[serde(tag = "validator_stake_struct_version")]
        enum Wire<'a> {
            V1 {
                account_id: &'a AccountId,
                public_key: &'a PublicKey,
                stake: NearToken,
            },
        }
        Wire::V1 {
            account_id: &self.account_id,
            public_key: &self.public_key,
            stake: self.stake,
        }
        .serialize(serializer)
    }
}

/// Slashed validator from challenge results.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[non_exhaustive]
pub struct SlashedValidator {
    /// Validator account ID.
    pub account_id: AccountId,
    /// Whether this was a double sign.
    pub is_double_sign: bool,
}

/// Chunk header with full details.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[non_exhaustive]
pub struct ChunkHeaderView {
    /// Chunk hash.
    pub chunk_hash: CryptoHash,
    /// Previous block hash.
    pub prev_block_hash: CryptoHash,
    /// Outcome root.
    pub outcome_root: CryptoHash,
    /// Previous state root.
    pub prev_state_root: CryptoHash,
    /// Encoded merkle root.
    pub encoded_merkle_root: CryptoHash,
    /// Encoded length.
    pub encoded_length: u64,
    /// Height when chunk was created.
    pub height_created: u64,
    /// Height when chunk was included.
    pub height_included: u64,
    /// Shard ID.
    pub shard_id: u64,
    /// Gas used in this chunk.
    pub gas_used: u64,
    /// Gas limit for this chunk.
    pub gas_limit: u64,
    /// Validator reward.
    pub validator_reward: NearToken,
    /// Balance burned.
    pub balance_burnt: NearToken,
    /// Outgoing receipts root.
    pub outgoing_receipts_root: CryptoHash,
    /// Transaction root.
    pub tx_root: CryptoHash,
    /// Validator proposals.
    #[serde(default)]
    pub validator_proposals: Vec<ValidatorStakeView>,
    /// Congestion info (optional, added in later protocol versions).
    pub congestion_info: Option<CongestionInfoView>,
    /// Bandwidth requests (optional, added in later protocol versions).
    pub bandwidth_requests: Option<BandwidthRequests>,
    /// Rent paid (deprecated; when present, always 0).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rent_paid: Option<NearToken>,
    /// Proposed trie split for resharding (`None` when absent or `null`;
    /// serializes as `null`, as current nodes send it).
    pub proposed_split: Option<TrieSplit>,
    /// Chunk signature.
    pub signature: Signature,
}

/// Bandwidth requests for a chunk (versioned).
#[derive(Debug, Clone, Deserialize, Serialize)]
#[non_exhaustive]
pub enum BandwidthRequests {
    /// Version 1.
    V1(BandwidthRequestsV1),
}

/// Bandwidth requests data (V1).
#[derive(Debug, Clone, Deserialize, Serialize)]
#[non_exhaustive]
pub struct BandwidthRequestsV1 {
    /// List of bandwidth requests.
    pub requests: Vec<BandwidthRequest>,
}

/// A single bandwidth request to a target shard.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[non_exhaustive]
pub struct BandwidthRequest {
    /// Target shard index.
    pub to_shard: u16,
    /// Bitmap of requested values.
    pub requested_values_bitmap: BandwidthRequestBitmap,
}

/// Bitmap for bandwidth request values.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[non_exhaustive]
pub struct BandwidthRequestBitmap {
    /// Raw bitmap data.
    pub data: [u8; 5],
}

/// Trie split information for resharding.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[non_exhaustive]
pub struct TrieSplit {
    /// Account boundary for the split.
    pub boundary_account: AccountId,
    /// Memory usage of the left child.
    pub left_memory: u64,
    /// Memory usage of the right child.
    pub right_memory: u64,
}

/// Congestion information for a shard.
#[serde_as]
#[derive(Debug, Clone, Deserialize, Serialize)]
#[non_exhaustive]
pub struct CongestionInfoView {
    /// Gas used by delayed receipts.
    #[serde_as(as = "PickFirst<(DisplayFromStr, _)>")]
    #[serde(default)]
    pub delayed_receipts_gas: u128,
    /// Gas used by buffered receipts.
    #[serde_as(as = "PickFirst<(DisplayFromStr, _)>")]
    #[serde(default)]
    pub buffered_receipts_gas: u128,
    /// Bytes used by receipts.
    #[serde(default)]
    pub receipt_bytes: u64,
    /// Allowed shard.
    #[serde(default)]
    pub allowed_shard: u16,
}

/// Gas price response.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[non_exhaustive]
pub struct GasPrice {
    /// Gas price in yoctoNEAR.
    pub gas_price: NearToken,
}

/// Overall transaction execution status.
///
/// Represents the final result of a transaction, matching nearcore's `FinalExecutionStatus`.
/// This is the `status` field in `FinalExecutionOutcome`.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[non_exhaustive]
pub enum FinalExecutionStatus {
    /// The transaction has not yet started execution.
    NotStarted,
    /// The transaction has started but the first receipt hasn't completed.
    Started,
    /// The transaction execution failed.
    Failure(TxExecutionError),
    /// The transaction execution succeeded (base64-encoded return value).
    SuccessValue(String),
}

/// Response returned for non-executed wait levels
/// ([`Submitted`](crate::transaction::Submitted),
/// [`Included`](crate::transaction::Included),
/// [`IncludedFinal`](crate::transaction::IncludedFinal)): enough to poll for
/// the final result later via `Near::tx_status`.
///
/// An executed outcome converts into one too, keeping the outcome
/// (`From<FinalExecutionOutcome>`, `From<CheckedOutcome>`), and every
/// [`TxSender::Output`](crate::TxSender::Output) converts into one, so code
/// generic over any sender can poll what it sent.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct SendTxResponse {
    /// Hash of the submitted transaction.
    pub transaction_hash: CryptoHash,
    /// The account that signed the transaction, which `tx_status` needs
    /// along with the hash.
    ///
    /// From a [`TxSender`](crate::TxSender) that acts through someone
    /// else's transaction, such as a wallet contract whose relayer signs or
    /// a relayed meta-transaction, this is the relayer, not the sender's
    /// [`account_id`](crate::TxSender::account_id).
    pub sender_id: AccountId,
    /// The execution outcome, once the node has one, exposed as-is (not
    /// validated): partial while the transaction runs, complete once it has
    /// finished. Check [`FinalExecutionOutcome::status`] for how far it got.
    ///
    /// - [`Submitted`](crate::transaction::Submitted): a sent transaction gets
    ///   none; `tx_status` returns whatever the node already has.
    /// - [`Included`](crate::transaction::Included): often [`None`], as the
    ///   node answers before it has stored the outcome.
    /// - [`IncludedFinal`](crate::transaction::IncludedFinal): present.
    ///
    /// Its `receipts` are filled in only by `Near::tx_status`
    /// (`EXPERIMENTAL_tx_status`), which lets a frontend poll at an early wait
    /// level to drive a progressive UI; from a send (`send_tx`) only
    /// `receipts_outcome` is.
    pub outcome: Option<FinalExecutionOutcome>,
}

impl SendTxResponse {
    /// A response for `transaction_hash` signed by `sender_id`, with the
    /// outcome the node had so far. For a backend that returns one (a test
    /// mock of a `TxSender` at an early wait level, say).
    pub fn new(
        transaction_hash: CryptoHash,
        sender_id: AccountId,
        outcome: Option<FinalExecutionOutcome>,
    ) -> Self {
        Self {
            transaction_hash,
            sender_id,
            outcome,
        }
    }
}

/// Response from `EXPERIMENTAL_receipt_to_tx`: the transaction that produced a receipt.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[non_exhaustive]
pub struct ReceiptToTxResponse {
    /// Hash of the transaction that produced the receipt.
    pub transaction_hash: CryptoHash,
    /// Account that signed the transaction.
    pub sender_account_id: AccountId,
}

/// A `send_tx` or `EXPERIMENTAL_tx_status` response: the wait level the
/// transaction reached and, once it has executed, its outcome.
///
/// near-kit's low-level `RpcClient::send_tx` and `RpcClient::tx_status`
/// return it. Sending through a client instead resolves to the typed
/// response of its [`WaitLevel`](crate::transaction::WaitLevel)
/// ([`FinalExecutionOutcome`] or [`SendTxResponse`]), built from this.
///
/// `outcome` follows the rules of [`SendTxResponse::outcome`].
///
/// Deserializing fails if the JSON carries an outcome that does not decode
/// (or only some of its fields); `outcome` is `None` only when the JSON has
/// no outcome fields at all.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct RpcTransactionResponse {
    /// Hash of the transaction. Not part of the JSON: `send_tx` fills it in
    /// from the signed transaction and `tx_status` from the outcome or the
    /// requested hash, so it is all zeros when you deserialize the JSON
    /// yourself.
    pub transaction_hash: CryptoHash,
    /// The wait level that was reached.
    pub final_execution_status: TxExecutionStatus,
    /// The execution outcome, present when the transaction has been executed.
    pub outcome: Option<FinalExecutionOutcome>,
}

impl RpcTransactionResponse {
    /// A response for `transaction_hash` that reached
    /// `final_execution_status`, with no outcome yet. For a test fixture; set
    /// [`outcome`](Self::outcome) afterwards once the transaction has
    /// executed:
    ///
    /// ```rust
    /// # fn outcome() -> near_kit_primitives::rpc::FinalExecutionOutcome { unimplemented!() }
    /// # fn run() {
    /// use near_kit_primitives::CryptoHash;
    /// use near_kit_primitives::rpc::{RpcTransactionResponse, TxExecutionStatus};
    ///
    /// let tx_hash = CryptoHash::hash(b"tx");
    /// let mut response = RpcTransactionResponse::new(tx_hash, TxExecutionStatus::Final);
    /// response.outcome = Some(outcome());
    /// # }
    /// ```
    ///
    /// [`FinalExecutionOutcome::new`] builds the outcome.
    pub fn new(transaction_hash: CryptoHash, final_execution_status: TxExecutionStatus) -> Self {
        Self {
            transaction_hash,
            final_execution_status,
            outcome: None,
        }
    }
}

// nearcore flattens an `Option<FinalExecutionOutcomeViewEnum>` into the
// response. A derived `#[serde(flatten)] Option<_>` would turn any decode
// error inside the outcome into `None`, so decode the outcome fields
// individually and require all or none of them.
impl<'de> Deserialize<'de> for RpcTransactionResponse {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Wire {
            final_execution_status: TxExecutionStatus,
            status: Option<FinalExecutionStatus>,
            transaction: Option<TransactionEnvelopeView>,
            transaction_outcome: Option<ExecutionOutcomeWithId>,
            receipts_outcome: Option<Vec<ExecutionOutcomeWithId>>,
            receipts: Option<Vec<Receipt>>,
        }

        let wire = Wire::deserialize(deserializer)?;
        let outcome = match (
            wire.status,
            wire.transaction,
            wire.transaction_outcome,
            wire.receipts_outcome,
        ) {
            (
                Some(status),
                Some(transaction),
                Some(transaction_outcome),
                Some(receipts_outcome),
            ) => Some(FinalExecutionOutcome {
                status,
                transaction,
                transaction_outcome,
                receipts_outcome,
                receipts: wire.receipts.unwrap_or_default(),
            }),
            (None, None, None, None) if wire.receipts.is_none() => None,
            (status, transaction, transaction_outcome, receipts_outcome) => {
                let missing = [
                    ("status", status.is_none()),
                    ("transaction", transaction.is_none()),
                    ("transaction_outcome", transaction_outcome.is_none()),
                    ("receipts_outcome", receipts_outcome.is_none()),
                ]
                .into_iter()
                .find_map(|(field, missing)| missing.then_some(field))
                .unwrap_or("status");
                return Err(serde::de::Error::missing_field(missing));
            }
        };
        Ok(Self {
            transaction_hash: CryptoHash::default(),
            final_execution_status: wire.final_execution_status,
            outcome,
        })
    }
}

/// The node's JSON: `final_execution_status` with the outcome's fields
/// flattened in, when there is one. `transaction_hash` isn't part of it.
impl Serialize for RpcTransactionResponse {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serialize_tx_response(
            self.final_execution_status,
            self.outcome.as_ref(),
            serializer,
        )
    }
}

/// `final_execution_status` and the flattened outcome, as nearcore's
/// `RpcTransactionResponse` writes them.
fn serialize_tx_response<S: serde::Serializer>(
    final_execution_status: TxExecutionStatus,
    outcome: Option<&FinalExecutionOutcome>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    #[derive(Serialize)]
    struct Wire<'a> {
        #[serde(flatten)]
        outcome: Option<&'a FinalExecutionOutcome>,
        final_execution_status: TxExecutionStatus,
    }

    Wire {
        outcome,
        final_execution_status,
    }
    .serialize(serializer)
}

/// What `send_tx` answers for an external call (nearcore 2.15+): the wait
/// level reached and, once the node has one, the outcome of the copy that
/// answers the send.
///
/// near-kit's low-level `RpcClient::send_external_call` returns it. There
/// is no transaction hash: a copy's id is its unique id at the height of the
/// block that includes it, so it is known only from the outcome
/// ([`transaction_id`](Self::transaction_id)). At `TxExecutionStatus::None`
/// the node answers before the call is included, with no outcome.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ExternalCallResponse {
    /// The wait level that was reached.
    pub final_execution_status: TxExecutionStatus,
    /// The outcome of the copy, present from `Included` on. Its transaction
    /// outcome carries the call's own result and logs; a refused copy has
    /// a failure there.
    pub outcome: Option<FinalExecutionOutcome>,
}

impl ExternalCallResponse {
    /// The unique id of the copy that answers the send, once the node has
    /// its outcome.
    pub fn transaction_id(&self) -> Option<CryptoHash> {
        self.outcome.as_ref().map(|o| o.transaction_outcome.id)
    }
}

impl<'de> Deserialize<'de> for ExternalCallResponse {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let response = RpcTransactionResponse::deserialize(deserializer)?;
        Ok(Self {
            final_execution_status: response.final_execution_status,
            outcome: response.outcome,
        })
    }
}

/// The node's JSON, like [`RpcTransactionResponse`]'s.
impl Serialize for ExternalCallResponse {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serialize_tx_response(
            self.final_execution_status,
            self.outcome.as_ref(),
            serializer,
        )
    }
}

/// Final execution outcome from a NEAR transaction.
///
/// Returned by both `send_tx` and `EXPERIMENTAL_tx_status` once the
/// transaction has executed.
///
/// A failed action still arrives as `Ok(outcome)`, so the type is
/// `#[must_use]`: check [`is_failure`](Self::is_failure) or
/// [`receipt_failures`](Self::receipt_failures), or call
/// [`checked`](Self::checked) (keeps the outcome) or
/// [`result`](Self::result) (keeps the return value) to turn the failure into
/// an `Err`.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[must_use = "a failed action is still Ok(outcome): check is_failure() or receipt_failures(), or call checked() or result()"]
#[non_exhaustive]
pub struct FinalExecutionOutcome {
    /// Overall transaction execution result.
    pub status: FinalExecutionStatus,
    /// The transaction that was executed: a signed transaction or an
    /// external call.
    pub transaction: TransactionEnvelopeView,
    /// Outcome of the transaction itself. An external call's carries the
    /// call's own result and logs, under its unique id.
    pub transaction_outcome: ExecutionOutcomeWithId,
    /// Outcomes of all receipts spawned by the transaction.
    pub receipts_outcome: Vec<ExecutionOutcomeWithId>,
    /// Full receipt details (populated by `tx_status`, empty from `send`).
    /// Left out of the JSON when empty, as from `send_tx`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub receipts: Vec<Receipt>,
}

/// Dropping a [`FinalExecutionOutcome`] is a `unused_must_use` warning:
///
/// ```compile_fail
/// #![deny(unused_must_use)]
/// fn send() -> near_kit_primitives::rpc::FinalExecutionOutcome {
///     unimplemented!()
/// }
/// fn main() {
///     send();
/// }
/// ```
///
/// Binding it compiles:
///
/// ```no_run
/// #![deny(unused_must_use)]
/// fn send() -> near_kit_primitives::rpc::FinalExecutionOutcome {
///     unimplemented!()
/// }
/// fn main() {
///     let _outcome = send();
/// }
/// ```
#[cfg(doctest)]
struct FinalExecutionOutcomeMustUse;

impl FinalExecutionOutcome {
    /// An outcome with `status`, for `transaction` and the outcomes of the
    /// transaction and its receipts. For a test fixture or a mock
    /// [`TxSender`](crate::TxSender) that returns one.
    ///
    /// [`receipts`](Self::receipts) starts empty, as from `send_tx`; push
    /// [`Receipt`]s onto it to mimic `tx_status`.
    ///
    /// # Example
    ///
    /// A function call that succeeded and logged a line:
    ///
    /// ```rust
    /// use near_kit_primitives::rpc::{
    ///     ActionReceiptData, ActionView, ExecutionOutcome, ExecutionOutcomeWithId,
    ///     ExecutionStatus, FinalExecutionOutcome, FinalExecutionStatus, Receipt, ReceiptContent,
    ///     TransactionView,
    /// };
    /// use near_kit_primitives::signer::SecretKey;
    /// use near_kit_primitives::{CryptoHash, Gas, NearToken, account};
    ///
    /// let key = SecretKey::ed25519_from_bytes([1; 32]);
    /// let tx_hash = CryptoHash::hash(b"tx");
    /// let receipt_id = CryptoHash::hash(b"receipt");
    /// let block_hash = CryptoHash::hash(b"block");
    ///
    /// let transaction = TransactionView::new(
    ///     account!("alice.near"),
    ///     key.public_key(),
    ///     1,
    ///     account!("guestbook.near"),
    ///     tx_hash,
    ///     key.sign(tx_hash.as_bytes()),
    /// );
    /// // The transaction turns into a receipt...
    /// let transaction_outcome = ExecutionOutcomeWithId::new(
    ///     tx_hash,
    ///     ExecutionOutcome::new(
    ///         account!("alice.near"),
    ///         Gas::from_tgas(1),
    ///         NearToken::from_millinear(1),
    ///         vec![],
    ///         vec![receipt_id],
    ///         ExecutionStatus::SuccessReceiptId(receipt_id),
    ///     ),
    ///     block_hash,
    /// );
    /// // ...which runs the call on guestbook.near.
    /// let receipt_outcome = ExecutionOutcomeWithId::new(
    ///     receipt_id,
    ///     ExecutionOutcome::new(
    ///         account!("guestbook.near"),
    ///         Gas::from_tgas(3),
    ///         NearToken::from_millinear(3),
    ///         vec!["message added".to_string()],
    ///         vec![],
    ///         ExecutionStatus::SuccessValue(vec![]),
    ///     ),
    ///     block_hash,
    /// );
    ///
    /// let mut outcome = FinalExecutionOutcome::new(
    ///     FinalExecutionStatus::SuccessValue(String::new()),
    ///     transaction,
    ///     transaction_outcome,
    ///     vec![receipt_outcome],
    /// );
    /// // The receipt itself, as `tx_status` lists it.
    /// outcome.receipts.push(Receipt::new(
    ///     account!("alice.near"),
    ///     account!("guestbook.near"),
    ///     receipt_id,
    ///     ReceiptContent::Action(ActionReceiptData::new(
    ///         account!("alice.near"),
    ///         key.public_key(),
    ///         NearToken::from_yoctonear(100_000_000),
    ///         vec![ActionView::function_call(
    ///             "add_message".to_string(),
    ///             br#"{"text":"hi"}"#.to_vec(),
    ///             Gas::from_tgas(30),
    ///             NearToken::from_yoctonear(0),
    ///         )],
    ///     )),
    /// ));
    ///
    /// assert!(outcome.is_success());
    /// assert_eq!(outcome.transaction_hash(), &tx_hash);
    /// assert_eq!(outcome.logs().collect::<Vec<_>>(), ["message added"]);
    /// ```
    ///
    /// [`ExecutionOutcome::new`] shows a receipt that failed.
    pub fn new(
        status: FinalExecutionStatus,
        transaction: impl Into<TransactionEnvelopeView>,
        transaction_outcome: ExecutionOutcomeWithId,
        receipts_outcome: Vec<ExecutionOutcomeWithId>,
    ) -> Self {
        Self {
            status,
            transaction: transaction.into(),
            transaction_outcome,
            receipts_outcome,
            receipts: Vec::new(),
        }
    }

    /// Whether the transaction's top-level [`status`](Self::status) is a
    /// success.
    ///
    /// This reads the main chain of receipts only. A receipt that fails off
    /// that chain, such as the user's inner call in a relayed transaction,
    /// leaves it `true`: see [`receipt_failures`](Self::receipt_failures).
    pub fn is_success(&self) -> bool {
        matches!(&self.status, FinalExecutionStatus::SuccessValue(_))
    }

    /// Whether the transaction's top-level [`status`](Self::status) is a
    /// failure: an action on the main chain of receipts failed, or the
    /// transaction was rejected when its chunk was applied.
    ///
    /// Like [`is_success`](Self::is_success), this doesn't see receipts that
    /// fail off the main chain; see [`receipt_failures`](Self::receipt_failures).
    pub fn is_failure(&self) -> bool {
        matches!(&self.status, FinalExecutionStatus::Failure(_))
    }

    /// Get the failure message if present.
    pub fn failure_message(&self) -> Option<String> {
        self.failure_error().map(ToString::to_string)
    }

    /// Get the typed execution error if present.
    pub fn failure_error(&self) -> Option<&TxExecutionError> {
        match &self.status {
            FinalExecutionStatus::Failure(err) => Some(err),
            _ => None,
        }
    }

    /// Every failed receipt's action error, in the order the RPC lists the
    /// receipt outcomes.
    ///
    /// [`is_failure`](Self::is_failure) and [`result`](Self::result) only
    /// see [`status`](Self::status), the result of the transaction's main
    /// chain of receipts. A receipt that fails off that chain doesn't change
    /// it. For a relayed transaction (an `Action::delegate`), `is_failure()`
    /// is `false` and `result()` is `Ok` even when the user's inner actions
    /// failed, while `receipt_failures()` is not empty. The same goes for a
    /// detached promise or a cross-contract call whose callback handled the
    /// failure.
    ///
    /// Gas refunds are left out. When a transaction deletes an account, the
    /// protocol (predecessor `system`) still sends that account the refund
    /// for unused gas, and the refund always fails with
    /// `AccountDoesNotExist`. That failure says nothing about the
    /// transaction, so it isn't listed. With [`receipts`](Self::receipts)
    /// filled in (from `tx_status`), a refund is a receipt whose predecessor
    /// is `system`. Without them (from a send), it is a receipt that burnt
    /// no tokens (refunds run at gas price 0) and failed because its own
    /// executor doesn't exist.
    ///
    /// # Example
    ///
    /// ```rust
    /// # use near_kit_primitives::rpc::FinalExecutionOutcome;
    /// fn check_relayed(outcome: &FinalExecutionOutcome) -> Result<(), String> {
    ///     if let Some(error) = outcome.receipt_failures().next() {
    ///         return Err(format!("an inner action failed: {error}"));
    ///     }
    ///     Ok(())
    /// }
    /// ```
    pub fn receipt_failures(&self) -> impl Iterator<Item = &ActionError> {
        self.receipts_outcome
            .iter()
            .filter(|receipt| !self.is_refund(receipt))
            .filter_map(|receipt| receipt.outcome.status.failure())
    }

    /// Whether `receipt` is a gas refund from the protocol: a receipt from
    /// `system` when the receipt details are known, else one that burnt no
    /// tokens and failed because its executor doesn't exist.
    fn is_refund(&self, receipt: &ExecutionOutcomeWithId) -> bool {
        if let Some(details) = self.receipts.iter().find(|r| r.receipt_id == receipt.id) {
            return details.predecessor_id.as_str() == "system";
        }
        let outcome = &receipt.outcome;
        outcome.tokens_burnt.is_zero()
            && outcome.status.failure().is_some_and(|error| {
                matches!(
                    &error.kind,
                    ActionErrorKind::AccountDoesNotExist { account_id }
                        if *account_id == outcome.executor_id
                )
            })
    }

    /// Get the transaction hash.
    pub fn transaction_hash(&self) -> &CryptoHash {
        &self.transaction_outcome.id
    }

    /// Every log line the transaction emitted: the transaction outcome's
    /// logs, then each receipt outcome's logs in the order the RPC lists them.
    ///
    /// The lines don't say which account logged them. That's fine for a test
    /// that compares them with the exact lines it expects, but not for
    /// reading events: any contract can log an `EVENT_JSON:` line claiming
    /// any `standard`. Read NEP-297 events with [`events`](Self::events)
    /// instead, which keeps the receipts that the contract you name executed
    /// and that succeeded.
    ///
    /// To build the line a near-sdk contract logs for an event, without
    /// near-sdk, and check it in a test, see [Checking NEP-297 events](https://docs.rs/near-kit/latest/near_kit/guide/testing/index.html#checking-nep-297-events)
    /// in the testing guide.
    ///
    /// # Example
    ///
    /// ```rust
    /// use near_kit_primitives::account;
    /// use near_kit_primitives::events::Event;
    /// use near_kit_primitives::rpc::FinalExecutionOutcome;
    ///
    /// # fn receipt(executor_id: &str, log: &str) -> serde_json::Value {
    /// #     serde_json::json!({
    /// #         "id": "3GTGoiN3FEoJenSw5ob4YMmFEV2Fbiichj3FDBnM78xK",
    /// #         "block_hash": "A6DJpKBhmAMmBuQXtY3dWbo8dGVSQ9yH7BQSJBfn8rBo",
    /// #         "outcome": {
    /// #             "executor_id": executor_id,
    /// #             "gas_burnt": 1,
    /// #             "tokens_burnt": "0",
    /// #             "logs": [log],
    /// #             "receipt_ids": [],
    /// #             "status": {"SuccessValue": ""},
    /// #         },
    /// #     })
    /// # }
    /// # let transfer = r#"EVENT_JSON:{"standard":"nep141","version":"1.0.0","event":"ft_transfer","data":[{"old_owner_id":"alice.near","new_owner_id":"bob.near","amount":"10"}]}"#;
    /// # let fake = r#"EVENT_JSON:{"standard":"nep141","version":"1.0.0","event":"ft_mint","data":[{"owner_id":"mallory.near","amount":"1000000"}]}"#;
    /// # let outcome: FinalExecutionOutcome = serde_json::from_value(serde_json::json!({
    /// #     "status": {"SuccessValue": ""},
    /// #     "transaction": {
    /// #         "signer_id": "alice.near",
    /// #         "public_key": "ed25519:6E8sCci9badyRkXb3JoRpBj5p8C6Tw41ELDZoiihKEtp",
    /// #         "nonce": 1,
    /// #         "receiver_id": "wrap.near",
    /// #         "actions": [],
    /// #         "signature": "ed25519:3s1dvMqNDCByoMnDnkhB4GPjTSXCRt4nt3Af5n1RX8W7aJ2FC6MfRf5BNXZ52EBifNJnNVBsGvke6GRYuaEYJXt5",
    /// #         "hash": "9FtHUFBQsZ2MG77K3x3MJ9wjX3UT8zE1TczCrhZEcG8U",
    /// #     },
    /// #     "transaction_outcome": receipt("alice.near", "signed"),
    /// #     "receipts_outcome": [receipt("wrap.near", transfer), receipt("mallory.near", fake)],
    /// # }))?;
    /// // `outcome` has a receipt on wrap.near that logged an `ft_transfer`
    /// // event, and one on mallory.near that logged a fake `nep141` mint.
    /// // In a test, comparing every line with the expected ones is enough.
    /// assert_eq!(outcome.logs().collect::<Vec<_>>(), ["signed", transfer, fake]);
    ///
    /// // To read events, name the contract.
    /// let events: Vec<Event> = outcome.events(&account!("wrap.near")).collect::<Result<_, _>>()?;
    /// assert_eq!(events.len(), 1);
    /// assert_eq!(events[0].standard, "nep141");
    /// assert_eq!(events[0].payload.event, "ft_transfer");
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn logs(&self) -> impl Iterator<Item = &str> {
        std::iter::once(&self.transaction_outcome)
            .chain(&self.receipts_outcome)
            .flat_map(|outcome| outcome.outcome.logs.iter().map(String::as_str))
    }

    /// The NEP-297 events `contract` emitted in receipts that succeeded, in
    /// the order the RPC lists the receipt outcomes.
    ///
    /// This is the safe way to read events: any contract can log an
    /// `EVENT_JSON:` line claiming any `standard`, and a failed receipt's
    /// logs stay although its changes were rolled back. It applies
    /// [`ExecutionOutcome::events`] to the outcomes that `contract` executed
    /// and that succeeded: the [`receipts_outcome`](Self::receipts_outcome)
    /// entries, and the transaction outcome of an external call, whose run
    /// happens there.
    ///
    /// The events are undecoded, since one transaction can carry several
    /// standards: keep the one you expect and [`decode`](Event::decode) it.
    ///
    /// # Example
    ///
    /// ```rust
    /// use near_kit_primitives::events::Event;
    /// use near_kit_primitives::rpc::FinalExecutionOutcome;
    /// use near_kit_primitives::{AccountId, account};
    /// use serde::Deserialize;
    ///
    /// /// The contract's events, as near-sdk's `#[near(event_json(..))]` writes them.
    /// #[derive(Debug, PartialEq, Deserialize)]
    /// #[serde(tag = "event", content = "data", rename_all = "snake_case")]
    /// enum DefuseEvent {
    ///     PublicKeyAdded { account_id: AccountId, public_key: String },
    ///     FeeChanged { old_fee: u32, new_fee: u32 },
    /// }
    ///
    /// # fn receipt(executor_id: &str, status: serde_json::Value, logs: &[&str]) -> serde_json::Value {
    /// #     serde_json::json!({
    /// #         "id": "3GTGoiN3FEoJenSw5ob4YMmFEV2Fbiichj3FDBnM78xK",
    /// #         "block_hash": "A6DJpKBhmAMmBuQXtY3dWbo8dGVSQ9yH7BQSJBfn8rBo",
    /// #         "outcome": {
    /// #             "executor_id": executor_id,
    /// #             "gas_burnt": 1,
    /// #             "tokens_burnt": "0",
    /// #             "logs": logs,
    /// #             "receipt_ids": [],
    /// #             "status": status,
    /// #         },
    /// #     })
    /// # }
    /// # let ok = serde_json::json!({"SuccessValue": ""});
    /// # let failed = serde_json::json!({"Failure": {"ActionError": {
    /// #     "index": 0,
    /// #     "kind": {"FunctionCallError": {"ExecutionError": "Smart contract panicked: no"}},
    /// # }}});
    /// # let key_added = r#"EVENT_JSON:{"standard":"dip4","version":"0.4.3","event":"public_key_added","data":{"account_id":"alice.near","public_key":"ed25519:6E8sCci9badyRkXb3JoRpBj5p8C6Tw41ELDZoiihKEtp"}}"#;
    /// # let mt_burn = r#"EVENT_JSON:{"standard":"nep245","version":"1.0.0","event":"mt_burn","data":[{"owner_id":"alice.near","token_ids":["nep141:wrap.near"],"amounts":["10"]}]}"#;
    /// # let fake = r#"EVENT_JSON:{"standard":"dip4","version":"0.3.0","event":"fee_changed","data":{"old_fee":1,"new_fee":0}}"#;
    /// # let rolled_back = r#"EVENT_JSON:{"standard":"dip4","version":"0.3.0","event":"fee_changed","data":{"old_fee":1,"new_fee":2}}"#;
    /// # let outcome: FinalExecutionOutcome = serde_json::from_value(serde_json::json!({
    /// #     "status": {"SuccessValue": ""},
    /// #     "transaction": {
    /// #         "signer_id": "alice.near",
    /// #         "public_key": "ed25519:6E8sCci9badyRkXb3JoRpBj5p8C6Tw41ELDZoiihKEtp",
    /// #         "nonce": 1,
    /// #         "receiver_id": "intents.near",
    /// #         "actions": [],
    /// #         "signature": "ed25519:3s1dvMqNDCByoMnDnkhB4GPjTSXCRt4nt3Af5n1RX8W7aJ2FC6MfRf5BNXZ52EBifNJnNVBsGvke6GRYuaEYJXt5",
    /// #         "hash": "9FtHUFBQsZ2MG77K3x3MJ9wjX3UT8zE1TczCrhZEcG8U",
    /// #     },
    /// #     "transaction_outcome": receipt("alice.near", ok.clone(), &[]),
    /// #     "receipts_outcome": [
    /// #         receipt("intents.near", ok.clone(), &["adding a key", key_added, mt_burn]),
    /// #         receipt("mallory.near", ok.clone(), &[fake]),
    /// #         receipt("intents.near", failed, &[rolled_back]),
    /// #     ],
    /// # }))?;
    /// // intents.near logged a `dip4` event and a `nep245` one; mallory.near
    /// // logged a fake `dip4` event, and a failed receipt on intents.near
    /// // logged one too.
    /// let defuse = account!("intents.near");
    /// let events = outcome
    ///     .checked()?
    ///     .events(&defuse)
    ///     .filter(|e| e.as_ref().map_or(true, |e| e.standard == "dip4"))
    ///     .map(|e| e?.decode::<DefuseEvent>())
    ///     .collect::<Result<Vec<_>, _>>()?;
    /// assert_eq!(
    ///     events,
    ///     [Event::new(
    ///         "dip4",
    ///         "0.4.3",
    ///         DefuseEvent::PublicKeyAdded {
    ///             account_id: account!("alice.near"),
    ///             public_key: "ed25519:6E8sCci9badyRkXb3JoRpBj5p8C6Tw41ELDZoiihKEtp".into(),
    ///         },
    ///     )]
    /// );
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn events(
        &self,
        contract: &AccountIdRef,
    ) -> impl Iterator<Item = Result<Event, serde_json::Error>> {
        std::iter::once(&self.transaction_outcome)
            .chain(&self.receipts_outcome)
            .map(|outcome| &outcome.outcome)
            .filter(move |outcome| outcome.executor_id == *contract && outcome.status.is_success())
            .flat_map(ExecutionOutcome::events)
    }

    /// Get total gas used across all receipts.
    pub fn total_gas_used(&self) -> Gas {
        let tx_gas = self.transaction_outcome.outcome.gas_burnt.as_gas();
        let receipt_gas: u64 = self
            .receipts_outcome
            .iter()
            .map(|r| r.outcome.gas_burnt.as_gas())
            .sum();
        Gas::from_gas(tx_gas + receipt_gas)
    }

    /// The return value as raw bytes, or the failure as an `Err`.
    ///
    /// A send returns `Ok(outcome)` even when an action failed, so
    /// `.await?.result()?` is the usual way to make a failed action an error
    /// ([`checked`](Self::checked) does the same and keeps the outcome):
    /// [`OutcomeError::ActionFailed`] (or `InvalidTx` for a transaction
    /// rejected when its chunk was applied). It is also `Err` if the status
    /// is not a finished `SuccessValue`, or the value is not valid base64. A
    /// method that returns nothing gives an empty `Vec`.
    ///
    /// Like [`is_failure`](Self::is_failure), it reads the top-level
    /// [`status`](Self::status) only; check
    /// [`receipt_failures`](Self::receipt_failures) for receipts that fail
    /// off the main chain, such as a relayed inner call.
    pub fn result(&self) -> Result<Vec<u8>, OutcomeError> {
        match &self.status {
            FinalExecutionStatus::Failure(TxExecutionError::InvalidTxError(e)) => {
                Err(OutcomeError::InvalidTx(Box::new(e.clone())))
            }
            FinalExecutionStatus::Failure(TxExecutionError::ActionError(e)) => {
                Err(OutcomeError::ActionFailed(Box::new(e.clone())))
            }
            FinalExecutionStatus::SuccessValue(s) => STANDARD
                .decode(s)
                .map_err(|e| OutcomeError::InvalidBase64(e.to_string())),
            other => Err(OutcomeError::NotSuccess(Box::new(other.clone()))),
        }
    }

    /// The outcome as a [`CheckedOutcome`], or the failure as an `Err`.
    ///
    /// The same check as [`result`](Self::result), with the same error, but
    /// it hands back the whole outcome on success instead of the return
    /// value, so `.await?.checked()?` fails on a failed action and still
    /// leaves the [`logs`](Self::logs), receipts and return value to read.
    /// `CheckedOutcome` derefs to the outcome and isn't `#[must_use]`, so a
    /// helper that returns it can be called without using the result.
    ///
    /// Like `result()`, it reads the top-level [`status`](Self::status) only,
    /// and is `Err` in the same cases: a failed action
    /// ([`OutcomeError::ActionFailed`]), a transaction rejected when its chunk
    /// was applied (`InvalidTx`), a status that is not a finished
    /// `SuccessValue`, or a value that is not valid base64. It doesn't check
    /// receipts that fail off the main chain: a relayed transaction whose
    /// inner actions failed is still `Ok`, and so is a `transfer_call` whose
    /// receiver failed and was refunded. Check
    /// [`receipt_failures`](Self::receipt_failures) for those, and the
    /// amount a token `transfer_call` returns.
    ///
    /// [Checking NEP-297 events](https://docs.rs/near-kit/latest/near_kit/guide/testing/index.html#checking-nep-297-events)
    /// in the testing guide compares a checked outcome's events with the
    /// expected ones.
    ///
    /// # Example
    ///
    /// ```rust
    /// use near_kit_primitives::AccountIdRef;
    /// use near_kit_primitives::events::Event;
    /// use near_kit_primitives::rpc::FinalExecutionOutcome;
    ///
    /// /// The events `contract` emitted, or an error if the transaction failed.
    /// fn events(
    ///     outcome: FinalExecutionOutcome,
    ///     contract: &AccountIdRef,
    /// ) -> Result<Vec<Event>, Box<dyn std::error::Error>> {
    ///     let outcome = outcome.checked()?;
    ///     Ok(outcome.events(contract).collect::<Result<_, _>>()?)
    /// }
    /// ```
    pub fn checked(self) -> Result<CheckedOutcome, OutcomeError> {
        self.result()?;
        Ok(CheckedOutcome(self))
    }

    /// Deserialize the return value as JSON.
    ///
    /// Returns `Err` if `result()` fails (on-chain failure, unexpected status,
    /// or invalid base64) or if JSON deserialization fails.
    pub fn json<T: serde::de::DeserializeOwned>(&self) -> Result<T, OutcomeError> {
        let bytes = self.result()?;
        // Empty SuccessValue (void change method) -> treat as null.
        let bytes: &[u8] = if bytes.is_empty() { b"null" } else { &bytes };
        Ok(serde_json::from_slice(bytes)?)
    }
}

/// A [`FinalExecutionOutcome`] that [`checked`](FinalExecutionOutcome::checked)
/// has passed.
///
/// `checked()` is the only way to get one, and it is read-only: it derefs to
/// the outcome, so its methods (`logs()`, `events(..)`, `json()`, ...) and
/// fields read as before, but it has no `DerefMut` or public field. Holding a
/// `CheckedOutcome` means the transaction's top-level
/// [`status`](FinalExecutionOutcome::status) is a finished `SuccessValue`
/// with a valid base64 value, so [`result`](FinalExecutionOutcome::result) is
/// `Ok`.
///
/// It says nothing about receipts that fail off the main chain: a relayed
/// transaction whose inner actions failed is still checked, and so is a
/// `transfer_call` whose receiver failed and was refunded. Check
/// [`receipt_failures`](FinalExecutionOutcome::receipt_failures) for those,
/// and the amount a token `transfer_call` returns.
///
/// Unlike `FinalExecutionOutcome`, it isn't `#[must_use]`: a helper that
/// checks an outcome and returns it can be called for its check alone.
/// [`into_inner`](Self::into_inner) (or `.into()`) hands back the
/// `FinalExecutionOutcome`, to move a field out or pass it on.
///
/// # Example
///
/// ```rust,no_run
/// #![deny(unused_must_use)]
/// use near_kit_primitives::rpc::{CheckedOutcome, FinalExecutionOutcome, OutcomeError};
///
/// /// Fails if the transaction failed, and hands back the outcome.
/// fn check(outcome: FinalExecutionOutcome) -> Result<CheckedOutcome, OutcomeError> {
///     outcome.checked()
/// }
///
/// fn send(outcome: FinalExecutionOutcome) -> Result<(), OutcomeError> {
///     // Dropping the checked outcome doesn't warn.
///     check(outcome)?;
///     Ok(())
/// }
/// # fn main() {}
/// ```
#[derive(Debug, Clone)]
pub struct CheckedOutcome(FinalExecutionOutcome);

impl CheckedOutcome {
    /// The checked [`FinalExecutionOutcome`], which is `#[must_use]` again.
    pub fn into_inner(self) -> FinalExecutionOutcome {
        self.0
    }
}

impl std::ops::Deref for CheckedOutcome {
    type Target = FinalExecutionOutcome;

    fn deref(&self) -> &FinalExecutionOutcome {
        &self.0
    }
}

impl AsRef<FinalExecutionOutcome> for CheckedOutcome {
    fn as_ref(&self) -> &FinalExecutionOutcome {
        &self.0
    }
}

/// The transaction's hash and signer, keeping the outcome, so the result of a
/// send at any wait level converts into a [`SendTxResponse`].
impl From<FinalExecutionOutcome> for SendTxResponse {
    fn from(outcome: FinalExecutionOutcome) -> Self {
        Self::new(
            outcome.transaction.id(),
            outcome.transaction.sender_id().clone(),
            Some(outcome),
        )
    }
}

/// Like `From<FinalExecutionOutcome>`.
impl From<CheckedOutcome> for SendTxResponse {
    fn from(outcome: CheckedOutcome) -> Self {
        outcome.0.into()
    }
}

impl From<CheckedOutcome> for FinalExecutionOutcome {
    fn from(outcome: CheckedOutcome) -> Self {
        outcome.0
    }
}

/// Per-receipt execution status.
///
/// Matches nearcore's `ExecutionStatusView`. Used in [`ExecutionOutcome`].
///
/// A receipt fails with an action error ([`Failure`](Self::Failure)). A
/// transaction outcome can also fail with an [`InvalidTxError`]
/// ([`InvalidTx`](Self::InvalidTx)) when the transaction was included in a
/// chunk but rejected when the chunk was applied; such a transaction resolves
/// to `OutcomeError::InvalidTx` (`near_kit::Error::InvalidTx`).
///
/// The NEAR RPC serializes a failure as `{"Failure": {"ActionError": {…}}}` or
/// `{"Failure": {"InvalidTxError": {…}}}`. A custom [`Deserialize`] impl
/// unwraps the outer `TxExecutionError` envelope.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum ExecutionStatus {
    /// The execution is pending or unknown.
    Unknown,
    /// Execution failed with an action error.
    Failure(ActionError),
    /// The transaction was rejected when its chunk was applied.
    InvalidTx(InvalidTxError),
    /// Execution succeeded with a return value.
    SuccessValue(Vec<u8>),
    /// Execution succeeded, producing a receipt.
    SuccessReceiptId(CryptoHash),
}

impl ExecutionStatus {
    /// Whether the receipt succeeded, with a return value or a new receipt.
    pub fn is_success(&self) -> bool {
        matches!(self, Self::SuccessValue(_) | Self::SuccessReceiptId(_))
    }

    /// Whether the execution failed, with an action error or an
    /// [`InvalidTx`](Self::InvalidTx) rejection.
    pub fn is_failure(&self) -> bool {
        matches!(self, Self::Failure(_) | Self::InvalidTx(_))
    }

    /// The action error, if the receipt failed.
    pub fn failure(&self) -> Option<&ActionError> {
        match self {
            Self::Failure(error) => Some(error),
            _ => None,
        }
    }
}

impl<'de> serde::Deserialize<'de> for ExecutionStatus {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        /// Mirror of the on-wire format that serde can derive.
        #[serde_as]
        #[derive(Deserialize)]
        enum Raw {
            Unknown,
            Failure(TxExecutionError),
            SuccessValue(#[serde_as(as = "Base64")] Vec<u8>),
            SuccessReceiptId(CryptoHash),
        }

        match Raw::deserialize(deserializer)? {
            Raw::Unknown => Ok(Self::Unknown),
            Raw::Failure(TxExecutionError::ActionError(e)) => Ok(Self::Failure(e)),
            Raw::Failure(TxExecutionError::InvalidTxError(e)) => Ok(Self::InvalidTx(e)),
            Raw::SuccessValue(v) => Ok(Self::SuccessValue(v)),
            Raw::SuccessReceiptId(h) => Ok(Self::SuccessReceiptId(h)),
        }
    }
}

/// The node's JSON, with a failure inside its `TxExecutionError` envelope:
/// `{"Failure": {"ActionError": {…}}}` or `{"Failure": {"InvalidTxError": {…}}}`.
impl Serialize for ExecutionStatus {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        /// `TxExecutionError`, borrowing the error.
        #[derive(Serialize)]
        enum Failure<'a> {
            ActionError(&'a ActionError),
            InvalidTxError(&'a InvalidTxError),
        }

        const NAME: &str = "ExecutionStatusView";
        match self {
            Self::Unknown => serializer.serialize_unit_variant(NAME, 0, "Unknown"),
            Self::Failure(e) => {
                serializer.serialize_newtype_variant(NAME, 1, "Failure", &Failure::ActionError(e))
            }
            Self::InvalidTx(e) => serializer.serialize_newtype_variant(
                NAME,
                1,
                "Failure",
                &Failure::InvalidTxError(e),
            ),
            Self::SuccessValue(v) => {
                serializer.serialize_newtype_variant(NAME, 2, "SuccessValue", &STANDARD.encode(v))
            }
            Self::SuccessReceiptId(h) => {
                serializer.serialize_newtype_variant(NAME, 3, "SuccessReceiptId", h)
            }
        }
    }
}

/// Transaction view in outcome.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[non_exhaustive]
pub struct TransactionView {
    /// Signer account.
    pub signer_id: AccountId,
    /// Signer public key.
    pub public_key: PublicKey,
    /// Transaction nonce.
    pub nonce: u64,
    /// Receiver account.
    pub receiver_id: AccountId,
    /// Transaction hash.
    pub hash: CryptoHash,
    /// Actions in the transaction.
    #[serde(default)]
    pub actions: Vec<ActionView>,
    /// Transaction signature.
    pub signature: Signature,
    /// Priority fee (optional, for congestion pricing).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority_fee: Option<u64>,
    /// Nonce index (for gas key multi-nonce support).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nonce_index: Option<u16>,
    /// Nonce validation mode (`None` from nodes older than nearcore 2.12; means monotonic).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nonce_mode: Option<NonceMode>,
}

impl TransactionView {
    /// The view of a transaction `signer_id` signed with `public_key` and
    /// sent to `receiver_id`, for a test fixture.
    ///
    /// [`actions`](Self::actions) starts empty, and the optional fields
    /// ([`priority_fee`](Self::priority_fee),
    /// [`nonce_index`](Self::nonce_index), [`nonce_mode`](Self::nonce_mode))
    /// start as `None`; set them afterwards. See
    /// [`FinalExecutionOutcome::new`] for a complete outcome.
    pub fn new(
        signer_id: AccountId,
        public_key: PublicKey,
        nonce: u64,
        receiver_id: AccountId,
        hash: CryptoHash,
        signature: Signature,
    ) -> Self {
        Self {
            signer_id,
            public_key,
            nonce,
            receiver_id,
            hash,
            actions: Vec::new(),
            signature,
            priority_fee: None,
            nonce_index: None,
            nonce_mode: None,
        }
    }
}

/// The view of an external call ([`ExternalCall`](crate::protocol::ExternalCall)),
/// as `tx`, `send_tx` and `broadcast_tx_commit` show the copy that ran.
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[non_exhaustive]
pub struct ExternalCallView {
    /// The contract that authorized, paid for and received the call.
    pub contract_id: AccountId,
    /// The call's input (base64 on the wire).
    #[serde_as(as = "Base64")]
    pub payload: Vec<u8>,
    /// The unique id of this copy of the call, which is its outcome id.
    pub transaction_id: CryptoHash,
    /// The borsh of the universal account state init this copy carries, if
    /// any (base64 on the wire). A producer may strip it.
    #[serde_as(as = "Option<Base64>")]
    pub state_init: Option<Vec<u8>>,
}

impl ExternalCallView {
    /// The view of a copy of a call to `contract_id` with `payload` and no
    /// state init, whose unique id is `transaction_id`, for a test fixture.
    pub fn new(contract_id: AccountId, payload: Vec<u8>, transaction_id: CryptoHash) -> Self {
        Self {
            contract_id,
            payload,
            transaction_id,
            state_init: None,
        }
    }
}

/// A transaction of either kind, as an outcome shows it: a signed
/// transaction or an external call.
///
/// nearcore 2.15 writes `"kind": "signed"` or `"kind": "external_call"`;
/// JSON without `kind`, from older nodes, reads as a signed transaction.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum TransactionEnvelopeView {
    /// A transaction signed by an access key or gas key.
    Signed(TransactionView),
    /// An external contract call.
    ExternalCall(ExternalCallView),
}

impl TransactionEnvelopeView {
    /// The id of the transaction's outcome, which `tx` takes as
    /// `tx_hash`: a signed transaction's hash, or the unique id of the
    /// external call's copy.
    pub fn id(&self) -> CryptoHash {
        match self {
            Self::Signed(tx) => tx.hash,
            Self::ExternalCall(call) => call.transaction_id,
        }
    }

    /// The account `tx` takes as `sender_account_id`: the signer, or the
    /// contract an external call went to.
    pub fn sender_id(&self) -> &AccountId {
        match self {
            Self::Signed(tx) => &tx.signer_id,
            Self::ExternalCall(call) => &call.contract_id,
        }
    }

    /// The account the transaction went to. An external call is addressed to
    /// its own contract.
    pub fn receiver_id(&self) -> &AccountId {
        match self {
            Self::Signed(tx) => &tx.receiver_id,
            Self::ExternalCall(call) => &call.contract_id,
        }
    }

    /// The signed transaction, unless this is an external call.
    pub fn as_signed(&self) -> Option<&TransactionView> {
        match self {
            Self::Signed(tx) => Some(tx),
            Self::ExternalCall(_) => None,
        }
    }

    /// The external call, unless this is a signed transaction.
    pub fn as_external_call(&self) -> Option<&ExternalCallView> {
        match self {
            Self::Signed(_) => None,
            Self::ExternalCall(call) => Some(call),
        }
    }
}

impl From<TransactionView> for TransactionEnvelopeView {
    fn from(tx: TransactionView) -> Self {
        Self::Signed(tx)
    }
}

impl From<ExternalCallView> for TransactionEnvelopeView {
    fn from(call: ExternalCallView) -> Self {
        Self::ExternalCall(call)
    }
}

// Decoded by hand rather than as an untagged enum, which would replace the
// error inside a malformed transaction with "did not match any variant".
impl<'de> Deserialize<'de> for TransactionEnvelopeView {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error as _;

        let mut value = serde_json::Value::deserialize(deserializer)?;
        let kind = match value.as_object_mut() {
            Some(object) => object.remove("kind"),
            None => return Err(D::Error::custom("expected a transaction object")),
        };
        match kind.as_ref().map(|kind| kind.as_str().ok_or(kind)) {
            None | Some(Ok("signed")) => serde_json::from_value(value)
                .map(Self::Signed)
                .map_err(D::Error::custom),
            Some(Ok("external_call")) => serde_json::from_value(value)
                .map(Self::ExternalCall)
                .map_err(D::Error::custom),
            Some(Ok(other)) => Err(D::Error::unknown_variant(
                other,
                &["signed", "external_call"],
            )),
            Some(Err(kind)) => Err(D::Error::custom(format!(
                "expected `kind` to be a string, got {kind}"
            ))),
        }
    }
}

/// nearcore 2.15's JSON: the transaction's fields with `"kind": "signed"` or
/// `"kind": "external_call"`.
impl Serialize for TransactionEnvelopeView {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        #[serde(tag = "kind", rename_all = "snake_case")]
        enum Wire<'a> {
            Signed(&'a TransactionView),
            ExternalCall(&'a ExternalCallView),
        }

        match self {
            Self::Signed(tx) => Wire::Signed(tx),
            Self::ExternalCall(call) => Wire::ExternalCall(call),
        }
        .serialize(serializer)
    }
}

/// Backward-compatible deserialization helper for `GlobalContractIdentifierView`.
///
/// Handles the view format (`{"hash": "<base58>"}` / `{"account_id": "alice.near"}`),
/// the pre-2.12 identifier format (`{"CodeHash": "<base58>"}` / `{"AccountId":
/// "alice.near"}`, used by `NO_GLOBAL_CONTRACT_CODE` errors before nearcore#15539),
/// and the deprecated format (bare string `"<base58>"` / `"alice.near"`).
#[derive(Deserialize)]
#[serde(untagged)]
enum GlobalContractIdCompat {
    CodeHash {
        #[serde(alias = "CodeHash")]
        hash: CryptoHash,
    },
    AccountId {
        #[serde(alias = "AccountId")]
        account_id: AccountId,
    },
    DeprecatedCodeHash(CryptoHash),
    DeprecatedAccountId(AccountId),
}

/// Global contract identifier in RPC view responses.
///
/// Identifies a global contract either by its code hash (immutable) or by the
/// publishing account ID (updatable). Supports both the current and deprecated
/// JSON serialization formats from nearcore, and serializes to the current
/// one: `{"hash": "<base58>"}` or `{"account_id": "alice.near"}`.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(from = "GlobalContractIdCompat")]
#[non_exhaustive]
pub enum GlobalContractIdentifierView {
    /// Referenced by code hash.
    #[serde(rename(serialize = "hash"))]
    CodeHash(CryptoHash),
    /// Referenced by publisher account ID.
    #[serde(rename(serialize = "account_id"))]
    AccountId(AccountId),
}

impl From<GlobalContractIdCompat> for GlobalContractIdentifierView {
    fn from(compat: GlobalContractIdCompat) -> Self {
        match compat {
            GlobalContractIdCompat::CodeHash { hash }
            | GlobalContractIdCompat::DeprecatedCodeHash(hash) => Self::CodeHash(hash),
            GlobalContractIdCompat::AccountId { account_id }
            | GlobalContractIdCompat::DeprecatedAccountId(account_id) => {
                Self::AccountId(account_id)
            }
        }
    }
}

impl std::fmt::Display for GlobalContractIdentifierView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::CodeHash(hash) => write!(f, "hash({hash})"),
            Self::AccountId(account_id) => write!(f, "{account_id}"),
        }
    }
}

/// View of a delegate action in RPC responses.
///
/// The node renders the inner actions as protocol [`Action`]s, not as
/// [`ActionView`]s: an inner deploy carries the full WASM, not its hash.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[non_exhaustive]
pub struct DelegateActionView {
    /// The account that signed the delegate action.
    pub sender_id: AccountId,
    /// The intended receiver of the inner actions.
    pub receiver_id: AccountId,
    /// The actions to execute, in the node's protocol [`Action`] JSON.
    pub actions: Vec<Action>,
    /// Nonce for replay protection.
    pub nonce: u64,
    /// Maximum block height before this delegate action expires.
    pub max_block_height: u64,
    /// Public key of the signer.
    pub public_key: PublicKey,
}

/// Nonce as it appears in a `DelegateV2` action view.
///
/// Externally tagged to match the node's JSON for nearcore's `TransactionNonce`:
/// `{"Nonce": {"nonce": N}}` for an ordinary key, or
/// `{"GasKeyNonce": {"nonce": N, "nonce_index": I}}` for a gas key.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[non_exhaustive]
pub enum TransactionNonceView {
    /// Ordinary access-key nonce.
    #[non_exhaustive]
    Nonce {
        /// The nonce value.
        nonce: u64,
    },
    /// Gas-key nonce selecting one of the key's parallel nonces.
    #[non_exhaustive]
    GasKeyNonce {
        /// The nonce value for the selected parallel nonce.
        nonce: u64,
        /// Which parallel nonce this advances.
        nonce_index: u16,
    },
}

/// View of a `DelegateActionV2` (gas-key meta-transaction) in RPC responses.
///
/// Mirrors nearcore's `DelegateActionV2`: like [`DelegateActionView`] but its
/// `nonce` is a gas-key-capable [`TransactionNonceView`].
#[derive(Debug, Clone, Deserialize, Serialize)]
#[non_exhaustive]
pub struct DelegateActionV2View {
    /// The account that signed the delegate action.
    pub sender_id: AccountId,
    /// The intended receiver of the inner actions.
    pub receiver_id: AccountId,
    /// The actions to execute, in the node's protocol [`Action`] JSON.
    pub actions: Vec<Action>,
    /// Nonce for replay protection (gas-key capable).
    pub nonce: TransactionNonceView,
    /// Maximum block height before this delegate action expires.
    pub max_block_height: u64,
    /// Public key of the signer.
    pub public_key: PublicKey,
}

/// Versioned delegate-action payload as it appears in a `DelegateV2` view.
///
/// Externally tagged to match the node's JSON for nearcore's
/// `VersionedDelegateActionPayload`: `{"V2": { ...DelegateActionV2View... }}`.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[non_exhaustive]
pub enum VersionedDelegateActionPayloadView {
    /// The V2 (gas-key) delegate action.
    V2(DelegateActionV2View),
}

/// Action view in transaction.
///
/// This is the node's JSON rendering of an [`Action`], as found in
/// `tx_status` responses ([`TransactionView::actions`]) and in action receipts.
/// Non-deploy variants can be turned back into an [`Action`] with
/// [`TryFrom<ActionView>`](Action#impl-TryFrom<ActionView>-for-Action). Deploy
/// variants are rejected because the view omits the contract code.
///
/// The inner actions of a [`Delegate`](Self::Delegate) or
/// [`DelegateV2`](Self::DelegateV2) view are not `ActionView`s: the node sends
/// them as protocol [`Action`]s (see [`DelegateActionView`]).
///
/// Byte fields arrive as base64 and are decoded during deserialization:
/// `FunctionCall`'s `args`, `DeterministicStateInit`'s `data` and
/// `UniversalStateInit`'s `state_init` are raw bytes, as nearcore's own
/// `ActionView` holds them.
///
/// # Deploy views carry the code *hash*, not the WASM
///
/// [`DeployContract`](Self::DeployContract),
/// [`DeployGlobalContract`](Self::DeployGlobalContract) and
/// [`DeployGlobalContractByAccountId`](Self::DeployGlobalContractByAccountId)
/// do **not** contain the contract code. The node replaces the WASM with the
/// base64 of its 32-byte SHA-256 code hash before serving the view (nearcore
/// `views.rs`: `hash(&action.code).as_ref().to_vec()`), and near-kit decodes it
/// into the variant's `code_hash`. [`deploy_code_hash`](Self::deploy_code_hash)
/// reads it from any of the three. Converting the view into an [`Action`]
/// returns [`ActionViewConversionError::DeployCodeUnavailable`].
#[serde_as]
#[derive(Debug, Clone, Deserialize, Serialize)]
#[non_exhaustive]
pub enum ActionView {
    /// Create the receiver account.
    CreateAccount,
    /// Deploy a contract to the account.
    #[non_exhaustive]
    DeployContract {
        /// Hash of the deployed code (the node sends it in place of the WASM).
        #[serde(
            rename = "code",
            deserialize_with = "base64_code_hash",
            serialize_with = "base64_code_hash_out"
        )]
        code_hash: CryptoHash,
    },
    /// Call a contract method.
    #[non_exhaustive]
    FunctionCall {
        /// The method called.
        method_name: String,
        /// The call's arguments, as raw bytes (base64 on the wire).
        #[serde_as(as = "Base64")]
        args: Vec<u8>,
        /// Gas attached to the call.
        #[serde(serialize_with = "gas_as_number")]
        gas: Gas,
        /// NEAR attached to the call.
        deposit: NearToken,
    },
    /// Transfer NEAR to the receiver.
    #[non_exhaustive]
    Transfer {
        /// The amount transferred.
        deposit: NearToken,
    },
    /// Stake NEAR as a validator.
    #[non_exhaustive]
    Stake {
        /// The total amount to stake.
        stake: NearToken,
        /// The validator key.
        public_key: PublicKey,
    },
    /// Add an access key to the account.
    #[non_exhaustive]
    AddKey {
        /// The key added.
        public_key: PublicKey,
        /// Its nonce and permission.
        access_key: AccessKeyDetails,
    },
    /// Delete an access key from the account.
    #[non_exhaustive]
    DeleteKey {
        /// The key deleted.
        public_key: PublicKey,
    },
    /// Delete the account and send its balance to `beneficiary_id`.
    #[non_exhaustive]
    DeleteAccount {
        /// The account that receives the remaining balance.
        beneficiary_id: AccountId,
    },
    /// A signed delegate action (NEP-366 meta-transaction) submitted by a
    /// relayer.
    #[non_exhaustive]
    Delegate {
        /// The delegate action.
        delegate_action: DelegateActionView,
        /// The delegate's signature over it.
        signature: Signature,
    },
    /// A versioned signed delegate action.
    #[non_exhaustive]
    DelegateV2 {
        /// The versioned delegate action payload.
        delegate_action: VersionedDelegateActionPayloadView,
        /// The delegate's signature over it.
        signature: Signature,
    },
    /// Publish a global contract, identified by its code hash.
    #[non_exhaustive]
    DeployGlobalContract {
        /// Hash of the published code (the node sends it in place of the WASM).
        #[serde(
            rename = "code",
            deserialize_with = "base64_code_hash",
            serialize_with = "base64_code_hash_out"
        )]
        code_hash: CryptoHash,
    },
    /// Publish a global contract, identified by the publisher's account ID.
    #[non_exhaustive]
    DeployGlobalContractByAccountId {
        /// Hash of the published code (the node sends it in place of the WASM).
        #[serde(
            rename = "code",
            deserialize_with = "base64_code_hash",
            serialize_with = "base64_code_hash_out"
        )]
        code_hash: CryptoHash,
    },
    /// Use a global contract published under a code hash as the account's
    /// contract.
    #[non_exhaustive]
    UseGlobalContract {
        /// The global contract's code hash.
        code_hash: CryptoHash,
    },
    /// Use the global contract published by an account as the account's
    /// contract.
    #[non_exhaustive]
    UseGlobalContractByAccountId {
        /// The publishing account.
        account_id: AccountId,
    },
    /// Initialize an account whose ID is derived from its contract and
    /// initial state (NEP-616).
    #[non_exhaustive]
    DeterministicStateInit {
        /// The global contract the account uses.
        code: GlobalContractIdentifierView,
        /// Initial storage entries, as raw key and value bytes (base64 on the
        /// wire).
        #[serde(default)]
        #[serde_as(as = "BTreeMap<Base64, Base64>")]
        data: BTreeMap<Vec<u8>, Vec<u8>>,
        /// NEAR attached to the account.
        deposit: NearToken,
    },
    /// Transfer NEAR to a gas key.
    #[non_exhaustive]
    TransferToGasKey {
        /// The gas key funded.
        public_key: PublicKey,
        /// The amount transferred.
        deposit: NearToken,
    },
    /// Withdraw NEAR from a gas key.
    #[non_exhaustive]
    WithdrawFromGasKey {
        /// The gas key withdrawn from.
        public_key: PublicKey,
        /// The amount withdrawn.
        amount: NearToken,
    },
    /// Create a `0u` universal account from its state init.
    #[non_exhaustive]
    UniversalStateInit {
        /// The borsh-encoded `UniversalStateInit` bytes (base64 on the wire).
        #[serde_as(as = "Base64")]
        state_init: Vec<u8>,
        /// NEAR attached to the account.
        deposit: NearToken,
    },
}

/// Fails with [`ActionViewConversionError::UnknownPermission`] for an
/// [`Unknown`](AccessKeyPermissionView::Unknown) permission.
impl TryFrom<AccessKeyPermissionView> for AccessKeyPermission {
    type Error = ActionViewConversionError;

    fn try_from(view: AccessKeyPermissionView) -> Result<Self, Self::Error> {
        Ok(match view {
            AccessKeyPermissionView::FullAccess => Self::FullAccess,
            AccessKeyPermissionView::FunctionCall {
                allowance,
                receiver_id,
                method_names,
            } => Self::FunctionCall(FunctionCallPermission {
                allowance,
                receiver_id,
                method_names,
            }),
            AccessKeyPermissionView::GasKeyFunctionCall {
                balance,
                num_nonces,
                allowance,
                receiver_id,
                method_names,
            } => Self::GasKeyFunctionCall(
                GasKeyInfo {
                    balance,
                    num_nonces,
                },
                FunctionCallPermission {
                    allowance,
                    receiver_id,
                    method_names,
                },
            ),
            AccessKeyPermissionView::GasKeyFullAccess {
                balance,
                num_nonces,
            } => Self::GasKeyFullAccess(GasKeyInfo {
                balance,
                num_nonces,
            }),
            AccessKeyPermissionView::Unknown { name, .. } => {
                return Err(ActionViewConversionError::UnknownPermission { name });
            }
        })
    }
}

/// Fails with [`ActionViewConversionError::UnknownPermission`] for an
/// [`Unknown`](AccessKeyPermissionView::Unknown) permission.
impl TryFrom<AccessKeyDetails> for AccessKey {
    type Error = ActionViewConversionError;

    fn try_from(view: AccessKeyDetails) -> Result<Self, Self::Error> {
        Ok(Self {
            nonce: view.nonce,
            permission: view.permission.try_into()?,
        })
    }
}

/// Drops the block metadata (`block_height` / `block_hash`) and keeps the
/// nonce and permission. Fails with
/// [`ActionViewConversionError::UnknownPermission`] for an
/// [`Unknown`](AccessKeyPermissionView::Unknown) permission.
impl TryFrom<AccessKeyView> for AccessKey {
    type Error = ActionViewConversionError;

    fn try_from(view: AccessKeyView) -> Result<Self, Self::Error> {
        Ok(Self {
            nonce: view.nonce,
            permission: view.permission.try_into()?,
        })
    }
}

impl From<GlobalContractIdentifierView> for GlobalContractId {
    fn from(view: GlobalContractIdentifierView) -> Self {
        match view {
            GlobalContractIdentifierView::CodeHash(hash) => Self::CodeHash(*hash.as_bytes()),
            GlobalContractIdentifierView::AccountId(account_id) => Self::AccountId(account_id),
        }
    }
}

impl From<TransactionNonceView> for TransactionNonce {
    fn from(view: TransactionNonceView) -> Self {
        match view {
            TransactionNonceView::Nonce { nonce } => Self::from_nonce(nonce),
            TransactionNonceView::GasKeyNonce { nonce, nonce_index } => {
                Self::from_nonce_and_index(nonce, nonce_index)
            }
        }
    }
}

impl ActionView {
    /// A [`FunctionCall`](Self::FunctionCall) view of a call to
    /// `method_name` with the raw argument bytes `args`, for a test fixture.
    pub fn function_call(method_name: String, args: Vec<u8>, gas: Gas, deposit: NearToken) -> Self {
        Self::FunctionCall {
            method_name,
            args,
            gas,
            deposit,
        }
    }

    /// A [`Transfer`](Self::Transfer) view of `deposit`, for a test fixture
    /// (a refund receipt carries one).
    pub fn transfer(deposit: NearToken) -> Self {
        Self::Transfer { deposit }
    }

    /// The code hash carried by a `DeployContract` / `DeployGlobalContract` /
    /// `DeployGlobalContractByAccountId` view; `None` for every other variant
    /// (see the
    /// [enum-level note](ActionView#deploy-views-carry-the-code-hash-not-the-wasm)).
    ///
    /// # Example
    ///
    /// ```rust
    /// use near_kit_primitives::CryptoHash;
    /// use near_kit_primitives::rpc::ActionView;
    ///
    /// // `code` is base64(sha256(wasm)); here the WASM is the empty byte string.
    /// let view: ActionView = serde_json::from_value(serde_json::json!({
    ///     "DeployContract": { "code": "47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=" }
    /// }))?;
    ///
    /// assert_eq!(view.deploy_code_hash(), Some(CryptoHash::hash(b"")));
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub fn deploy_code_hash(&self) -> Option<CryptoHash> {
        match self {
            Self::DeployContract { code_hash }
            | Self::DeployGlobalContract { code_hash }
            | Self::DeployGlobalContractByAccountId { code_hash } => Some(*code_hash),
            _ => None,
        }
    }
}

/// Serialize a deploy view's `code` as the node sends it: the base64 of the
/// code hash's 32 bytes.
fn base64_code_hash_out<S: serde::Serializer>(
    code_hash: &CryptoHash,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&STANDARD.encode(code_hash.as_bytes()))
}

/// Deserialize a deploy view's `code`: the base64 of a 32-byte code hash.
fn base64_code_hash<'de, D: serde::Deserializer<'de>>(d: D) -> Result<CryptoHash, D::Error> {
    let bytes = <Base64 as serde_with::DeserializeAs<'de, Vec<u8>>>::deserialize_as(d)?;
    CryptoHash::try_from(bytes.as_slice()).map_err(|_| {
        serde::de::Error::custom(format_args!(
            "expected a 32-byte code hash in a deploy action view's `code`, got {} bytes",
            bytes.len()
        ))
    })
}

/// Wrap the inner actions of a delegate view, rejecting nested delegates.
fn non_delegate_actions(
    actions: Vec<Action>,
) -> Result<Vec<NonDelegateAction>, ActionViewConversionError> {
    actions
        .into_iter()
        .map(|action| {
            NonDelegateAction::from_action(action).ok_or(ActionViewConversionError::NestedDelegate)
        })
        .collect()
}

impl TryFrom<DelegateActionView> for DelegateAction {
    type Error = ActionViewConversionError;

    fn try_from(view: DelegateActionView) -> Result<Self, Self::Error> {
        Ok(Self {
            sender_id: view.sender_id,
            receiver_id: view.receiver_id,
            actions: non_delegate_actions(view.actions)?,
            nonce: view.nonce,
            max_block_height: view.max_block_height,
            public_key: view.public_key,
        })
    }
}

impl TryFrom<DelegateActionV2View> for DelegateActionV2 {
    type Error = ActionViewConversionError;

    fn try_from(view: DelegateActionV2View) -> Result<Self, Self::Error> {
        Ok(Self {
            sender_id: view.sender_id,
            receiver_id: view.receiver_id,
            actions: non_delegate_actions(view.actions)?,
            nonce: view.nonce.into(),
            max_block_height: view.max_block_height,
            public_key: view.public_key,
        })
    }
}

impl TryFrom<VersionedDelegateActionPayloadView> for VersionedDelegateActionPayload {
    type Error = ActionViewConversionError;

    fn try_from(view: VersionedDelegateActionPayloadView) -> Result<Self, Self::Error> {
        match view {
            VersionedDelegateActionPayloadView::V2(d) => Ok(Self::V2(d.try_into()?)),
        }
    }
}

/// Convert a node-reported action view back into a wire [`Action`], e.g. to
/// re-sign or replay a transaction fetched with `tx_status`.
///
/// # Errors
///
/// * A deploy view, which carries only the code hash (see [`ActionView`]) →
///   [`ActionViewConversionError::DeployCodeUnavailable`]. Fetch the code
///   separately, for example with `view_code` on an archival node.
/// * A delegate action nested inside a `Delegate` / `DelegateV2` view →
///   [`ActionViewConversionError::NestedDelegate`].
///
/// # Example
///
/// The `transaction.actions` of a `tx_status` response, converted back to
/// [`Action`]s (one action shown, deserialized from the JSON the node returns):
///
/// ```rust
/// use near_kit_primitives::{Gas, NearToken};
/// use near_kit_primitives::protocol::Action;
/// use near_kit_primitives::rpc::ActionView;
///
/// let view: ActionView = serde_json::from_value(serde_json::json!({
///     "FunctionCall": {
///         "method_name": "set_greeting",
///         "args": "eyJncmVldGluZyI6ImhpIn0=",
///         "gas": 30000000000000u64,
///         "deposit": "0"
///     }
/// }))?;
///
/// let action = Action::try_from(view)?;
/// assert_eq!(
///     action,
///     Action::function_call(
///         "set_greeting",
///         br#"{"greeting":"hi"}"#.to_vec(),
///         Gas::from_tgas(30),
///         NearToken::from_yoctonear(0),
///     )
/// );
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// From a full outcome, such as the one near-kit's
/// `near.tx_status(&tx_hash, sender).wait_until::<Final>().await?` returns:
///
/// ```rust
/// use near_kit_primitives::protocol::{Action, ActionViewConversionError};
/// use near_kit_primitives::rpc::{FinalExecutionOutcome, TransactionEnvelopeView};
///
/// fn actions_of(outcome: FinalExecutionOutcome) -> Result<Vec<Action>, ActionViewConversionError> {
///     match outcome.transaction {
///         TransactionEnvelopeView::Signed(tx) => tx.actions.into_iter().map(Action::try_from).collect(),
///         // An external call carries a payload, not actions.
///         _ => Ok(Vec::new()),
///     }
/// }
/// ```
impl TryFrom<ActionView> for Action {
    type Error = ActionViewConversionError;

    fn try_from(view: ActionView) -> Result<Self, Self::Error> {
        Ok(match view {
            ActionView::CreateAccount => Self::CreateAccount(CreateAccountAction),
            ActionView::DeployContract { code_hash }
            | ActionView::DeployGlobalContract { code_hash }
            | ActionView::DeployGlobalContractByAccountId { code_hash } => {
                return Err(ActionViewConversionError::DeployCodeUnavailable { code_hash });
            }
            ActionView::FunctionCall {
                method_name,
                args,
                gas,
                deposit,
            } => Self::FunctionCall(FunctionCallAction {
                method_name,
                args,
                gas,
                deposit,
            }),
            ActionView::Transfer { deposit } => Self::Transfer(TransferAction { deposit }),
            ActionView::Stake { stake, public_key } => {
                Self::Stake(StakeAction { stake, public_key })
            }
            ActionView::AddKey {
                public_key,
                access_key,
            } => Self::AddKey(AddKeyAction {
                public_key,
                access_key: access_key.try_into()?,
            }),
            ActionView::DeleteKey { public_key } => Self::DeleteKey(DeleteKeyAction { public_key }),
            ActionView::DeleteAccount { beneficiary_id } => {
                Self::DeleteAccount(DeleteAccountAction { beneficiary_id })
            }
            ActionView::Delegate {
                delegate_action,
                signature,
            } => Self::Delegate(Box::new(SignedDelegateAction {
                delegate_action: delegate_action.try_into()?,
                signature,
            })),
            ActionView::DelegateV2 {
                delegate_action,
                signature,
            } => Self::DelegateV2(Box::new(VersionedSignedDelegateAction {
                delegate_action: delegate_action.try_into()?,
                signature,
            })),
            ActionView::UseGlobalContract { code_hash } => {
                Self::UseGlobalContract(UseGlobalContractAction {
                    contract_identifier: GlobalContractId::CodeHash(*code_hash.as_bytes()),
                })
            }
            ActionView::UseGlobalContractByAccountId { account_id } => {
                Self::UseGlobalContract(UseGlobalContractAction {
                    contract_identifier: GlobalContractId::AccountId(account_id),
                })
            }
            ActionView::DeterministicStateInit {
                code,
                data,
                deposit,
            } => Self::DeterministicStateInit(DeterministicStateInitAction {
                state_init: StateInit::V1(StateInitV1 {
                    code: code.into(),
                    data,
                }),
                deposit,
            }),
            ActionView::TransferToGasKey {
                public_key,
                deposit,
            } => Self::TransferToGasKey(TransferToGasKeyAction {
                public_key,
                deposit,
            }),
            ActionView::WithdrawFromGasKey { public_key, amount } => {
                Self::WithdrawFromGasKey(WithdrawFromGasKeyAction { public_key, amount })
            }
            ActionView::UniversalStateInit {
                state_init,
                deposit,
            } => Self::UniversalStateInit(UniversalStateInitAction {
                state_init,
                deposit,
            }),
        })
    }
}

/// Like [`TryFrom<ActionView> for Action`](Action#impl-TryFrom<ActionView>-for-Action),
/// additionally rejecting `Delegate` / `DelegateV2` views with
/// [`ActionViewConversionError::NestedDelegate`].
impl TryFrom<ActionView> for NonDelegateAction {
    type Error = ActionViewConversionError;

    fn try_from(view: ActionView) -> Result<Self, Self::Error> {
        Self::from_action(Action::try_from(view)?).ok_or(ActionViewConversionError::NestedDelegate)
    }
}

/// Merkle path item for cryptographic proofs.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[non_exhaustive]
pub struct MerklePathItem {
    /// Hash at this node.
    pub hash: CryptoHash,
    /// Direction of the path.
    pub direction: MerkleDirection,
}

/// Direction in merkle path.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub enum MerkleDirection {
    /// The sibling hash is on the left.
    Left,
    /// The sibling hash is on the right.
    Right,
}

/// Execution outcome with ID.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[non_exhaustive]
pub struct ExecutionOutcomeWithId {
    /// Receipt or transaction ID.
    pub id: CryptoHash,
    /// Outcome details.
    pub outcome: ExecutionOutcome,
    /// Proof of execution.
    #[serde(default)]
    pub proof: Vec<MerklePathItem>,
    /// Block hash where this was executed.
    pub block_hash: CryptoHash,
}

impl ExecutionOutcomeWithId {
    /// The `outcome` of the transaction or receipt `id`, executed in
    /// `block_hash`, for a test fixture. [`proof`](Self::proof) starts empty.
    pub fn new(id: CryptoHash, outcome: ExecutionOutcome, block_hash: CryptoHash) -> Self {
        Self {
            id,
            outcome,
            proof: Vec::new(),
            block_hash,
        }
    }
}

/// Execution outcome details.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[non_exhaustive]
pub struct ExecutionOutcome {
    /// Executor account.
    pub executor_id: AccountId,
    /// Gas burned during execution.
    #[serde(serialize_with = "gas_as_number")]
    pub gas_burnt: Gas,
    /// Tokens burned for gas.
    pub tokens_burnt: NearToken,
    /// Logs emitted.
    pub logs: Vec<String>,
    /// Receipt IDs generated.
    pub receipt_ids: Vec<CryptoHash>,
    /// Execution status.
    pub status: ExecutionStatus,
    /// Execution metadata (gas profiling). The node always sends it; `None`
    /// (from [`new`](Self::new)) is left out of the JSON.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<ExecutionMetadata>,
}

impl ExecutionOutcome {
    /// What `executor_id` did with a transaction or receipt: the gas and
    /// tokens it burnt, the lines it logged, the receipts it created and how
    /// it ended. For a test fixture. [`metadata`](Self::metadata) starts as
    /// `None`.
    ///
    /// # Example
    ///
    /// A contract call that panicked, and the transaction status it leads
    /// to (see [`FinalExecutionOutcome::new`] for the whole outcome):
    ///
    /// ```rust
    /// use near_kit_primitives::protocol::{
    ///     ActionError, ActionErrorKind, FunctionCallError, TxExecutionError,
    /// };
    /// use near_kit_primitives::rpc::{ExecutionOutcome, ExecutionStatus, FinalExecutionStatus};
    /// use near_kit_primitives::{Gas, NearToken, account};
    ///
    /// let error = ActionError {
    ///     index: Some(0),
    ///     kind: ActionErrorKind::FunctionCallError(FunctionCallError::ExecutionError(
    ///         "Smart contract panicked: message too long".to_string(),
    ///     )),
    /// };
    /// let receipt_outcome = ExecutionOutcome::new(
    ///     account!("guestbook.near"),
    ///     Gas::from_tgas(3),
    ///     NearToken::from_millinear(3),
    ///     vec![],
    ///     vec![],
    ///     ExecutionStatus::Failure(error.clone()),
    /// );
    /// let status = FinalExecutionStatus::Failure(TxExecutionError::ActionError(error));
    ///
    /// assert!(receipt_outcome.status.is_failure());
    /// assert_eq!(
    ///     receipt_outcome.status.failure().map(ToString::to_string).as_deref(),
    ///     Some("Action #0: execution error: Smart contract panicked: message too long"),
    /// );
    /// assert!(matches!(status, FinalExecutionStatus::Failure(_)));
    /// ```
    pub fn new(
        executor_id: AccountId,
        gas_burnt: Gas,
        tokens_burnt: NearToken,
        logs: Vec<String>,
        receipt_ids: Vec<CryptoHash>,
        status: ExecutionStatus,
    ) -> Self {
        Self {
            executor_id,
            gas_burnt,
            tokens_burnt,
            logs,
            receipt_ids,
            status,
            metadata: None,
        }
    }

    /// The NEP-297 events in this outcome's [`logs`](Self::logs), in order,
    /// parsed with [`Event::from_log`]: other lines are skipped, and a
    /// malformed event is an `Err`.
    ///
    /// It doesn't check [`executor_id`](Self::executor_id) or
    /// [`status`](Self::status); [`FinalExecutionOutcome::events`] does.
    pub fn events(&self) -> impl Iterator<Item = Result<Event, serde_json::Error>> {
        self.logs.iter().filter_map(|log| Event::from_log(log))
    }
}

/// Execution metadata with gas profiling.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[non_exhaustive]
pub struct ExecutionMetadata {
    /// Metadata version (V1=1, V2=2, V3=3, V4=4).
    pub version: u32,
    /// Gas profile entries.
    pub gas_profile: Option<Vec<GasProfileEntry>>,
    /// The contract attached to the receiver account immediately before each
    /// action in the receipt ran — one entry per action, in order
    /// (`ExecutionMetadata` V4+, protocol 2.13).
    ///
    /// The inner `Option` is `None` (JSON `null`) when the account had no
    /// contract at that point (no code, or it did not yet exist). The outer
    /// `Option` is `None` when the field is absent (older V1–V3 metadata) or
    /// explicitly `null`, and is then left out of the JSON, as nearcore does.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub contracts: Option<Vec<Option<AccountContractView>>>,
}

/// The contract attached to an account, as reported per-action in
/// [`ExecutionMetadata::contracts`] (V4+).
///
/// A receipt action with no contract is represented as `None` in the
/// surrounding `Option`, so this enum only covers the cases where a contract
/// was present.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum AccountContractView {
    /// A regular contract deployed to the account, identified by its code hash.
    Local(CryptoHash),
    /// A global contract referenced by its code hash.
    GlobalHash(CryptoHash),
    /// A global contract referenced by the account that deployed it.
    GlobalAccountId(AccountId),
}

/// Gas profile entry for detailed gas accounting.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[non_exhaustive]
pub struct GasProfileEntry {
    /// Cost category (ACTION_COST or WASM_HOST_COST).
    pub cost_category: String,
    /// Cost name.
    pub cost: String,
    /// Gas used for this cost (a decimal string on the wire, unlike other
    /// gas amounts).
    pub gas_used: Gas,
}

/// A view function result and metadata from the same successful RPC response.
///
/// The default payload is raw bytes, as [`View::fetch_raw`](crate::View::fetch_raw)
/// returns it. Typed views using `with_metadata().await` return this same
/// structure with a decoded payload.
///
/// With raw bytes it serializes as the node's `call_function` JSON (`result`
/// as an array of byte values); a decoded payload serializes as itself.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[non_exhaustive]
pub struct ViewFunctionResult<T = Vec<u8>> {
    /// Raw return bytes or the decoded contract return value.
    pub result: T,
    /// Logs emitted during view call.
    pub logs: Vec<String>,
    /// Block height of the query.
    pub block_height: u64,
    /// Block hash of the query.
    pub block_hash: CryptoHash,
}

impl<T> ViewFunctionResult<T> {
    /// A result read at `block_height` / `block_hash`, with no logs.
    ///
    /// [`Viewer`](crate::Viewer) implementations build their results with
    /// this (and [`with_logs`](Self::with_logs)) rather than a struct
    /// literal, so fields can be added later without breaking them.
    pub fn new(result: T, block_height: u64, block_hash: CryptoHash) -> Self {
        Self {
            result,
            logs: Vec::new(),
            block_height,
            block_hash,
        }
    }

    /// Attach the logs the view emitted.
    pub fn with_logs(mut self, logs: Vec<String>) -> Self {
        self.logs = logs;
        self
    }
}

impl ViewFunctionResult {
    /// The result as UTF-8 text.
    pub fn text(&self) -> Result<String, std::string::FromUtf8Error> {
        String::from_utf8(self.result.clone())
    }

    /// Deserialize the result as JSON.
    ///
    /// # Example
    ///
    /// ```rust
    /// use near_kit_primitives::CryptoHash;
    /// use near_kit_primitives::rpc::ViewFunctionResult;
    ///
    /// #[derive(serde::Deserialize)]
    /// struct Stats {
    ///     count: u64,
    /// }
    ///
    /// // A view's raw result, as a `Viewer` returns it.
    /// let result = ViewFunctionResult::new(br#"{"count":3}"#.to_vec(), 1, CryptoHash::ZERO);
    /// let stats: Stats = result.json()?;
    /// assert_eq!(stats.count, 3);
    ///
    /// // A method that returns nothing decodes as `()`.
    /// let empty = ViewFunctionResult::new(Vec::new(), 1, CryptoHash::ZERO);
    /// let () = empty.json()?;
    /// # Ok::<(), serde_json::Error>(())
    /// ```
    pub fn json<T: serde::de::DeserializeOwned>(&self) -> Result<T, serde_json::Error> {
        // NEAR returns zero bytes for `()`-returning (void) methods; map empty -> null so
        // `()` and `Option<T>` deserialize instead of failing with "EOF while parsing a value".
        let bytes: &[u8] = if self.result.is_empty() {
            b"null"
        } else {
            &self.result
        };
        serde_json::from_slice(bytes)
    }

    /// Deserialize the result as Borsh.
    ///
    /// Use this for contracts that return Borsh-encoded data instead of JSON.
    ///
    /// # Example
    ///
    /// ```rust
    /// use near_kit_primitives::CryptoHash;
    /// use near_kit_primitives::rpc::ViewFunctionResult;
    ///
    /// let bytes = borsh::to_vec(&(7u32, true))?;
    /// let result = ViewFunctionResult::new(bytes, 1, CryptoHash::ZERO);
    /// let state: (u32, bool) = result.borsh()?;
    /// assert_eq!(state, (7, true));
    /// # Ok::<(), borsh::io::Error>(())
    /// ```
    pub fn borsh<T: borsh::BorshDeserialize>(&self) -> Result<T, borsh::io::Error> {
        borsh::from_slice(&self.result)
    }
}

/// A receipt, as `EXPERIMENTAL_receipt` returns it and
/// `EXPERIMENTAL_tx_status` lists it in [`FinalExecutionOutcome::receipts`].
#[derive(Debug, Clone, Deserialize, Serialize)]
#[non_exhaustive]
pub struct Receipt {
    /// Predecessor account that created this receipt.
    pub predecessor_id: AccountId,
    /// Receiver account for this receipt.
    pub receiver_id: AccountId,
    /// Receipt ID.
    pub receipt_id: CryptoHash,
    /// Receipt content (action or data).
    pub receipt: ReceiptContent,
    /// Priority (optional, for congestion pricing).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<u64>,
}

impl Receipt {
    /// Receipt `receipt_id` from `predecessor_id` to `receiver_id`, for a
    /// test fixture. [`priority`](Self::priority) starts as `None`.
    pub fn new(
        predecessor_id: AccountId,
        receiver_id: AccountId,
        receipt_id: CryptoHash,
        receipt: ReceiptContent,
    ) -> Self {
        Self {
            predecessor_id,
            receiver_id,
            receipt_id,
            receipt,
            priority: None,
        }
    }
}

/// Receipt content - action, data, or global contract distribution.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[non_exhaustive]
pub enum ReceiptContent {
    /// Action receipt.
    Action(ActionReceiptData),
    /// Data receipt.
    Data(DataReceiptData),
    /// Global contract distribution receipt.
    #[non_exhaustive]
    GlobalContractDistribution {
        /// Global contract identifier.
        id: GlobalContractIdentifierView,
        /// Target shard ID.
        target_shard: u64,
        /// Shards that have already received this contract.
        #[serde(default)]
        already_delivered_shards: Vec<u64>,
        /// Code bytes (base64).
        code: String,
        /// Nonce (present in v2 receipts).
        #[serde(skip_serializing_if = "Option::is_none")]
        nonce: Option<u64>,
    },
}

/// Data receiver for output data in action receipts.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[non_exhaustive]
pub struct DataReceiverView {
    /// Data ID.
    pub data_id: CryptoHash,
    /// Receiver account ID.
    pub receiver_id: AccountId,
}

impl DataReceiverView {
    /// A receiver that gets the data `data_id` on `receiver_id`, for a test
    /// fixture.
    pub fn new(data_id: CryptoHash, receiver_id: AccountId) -> Self {
        Self {
            data_id,
            receiver_id,
        }
    }
}

/// Action receipt data.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[non_exhaustive]
pub struct ActionReceiptData {
    /// The signer of the transaction that started the chain of receipts, or
    /// the contract that accepted an external call.
    pub signer_id: AccountId,
    /// The key that signed the transaction that started the chain. `None`
    /// in the chain an external call started, which no key signed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signer_public_key: Option<PublicKey>,
    /// Gas price for this receipt.
    pub gas_price: NearToken,
    /// Output data receivers.
    #[serde(default)]
    pub output_data_receivers: Vec<DataReceiverView>,
    /// Input data IDs.
    #[serde(default)]
    pub input_data_ids: Vec<CryptoHash>,
    /// Actions in this receipt.
    pub actions: Vec<ActionView>,
    /// Whether this is a promise yield.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_promise_yield: Option<bool>,
    /// The account that gets the receipt's gas and deposit refunds, when it
    /// is not the predecessor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refund_to: Option<AccountId>,
    /// What authorized the chain of receipts. Every action receipt created
    /// from protocol version 89 (nearcore 2.15) records it; older ones are
    /// `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorization_context: Option<AuthorizationContext>,
    /// The protocol version the receipt was created at, whose fees price it.
    /// Recorded from protocol version 89 on, with
    /// [`authorization_context`](Self::authorization_context).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creation_protocol_version: Option<u32>,
}

/// What authorized an action receipt's chain of receipts.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[non_exhaustive]
pub enum AuthorizationContext {
    /// A transaction signed with this key started the chain.
    AccessKey(PublicKey),
    /// An external call, which no key signs, started the chain.
    ExternalContractCall,
}

impl ActionReceiptData {
    /// An action receipt that runs `actions` for `signer_id`, signed with
    /// `signer_public_key` and paid at `gas_price`, for a test fixture.
    ///
    /// [`output_data_receivers`](Self::output_data_receivers) and
    /// [`input_data_ids`](Self::input_data_ids) start empty, and
    /// [`is_promise_yield`](Self::is_promise_yield) and the fields of newer
    /// receipts as `None`; set them afterwards. See [`FinalExecutionOutcome::new`] for an example.
    pub fn new(
        signer_id: AccountId,
        signer_public_key: impl Into<Option<PublicKey>>,
        gas_price: NearToken,
        actions: Vec<ActionView>,
    ) -> Self {
        Self {
            signer_id,
            signer_public_key: signer_public_key.into(),
            gas_price,
            output_data_receivers: Vec::new(),
            input_data_ids: Vec::new(),
            actions,
            is_promise_yield: None,
            refund_to: None,
            authorization_context: None,
            creation_protocol_version: None,
        }
    }
}

/// Data receipt data.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[non_exhaustive]
pub struct DataReceiptData {
    /// Data ID.
    pub data_id: CryptoHash,
    /// Data content (optional).
    pub data: Option<String>,
}

impl DataReceiptData {
    /// A data receipt for `data_id`, for a test fixture.
    /// [`data`](Self::data) starts as `None`; set it to the base64 of the
    /// bytes the receipt carries.
    pub fn new(data_id: CryptoHash) -> Self {
        Self {
            data_id,
            data: None,
        }
    }
}

/// Node status response.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[non_exhaustive]
pub struct StatusResponse {
    /// Protocol version.
    pub protocol_version: u32,
    /// Latest protocol version supported.
    pub latest_protocol_version: u32,
    /// Chain ID.
    pub chain_id: String,
    /// Genesis hash.
    pub genesis_hash: CryptoHash,
    /// RPC address.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rpc_addr: Option<String>,
    /// Node public key.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node_public_key: Option<String>,
    /// Node key (deprecated).
    pub node_key: Option<String>,
    /// Validator account ID (if validating).
    pub validator_account_id: Option<AccountId>,
    /// Validator public key (if validating).
    pub validator_public_key: Option<PublicKey>,
    /// List of current validators.
    #[serde(default)]
    pub validators: Vec<ValidatorInfo>,
    /// Sync information.
    pub sync_info: SyncInfo,
    /// Node version.
    pub version: NodeVersion,
    /// Uptime in seconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uptime_sec: Option<u64>,
}

/// Validator information.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[non_exhaustive]
pub struct ValidatorInfo {
    /// Validator account ID.
    pub account_id: AccountId,
}

/// Sync information.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[non_exhaustive]
pub struct SyncInfo {
    /// Latest block hash.
    pub latest_block_hash: CryptoHash,
    /// Latest block height.
    pub latest_block_height: u64,
    /// Latest state root.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_state_root: Option<CryptoHash>,
    /// Latest block timestamp.
    pub latest_block_time: String,
    /// Whether the node is syncing.
    pub syncing: bool,
    /// Earliest block hash (if available).
    pub earliest_block_hash: Option<CryptoHash>,
    /// Earliest block height (if available).
    pub earliest_block_height: Option<u64>,
    /// Earliest block time (if available).
    pub earliest_block_time: Option<String>,
    /// Current epoch ID.
    pub epoch_id: Option<CryptoHash>,
    /// Epoch start height.
    pub epoch_start_height: Option<u64>,
}

/// Node version information.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[non_exhaustive]
pub struct NodeVersion {
    /// Version string.
    pub version: String,
    /// Build string.
    pub build: String,
    /// Git commit hash.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// Rust compiler version.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rustc_version: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_transaction_envelope_reads_the_same_for_both_kinds() {
        let key = crate::types::SecretKey::ed25519_from_bytes([1; 32]);
        let hash = CryptoHash::hash(b"tx");
        let signed: TransactionEnvelopeView = TransactionView::new(
            "alice.near".parse().unwrap(),
            key.public_key(),
            1,
            "bob.near".parse().unwrap(),
            hash,
            key.sign(hash.as_bytes()),
        )
        .into();
        assert_eq!(signed.id(), hash);
        assert_eq!(signed.sender_id(), "alice.near");
        assert_eq!(signed.receiver_id(), "bob.near");
        assert_eq!(signed.as_signed().map(|tx| tx.nonce), Some(1));
        assert!(signed.as_external_call().is_none());

        let id = CryptoHash::hash(b"copy");
        let call: TransactionEnvelopeView =
            ExternalCallView::new("wallet.near".parse().unwrap(), vec![1, 2], id).into();
        assert_eq!(call.id(), id);
        assert_eq!(call.sender_id(), "wallet.near");
        assert_eq!(call.receiver_id(), "wallet.near");
        assert!(call.as_signed().is_none());
        let view = call.as_external_call().unwrap();
        assert_eq!(view.payload, [1, 2]);
        assert_eq!(view.state_init, None);
    }

    #[test]
    fn an_action_receipt_built_without_a_key_has_none() {
        let receipt = ActionReceiptData::new(
            "wallet.near".parse().unwrap(),
            None,
            NearToken::from_yoctonear(1),
            vec![],
        );
        assert_eq!(receipt.signer_public_key, None);
        assert_eq!(receipt.authorization_context, None);
        assert_eq!(receipt.creation_protocol_version, None);
        assert_eq!(receipt.refund_to, None);
        let key = crate::types::SecretKey::ed25519_from_bytes([1; 32]).public_key();
        let signed = ActionReceiptData::new(
            "alice.near".parse().unwrap(),
            key.clone(),
            NearToken::from_yoctonear(1),
            vec![],
        );
        assert_eq!(signed.signer_public_key, Some(key));
    }
    use crate::protocol::ActionErrorKind;
    use crate::signer::KeyType;

    const PK: &str = "ed25519:6E8sCci9badyRkXb3JoRpBj5p8C6Tw41ELDZoiihKEtp";
    const SIG: &str = "ed25519:3s1dvMqNDCByoMnDnkhB4GPjTSXCRt4nt3Af5n1RX8W7aJ2FC6MfRf5BNXZ52EBifNJnNVBsGvke6GRYuaEYJXt5";
    const TX_HASH: &str = "9FtHUFBQsZ2MG77K3x3MJ9wjX3UT8zE1TczCrhZEcG8U";
    const RECEIPT_ID: &str = "3GTGoiN3FEoJenSw5ob4YMmFEV2Fbiichj3FDBnM78xK";

    #[test]
    fn test_access_key_list_parses_ml_dsa65_hash_handle() {
        // A 2.13 node returns ML-DSA-65 access keys as a 32-byte `ml-dsa-65-hash:`
        // handle (the full pubkey is not stored on-trie). View parsing must
        // accept it without panicking — in the key list and as the `last_key`
        // pagination cursor, which is the same handle type.
        let handle = format!("ml-dsa-65-hash:{}", bs58::encode([3u8; 32]).into_string());
        let json = serde_json::json!({
            "keys": [
                {
                    "public_key": handle,
                    "access_key": { "nonce": 1u64, "permission": "FullAccess" }
                },
                {
                    "public_key": PK,
                    "access_key": { "nonce": 2u64, "permission": "FullAccess" }
                }
            ],
            "last_key": handle,
            "block_height": 42u64,
            "block_hash": "11111111111111111111111111111111"
        });

        let list: AccessKeyListView = serde_json::from_value(json).unwrap();
        assert_eq!(list.keys.len(), 2);
        assert!(list.keys[0].public_key.is_ml_dsa65_hash());
        assert!(list.keys[0].public_key.as_full().is_none());
        assert_eq!(list.keys[0].public_key.key_type(), KeyType::MlDsa65);
        assert_eq!(list.keys[0].public_key.to_string(), handle);
        // The ed25519 entry is a full, usable key.
        let ed = list.keys[1].public_key.as_full().unwrap();
        assert_eq!(ed.key_type(), KeyType::Ed25519);
        assert_eq!(ed.to_string(), PK);
        // The cursor round-trips to the exact wire string, so it can be sent
        // back verbatim as `after_key`.
        let last_key = list.last_key.expect("last_key present");
        assert_eq!(last_key, list.keys[0].public_key);
        assert_eq!(last_key.to_string(), handle);
    }

    #[test]
    fn test_access_key_list_without_last_key_is_final_page() {
        // Pre-pagination nodes (and the last page of a paginated listing) omit
        // `last_key` entirely.
        let json = serde_json::json!({
            "keys": [],
            "block_height": 42u64,
            "block_hash": "11111111111111111111111111111111"
        });
        let list: AccessKeyListView = serde_json::from_value(json).unwrap();
        assert!(list.keys.is_empty());
        assert_eq!(list.last_key, None);
    }

    #[test]
    fn test_view_state_result_deserializes_with_cursor() {
        // `key`/`value`/`last_key` are base64 on the wire.
        let json = serde_json::json!({
            "values": [
                { "key": STANDARD.encode(b"STATE"), "value": STANDARD.encode(b"v1") },
                { "key": STANDARD.encode(b"k2"), "value": STANDARD.encode([0u8, 1, 2]) }
            ],
            "last_key": STANDARD.encode(b"k2"),
            "block_height": 12345,
            "block_hash": "11111111111111111111111111111111"
        });
        let result: ViewStateResult = serde_json::from_value(json).unwrap();
        assert_eq!(result.values.len(), 2);
        assert_eq!(result.values[0].key, b"STATE");
        assert_eq!(result.values[0].value, b"v1");
        assert_eq!(result.values[1].value, vec![0u8, 1, 2]);
        assert_eq!(result.last_key.as_deref(), Some(b"k2".as_slice()));
        assert_eq!(result.block_height, 12345);
        assert_eq!(
            result.block_hash,
            "11111111111111111111111111111111".parse().unwrap()
        );
    }

    #[test]
    fn test_view_state_result_last_page_has_no_cursor() {
        // The final page omits `last_key`.
        let json = serde_json::json!({
            "values": [{ "key": STANDARD.encode(b"k"), "value": STANDARD.encode(b"v") }],
            "block_height": 12345,
            "block_hash": "11111111111111111111111111111111"
        });
        let result: ViewStateResult = serde_json::from_value(json).unwrap();
        assert_eq!(result.values.len(), 1);
        assert!(result.last_key.is_none());
    }

    #[test]
    fn test_execution_metadata_v4_contracts_parsed() {
        // Captured from a 2.13 node: V4 metadata with one contract per action.
        let json = serde_json::json!({
            "version": 4,
            "gas_profile": [],
            "contracts": [
                null,
                { "local": "11111111111111111111111111111111" },
                { "global_hash": "11111111111111111111111111111111" },
                { "global_account_id": "contract.near" }
            ]
        });
        let meta: ExecutionMetadata = serde_json::from_value(json).unwrap();
        assert_eq!(meta.version, 4);
        let contracts = meta.contracts.expect("V4 carries contracts");
        assert_eq!(contracts.len(), 4);
        assert!(contracts[0].is_none());
        assert!(matches!(contracts[1], Some(AccountContractView::Local(_))));
        assert!(matches!(
            contracts[2],
            Some(AccountContractView::GlobalHash(_))
        ));
        match &contracts[3] {
            Some(AccountContractView::GlobalAccountId(id)) => {
                assert_eq!(id.as_str(), "contract.near")
            }
            other => panic!("expected global_account_id, got {other:?}"),
        }
    }

    #[test]
    fn test_execution_metadata_v3_has_no_contracts() {
        // V1-V3 omit `contracts`; parsing must stay backward-compatible.
        let json = serde_json::json!({
            "version": 3,
            "gas_profile": [
                { "cost_category": "WASM_HOST_COST", "cost": "BASE", "gas_used": "100" }
            ]
        });
        let meta: ExecutionMetadata = serde_json::from_value(json).unwrap();
        assert_eq!(meta.version, 3);
        assert!(meta.contracts.is_none());
        assert_eq!(meta.gas_profile.as_ref().unwrap().len(), 1);
    }

    #[test]
    fn test_account_view_initialized_omits_state() {
        // Pre-2.14 nodes and initialized accounts omit both fields.
        let view: AccountView = serde_json::from_value(serde_json::json!({
            "amount": "1000000000000000000000000",
            "locked": "0",
            "code_hash": "11111111111111111111111111111111",
            "storage_usage": 182,
            "block_height": 100,
            "block_hash": "11111111111111111111111111111111"
        }))
        .unwrap();
        assert_eq!(view.state, AccountState::Initialized);
        assert_eq!(view.bootstrap_nonce, None);
    }

    #[test]
    fn test_account_view_uninitialized_universal_account() {
        let view: AccountView = serde_json::from_value(serde_json::json!({
            "amount": "1000000000000000000000000",
            "locked": "0",
            "code_hash": "11111111111111111111111111111111",
            "storage_usage": 100,
            "state": "uninitialized",
            "bootstrap_nonce": 100000000,
            "block_height": 100,
            "block_hash": "11111111111111111111111111111111"
        }))
        .unwrap();
        assert_eq!(view.state, AccountState::Uninitialized);
        assert_eq!(view.bootstrap_nonce, Some(100_000_000));
    }

    fn make_account_view(amount: u128, locked: u128, storage_usage: u64) -> AccountView {
        AccountView {
            amount: NearToken::from_yoctonear(amount),
            locked: NearToken::from_yoctonear(locked),
            code_hash: CryptoHash::default(),
            storage_usage,
            storage_paid_at: 0,
            global_contract_hash: None,
            global_contract_account_id: None,
            state: AccountState::Initialized,
            bootstrap_nonce: None,
            block_height: 0,
            block_hash: CryptoHash::default(),
        }
    }

    #[test]
    fn test_available_balance_no_stake_no_storage() {
        // No storage, no stake -> all balance is available
        let view = make_account_view(1_000_000_000_000_000_000_000_000, 0, 0); // 1 NEAR
        assert_eq!(view.available(), view.amount);
    }

    #[test]
    fn test_available_balance_with_storage_no_stake() {
        // 1000 bytes storage (= 0.00001 NEAR * 1000 = 0.01 NEAR = 10^22 yocto)
        // Amount: 1 NEAR = 10^24 yocto
        // Available should be: 1 NEAR - 0.01 NEAR = 0.99 NEAR
        let amount = 1_000_000_000_000_000_000_000_000u128; // 1 NEAR
        let storage_usage = 1000u64;
        let storage_cost = STORAGE_AMOUNT_PER_BYTE.as_yoctonear() * storage_usage as u128; // 10^22

        let view = make_account_view(amount, 0, storage_usage);
        let expected = NearToken::from_yoctonear(amount - storage_cost);
        assert_eq!(view.available(), expected);
    }

    #[test]
    fn test_available_balance_stake_covers_storage() {
        // Staked amount >= storage cost -> all liquid balance is available
        // 1000 bytes storage = 10^22 yocto cost
        // 1 NEAR staked = 10^24 yocto (more than storage cost)
        let amount = 1_000_000_000_000_000_000_000_000u128; // 1 NEAR liquid
        let locked = 1_000_000_000_000_000_000_000_000u128; // 1 NEAR staked
        let storage_usage = 1000u64;

        let view = make_account_view(amount, locked, storage_usage);
        // All liquid balance should be available since stake covers storage
        assert_eq!(view.available(), view.amount);
    }

    #[test]
    fn test_available_balance_stake_partially_covers_storage() {
        // Staked = 0.005 NEAR = 5 * 10^21 yocto
        // Storage = 1000 bytes = 0.01 NEAR = 10^22 yocto
        // Reserved = 0.01 - 0.005 = 0.005 NEAR = 5 * 10^21 yocto
        // Amount = 1 NEAR
        // Available = 1 NEAR - 0.005 NEAR = 0.995 NEAR
        let amount = 1_000_000_000_000_000_000_000_000u128; // 1 NEAR
        let locked = 5_000_000_000_000_000_000_000u128; // 0.005 NEAR
        let storage_usage = 1000u64;
        let storage_cost = STORAGE_AMOUNT_PER_BYTE.as_yoctonear() * storage_usage as u128; // 10^22
        let reserved = storage_cost - locked; // 5 * 10^21

        let view = make_account_view(amount, locked, storage_usage);
        let expected = NearToken::from_yoctonear(amount - reserved);
        assert_eq!(view.available(), expected);
    }

    #[test]
    fn test_zero_balance_accounts_keep_no_storage_stake() {
        // NEP-448: up to 770 bytes needs no stake; one byte more needs it all.
        let amount = 1_000_000_000_000_000_000_000_000u128; // 1 NEAR
        let small = make_account_view(amount, 0, 770);
        assert_eq!(small.storage_cost(), NearToken::ZERO);
        assert_eq!(small.available(), small.amount);
        let over = make_account_view(amount, 0, 771);
        let cost = STORAGE_AMOUNT_PER_BYTE.as_yoctonear() * 771;
        assert_eq!(over.storage_cost(), NearToken::from_yoctonear(cost));
        assert_eq!(over.available(), NearToken::from_yoctonear(amount - cost));
    }

    #[test]
    fn test_storage_cost_calculation() {
        let storage_usage = 1000u64;
        let view = make_account_view(1_000_000_000_000_000_000_000_000, 0, storage_usage);

        let expected_cost = STORAGE_AMOUNT_PER_BYTE.as_yoctonear() * storage_usage as u128;
        assert_eq!(
            view.storage_cost(),
            NearToken::from_yoctonear(expected_cost)
        );
    }

    #[test]
    fn test_storage_cost_zero_when_stake_covers() {
        // Staked > storage cost -> storage_cost returns 0
        let locked = 1_000_000_000_000_000_000_000_000u128; // 1 NEAR
        let view = make_account_view(1_000_000_000_000_000_000_000_000, locked, 1000);

        assert_eq!(view.storage_cost(), NearToken::ZERO);
    }

    #[test]
    fn test_account_balance_from_view() {
        let amount = 1_000_000_000_000_000_000_000_000u128; // 1 NEAR
        let locked = 500_000_000_000_000_000_000_000u128; // 0.5 NEAR
        let storage_usage = 1000u64;

        let view = make_account_view(amount, locked, storage_usage);
        let balance = AccountBalance::from(view.clone());

        assert_eq!(balance.total, view.amount);
        assert_eq!(balance.available, view.available());
        assert_eq!(balance.locked, view.locked);
        assert_eq!(balance.storage_cost, view.storage_cost());
        assert_eq!(balance.storage_usage, storage_usage);
        // Display shows the spendable amount.
        assert_eq!(balance.to_string(), view.available().to_string());
    }

    #[test]
    fn test_has_contract_follows_the_code_hash() {
        let mut view = make_account_view(1, 0, 0);
        assert!(!view.has_contract());
        view.code_hash = CryptoHash::hash(b"wasm");
        assert!(view.has_contract());
    }

    /// An account on a global contract has a zero `code_hash`, and still has a
    /// contract.
    #[test]
    fn test_has_contract_counts_global_contracts() {
        let mut by_hash = make_account_view(1, 0, 0);
        by_hash.global_contract_hash = Some(CryptoHash::hash(b"wasm"));
        assert!(by_hash.has_contract());

        let mut by_account = make_account_view(1, 0, 0);
        by_account.global_contract_account_id = Some("publisher.near".parse().unwrap());
        assert!(by_account.has_contract());
    }

    #[test]
    fn test_max_nonces_for_gas_key() {
        // Mirrors nearcore's cap on a gas key's nonce slots.
        assert_eq!(AccessKeyPermission::MAX_NONCES_FOR_GAS_KEY, 1024);
    }

    #[test]
    fn test_receipt_to_tx_response() {
        let json = serde_json::json!({
            "transaction_hash": "9FtHUFBQsZ2MG77K3x3MJ9wjX3UT8zE1TczCrhZEcG8U",
            "sender_account_id": "alice.near"
        });
        let response: ReceiptToTxResponse = serde_json::from_value(json).unwrap();
        assert_eq!(
            response.transaction_hash.to_string(),
            "9FtHUFBQsZ2MG77K3x3MJ9wjX3UT8zE1TczCrhZEcG8U"
        );
        assert_eq!(response.sender_account_id.as_str(), "alice.near");
    }

    fn make_view_result(result: Vec<u8>) -> ViewFunctionResult {
        ViewFunctionResult::new(result, 12345, CryptoHash::default())
    }

    #[test]
    fn test_view_function_result_text() {
        let result = make_view_result(b"hello world".to_vec());
        assert_eq!(result.text().unwrap(), "hello world");
    }

    #[test]
    fn test_view_function_result_borsh() {
        let result = make_view_result(borsh::to_vec(&42u64).unwrap());
        assert_eq!(result.borsh::<u64>().unwrap(), 42);
        // Too short for a u64.
        let result = make_view_result(vec![1, 2, 3]);
        assert!(result.borsh::<u64>().is_err());
        // Trailing bytes are rejected too.
        let result = make_view_result(vec![0; 9]);
        assert!(result.borsh::<u64>().is_err());
    }

    #[test]
    fn test_view_function_result_json_empty_option_is_none() {
        // Empty bytes map to JSON null, so `Option<T>` decodes to `None`.
        let result = make_view_result(vec![]);
        let value: Option<u64> = result.json().unwrap();
        assert_eq!(value, None);
    }

    #[test]
    fn test_view_function_result_json_non_empty_option_is_some() {
        // Non-empty payloads are unchanged: `42` decodes to both u64 and Some(42).
        let result = make_view_result(b"42".to_vec());
        let scalar: u64 = result.json().unwrap();
        assert_eq!(scalar, 42);
        let opt: Option<u64> = result.json().unwrap();
        assert_eq!(opt, Some(42));
    }

    #[test]
    fn test_gas_profile_entry_string_gas_used() {
        let json = serde_json::json!({
            "cost_category": "WASM_HOST_COST",
            "cost": "BASE",
            "gas_used": "123456789"
        });
        let entry: GasProfileEntry = serde_json::from_value(json).unwrap();
        assert_eq!(entry.gas_used.as_gas(), 123456789);
    }

    #[test]
    fn test_gas_profile_entry_numeric_gas_used() {
        let json = serde_json::json!({
            "cost_category": "ACTION_COST",
            "cost": "FUNCTION_CALL",
            "gas_used": 999000000
        });
        let entry: GasProfileEntry = serde_json::from_value(json).unwrap();
        assert_eq!(entry.gas_used.as_gas(), 999000000);
    }

    #[test]
    fn congestion_info_gas_decodes_from_a_decimal_string_or_a_number() {
        let info: CongestionInfoView = serde_json::from_str(
            r#"{"delayed_receipts_gas":"340282366920938463463374607431768211455","buffered_receipts_gas":"7","receipt_bytes":3,"allowed_shard":1}"#,
        )
        .unwrap();
        assert_eq!(info.delayed_receipts_gas, u128::MAX);
        assert_eq!(info.buffered_receipts_gas, 7);

        let info: CongestionInfoView = serde_json::from_str("{}").unwrap();
        assert_eq!(info.delayed_receipts_gas, 0);
        assert_eq!(info.buffered_receipts_gas, 0);

        // nearcore sends these as strings, but a bare number decodes too.
        let info: CongestionInfoView =
            serde_json::from_str(r#"{"delayed_receipts_gas":7,"buffered_receipts_gas":"9"}"#)
                .unwrap();
        assert_eq!(info.delayed_receipts_gas, 7);
        assert_eq!(info.buffered_receipts_gas, 9);
        let info: CongestionInfoView =
            serde_json::from_str(r#"{"buffered_receipts_gas":18446744073709551615}"#).unwrap();
        assert_eq!(info.buffered_receipts_gas, u128::from(u64::MAX));

        for bad in [
            r#"{"delayed_receipts_gas":"x"}"#,
            r#"{"delayed_receipts_gas":-1}"#,
            r#"{"delayed_receipts_gas":1.5}"#,
        ] {
            assert!(
                serde_json::from_str::<CongestionInfoView>(bad).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn test_delegate_v2_action_view_plain_nonce() {
        // The V2 view must also accept an ordinary (non-gas-key) nonce.
        let json = serde_json::json!({
            "DelegateV2": {
                "delegate_action": {
                    "V2": {
                        "sender_id": "alice.near",
                        "receiver_id": "contract.near",
                        "actions": [],
                        "nonce": { "Nonce": { "nonce": 7 } },
                        "max_block_height": 1,
                        "public_key": PK
                    }
                },
                "signature": SIG
            }
        });
        let action: ActionView = serde_json::from_value(json).unwrap();
        let ActionView::DelegateV2 {
            delegate_action: VersionedDelegateActionPayloadView::V2(d),
            ..
        } = action
        else {
            panic!("Expected DelegateV2 action");
        };
        assert_eq!(d.nonce, TransactionNonceView::Nonce { nonce: 7 });
    }

    #[test]
    fn test_final_execution_status_decodes() {
        let decode = |json| serde_json::from_value::<FinalExecutionStatus>(json).unwrap();
        assert!(matches!(
            decode(serde_json::json!("NotStarted")),
            FinalExecutionStatus::NotStarted
        ));
        assert!(matches!(
            decode(serde_json::json!("Started")),
            FinalExecutionStatus::Started
        ));
        assert!(matches!(
            decode(serde_json::json!({"SuccessValue": "aGVsbG8="})),
            FinalExecutionStatus::SuccessValue(s) if s == "aGVsbG8="
        ));
        assert!(matches!(
            decode(panicked("Smart contract panicked")),
            FinalExecutionStatus::Failure(_)
        ));
    }

    /// The JSON of an outcome whose top-level status is `status`, with one
    /// receipt outcome per entry of `receipts` (each a receipt status).
    /// `logs[0]` holds the transaction outcome's logs and `logs[i + 1]` those
    /// of receipt `i`; a missing entry logs nothing.
    fn outcome_json(
        status: serde_json::Value,
        receipts: &[serde_json::Value],
        logs: &[&[&str]],
    ) -> serde_json::Value {
        let outcome = |id: &str, status: &serde_json::Value, i: usize| {
            serde_json::json!({
                "id": id,
                "outcome": {
                    "executor_id": "alice.near",
                    "gas_burnt": 1,
                    "tokens_burnt": "0",
                    "logs": logs.get(i).copied().unwrap_or_default(),
                    "receipt_ids": [],
                    "status": status
                },
                "block_hash": "A6DJpKBhmAMmBuQXtY3dWbo8dGVSQ9yH7BQSJBfn8rBo",
                "proof": []
            })
        };
        let tx_status = serde_json::json!({"SuccessReceiptId": RECEIPT_ID});
        serde_json::json!({
            "status": status,
            "transaction": {
                "signer_id": "alice.near",
                "public_key": PK,
                "nonce": 1,
                "receiver_id": "bob.near",
                "actions": [],
                "signature": SIG,
                "hash": TX_HASH
            },
            "transaction_outcome": outcome(TX_HASH, &tx_status, 0),
            "receipts_outcome": receipts
                .iter()
                .enumerate()
                .map(|(i, status)| outcome(RECEIPT_ID, status, i + 1))
                .collect::<Vec<_>>(),
        })
    }

    fn outcome_with_receipts(
        status: serde_json::Value,
        receipts: &[serde_json::Value],
    ) -> FinalExecutionOutcome {
        serde_json::from_value(outcome_json(status, receipts, &[])).unwrap()
    }

    fn panicked(message: &str) -> serde_json::Value {
        serde_json::json!({"Failure": {"ActionError": {
            "index": 0,
            "kind": {"FunctionCallError": {"ExecutionError": message}}
        }}})
    }

    #[test]
    fn test_final_execution_outcome_logs_in_order() {
        let ok = serde_json::json!({"SuccessValue": ""});
        let json = outcome_json(
            ok.clone(),
            &[ok.clone(), ok.clone(), ok],
            &[&["tx"], &["a", "b"], &[], &["c"]],
        );
        let outcome: FinalExecutionOutcome = serde_json::from_value(json).unwrap();
        assert_eq!(outcome.logs().collect::<Vec<_>>(), ["tx", "a", "b", "c"]);
    }

    #[test]
    fn test_events_keep_the_contracts_successful_receipts_in_order() {
        let event = |name: &str| {
            format!(r#"EVENT_JSON:{{"standard":"nep141","version":"1.0.0","event":"{name}"}}"#)
        };
        let (a, b, fake, rolled_back, c) = (
            event("a"),
            event("b"),
            event("fake"),
            event("rolled_back"),
            event("c"),
        );
        let ok = serde_json::json!({"SuccessValue": ""});
        let receipts = [
            (
                "wrap.near",
                ok.clone(),
                vec!["plain line", &*a, "EVENT_JSON:{", &*b],
            ),
            ("mallory.near", ok.clone(), vec![&*fake]),
            ("wrap.near", panicked("no"), vec![&*rolled_back]),
            (
                "wrap.near",
                serde_json::json!({"SuccessReceiptId": RECEIPT_ID}),
                vec![&*c],
            ),
        ];
        let statuses: Vec<_> = receipts.iter().map(|(_, s, _)| s.clone()).collect();
        let mut logs: Vec<&[&str]> = vec![&[]];
        logs.extend(receipts.iter().map(|(_, _, l)| l.as_slice()));
        let mut json = outcome_json(ok, &statuses, &logs);
        for (i, (executor, _, _)) in receipts.iter().enumerate() {
            json["receipts_outcome"][i]["outcome"]["executor_id"] = (*executor).into();
        }
        let outcome: FinalExecutionOutcome = serde_json::from_value(json).unwrap();

        let wrap = AccountId::from(const { AccountIdRef::new_or_panic("wrap.near") });
        let names: Vec<_> = outcome
            .events(&wrap)
            .map(|e| e.map(|e| e.payload.event).map_err(drop))
            .collect();
        assert_eq!(
            names,
            [Ok("a".into()), Err(()), Ok("b".into()), Ok("c".into())]
        );
        // One outcome's events, whoever executed it and however it ended.
        let failed: Vec<_> = outcome.receipts_outcome[2].outcome.events().collect();
        assert_eq!(failed[0].as_ref().unwrap().payload.event, "rolled_back");
    }

    #[test]
    fn test_send_tx_response_pending_none() {
        let json = serde_json::json!({
            "final_execution_status": "NONE"
        });
        let response: RpcTransactionResponse = serde_json::from_value(json).unwrap();
        assert_eq!(response.final_execution_status, TxExecutionStatus::None);
        assert!(response.outcome.is_none());
        // `transaction_hash` isn't in the JSON; the rpc methods fill it in.
        assert!(response.transaction_hash.is_zero());
    }

    /// A relayed transaction whose inner call panicked: the delegate receipt
    /// succeeded, so the top-level status is a success, but the inner
    /// receipt's failure shows in `receipt_failures`.
    #[test]
    fn test_receipt_failures_relayed_inner_failure() {
        let ok = serde_json::json!({"SuccessValue": ""});
        let outcome = outcome_with_receipts(
            ok.clone(),
            &[
                serde_json::json!({"SuccessReceiptId": "A6DJpKBhmAMmBuQXtY3dWbo8dGVSQ9yH7BQSJBfn8rBo"}),
                panicked("inner call panicked"),
                ok,
            ],
        );
        assert!(!outcome.is_failure());
        assert!(outcome.is_success());
        assert!(outcome.result().is_ok());

        let failures: Vec<_> = outcome.receipt_failures().collect();
        assert_eq!(failures.len(), 1);
        assert!(
            matches!(
                &failures[0].kind,
                ActionErrorKind::FunctionCallError(e) if format!("{e:?}").contains("inner call panicked")
            ),
            "{failures:?}"
        );
    }

    /// A cross-contract call whose receipts failed: every failure is listed,
    /// in the order the RPC gives the receipt outcomes.
    #[test]
    fn test_receipt_failures_cross_contract_in_rpc_order() {
        let missing = serde_json::json!({"Failure": {"ActionError": {
            "index": 1,
            "kind": {"AccountDoesNotExist": {"account_id": "nobody.near"}}
        }}});
        let outcome = outcome_with_receipts(
            panicked("first"),
            &[
                serde_json::json!({"SuccessValue": ""}),
                panicked("first"),
                missing,
            ],
        );
        assert!(outcome.is_failure());

        let failures: Vec<_> = outcome.receipt_failures().collect();
        assert_eq!(failures.len(), 2);
        assert!(matches!(
            failures[0].kind,
            ActionErrorKind::FunctionCallError(_)
        ));
        assert_eq!(failures[1].index, Some(1));
        assert!(matches!(
            &failures[1].kind,
            ActionErrorKind::AccountDoesNotExist { account_id } if account_id.as_str() == "nobody.near"
        ));
    }

    /// The gas refund sent to an account the transaction deleted fails with
    /// `AccountDoesNotExist`; `receipt_failures` leaves it out, and keeps a
    /// real failure of the same kind.
    #[test]
    fn test_receipt_failures_skip_refund_to_deleted_account() {
        let ok = serde_json::json!({"SuccessValue": ""});
        let missing = |who: &str| {
            serde_json::json!({"Failure": {"ActionError": {
                "index": 0,
                "kind": {"AccountDoesNotExist": {"account_id": who}}
            }}})
        };
        // Send-shaped: no receipt details. The refund ran at gas price 0 on
        // the deleted account; the user receipt to a missing account burnt
        // tokens.
        let mut json = outcome_json(
            ok.clone(),
            &[ok.clone(), missing("doomed.near"), missing("nobody.near")],
            &[],
        );
        json["receipts_outcome"][1]["outcome"]["executor_id"] = "doomed.near".into();
        json["receipts_outcome"][2]["outcome"]["executor_id"] = "nobody.near".into();
        json["receipts_outcome"][2]["outcome"]["tokens_burnt"] = "22400000000000000000".into();
        let outcome: FinalExecutionOutcome = serde_json::from_value(json.clone()).unwrap();
        let failures: Vec<_> = outcome.receipt_failures().collect();
        assert_eq!(failures.len(), 1, "{failures:?}");
        assert!(matches!(
            &failures[0].kind,
            ActionErrorKind::AccountDoesNotExist { account_id } if account_id.as_str() == "nobody.near"
        ));

        // A zero-token failure for another account is not a refund.
        let mut other = json.clone();
        other["receipts_outcome"][1]["outcome"]["executor_id"] = "alice.near".into();
        let outcome: FinalExecutionOutcome = serde_json::from_value(other).unwrap();
        assert_eq!(outcome.receipt_failures().count(), 2);

        // With receipt details (`tx_status`), the predecessor decides: one
        // from `system` is a refund, one from a user is not, whatever it
        // burnt.
        let ids = [
            "A6DJpKBhmAMmBuQXtY3dWbo8dGVSQ9yH7BQSJBfn8rBo",
            "8MwVqbG4fPEbwh8TvyL6Q5hCz2NAJ1SHmChHiQaBdcHT",
            "GGjpX8EJmbqBCrKvJ8zJGNaUHG5YZb5Dt5k9sqBBA1vr",
        ];
        let receipt = |id: &str, from: &str, to: &str| {
            serde_json::json!({
                "predecessor_id": from,
                "receiver_id": to,
                "receipt_id": id,
                "receipt": {"Action": {
                    "signer_id": "alice.near",
                    "signer_public_key": PK,
                    "gas_price": "0",
                    "output_data_receivers": [],
                    "input_data_ids": [],
                    "actions": []
                }}
            })
        };
        let mut detailed = json;
        for (i, id) in ids.iter().enumerate() {
            detailed["receipts_outcome"][i]["id"] = (*id).into();
        }
        detailed["receipts_outcome"][1]["outcome"]["tokens_burnt"] = "1".into();
        detailed["receipts_outcome"][2]["outcome"]["tokens_burnt"] = "0".into();
        detailed["receipts_outcome"][2]["outcome"]["executor_id"] = "nobody.near".into();
        detailed["receipts"] = serde_json::json!([
            receipt(ids[0], "alice.near", "bob.near"),
            receipt(ids[1], "system", "doomed.near"),
            receipt(ids[2], "alice.near", "nobody.near"),
        ]);
        let outcome: FinalExecutionOutcome = serde_json::from_value(detailed).unwrap();
        let failures: Vec<_> = outcome.receipt_failures().collect();
        assert_eq!(failures.len(), 1, "{failures:?}");
        assert!(matches!(
            &failures[0].kind,
            ActionErrorKind::AccountDoesNotExist { account_id } if account_id.as_str() == "nobody.near"
        ));
    }

    #[test]
    fn test_receipt_failures_none() {
        let ok = serde_json::json!({"SuccessValue": ""});
        let outcome = outcome_with_receipts(ok.clone(), &[ok.clone(), ok]);
        assert!(outcome.is_success());
        assert_eq!(outcome.receipt_failures().count(), 0);

        // An outcome from `send_tx` with no receipt outcomes has none either.
        assert_eq!(make_success_outcome("").receipt_failures().count(), 0);
    }

    fn make_success_outcome(base64_value: &str) -> FinalExecutionOutcome {
        let mut json = outcome_json(serde_json::json!({"SuccessValue": base64_value}), &[], &[]);
        json["final_execution_status"] = "FINAL".into();
        let response: RpcTransactionResponse = serde_json::from_value(json).unwrap();
        assert_eq!(response.final_execution_status, TxExecutionStatus::Final);
        response.outcome.unwrap()
    }

    #[test]
    fn send_tx_response_from_outcome_keeps_hash_signer_and_outcome() {
        let outcome = make_success_outcome("");
        let signed = outcome.transaction.as_signed().unwrap();
        let hash = signed.hash;
        let signer = signed.signer_id.clone();

        let response = SendTxResponse::from(outcome.clone());
        assert_eq!(response.transaction_hash, hash);
        assert_eq!(response.transaction_hash, *outcome.transaction_hash());
        assert_eq!(response.sender_id, signer);
        assert_eq!(
            response
                .outcome
                .as_ref()
                .map(FinalExecutionOutcome::transaction_hash),
            Some(&hash)
        );

        let checked = outcome.checked().unwrap();
        let response = SendTxResponse::from(checked);
        assert_eq!(response.transaction_hash, hash);
        assert_eq!(response.sender_id, signer);
        assert!(response.outcome.is_some());
    }

    #[test]
    fn test_outcome_result() {
        // "hello" in base64
        let outcome = make_success_outcome("aGVsbG8=");
        assert_eq!(outcome.result().unwrap(), b"hello");
    }

    #[test]
    fn test_outcome_result_empty() {
        let outcome = make_success_outcome("");
        assert_eq!(outcome.result().unwrap(), b"");
    }

    #[test]
    fn test_outcome_json() {
        // JSON `42` in base64
        let outcome = make_success_outcome("NDI=");
        let val: u64 = outcome.json().unwrap();
        assert_eq!(val, 42);
    }

    #[test]
    fn test_outcome_json_empty_option_is_none() {
        // Empty SuccessValue maps to JSON null, so `Option<T>` decodes to `None`.
        let outcome = make_success_outcome("");
        let val: Option<u64> = outcome.json().unwrap();
        assert_eq!(val, None);
    }

    #[test]
    fn test_outcome_json_bad_data() {
        // "hello" is not valid JSON
        let outcome = make_success_outcome("aGVsbG8=");
        let result: Result<u64, _> = outcome.json();
        assert!(result.is_err());
    }

    #[test]
    fn test_outcome_result_invalid_base64_returns_err() {
        // If the RPC somehow returns invalid base64 (protocol bug),
        // result() returns an error so callers can distinguish it from empty values.
        let outcome = make_success_outcome("not-valid-base64!!!");
        let err = outcome.result().unwrap_err();
        assert!(
            err.to_string().contains("base64"),
            "Error should mention base64 decode failure, got: {err}"
        );
    }

    #[test]
    fn test_outcome_failure_result_returns_err() {
        let mut json = outcome_json(panicked("test error"), &[], &[]);
        json["final_execution_status"] = "EXECUTED_OPTIMISTIC".into();
        let response: RpcTransactionResponse = serde_json::from_value(json).unwrap();
        let outcome = response.outcome.unwrap();

        assert!(outcome.is_failure());
        assert!(!outcome.is_success());
        let message = outcome.failure_message().unwrap();
        assert!(message.contains("test error"), "{message}");
        assert_eq!(message, outcome.failure_error().unwrap().to_string());
        assert!(outcome.result().is_err());
        assert!(outcome.json::<u64>().is_err());
        // Metadata is still accessible
        assert!(!outcome.transaction_hash().is_zero());
        assert!(outcome.total_gas_used().as_gas() > 0);

        let success = make_success_outcome("");
        assert!(success.is_success() && !success.is_failure());
        assert_eq!(success.failure_message(), None);
    }

    /// `failure_message()` and `result()` describe an action failure in the
    /// same words, nearcore's: `Action #<index>: <kind>`.
    #[test]
    fn test_failure_message_and_result_agree() {
        let outcome = outcome_with_receipts(panicked("boom"), &[]);
        let message = outcome.failure_message().unwrap();
        assert_eq!(message, "Action #0: execution error: boom");
        assert_eq!(outcome.result().unwrap_err().to_string(), message);
    }

    /// On success `checked()` hands back the outcome it was given: logs,
    /// receipt outcomes, receipts and the return value are all still there.
    #[test]
    fn test_checked_success_keeps_outcome() {
        let ok = serde_json::json!({"SuccessValue": "aGVsbG8="});
        let mut json = outcome_json(
            ok.clone(),
            &[ok.clone(), ok],
            &[&["tx"], &["a", "b"], &["c"]],
        );
        json["receipts"] = serde_json::json!([{
            "predecessor_id": "alice.near",
            "receiver_id": "bob.near",
            "receipt_id": RECEIPT_ID,
            "receipt": {"Action": {
                "signer_id": "alice.near",
                "signer_public_key": PK,
                "gas_price": "100000000",
                "output_data_receivers": [],
                "input_data_ids": [],
                "actions": []
            }}
        }]);
        let outcome: FinalExecutionOutcome = serde_json::from_value(json).unwrap();
        let before = format!("{outcome:?}");

        let checked = outcome.checked().unwrap();
        assert_eq!(format!("{:?}", *checked), before);
        assert_eq!(checked.logs().collect::<Vec<_>>(), ["tx", "a", "b", "c"]);
        assert_eq!(checked.receipts_outcome.len(), 2);
        assert_eq!(checked.receipts.len(), 1);
        assert_eq!(checked.result().unwrap(), b"hello");
        assert_eq!(format!("{:?}", checked.as_ref()), before);

        let inner: FinalExecutionOutcome = checked.clone().into();
        assert_eq!(format!("{inner:?}"), before);
        assert_eq!(format!("{:?}", checked.into_inner()), before);
    }

    /// A failed transaction gives the same `OutcomeError` from `checked()`
    /// as from `result()`, for every way `result()` can fail.
    #[test]
    fn test_checked_failure_same_error_as_result() {
        let invalid_tx = serde_json::json!({"Failure": {"InvalidTxError": "Expired"}});
        let cases = [
            (outcome_with_receipts(panicked("boom"), &[]), "ActionFailed"),
            (outcome_with_receipts(invalid_tx, &[]), "InvalidTx"),
            (
                outcome_with_receipts(serde_json::json!("Started"), &[]),
                "NotSuccess",
            ),
            (make_success_outcome("not-valid-base64!!!"), "InvalidBase64"),
        ];
        for (outcome, variant) in cases {
            let expected = outcome.result().unwrap_err();
            let err = outcome.checked().unwrap_err();
            assert_eq!(format!("{err:?}"), format!("{expected:?}"));
            assert_eq!(err.to_string(), expected.to_string());
            assert!(format!("{err:?}").starts_with(variant), "{err:?}");
        }
    }

    /// `checked()` reads the top-level status only, like `result()`: a
    /// relayed transaction or `transfer_call` whose receipt failed off the
    /// main chain is still `Ok`, and the failure is in `receipt_failures`.
    #[test]
    fn test_checked_ignores_receipt_failures_off_main_chain() {
        let ok = serde_json::json!({"SuccessValue": ""});
        let outcome = outcome_with_receipts(
            ok.clone(),
            &[
                serde_json::json!({"SuccessReceiptId": "A6DJpKBhmAMmBuQXtY3dWbo8dGVSQ9yH7BQSJBfn8rBo"}),
                panicked("ft_on_transfer panicked"),
                ok,
            ],
        );
        assert!(outcome.result().is_ok());

        let checked = outcome.checked().unwrap();
        assert_eq!(checked.receipt_failures().count(), 1);
    }

    #[test]
    fn test_execution_status_unknown() {
        let json = serde_json::json!("Unknown");
        let status: ExecutionStatus = serde_json::from_value(json).unwrap();
        assert!(matches!(status, ExecutionStatus::Unknown));
    }

    #[test]
    fn test_execution_status_accessors() {
        let value: ExecutionStatus =
            serde_json::from_value(serde_json::json!({"SuccessValue": "aGVsbG8="})).unwrap();
        assert!(value.is_success() && !value.is_failure());
        assert!(matches!(&value, ExecutionStatus::SuccessValue(v) if v == b"hello"));
        assert!(value.failure().is_none());

        let receipt: ExecutionStatus =
            serde_json::from_value(serde_json::json!({"SuccessReceiptId": TX_HASH})).unwrap();
        assert!(receipt.is_success() && !receipt.is_failure());
        assert!(matches!(receipt, ExecutionStatus::SuccessReceiptId(_)));

        let failure: ExecutionStatus = serde_json::from_value(serde_json::json!({
            "Failure": {"ActionError": {"index": 0, "kind": {
                "FunctionCallError": {"ExecutionError": "Smart contract panicked"}
            }}}
        }))
        .unwrap();
        assert!(failure.is_failure() && !failure.is_success());
        assert_eq!(failure.failure().and_then(|e| e.index), Some(0));

        assert!(!ExecutionStatus::Unknown.is_success());
        assert!(!ExecutionStatus::Unknown.is_failure());
    }

    #[test]
    fn test_execution_status_failure_invalid_tx_error() {
        let json = serde_json::json!({
            "Failure": {
                "InvalidTxError": "InvalidSignature"
            }
        });
        let status = serde_json::from_value::<ExecutionStatus>(json).unwrap();
        assert!(matches!(
            status,
            ExecutionStatus::InvalidTx(InvalidTxError::InvalidSignature)
        ));
        assert!(status.is_failure() && !status.is_success());
        assert!(status.failure().is_none());
    }

    #[test]
    fn test_global_contract_id_view_formats() {
        // The view format, the pre-2.12 identifier format and the bare string.
        let hash = "9SP8Y3sVADWNN5QoEB5CsvPUE5HT4o8YfBaCnhLss87K";
        for json in [
            serde_json::json!({ "hash": hash }),
            serde_json::json!({ "CodeHash": hash }),
            serde_json::json!(hash),
        ] {
            let id: GlobalContractIdentifierView = serde_json::from_value(json).unwrap();
            assert!(
                matches!(id, GlobalContractIdentifierView::CodeHash(h) if h.to_string() == hash)
            );
        }
        for json in [
            serde_json::json!({ "account_id": "alice.near" }),
            serde_json::json!({ "AccountId": "alice.near" }),
            serde_json::json!("alice.near"),
        ] {
            let id: GlobalContractIdentifierView = serde_json::from_value(json).unwrap();
            assert!(
                matches!(id, GlobalContractIdentifierView::AccountId(a) if a.as_str() == "alice.near")
            );
        }
    }

    #[test]
    fn test_action_view_deterministic_state_init_empty_data() {
        let json = serde_json::json!({
            "DeterministicStateInit": {
                "code": {"account_id": "publisher.near"},
                "deposit": "0"
            }
        });
        let action: ActionView = serde_json::from_value(json).unwrap();
        match action {
            ActionView::DeterministicStateInit { code, data, .. } => {
                assert!(matches!(code, GlobalContractIdentifierView::AccountId(_)));
                assert!(data.is_empty());
            }
            _ => panic!("Expected DeterministicStateInit"),
        }
    }

    #[test]
    fn test_receipt_global_contract_distribution() {
        let json = serde_json::json!({
            "GlobalContractDistribution": {
                "id": {"hash": "9SP8Y3sVADWNN5QoEB5CsvPUE5HT4o8YfBaCnhLss87K"},
                "target_shard": 3,
                "already_delivered_shards": [0, 1, 2],
                "code": "AGFzbQ==",
                "nonce": 42
            }
        });
        let content: ReceiptContent = serde_json::from_value(json).unwrap();
        match content {
            ReceiptContent::GlobalContractDistribution {
                id,
                target_shard,
                already_delivered_shards,
                code,
                nonce,
            } => {
                assert!(matches!(id, GlobalContractIdentifierView::CodeHash(_)));
                assert_eq!(target_shard, 3);
                assert_eq!(already_delivered_shards, vec![0, 1, 2]);
                assert_eq!(code, "AGFzbQ==");
                assert_eq!(nonce, Some(42));
            }
            _ => panic!("Expected GlobalContractDistribution"),
        }
    }

    #[test]
    fn test_receipt_global_contract_distribution_without_nonce() {
        let json = serde_json::json!({
            "GlobalContractDistribution": {
                "id": {"account_id": "publisher.near"},
                "target_shard": 0,
                "already_delivered_shards": [],
                "code": "AGFzbQ=="
            }
        });
        let content: ReceiptContent = serde_json::from_value(json).unwrap();
        match content {
            ReceiptContent::GlobalContractDistribution { nonce, .. } => {
                assert_eq!(nonce, None);
            }
            _ => panic!("Expected GlobalContractDistribution"),
        }
    }

    #[test]
    fn test_transaction_view_nonce_mode() {
        // Nodes older than nearcore 2.12 send no `nonce_mode`.
        for (nonce_mode, expected) in [(None, None), (Some("strict"), Some(NonceMode::Strict))] {
            let mut json = serde_json::json!({
                "signer_id": "alice.near",
                "public_key": PK,
                "nonce": 1,
                "receiver_id": "bob.near",
                "hash": TX_HASH,
                "actions": [{"Transfer": {"deposit": "1000000000000000000000000"}}],
                "signature": SIG
            });
            if let Some(mode) = nonce_mode {
                json["nonce_mode"] = mode.into();
            }
            let tx: TransactionView = serde_json::from_value(json).unwrap();
            assert_eq!(tx.signer_id.as_str(), "alice.near");
            assert_eq!(tx.signature, SIG.parse().unwrap());
            assert_eq!(tx.nonce_mode, expected);
        }
    }

    fn pk() -> PublicKey {
        PK.parse().unwrap()
    }

    fn convert(json: serde_json::Value) -> Result<Action, ActionViewConversionError> {
        let view: ActionView = serde_json::from_value(json).unwrap();
        Action::try_from(view)
    }

    #[test]
    fn function_call_decodes_base64_args() {
        let expected = Action::function_call(
            "set_greeting",
            br#"{"greeting":"hi"}"#.to_vec(),
            Gas::from_tgas(30),
            NearToken::from_near(1),
        );
        let json = serde_json::json!({
            "FunctionCall": {
                "method_name": "set_greeting",
                "args": STANDARD.encode(br#"{"greeting":"hi"}"#),
                "gas": 30000000000000_u64,
                "deposit": "1000000000000000000000000"
            }
        });
        assert_eq!(convert(json).unwrap(), expected);
    }

    #[test]
    fn function_call_view_holds_decoded_args() {
        let json = serde_json::json!({
            "FunctionCall": {
                "method_name": "set_greeting",
                "args": "eyJncmVldGluZyI6ImhpIn0=",
                "gas": 1_u64,
                "deposit": "0"
            }
        });
        let view: ActionView = serde_json::from_value(json).unwrap();
        let ActionView::FunctionCall { args, .. } = view else {
            panic!("expected FunctionCall");
        };
        assert_eq!(args, br#"{"greeting":"hi"}"#);
    }

    #[test]
    fn invalid_base64_fails_deserialization() {
        for json in [
            serde_json::json!({
                "FunctionCall": { "method_name": "m", "args": "not*base64", "gas": 1_u64, "deposit": "0" }
            }),
            serde_json::json!({
                "UniversalStateInit": { "state_init": "not base64!", "deposit": "0" }
            }),
            serde_json::json!({
                "DeterministicStateInit": {
                    "code": {"account_id": "publisher.near"},
                    "data": { "not base64!": "AA==" },
                    "deposit": "0"
                }
            }),
            serde_json::json!({ "DeployContract": { "code": "not base64!" } }),
        ] {
            assert!(serde_json::from_value::<ActionView>(json).is_err());
        }
    }

    #[test]
    fn universal_state_init_decodes_base64() {
        let json = serde_json::json!({
            "UniversalStateInit": {
                "state_init": "AAAA",
                "deposit": "1000000000000000000000000"
            }
        });
        assert_eq!(
            convert(json).unwrap(),
            Action::UniversalStateInit(UniversalStateInitAction {
                state_init: vec![0, 0, 0],
                deposit: NearToken::from_near(1),
            })
        );
    }

    #[test]
    fn simple_actions_round_trip() {
        assert_eq!(
            convert(serde_json::json!("CreateAccount")).unwrap(),
            Action::create_account()
        );
        assert_eq!(
            convert(serde_json::json!({ "Transfer": { "deposit": "5" } })).unwrap(),
            Action::transfer(NearToken::from_yoctonear(5))
        );
        assert_eq!(
            convert(serde_json::json!({ "Stake": { "stake": "7", "public_key": PK } })).unwrap(),
            Action::stake(NearToken::from_yoctonear(7), pk())
        );
        assert_eq!(
            convert(serde_json::json!({ "DeleteKey": { "public_key": PK } })).unwrap(),
            Action::delete_key(pk())
        );
        assert_eq!(
            convert(serde_json::json!({ "DeleteAccount": { "beneficiary_id": "bob.near" } }))
                .unwrap(),
            Action::delete_account("bob.near".parse().unwrap())
        );
        assert_eq!(
            convert(serde_json::json!({
                "TransferToGasKey": { "public_key": PK, "deposit": "3" }
            }))
            .unwrap(),
            Action::transfer_to_gas_key(pk(), NearToken::from_yoctonear(3))
        );
        assert_eq!(
            convert(serde_json::json!({
                "WithdrawFromGasKey": { "public_key": PK, "amount": "4" }
            }))
            .unwrap(),
            Action::withdraw_from_gas_key(pk(), NearToken::from_yoctonear(4))
        );
    }

    #[test]
    fn add_key_function_call_permission_round_trips() {
        let json = serde_json::json!({
            "AddKey": {
                "public_key": PK,
                "access_key": {
                    "nonce": 9_u64,
                    "permission": {
                        "FunctionCall": {
                            "allowance": "250000000000000000000000",
                            "receiver_id": "contract.near",
                            "method_names": ["a", "b"]
                        }
                    }
                }
            }
        });
        let expected = Action::AddKey(AddKeyAction {
            public_key: pk(),
            access_key: AccessKey {
                nonce: 9,
                permission: AccessKeyPermission::FunctionCall(FunctionCallPermission {
                    allowance: Some(NearToken::from_millinear(250)),
                    receiver_id: "contract.near".parse().unwrap(),
                    method_names: vec!["a".into(), "b".into()],
                }),
            },
        });
        assert_eq!(convert(json).unwrap(), expected);
    }

    #[test]
    fn add_key_gas_key_permissions_round_trip() {
        let json = serde_json::json!({
            "AddKey": {
                "public_key": PK,
                "access_key": {
                    "nonce": 0_u64,
                    "permission": {
                        "GasKeyFunctionCall": {
                            "balance": "1000",
                            "num_nonces": 8,
                            "allowance": null,
                            "receiver_id": "contract.near",
                            "method_names": []
                        }
                    }
                }
            }
        });
        let expected = Action::AddKey(AddKeyAction {
            public_key: pk(),
            access_key: AccessKey {
                nonce: 0,
                permission: AccessKeyPermission::GasKeyFunctionCall(
                    GasKeyInfo {
                        balance: NearToken::from_yoctonear(1000),
                        num_nonces: 8,
                    },
                    FunctionCallPermission {
                        allowance: None,
                        receiver_id: "contract.near".parse().unwrap(),
                        method_names: vec![],
                    },
                ),
            },
        });
        assert_eq!(convert(json).unwrap(), expected);

        let full = AccessKeyPermission::try_from(
            serde_json::from_value::<AccessKeyPermissionView>(
                serde_json::json!({ "GasKeyFullAccess": { "balance": "1", "num_nonces": 2 } }),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            full,
            AccessKeyPermission::GasKeyFullAccess(GasKeyInfo {
                balance: NearToken::from_yoctonear(1),
                num_nonces: 2,
            })
        );
        let full_access = AccessKeyPermission::try_from(
            serde_json::from_value::<AccessKeyPermissionView>(serde_json::json!("FullAccess"))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(full_access, AccessKeyPermission::FullAccess);
    }

    #[test]
    fn access_key_view_drops_block_metadata() {
        let view: AccessKeyView = serde_json::from_value(serde_json::json!({
            "nonce": 5_u64,
            "permission": "FullAccess",
            "block_height": 1_u64,
            "block_hash": "11111111111111111111111111111111"
        }))
        .unwrap();
        assert_eq!(
            AccessKey::try_from(view).unwrap(),
            AccessKey {
                nonce: 5,
                permission: AccessKeyPermission::FullAccess
            }
        );
    }

    #[test]
    fn key_list_decodes_a_permission_kind_from_a_newer_node_as_unknown() {
        let new_kind = serde_json::json!({ "SomeNewKind": { "x": 1 } });
        let json = serde_json::json!({
            "keys": [
                {
                    "public_key": PK,
                    "access_key": { "nonce": 1u64, "permission": "FullAccess" }
                },
                {
                    "public_key": PK,
                    "access_key": { "nonce": 2u64, "permission": { "FunctionCall": {
                        "allowance": null, "receiver_id": "app.near", "method_names": []
                    } } }
                },
                {
                    "public_key": PK,
                    "access_key": { "nonce": 3u64, "permission": new_kind }
                }
            ],
            "block_height": 42u64,
            "block_hash": "11111111111111111111111111111111"
        });

        let list: AccessKeyListView = serde_json::from_value(json.clone()).unwrap();
        assert!(matches!(
            list.keys[0].access_key.permission,
            AccessKeyPermissionView::FullAccess
        ));
        assert!(matches!(
            &list.keys[1].access_key.permission,
            AccessKeyPermissionView::FunctionCall { receiver_id, .. } if receiver_id == "app.near"
        ));
        match &list.keys[2].access_key.permission {
            AccessKeyPermissionView::Unknown { name, raw } => {
                assert_eq!(name, "SomeNewKind");
                assert_eq!(raw, &new_kind);
            }
            other => panic!("expected Unknown, got {other:?}"),
        }

        // The unknown key writes back as the node sent it.
        assert_eq!(serde_json::to_value(&list).unwrap(), json);
        // It never converts to a wire permission.
        assert_eq!(
            AccessKey::try_from(list.keys[2].access_key.clone()),
            Err(ActionViewConversionError::UnknownPermission {
                name: "SomeNewKind".to_string()
            })
        );
    }

    #[test]
    fn unknown_permission_as_a_bare_string() {
        let json = serde_json::json!("SomeNewFlag");
        let permission: AccessKeyPermissionView = serde_json::from_value(json.clone()).unwrap();
        match &permission {
            AccessKeyPermissionView::Unknown { name, raw } => {
                assert_eq!(name, "SomeNewFlag");
                assert_eq!(raw, &json);
            }
            other => panic!("expected Unknown, got {other:?}"),
        }
        assert_eq!(serde_json::to_value(&permission).unwrap(), json);

        let view: AccessKeyView = serde_json::from_value(serde_json::json!({
            "nonce": 5_u64,
            "permission": json,
            "block_height": 1_u64,
            "block_hash": "11111111111111111111111111111111"
        }))
        .unwrap();
        assert!(matches!(
            AccessKey::try_from(view),
            Err(ActionViewConversionError::UnknownPermission { .. })
        ));
    }

    #[test]
    fn known_permission_with_a_bad_body_is_an_error_not_unknown() {
        for json in [
            serde_json::json!({ "FullAccess": { "x": 1 } }),
            serde_json::json!({ "FunctionCall": { "receiver_id": 7 } }),
            serde_json::json!("FunctionCall"),
            serde_json::json!({ "GasKeyFunctionCall": { "balance": "1" } }),
            serde_json::json!({ "GasKeyFullAccess": { "balance": "1", "num_nonces": "two" } }),
            // Not a permission at all.
            serde_json::json!(7),
            serde_json::json!({}),
            serde_json::json!({ "FullAccess": null, "SomeNewKind": null }),
        ] {
            assert!(
                serde_json::from_value::<AccessKeyPermissionView>(json.clone()).is_err(),
                "{json} decoded"
            );
        }
    }

    #[test]
    fn known_permissions_round_trip() {
        for json in [
            serde_json::json!("FullAccess"),
            serde_json::json!({ "FunctionCall": {
                "allowance": "5", "receiver_id": "app.near", "method_names": ["a", "b"]
            } }),
            serde_json::json!({ "GasKeyFunctionCall": {
                "balance": "1", "num_nonces": 2, "allowance": null,
                "receiver_id": "app.near", "method_names": []
            } }),
            serde_json::json!({ "GasKeyFullAccess": { "balance": "1", "num_nonces": 2 } }),
        ] {
            let permission: AccessKeyPermissionView = serde_json::from_value(json.clone()).unwrap();
            assert!(!matches!(
                permission,
                AccessKeyPermissionView::Unknown { .. }
            ));
            assert_eq!(serde_json::to_value(&permission).unwrap(), json);
        }
    }

    #[test]
    fn add_key_view_with_an_unknown_permission_decodes_but_does_not_convert() {
        let json = serde_json::json!({ "AddKey": {
            "public_key": PK,
            "access_key": { "nonce": 0u64, "permission": { "SomeNewKind": { "x": 1 } } }
        } });
        let view: ActionView = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(serde_json::to_value(&view).unwrap(), json);
        assert_eq!(
            Action::try_from(view),
            Err(ActionViewConversionError::UnknownPermission {
                name: "SomeNewKind".to_string()
            })
        );
    }

    #[test]
    fn deploy_views_expose_hash_but_cannot_convert_to_actions() {
        let hash = CryptoHash::hash(b"contract code");
        for tag in [
            "DeployContract",
            "DeployGlobalContract",
            "DeployGlobalContractByAccountId",
        ] {
            let json = serde_json::json!({ tag: { "code": STANDARD.encode(hash) } });
            let view: ActionView = serde_json::from_value(json).unwrap();
            assert_eq!(view.deploy_code_hash(), Some(hash));
            let error = Action::try_from(view).unwrap_err();
            assert_eq!(
                error,
                ActionViewConversionError::DeployCodeUnavailable { code_hash: hash }
            );
            assert_eq!(
                error.to_string(),
                format!(
                    "Cannot convert deploy action view: the node returned only code hash {hash}, not the contract code"
                )
            );
        }
        // Non-deploy views have no code hash.
        let view: ActionView = serde_json::from_value(serde_json::json!("CreateAccount")).unwrap();
        assert!(view.deploy_code_hash().is_none());
    }

    #[test]
    fn deploy_view_with_wrong_length_code_is_rejected() {
        // Someone (or some tool) put actual WASM bytes in `code` instead of the hash.
        let json = serde_json::json!({ "DeployContract": { "code": STANDARD.encode(b"\0asm\x01\0\0\0") } });
        let error = serde_json::from_value::<ActionView>(json).unwrap_err();
        assert!(
            error.to_string().contains(
                "expected a 32-byte code hash in a deploy action view's `code`, got 8 bytes"
            ),
            "{error}"
        );
    }

    #[test]
    fn use_global_contract_by_hash_and_account() {
        let hash = CryptoHash::hash(b"x");
        assert_eq!(
            convert(serde_json::json!({
                "UseGlobalContract": { "code_hash": hash.to_string() }
            }))
            .unwrap(),
            Action::deploy_from(hash)
        );
        assert_eq!(
            convert(serde_json::json!({
                "UseGlobalContractByAccountId": { "account_id": "publisher.near" }
            }))
            .unwrap(),
            Action::deploy_from("publisher.near".parse::<AccountId>().unwrap())
        );
    }

    #[test]
    fn deterministic_state_init_decodes_base64_data() {
        let hash = CryptoHash::hash(b"y");
        let json = serde_json::json!({
            "DeterministicStateInit": {
                "code": { "hash": hash.to_string() },
                "data": { STANDARD.encode(b"key"): STANDARD.encode(b"value") },
                "deposit": "1"
            }
        });
        let expected = Action::state_init(
            StateInitV1::code(hash)
                .with_data_entry(b"key", b"value")
                .into(),
            NearToken::from_yoctonear(1),
        );
        assert_eq!(convert(json).unwrap(), expected);
    }

    #[test]
    fn delegate_with_nested_function_call_round_trips() {
        let json = serde_json::json!({
            "Delegate": {
                "delegate_action": {
                    "sender_id": "alice.near",
                    "receiver_id": "contract.near",
                    "actions": [{
                        "FunctionCall": {
                            "method_name": "hi",
                            "args": STANDARD.encode(b"{}"),
                            "gas": 5000000000000_u64,
                            "deposit": "0"
                        }
                    }],
                    "nonce": 42_u64,
                    "max_block_height": 100_u64,
                    "public_key": PK
                },
                "signature": SIG
            }
        });
        let inner = Action::function_call(
            "hi",
            b"{}".to_vec(),
            Gas::from_tgas(5),
            NearToken::from_yoctonear(0),
        );
        let expected = Action::Delegate(Box::new(SignedDelegateAction {
            delegate_action: DelegateAction {
                sender_id: "alice.near".parse().unwrap(),
                receiver_id: "contract.near".parse().unwrap(),
                actions: vec![NonDelegateAction::from_action(inner).unwrap()],
                nonce: 42,
                max_block_height: 100,
                public_key: pk(),
            },
            signature: SIG.parse().unwrap(),
        }));
        assert_eq!(convert(json).unwrap(), expected);
    }

    #[test]
    fn delegate_v2_with_gas_key_nonce_round_trips() {
        let json = serde_json::json!({
            "DelegateV2": {
                "delegate_action": {
                    "V2": {
                        "sender_id": "alice.near",
                        "receiver_id": "bob.near",
                        "actions": [{ "Transfer": { "deposit": "1" } }],
                        "nonce": { "GasKeyNonce": { "nonce": 42, "nonce_index": 3 } },
                        "max_block_height": 100,
                        "public_key": PK
                    }
                },
                "signature": SIG
            }
        });
        let expected = Action::DelegateV2(Box::new(VersionedSignedDelegateAction {
            delegate_action: VersionedDelegateActionPayload::V2(DelegateActionV2 {
                sender_id: "alice.near".parse().unwrap(),
                receiver_id: "bob.near".parse().unwrap(),
                actions: vec![
                    NonDelegateAction::from_action(Action::transfer(NearToken::from_yoctonear(1)))
                        .unwrap(),
                ],
                nonce: TransactionNonce::from_nonce_and_index(42, 3),
                max_block_height: 100,
                public_key: pk(),
            }),
            signature: SIG.parse().unwrap(),
        }));
        assert_eq!(convert(json).unwrap(), expected);
    }

    #[test]
    fn nested_delegate_is_rejected() {
        let inner_delegate = serde_json::json!({
            "Delegate": {
                "delegate_action": {
                    "sender_id": "alice.near",
                    "receiver_id": "bob.near",
                    "actions": [],
                    "nonce": 1_u64,
                    "max_block_height": 1_u64,
                    "public_key": PK
                },
                "signature": SIG
            }
        });
        let json = serde_json::json!({
            "Delegate": {
                "delegate_action": {
                    "sender_id": "alice.near",
                    "receiver_id": "bob.near",
                    "actions": [inner_delegate],
                    "nonce": 1_u64,
                    "max_block_height": 1_u64,
                    "public_key": PK
                },
                "signature": SIG
            }
        });
        assert_eq!(
            convert(json),
            Err(ActionViewConversionError::NestedDelegate)
        );
    }

    /// Deserialize `json` as a `T` and serialize it back.
    fn reserialize<T: serde::de::DeserializeOwned + Serialize>(
        json: &serde_json::Value,
    ) -> serde_json::Value {
        let typed: T = serde_json::from_value(json.clone()).unwrap();
        serde_json::to_value(&typed).unwrap()
    }

    #[track_caller]
    fn assert_round_trips<T: serde::de::DeserializeOwned + Serialize>(json: serde_json::Value) {
        assert_eq!(reserialize::<T>(&json), json);
    }

    /// Every `ActionView` variant serializes as nearcore's `ActionView`: gas
    /// as a number, amounts as decimal strings, bytes and deploy code hashes
    /// as base64, and a delegate's inner actions as protocol `Action`s.
    #[test]
    fn every_action_view_serializes_as_the_node_sends_it() {
        let hash = CryptoHash::hash(b"code");
        let inner = serde_json::json!([
            { "CreateAccount": {} },
            { "FunctionCall": {
                "method_name": "hi", "args": "e30=", "gas": 5000000000000_u64, "deposit": "0"
            } },
        ]);
        for json in [
            serde_json::json!("CreateAccount"),
            serde_json::json!({ "DeployContract": { "code": STANDARD.encode(hash) } }),
            serde_json::json!({ "FunctionCall": {
                "method_name": "set", "args": "eyJhIjoxfQ==", "gas": 30000000000000_u64,
                "deposit": "1000000000000000000000000"
            } }),
            serde_json::json!({ "Transfer": { "deposit": "1" } }),
            serde_json::json!({ "Stake": { "stake": "7", "public_key": PK } }),
            serde_json::json!({ "AddKey": { "public_key": PK, "access_key": {
                "nonce": 0, "permission": "FullAccess"
            } } }),
            serde_json::json!({ "AddKey": { "public_key": PK, "access_key": {
                "nonce": 3, "permission": { "FunctionCall": {
                    "allowance": null, "receiver_id": "c.near", "method_names": []
                } }
            } } }),
            serde_json::json!({ "AddKey": { "public_key": PK, "access_key": {
                "nonce": 0, "permission": { "GasKeyFunctionCall": {
                    "balance": "0", "num_nonces": 4, "allowance": null,
                    "receiver_id": "c.near", "method_names": ["a"]
                } }
            } } }),
            serde_json::json!({ "AddKey": { "public_key": PK, "access_key": {
                "nonce": 0, "permission": { "GasKeyFullAccess": { "balance": "5", "num_nonces": 2 } }
            } } }),
            serde_json::json!({ "DeleteKey": { "public_key": PK } }),
            serde_json::json!({ "DeleteAccount": { "beneficiary_id": "bob.near" } }),
            serde_json::json!({ "Delegate": {
                "delegate_action": {
                    "sender_id": "alice.near", "receiver_id": "c.near", "actions": inner,
                    "nonce": 42, "max_block_height": 100, "public_key": PK
                },
                "signature": SIG
            } }),
            serde_json::json!({ "DelegateV2": {
                "delegate_action": { "V2": {
                    "sender_id": "alice.near", "receiver_id": "c.near", "actions": inner,
                    "nonce": { "GasKeyNonce": { "nonce": 42, "nonce_index": 3 } },
                    "max_block_height": 100, "public_key": PK
                } },
                "signature": SIG
            } }),
            serde_json::json!({ "DelegateV2": {
                "delegate_action": { "V2": {
                    "sender_id": "alice.near", "receiver_id": "c.near", "actions": [],
                    "nonce": { "Nonce": { "nonce": 7 } },
                    "max_block_height": 1, "public_key": PK
                } },
                "signature": SIG
            } }),
            serde_json::json!({ "DeployGlobalContract": { "code": STANDARD.encode(hash) } }),
            serde_json::json!({
                "DeployGlobalContractByAccountId": { "code": STANDARD.encode(hash) }
            }),
            serde_json::json!({ "UseGlobalContract": { "code_hash": hash.to_string() } }),
            serde_json::json!({ "UseGlobalContractByAccountId": { "account_id": "pub.near" } }),
            serde_json::json!({ "DeterministicStateInit": {
                "code": { "hash": hash.to_string() },
                "data": { STANDARD.encode(b"k"): STANDARD.encode(b"v") },
                "deposit": "1"
            } }),
            serde_json::json!({ "DeterministicStateInit": {
                "code": { "account_id": "pub.near" }, "data": {}, "deposit": "0"
            } }),
            serde_json::json!({ "TransferToGasKey": { "public_key": PK, "deposit": "3" } }),
            serde_json::json!({ "WithdrawFromGasKey": { "public_key": PK, "amount": "4" } }),
            serde_json::json!({ "UniversalStateInit": { "state_init": "AAAA", "deposit": "1" } }),
        ] {
            assert_round_trips::<ActionView>(json);
        }
    }

    /// A view built in code serializes gas as a number and the deploy hash
    /// as base64, not with `NearGas`'s or `CryptoHash`'s own string forms.
    #[test]
    fn action_view_gas_and_code_hash_encodings() {
        let view = ActionView::function_call(
            "m".into(),
            b"{}".to_vec(),
            Gas::from_tgas(30),
            NearToken::from_near(1),
        );
        assert_eq!(
            serde_json::to_value(&view).unwrap(),
            serde_json::json!({ "FunctionCall": {
                "method_name": "m", "args": "e30=", "gas": 30000000000000_u64,
                "deposit": "1000000000000000000000000"
            } })
        );
        let hash = CryptoHash::hash(b"");
        let deploy = ActionView::DeployContract { code_hash: hash };
        assert_eq!(
            serde_json::to_value(&deploy).unwrap(),
            serde_json::json!({ "DeployContract": {
                "code": "47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU="
            } })
        );
    }

    /// Every `ExecutionStatus` variant serializes as nearcore's
    /// `ExecutionStatusView`, a failure inside its `TxExecutionError`.
    #[test]
    fn every_execution_status_serializes_as_the_node_sends_it() {
        for json in [
            serde_json::json!("Unknown"),
            panicked("boom"),
            serde_json::json!({ "Failure": { "InvalidTxError": "Expired" } }),
            serde_json::json!({ "Failure": { "InvalidTxError": {
                "InvalidNonce": { "tx_nonce": 1, "ak_nonce": 2 }
            } } }),
            serde_json::json!({ "SuccessValue": "" }),
            serde_json::json!({ "SuccessValue": "aGVsbG8=" }),
            serde_json::json!({ "SuccessReceiptId": RECEIPT_ID }),
        ] {
            assert_round_trips::<ExecutionStatus>(json);
        }
        assert_eq!(
            serde_json::to_value(ExecutionStatus::SuccessValue(b"hello".to_vec())).unwrap(),
            serde_json::json!({ "SuccessValue": "aGVsbG8=" })
        );
    }

    #[test]
    fn every_final_execution_status_serializes_as_the_node_sends_it() {
        for json in [
            serde_json::json!("NotStarted"),
            serde_json::json!("Started"),
            panicked("boom"),
            serde_json::json!({ "Failure": { "InvalidTxError": "InvalidSignature" } }),
            serde_json::json!({ "SuccessValue": "aGVsbG8=" }),
        ] {
            assert_round_trips::<FinalExecutionStatus>(json);
        }
    }

    /// An outcome built in code, without `metadata` or receipts, leaves
    /// both out; one deserialized keeps what the node sent.
    #[test]
    fn outcome_built_in_code_serializes() {
        let mut json = outcome_json(
            panicked("boom"),
            &[serde_json::json!({"SuccessValue": ""})],
            &[&["tx"], &["a"]],
        );
        // An older node's transaction has no `kind`; 2.15 writes one.
        let emitted = reserialize::<FinalExecutionOutcome>(&json);
        assert_eq!(emitted["transaction"]["kind"], "signed");
        json["transaction"]["kind"] = "signed".into();
        assert_eq!(emitted, json);

        let outcome = FinalExecutionOutcome::new(
            FinalExecutionStatus::SuccessValue(String::new()),
            serde_json::from_value::<TransactionView>(json["transaction"].clone()).unwrap(),
            ExecutionOutcomeWithId::new(
                TX_HASH.parse().unwrap(),
                ExecutionOutcome::new(
                    "alice.near".parse().unwrap(),
                    Gas::from_gas(1),
                    NearToken::ZERO,
                    vec![],
                    vec![],
                    ExecutionStatus::SuccessValue(vec![]),
                ),
                CryptoHash::default(),
            ),
            vec![],
        );
        let emitted = serde_json::to_value(&outcome).unwrap();
        assert!(emitted.get("receipts").is_none());
        assert!(
            emitted["transaction_outcome"]["outcome"]
                .get("metadata")
                .is_none()
        );
        assert_eq!(
            emitted["transaction_outcome"]["outcome"]["gas_burnt"],
            serde_json::json!(1)
        );
    }

    #[test]
    fn tx_response_without_an_outcome_serializes_the_status_alone() {
        let json = serde_json::json!({ "final_execution_status": "INCLUDED" });
        assert_round_trips::<RpcTransactionResponse>(json.clone());
        assert_round_trips::<ExternalCallResponse>(json);
        let response =
            RpcTransactionResponse::new(CryptoHash::hash(b"tx"), TxExecutionStatus::None);
        assert_eq!(
            serde_json::to_value(&response).unwrap(),
            serde_json::json!({ "final_execution_status": "NONE" })
        );
    }

    #[test]
    fn validator_stake_serializes_with_its_version_tag() {
        let key = crate::types::SecretKey::ed25519_from_bytes([1; 32]).public_key();
        let json = serde_json::json!({
            "validator_stake_struct_version": "V1",
            "account_id": "validator.near",
            "public_key": key.to_string(),
            "stake": "100000000000000000000000000",
        });
        assert_round_trips::<ValidatorStakeView>(json);
    }

    #[test]
    fn account_views_serialize_as_the_node_sends_them() {
        let hash = CryptoHash::hash(b"code").to_string();
        let base = serde_json::json!({
            "amount": "1000000000000000000000000",
            "locked": "5",
            "code_hash": "11111111111111111111111111111111",
            "storage_usage": 182,
            "storage_paid_at": 0,
            "block_height": 100,
            "block_hash": "11111111111111111111111111111111"
        });
        assert_round_trips::<AccountView>(base.clone());
        // An uninitialized universal account, and accounts on a global
        // contract.
        for extra in [
            serde_json::json!({ "state": "uninitialized", "bootstrap_nonce": 100000000 }),
            serde_json::json!({ "global_contract_hash": hash }),
            serde_json::json!({ "global_contract_account_id": "pub.near" }),
        ] {
            let mut json = base.clone();
            json.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            assert_round_trips::<AccountView>(json);
        }
        // An old node's view without `storage_paid_at` gains the 0 nearcore
        // writes.
        let mut old = base.clone();
        old.as_object_mut().unwrap().remove("storage_paid_at");
        assert_eq!(reserialize::<AccountView>(&old), base);

        assert_round_trips::<ContractCodeView>(serde_json::json!({
            "code_base64": "AGFzbQEAAAA=",
            "hash": hash,
            "block_height": 1,
            "block_hash": "11111111111111111111111111111111"
        }));
        assert_round_trips::<AccessKeyView>(serde_json::json!({
            "nonce": 5,
            "permission": { "FunctionCall": {
                "allowance": "1", "receiver_id": "c.near", "method_names": ["a", "b"]
            } },
            "block_height": 1,
            "block_hash": "11111111111111111111111111111111"
        }));
        // A truncated page keeps its cursor.
        let handle = format!("ml-dsa-65-hash:{}", bs58::encode([3u8; 32]).into_string());
        assert_round_trips::<AccessKeyListView>(serde_json::json!({
            "keys": [{
                "public_key": handle,
                "access_key": { "nonce": 1, "permission": "FullAccess" }
            }],
            "last_key": handle,
            "block_height": 42,
            "block_hash": "11111111111111111111111111111111"
        }));
    }

    #[test]
    fn view_function_result_serializes_its_payload() {
        // Raw bytes: the node's `call_function` JSON.
        let json = serde_json::json!({
            "result": [52, 50],
            "logs": ["log"],
            "block_height": 7,
            "block_hash": "11111111111111111111111111111111"
        });
        assert_round_trips::<ViewFunctionResult>(json);
        // A decoded payload serializes as itself.
        let typed = ViewFunctionResult::new(42_u64, 7, CryptoHash::default());
        assert_eq!(
            serde_json::to_value(&typed).unwrap(),
            serde_json::json!({
                "result": 42,
                "logs": [],
                "block_height": 7,
                "block_hash": "11111111111111111111111111111111"
            })
        );
    }

    #[test]
    fn global_contract_identifiers_serialize_in_the_current_form() {
        let hash = "9SP8Y3sVADWNN5QoEB5CsvPUE5HT4o8YfBaCnhLss87K";
        for json in [
            serde_json::json!({ "hash": hash }),
            serde_json::json!({ "CodeHash": hash }),
            serde_json::json!(hash),
        ] {
            assert_eq!(
                reserialize::<GlobalContractIdentifierView>(&json),
                serde_json::json!({ "hash": hash })
            );
        }
        for json in [
            serde_json::json!({ "account_id": "alice.near" }),
            serde_json::json!({ "AccountId": "alice.near" }),
            serde_json::json!("alice.near"),
        ] {
            assert_eq!(
                reserialize::<GlobalContractIdentifierView>(&json),
                serde_json::json!({ "account_id": "alice.near" })
            );
        }
    }

    #[test]
    fn receipts_serialize_as_the_node_sends_them() {
        for content in [
            serde_json::json!({ "Data": { "data_id": RECEIPT_ID, "data": "AQI=" } }),
            serde_json::json!({ "Data": { "data_id": RECEIPT_ID, "data": null } }),
            serde_json::json!({ "GlobalContractDistribution": {
                "id": { "hash": "9SP8Y3sVADWNN5QoEB5CsvPUE5HT4o8YfBaCnhLss87K" },
                "target_shard": 3,
                "already_delivered_shards": [0, 1, 2],
                "code": "AGFzbQ==",
                "nonce": 42
            } }),
            serde_json::json!({ "GlobalContractDistribution": {
                "id": { "account_id": "publisher.near" },
                "target_shard": 0,
                "already_delivered_shards": [],
                "code": "AGFzbQ=="
            } }),
            serde_json::json!({ "Action": {
                "signer_id": "alice.near",
                "signer_public_key": PK,
                "gas_price": "100000000",
                "output_data_receivers": [{ "data_id": RECEIPT_ID, "receiver_id": "bob.near" }],
                "input_data_ids": [TX_HASH],
                "actions": [{ "Transfer": { "deposit": "1" } }],
                "is_promise_yield": true,
                "refund_to": "carol.near",
                "authorization_context": { "AccessKey": PK },
                "creation_protocol_version": 89
            } }),
        ] {
            assert_round_trips::<Receipt>(serde_json::json!({
                "predecessor_id": "alice.near",
                "receiver_id": "bob.near",
                "receipt_id": RECEIPT_ID,
                "receipt": content,
                "priority": 0
            }));
        }
    }

    #[test]
    fn execution_metadata_serializes_as_the_node_sends_it() {
        for json in [
            serde_json::json!({ "version": 1, "gas_profile": null }),
            serde_json::json!({
                "version": 3,
                "gas_profile": [
                    { "cost_category": "WASM_HOST_COST", "cost": "BASE", "gas_used": "100" }
                ]
            }),
            serde_json::json!({
                "version": 4,
                "gas_profile": [],
                "contracts": [
                    null,
                    { "local": "11111111111111111111111111111111" },
                    { "global_hash": "11111111111111111111111111111111" },
                    { "global_account_id": "contract.near" }
                ]
            }),
        ] {
            assert_round_trips::<ExecutionMetadata>(json);
        }
        // `gas_used` is a decimal string even when it arrived as a number.
        assert_eq!(
            reserialize::<GasProfileEntry>(&serde_json::json!({
                "cost_category": "ACTION_COST", "cost": "FUNCTION_CALL", "gas_used": 999
            }))["gas_used"],
            "999"
        );
    }
}
