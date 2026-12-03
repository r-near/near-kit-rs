//! Low-level JSON-RPC client for NEAR.

use std::num::NonZeroU32;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;

use super::endpoint::RpcEndpoint;
use super::transport::RpcTransport;
// Only logs show endpoint URLs; `Debug` goes through `RpcEndpoint`.
#[cfg(any(test, feature = "tracing"))]
use super::transport::redact_url;
// The module itself is only referenced for `default_transport`, which doesn't
// exist on WASI builds without the `wasi-http` feature (no built-in transport).
#[cfg(any(
    not(all(target_arch = "wasm32", target_os = "wasi")),
    all(feature = "wasi-http", target_env = "p2")
))]
#[cfg(test)]
use super::transport;
use crate::error::{ReceiptToTxError, RpcError, TimeoutCause};
use crate::trace;
use crate::types::{
    AccessKeyListView, AccessKeyView, AccountId, AccountIdRef, AccountView, BlockReference,
    BlockView, CompilationError, ContractCodeView, CryptoHash, EpochValidatorInfo,
    FunctionCallError, GasKeyNoncesView, GasPrice, GlobalContractId, GlobalContractIdentifierView,
    HostError, MethodResolveError, PublicKey, PublicKeyHandle, Receipt, ReceiptToTxResponse,
    SignedTransactionV1, StatusResponse, SyncCheckpoint, TxExecutionStatus, ViewFunctionResult,
    ViewStateAllResult, ViewStateResult,
};
use crate::types::{
    EXTERNAL_CALL_METHOD, ExternalCall, RawStateInit, RpcTransactionResponse, TxExecutionError,
};

/// Platform-appropriate async sleep, used for retry backoff.
///
/// - Native (non-wasm): `tokio::time::sleep`.
/// - WASI: `std::thread::sleep`. A WASI guest is single-threaded with no tokio
///   runtime, so `tokio::time::sleep` would panic ("no reactor running") —
///   and blocking the one thread is fine, since the whole guest is already
///   blocked on this future (the wasi:http transport is blocking too).
/// - `wasm32-unknown-unknown`: no OS timers — use the JS host's via `gloo-timers`.
pub(crate) async fn async_sleep(duration: Duration) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        tokio::time::sleep(duration).await;
    }

    #[cfg(all(target_arch = "wasm32", target_os = "wasi"))]
    {
        std::thread::sleep(duration);
    }

    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        gloo_timers::future::sleep(duration).await;
    }
}

/// Retry configuration for RPC calls.
///
/// Governs how [`RpcClient::request`] retries transient failures (transport
/// errors, timeouts, 5xx / server-side errors — anything where
/// [`RpcError::is_retryable`] is `true`). Delays grow exponentially from
/// `initial_delay_ms`, capped at `max_delay_ms`.
///
/// A client with [fallback endpoints](crate::NearBuilder::fallback) tries each
/// endpoint in turn without waiting, and waits only once all of them have
/// failed; `max_retries` counts those rounds, so every endpoint gets
/// `max_retries + 1` attempts.
///
/// An `InvalidNonce` rejection is not retried here (see
/// [`RpcError::is_retryable`]); the `SigningNear` transaction path re-signs
/// instead (see `NearBuilder::max_nonce_retries`).
///
/// Use [`RetryConfig::none()`] to disable retries entirely, e.g. when the
/// caller runs its own retry loop.
#[derive(Clone, Debug)]
pub struct RetryConfig {
    /// Maximum number of retries after the first attempt (`0` = one attempt
    /// per endpoint).
    pub max_retries: u32,
    /// Delay before the first retry, in milliseconds. Doubles on each
    /// subsequent retry.
    pub initial_delay_ms: u64,
    /// Upper bound on the delay between retries, in milliseconds.
    pub max_delay_ms: u64,
}

impl RetryConfig {
    /// Disable retries: every call makes exactly one attempt and returns the
    /// first error, retryable or not.
    ///
    /// Useful when the caller owns its retry policy (a CLI with its own
    /// "retry?" prompt, a relayer with its own backoff), so near-kit's
    /// built-in loop doesn't add hidden delay on top.
    ///
    /// # Example
    ///
    /// ```rust
    /// use near_kit::Near;
    /// use near_kit::rpc::RetryConfig;
    ///
    /// let near = Near::testnet()
    ///     .retry_config(RetryConfig::none())
    ///     .build();
    /// ```
    pub fn none() -> Self {
        Self {
            max_retries: 0,
            ..Self::default()
        }
    }
}

impl Default for RetryConfig {
    /// Three retries (four attempts total) with exponential backoff starting
    /// at 500 ms and capped at 5 s: 500 ms, 1 s, 2 s.
    fn default() -> Self {
        Self {
            max_retries: 3,
            initial_delay_ms: 500,
            max_delay_ms: 5000,
        }
    }
}

/// JSON-RPC request structure.
#[derive(Serialize)]
struct JsonRpcRequest<'a, P: Serialize> {
    jsonrpc: &'static str,
    id: u64,
    method: &'a str,
    params: P,
}

/// JSON-RPC response structure.
///
/// The `result` field is deserialized as raw JSON first, then parsed into `T`
/// only after confirming no error is present. This avoids deserialization
/// failures when the RPC returns an error with a partial/unexpected `result`.
///
/// `id` is `null` on JSON-RPC 2.0 errors for requests the server couldn't
/// read (parse errors, invalid requests), so it is optional here; a `result`
/// without an `id` is still rejected in `try_request`.
#[derive(Deserialize)]
struct JsonRpcResponse {
    #[allow(dead_code)]
    jsonrpc: String,
    id: Option<u64>,
    result: Option<serde_json::Value>,
    error: Option<JsonRpcError>,
}

/// JSON-RPC error structure.
/// NEAR RPC returns structured errors with name/cause/info pattern.
#[derive(Debug, Deserialize)]
struct JsonRpcError {
    code: i64,
    message: String,
    #[serde(default)]
    data: Option<serde_json::Value>,
    #[serde(default)]
    cause: Option<ErrorCause>,
    #[serde(default)]
    #[allow(dead_code)]
    name: Option<String>,
}

/// Structured error cause from NEAR RPC.
#[derive(Debug, Deserialize)]
struct ErrorCause {
    name: String,
    #[serde(default)]
    info: Option<serde_json::Value>,
}

/// Placeholder account for errors whose payload doesn't name one; the typed
/// helpers patch in the caller-known account where they can.
fn unknown_account() -> AccountId {
    "unknown".parse().expect("`unknown` is a valid account id")
}

/// Extract the block context included in view RPC error payloads.
fn parse_error_block_context(
    info: Option<&serde_json::Value>,
) -> (Option<u64>, Option<CryptoHash>) {
    let block_height = info
        .and_then(|value| value.get("block_height"))
        .and_then(serde_json::Value::as_u64);
    let block_hash = info
        .and_then(|value| value.get("block_hash"))
        .and_then(serde_json::Value::as_str)
        .and_then(|value| value.parse().ok());
    (block_height, block_hash)
}

/// Extract nearcore's structured `FunctionCallError` from a handler error.
///
/// Current nodes use `info.vm_error`; the initial structured endpoint shape
/// used `info.error`. Accept both so providers on either nearcore generation
/// get the same typed classification.
fn parse_function_call_error(info: Option<&serde_json::Value>) -> Option<FunctionCallError> {
    let info = info?;

    ["vm_error", "error"].into_iter().find_map(|key| {
        let value = info.get(key)?;
        // The legacy `query` endpoint also has a `vm_error` string. It is not
        // structured and should not mask a structured `error` sibling.
        if !value.is_object() {
            return None;
        }
        let value = value.get("FunctionCallError").unwrap_or(value);
        match serde_json::from_value(value.clone()).ok()? {
            FunctionCallError::Unknown(_) => None,
            error => Some(error),
        }
    })
}

/// Map the function-call cases callers need to branch on independently.
fn classify_function_call_error(
    error: &FunctionCallError,
    contract_id: &AccountId,
    method_name: Option<&str>,
    block_height: Option<u64>,
    block_hash: Option<CryptoHash>,
) -> Option<RpcError> {
    match error {
        FunctionCallError::CompilationError(CompilationError::CodeDoesNotExist {
            account_id,
            ..
        }) => Some(RpcError::ContractNotDeployed {
            account_id: account_id.to_owned(),
            block_height,
            block_hash,
        }),
        FunctionCallError::MethodResolveError(MethodResolveError::MethodNotFound) => {
            Some(RpcError::MethodNotFound {
                contract_id: contract_id.clone(),
                method_name: method_name.unwrap_or("unknown").to_string(),
                block_height,
                block_hash,
            })
        }
        FunctionCallError::HostError(HostError::GuestPanic { panic_msg, .. }) => {
            Some(RpcError::ContractPanic {
                message: panic_msg.clone(),
                block_height,
                block_hash,
            })
        }
        FunctionCallError::ExecutionError(message) => {
            extract_contract_panic_message(message).map(|message| RpcError::ContractPanic {
                message,
                block_height,
                block_hash,
            })
        }
        _ => None,
    }
}

/// Classify the string form of a `FunctionCallError` when no usable structured
/// `vm_error` accompanies it.
///
/// Older nodes and some providers only report the `Debug` rendering of the
/// error, wrapped in `Function call returned an error: ...` (RPC `data`) or
/// `wasm execution failed with error: ...` (legacy `query` `vm_error`
/// string). Map the same cases as [`classify_function_call_error`] so callers
/// can rely on the typed variants regardless of which shape the provider
/// returns. Anything unrecognized stays `None` so the caller keeps the raw
/// message in [`RpcError::ContractExecution`].
fn classify_legacy_function_call_error(
    message: &str,
    contract_id: &AccountId,
    method_name: Option<&str>,
    block_height: Option<u64>,
    block_hash: Option<CryptoHash>,
) -> Option<RpcError> {
    const ENVELOPES: [&str; 2] = [
        "Function call returned an error:",
        "wasm execution failed with error:",
    ];

    let error = ENVELOPES.iter().fold(message.trim(), |rest, prefix| {
        rest.strip_prefix(prefix).map_or(rest, str::trim_start)
    });

    // Anchor on the outer variant. String-bearing variants (`LinkError`,
    // `ExecutionError`, ...) carry free text that could embed any of these
    // tokens, so only a match at the start of the rendering counts.
    if let Some(rest) = error.strip_prefix("ExecutionError(") {
        // `ExecutionError("Smart contract panicked: ...")`
        let inner = parse_debug_str(rest)
            .unwrap_or_else(|| rest.trim_end().trim_end_matches(')').to_string());
        return extract_contract_panic_message(&inner).map(|message| RpcError::ContractPanic {
            message,
            block_height,
            block_hash,
        });
    }
    if let Some(rest) = error.strip_prefix("HostError(GuestPanic") {
        // `HostError(GuestPanic { panic_msg: "..." })`
        let message = rest
            .split_once("panic_msg:")
            .and_then(|(_, rest)| parse_debug_str(rest.trim_start()))
            .unwrap_or_else(|| error.to_string());
        return Some(RpcError::ContractPanic {
            message,
            block_height,
            block_hash,
        });
    }
    if let Some(rest) = error.strip_prefix("CompilationError(CodeDoesNotExist") {
        // `CompilationError(CodeDoesNotExist { account_id: AccountId("x.near") })`
        let account_id = rest
            .split_once("account_id:")
            .and_then(|(_, rest)| rest.find('"').map(|index| &rest[index..]))
            .and_then(parse_debug_str)
            .and_then(|account_id| account_id.parse().ok())
            .unwrap_or_else(|| contract_id.clone());
        return Some(RpcError::ContractNotDeployed {
            account_id,
            block_height,
            block_hash,
        });
    }
    if error.starts_with("MethodResolveError(MethodNotFound)") {
        return Some(RpcError::MethodNotFound {
            contract_id: contract_id.clone(),
            method_name: method_name.unwrap_or("unknown").to_string(),
            block_height,
            block_hash,
        });
    }

    // `Display` rendering of a guest panic.
    extract_contract_panic_message(error).map(|message| RpcError::ContractPanic {
        message,
        block_height,
        block_hash,
    })
}

/// Parse a Rust `Debug`-formatted string literal (`"..."`, with escapes) at the
/// start of `input`, returning its unescaped contents.
fn parse_debug_str(input: &str) -> Option<String> {
    let mut chars = input.strip_prefix('"')?.chars();
    let mut out = String::new();
    loop {
        match chars.next()? {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                '0' => out.push('\0'),
                'u' => {
                    // `\u{XXXX}`
                    if chars.next()? != '{' {
                        return None;
                    }
                    let hex: String = chars.by_ref().take_while(|c| *c != '}').collect();
                    out.push(
                        u32::from_str_radix(&hex, 16)
                            .ok()
                            .and_then(char::from_u32)?,
                    );
                }
                // `\"`, `\\`, `\'`
                escaped => out.push(escaped),
            },
            c => out.push(c),
        }
    }
}

/// nearcore collapses current execution failures to strings, but retains a
/// stable prefix for explicit guest panics.
fn extract_contract_panic_message(message: &str) -> Option<String> {
    const PREFIX: &str = "Smart contract panicked";

    let candidate_prefix = message.get(..PREFIX.len())?;
    if !candidate_prefix.eq_ignore_ascii_case(PREFIX) {
        return None;
    }

    match &message[PREFIX.len()..] {
        "" => Some(message.to_string()),
        rest if rest.starts_with(':') => {
            let panic_message = rest[1..].trim_start();
            Some(if panic_message.is_empty() {
                message.to_string()
            } else {
                panic_message.to_string()
            })
        }
        _ => None,
    }
}

/// Parse an RPC error returned by `method`. Causes whose meaning depends
/// on the method are mapped here; the rest by [`parse_rpc_error`].
fn parse_method_rpc_error(method: &str, error: &JsonRpcError) -> RpcError {
    // `UNSUPPORTED` is also an indexer cause, so only read these causes
    // as `RpcReceiptToTxError` on `EXPERIMENTAL_receipt_to_tx`.
    if method == "EXPERIMENTAL_receipt_to_tx"
        && let Some(cause) = &error.cause
        && let Some(receipt_to_tx) = parse_receipt_to_tx_error(&cause.name, cause.info.as_ref())
    {
        return RpcError::ReceiptToTx(receipt_to_tx);
    }
    parse_rpc_error(error)
}

/// Parse an RPC error into a specific error type.
fn parse_rpc_error(error: &JsonRpcError) -> RpcError {
    // First, check the direct cause field (NEAR RPC structured errors)
    if let Some(cause) = &error.cause {
        let cause_name = cause.name.as_str();
        let info = cause.info.as_ref();
        let data = &error.data;
        let (block_height, block_hash) = parse_error_block_context(info);
        let info_str = |key: &str| info.and_then(|i| i.get(key)).and_then(Value::as_str);
        let data_or_message = data
            .as_ref()
            .and_then(Value::as_str)
            .unwrap_or(&error.message);
        // nearcore uses `contract_account_id`; the other keys are lenient
        // fallbacks. The first key present wins.
        let contract_key = info
            .and_then(|i| {
                ["contract_account_id", "account_id", "contract_id"]
                    .into_iter()
                    .find_map(|key| i.get(key))
            })
            .and_then(Value::as_str);

        match cause_name {
            "UNKNOWN_ACCOUNT" => {
                if let Some(Ok(account_id)) = info_str("requested_account_id").map(str::parse) {
                    return RpcError::AccountNotFound {
                        account_id,
                        block_height,
                        block_hash,
                    };
                }
            }
            "UNINITIALIZED_ACCOUNT" => {
                // Every method that returns it (the `query` request types and
                // their `EXPERIMENTAL_*` forms) carries `requested_account_id`,
                // so there is nothing to patch in afterwards.
                if let Some(Ok(account_id)) = info_str("requested_account_id").map(str::parse) {
                    return RpcError::UninitializedAccount {
                        account_id,
                        block_height,
                        block_hash,
                    };
                }
            }
            "INVALID_ACCOUNT" => {
                let account_id = info_str("requested_account_id").unwrap_or("unknown");
                return RpcError::InvalidAccount {
                    account_id: account_id.to_string(),
                    block_height,
                    block_hash,
                };
            }
            "UNKNOWN_ACCESS_KEY" | "UNKNOWN_GAS_KEY" => {
                if let Some(public_key) = info_str("public_key").and_then(|k| k.parse().ok()) {
                    // nearcore's payload only carries the public key
                    // (`requested_account_id` is a legacy `query` extra);
                    // the typed helpers patch in the caller-known account.
                    // Fall back to "unknown".
                    let account_id = info_str("requested_account_id")
                        .and_then(|a| a.parse().ok())
                        .unwrap_or_else(unknown_account);
                    if cause_name == "UNKNOWN_GAS_KEY" {
                        return RpcError::GasKeyNotFound {
                            account_id,
                            public_key,
                            block_height,
                            block_hash,
                        };
                    }
                    return RpcError::AccessKeyNotFound {
                        account_id,
                        public_key,
                        block_height,
                        block_hash,
                    };
                }
            }
            "UNKNOWN_BLOCK" => {
                return RpcError::BlockNotFound(data_or_message.to_string());
            }
            "GARBAGE_COLLECTED_BLOCK" => {
                // A height-based `query` past the node's GC horizon
                // (`RpcQueryError::GarbageCollectedBlock`). Same remedy as
                // an unknown block (archival node), and equally
                // deterministic, so it must not land on the retryable
                // catch-all. nearcore fills `block_hash` with
                // `unwrap_or_default()` when the header is gone too, so
                // the all-zero hash is noise and is left out.
                let block_ref = match (block_height, block_hash) {
                    (Some(height), Some(hash)) if !hash.is_zero() => {
                        format!("#{height} ({hash})")
                    }
                    (Some(height), _) => format!("#{height}"),
                    (None, _) => data_or_message.to_string(),
                };
                return RpcError::BlockNotFound(block_ref);
            }
            "UNKNOWN_CHUNK" => {
                let chunk_ref = info_str("chunk_hash").unwrap_or(&error.message);
                return RpcError::ChunkNotFound(chunk_ref.to_string());
            }
            "UNKNOWN_EPOCH" => {
                return RpcError::EpochNotFound(data_or_message.to_string());
            }
            "UNKNOWN_TRANSACTION" => {
                // `RpcTransactionError::UnknownTransaction`. Without a
                // hash, fall through to the generic error rather than
                // inventing one.
                if let Some(hash) =
                    info_str("requested_transaction_hash").and_then(|h| h.parse().ok())
                {
                    return RpcError::TransactionNotFound(hash);
                }
            }
            "DOES_NOT_TRACK_SHARD" => {
                return RpcError::ShardNotTracked;
            }
            "UNKNOWN_RECEIPT" => {
                let receipt_id = info_str("receipt_id").unwrap_or("unknown");
                return RpcError::ReceiptNotFound(receipt_id.to_string());
            }
            "NO_CONTRACT_CODE" => {
                if let Ok(account_id) = contract_key.unwrap_or("unknown").parse() {
                    return RpcError::ContractNotDeployed {
                        account_id,
                        block_height,
                        block_hash,
                    };
                }
            }
            "NO_GLOBAL_CONTRACT_CODE" => {
                // The cause name is authoritative; the identifier parse is
                // best-effort so an unexpected shape can't demote this to a
                // generic error. `view_global_contract_code` patches in the
                // caller-known identifier anyway.
                let identifier = info
                    .and_then(|i| i.get("identifier"))
                    .and_then(|v| {
                        serde_json::from_value::<GlobalContractIdentifierView>(v.clone()).ok()
                    })
                    .unwrap_or_else(|| GlobalContractIdentifierView::AccountId(unknown_account()));
                return RpcError::GlobalContractNotFound {
                    identifier,
                    block_height,
                    block_hash,
                };
            }
            "EXTERNAL_CALL_REFUSED" => {
                // The cause name is authoritative: an error near-kit cannot
                // decode keeps the node's text instead of demoting this to a
                // generic error. `call_function` fills in the contract.
                let error = info
                    .and_then(|i| i.get("error"))
                    .and_then(|e| serde_json::from_value::<TxExecutionError>(e.clone()).ok());
                let logs = info
                    .and_then(|i| i.get("logs"))
                    .and_then(|l| serde_json::from_value::<Vec<String>>(l.clone()).ok())
                    .unwrap_or_default();
                let message = error
                    .as_ref()
                    .map(ToString::to_string)
                    .unwrap_or_else(|| data_or_message.to_string());
                return RpcError::ExternalCallRefused {
                    contract_id: unknown_account(),
                    error,
                    message,
                    logs,
                    block_height,
                    block_hash,
                };
            }
            "TOO_LARGE_CONTRACT_STATE" => {
                // Without a parseable account, fall through to the generic
                // error rather than inventing an account id.
                if let Some(account_id) = contract_key.and_then(|a| a.parse().ok()) {
                    return RpcError::ContractStateTooLarge {
                        account_id,
                        block_height,
                        block_hash,
                    };
                }
            }
            "CONTRACT_EXECUTION_ERROR" => {
                // Legacy `query` includes contract_id/method_name;
                // EXPERIMENTAL_call_function does not (the caller
                // already knows them). Fall back to "unknown".
                let contract_id = info_str("contract_id")
                    .and_then(|c| c.parse().ok())
                    .unwrap_or_else(unknown_account);
                let method_name = info_str("method_name").map(String::from);
                let function_call_error = parse_function_call_error(info);
                if let Some(specific_error) = function_call_error.as_ref().and_then(|error| {
                    classify_function_call_error(
                        error,
                        &contract_id,
                        method_name.as_deref(),
                        block_height,
                        block_hash,
                    )
                }) {
                    return specific_error;
                }

                // Legacy shape: no usable structured `vm_error`, only the
                // Debug rendering of the error in `data` (or in the legacy
                // `query` endpoint's `vm_error` string).
                let legacy_messages = [data.as_ref().and_then(Value::as_str), info_str("vm_error")];
                if let Some(specific_error) =
                    legacy_messages.into_iter().flatten().find_map(|message| {
                        classify_legacy_function_call_error(
                            message,
                            &contract_id,
                            method_name.as_deref(),
                            block_height,
                            block_hash,
                        )
                    })
                {
                    return specific_error;
                }

                let message = data
                    .as_ref()
                    .and_then(Value::as_str)
                    .map(String::from)
                    .or_else(|| function_call_error.as_ref().map(ToString::to_string))
                    .or_else(|| {
                        // EXPERIMENTAL endpoint: use vm_error as fallback
                        // when data isn't a string
                        info.and_then(|i| i.get("vm_error")).map(|v| v.to_string())
                    })
                    .unwrap_or_else(|| error.message.clone());
                return RpcError::ContractExecution {
                    contract_id,
                    method_name,
                    message,
                    block_height,
                    block_hash,
                };
            }
            "UNAVAILABLE_SHARD" => {
                return RpcError::ShardUnavailable(error.message.clone());
            }
            "NO_SYNCED_BLOCKS" | "NOT_SYNCED_YET" => {
                return RpcError::NodeNotSynced(error.message.clone());
            }
            "INVALID_SHARD_ID" => {
                let shard_id = info
                    .and_then(|i| i.get("shard_id"))
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| "unknown".to_string());
                return RpcError::InvalidShardId(shard_id);
            }
            "INVALID_TRANSACTION" => {
                return RpcError::invalid_tx(&error.message, data.clone());
            }
            "TIMEOUT_ERROR" => {
                let transaction_hash = info_str("transaction_hash").and_then(|h| h.parse().ok());
                return RpcError::Timeout {
                    message: error.message.clone(),
                    transaction_hash,
                    cause: info.and_then(parse_timeout_cause),
                };
            }
            "PARSE_ERROR" => {
                return RpcError::ParseError(error.message.clone());
            }
            "INTERNAL_ERROR" => {
                return RpcError::InternalError(error.message.clone());
            }
            "TOO_MANY_ACCESS_KEYS" => {
                // Both fields are required; without them fall through to the
                // generic error rather than inventing an account id or cap.
                let account_id = info_str("requested_account_id").and_then(|a| a.parse().ok());
                let limit = info
                    .and_then(|i| i.get("limit"))
                    .and_then(serde_json::Value::as_u64)
                    .and_then(|l| u32::try_from(l).ok());
                if let (Some(account_id), Some(limit)) = (account_id, limit) {
                    return RpcError::TooManyAccessKeys {
                        account_id,
                        limit,
                        block_height,
                        block_hash,
                    };
                }
            }
            _ => {}
        }
    }

    // Fallback: check for string error messages in data field
    if let Some(data) = &error.data
        && let Some(error_str) = data.as_str()
        && error_str.contains("does not exist")
    {
        // Try to extract account ID from error message
        // Format: "account X does not exist while viewing"
        if let Some(start) = error_str.strip_prefix("account ")
            && let Some(account_str) = start.split_whitespace().next()
            && let Ok(account_id) = account_str.parse()
        {
            return RpcError::AccountNotFound {
                account_id,
                block_height: None,
                block_hash: None,
            };
        }
    }

    // nearcore's text for `UNINITIALIZED_ACCOUNT`, for a response that lost
    // its `cause`: without a cause, a -32000 error would be retried.
    if let Some(account_str) = error
        .data
        .as_ref()
        .and_then(Value::as_str)
        .and_then(|data| data.strip_prefix("account "))
        .and_then(|rest| rest.strip_suffix(" exists but is not initialized"))
        && let Ok(account_id) = account_str.parse()
    {
        return RpcError::UninitializedAccount {
            account_id,
            block_height: None,
            block_hash: None,
        };
    }

    RpcError::Rpc {
        code: error.code,
        message: error.message.clone(),
        data: error.data.clone(),
        cause: error.cause.as_ref().map(|cause| cause.name.clone()),
        info: error.cause.as_ref().and_then(|cause| cause.info.clone()),
    }
}

/// Response from EXPERIMENTAL_call_function.
/// Errors are returned through the JSON-RPC error envelope, so no `error`
/// field is needed here.
#[derive(Debug, Deserialize)]
struct CallFunctionResponse {
    result: Vec<u8>,
    #[serde(default)]
    logs: Vec<String>,
    block_height: u64,
    block_hash: CryptoHash,
}

/// Low-level JSON-RPC client for NEAR.
///
/// A client talks to one [`RpcEndpoint`] and, optionally, to
/// [fallbacks](crate::NearBuilder::fallback) it tries when that one fails
/// with a retryable error; see [`request`](Self::request). Configure it on a
/// [`NearBuilder`](crate::NearBuilder) and reach it through
/// [`Near::rpc`](crate::Near::rpc).
pub struct RpcClient {
    /// The primary endpoint, then the fallbacks in the order they were added.
    /// Never empty.
    endpoints: Vec<RpcEndpoint>,
    transport: Arc<dyn RpcTransport>,
    retry_config: RetryConfig,
    request_id: AtomicU64,
}

// Keep the public, structured RPC errors directly matchable. Their account/key
// and block context can exceed Clippy's size threshold; boxing these return
// values would change the low-level API for a cold error path.
#[allow(clippy::result_large_err)]
impl RpcClient {
    /// Page size [`RpcClient::view_state_all`] uses when asked for `0`.
    ///
    /// This is nearcore's `MAX_VIEW_STATE_PAGE_ITEMS`; the node also caps every
    /// page at ~50 KB of state, so the exact value rarely matters. What does
    /// matter is that a `limit` is always sent: nearcore only treats a
    /// `view_state` query as paginated when `limit` or `after_key` is present,
    /// and only paginated queries are exempt from the `TOO_LARGE_CONTRACT_STATE`
    /// size gate.
    pub(crate) const DEFAULT_VIEW_STATE_PAGE_SIZE: u32 = 10_000;

    /// Page size [`RpcClient::view_access_key_list`] requests per round trip.
    ///
    /// This is nearcore's default `view_access_keys_limit`. The node clamps a
    /// larger `limit` down to its configured cap, so asking for more would not
    /// save round trips. What matters is that a `limit` is always sent:
    /// nearcore only treats a `view_access_key_list` request as paginated when
    /// `limit` or `after_key` is present, and an unpaginated request for an
    /// account with more keys than the cap fails with
    /// [`RpcError::TooManyAccessKeys`] instead of returning the list.
    pub(crate) const DEFAULT_VIEW_ACCESS_KEYS_PAGE_SIZE: NonZeroU32 = NonZeroU32::new(100).unwrap();

    /// A client for `endpoint` over the target's default transport, with the
    /// default retries.
    #[cfg(test)]
    pub(crate) fn new(endpoint: impl Into<RpcEndpoint>) -> Self {
        Self::with_transport_and_retry_config(
            endpoint,
            transport::default_transport(),
            RetryConfig::default(),
        )
    }

    /// A client for `endpoint` over `transport`. [`NearBuilder::build`]
    /// builds every public client through this.
    ///
    /// [`NearBuilder::build`]: super::NearBuilder::build
    pub(crate) fn with_transport_and_retry_config(
        endpoint: impl Into<RpcEndpoint>,
        transport: Arc<dyn RpcTransport>,
        retry_config: RetryConfig,
    ) -> Self {
        Self {
            endpoints: vec![endpoint.into()],
            transport,
            retry_config,
            request_id: AtomicU64::new(0),
        }
    }

    /// Add `endpoint` as a fallback; see
    /// [`NearBuilder::fallback`](super::NearBuilder::fallback).
    #[must_use]
    pub(crate) fn fallback(mut self, endpoint: impl Into<RpcEndpoint>) -> Self {
        self.endpoints.push(endpoint.into());
        self
    }

    /// Replace the retry configuration.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn retry_config(mut self, retry_config: RetryConfig) -> Self {
        self.retry_config = retry_config;
        self
    }

    /// The primary endpoint's URL.
    #[cfg(test)]
    pub(crate) fn url(&self) -> &str {
        &self.endpoints[0].url
    }

    /// The endpoints this client sends to: the primary first, then the
    /// [fallbacks](super::NearBuilder::fallback) in the order they were
    /// added. Never empty.
    ///
    /// ```rust
    /// use near_kit::Near;
    ///
    /// let near = Near::testnet().fallback("https://rpc.testnet.near.org").build();
    /// assert_eq!(near.rpc().endpoints()[0].url(), "https://test.rpc.fastnear.com");
    /// assert_eq!(near.rpc().endpoints().len(), 2);
    /// ```
    pub fn endpoints(&self) -> &[RpcEndpoint] {
        &self.endpoints
    }

    /// Make a raw RPC call with retries.
    ///
    /// Transient failures ([`RpcError::is_retryable`]) are retried according
    /// to the client's [`RetryConfig`], moving through the
    /// [fallback endpoints](super::NearBuilder::fallback) first: each call starts at the
    /// primary, a retryable error moves on to the next endpoint at once, and
    /// the backoff delay comes only after every endpoint has failed. When
    /// every round has failed, the last error is returned. Any other error is
    /// returned at once. `sandbox_fast_forward` is never retried or sent to a
    /// fallback, since it is not idempotent, nor is
    /// [`send_external_call`](Self::send_external_call).
    pub async fn request<P: Serialize, R: DeserializeOwned>(
        &self,
        method: &str,
        params: P,
    ) -> Result<R, RpcError> {
        self.request_with(method, params, is_idempotent(method))
            .await
    }

    /// [`request`](Self::request), sent once to the primary endpoint when
    /// `repeatable` is false.
    #[cfg_attr(feature = "tracing", tracing::instrument(name = "request", skip(self, params), fields(rpc.method = method, rpc.url = %redact_url(&self.endpoints[0].url))))]
    async fn request_with<P: Serialize, R: DeserializeOwned>(
        &self,
        method: &str,
        params: P,
        repeatable: bool,
    ) -> Result<R, RpcError> {
        let max_retries = self.retry_config.max_retries;
        let mut round: u32 = 0;

        loop {
            for (index, endpoint) in self.endpoints.iter().enumerate() {
                let request_id = self.request_id.fetch_add(1, Ordering::Relaxed);

                let request = JsonRpcRequest {
                    jsonrpc: "2.0",
                    id: request_id,
                    method,
                    params: &params,
                };

                let e = match self.try_request::<R>(endpoint, &request).await {
                    Ok(result) => return Ok(result),
                    Err(e) => e,
                };
                let last_endpoint = index + 1 == self.endpoints.len();
                if !(repeatable && e.is_retryable()) || (last_endpoint && round >= max_retries) {
                    // DEBUG, not ERROR: the error is returned to the caller,
                    // who decides whether it is worth reporting. Only the
                    // variant is logged — the typed helpers may still patch
                    // caller-known context (contract, method, ...) into it,
                    // so its `Display` text can be misleading here.
                    trace::debug!(
                        endpoint = %redact_url(&endpoint.url),
                        round = u64::from(round) + 1,
                        error.kind = e.variant_name(),
                        "RPC request failed"
                    );
                    return Err(e);
                }
                // DEBUG, not WARN: the retry is routine and the caller sees
                // the final outcome either way. Retryable variants are never
                // enriched downstream, so `Display` is accurate.
                if !last_endpoint {
                    trace::debug!(
                        attempt = self.attempt_number(round, index),
                        max_attempts = self.attempt_number(max_retries, self.endpoints.len() - 1),
                        round = u64::from(round) + 1,
                        endpoint = %redact_url(&endpoint.url),
                        error = %e,
                        "RPC request failed, trying the next endpoint"
                    );
                    continue;
                }
                let delay = retry_delay_ms(&self.retry_config, round);
                trace::debug!(
                    attempt = self.attempt_number(round, index),
                    max_attempts = self.attempt_number(max_retries, self.endpoints.len() - 1),
                    round = u64::from(round) + 1,
                    endpoint = %redact_url(&endpoint.url),
                    delay_ms = delay,
                    error = %e,
                    "RPC request failed, retrying"
                );
                async_sleep(Duration::from_millis(delay)).await;
                round += 1;
            }
        }
    }

    /// The 1-based number of the attempt at endpoint `index` in round `round`
    /// (0-based), counting every endpoint's attempts; saturates.
    #[cfg(feature = "tracing")]
    fn attempt_number(&self, round: u32, index: usize) -> u64 {
        let endpoints = self.endpoints.len() as u64;
        u64::from(round)
            .saturating_mul(endpoints)
            .saturating_add(index as u64 + 1)
    }

    /// Single attempt to make an RPC call to `endpoint`.
    async fn try_request<R: DeserializeOwned>(
        &self,
        endpoint: &RpcEndpoint,
        request: &JsonRpcRequest<'_, impl Serialize>,
    ) -> Result<R, RpcError> {
        // Gated on the feature (not routed through `crate::trace`) because the
        // no-op macros would leave `json` unused.
        #[cfg(feature = "tracing")]
        if tracing::enabled!(tracing::Level::TRACE)
            && let Ok(json) = serde_json::to_string(request)
        {
            tracing::trace!(payload = %json, "RPC request");
        }

        let request_body = serde_json::to_vec(request).map_err(RpcError::Json)?;
        let response = self
            .transport
            .post_json(&endpoint.url, &endpoint.headers, request_body)
            .await?;

        let status = response.status;
        // Lossy decode matches what reqwest's `text()` did here before the
        // transport seam: the RPC's JSON bodies are UTF-8, and anything mangled
        // by a proxy fails in the JSON parse below with the payload visible.
        let body = String::from_utf8_lossy(&response.body);

        trace::trace!(payload = %body, "RPC response");

        if !(200..300).contains(&status) {
            // nearcore returns non-2xx (e.g. 422 UNKNOWN_BLOCK, 408 TIMEOUT_ERROR) with
            // a well-formed JSON-RPC error body — try to decode that first so callers
            // get typed variants instead of an opaque Network error. Falls back to the
            // original Network error for non-JSON bodies (HTML error pages, etc.).
            if let Ok(parsed) = serde_json::from_str::<JsonRpcResponse>(&body)
                && let Some(error) = parsed.error
            {
                let parsed_err = parse_method_rpc_error(request.method, &error);
                return Err(preserve_http_retry_classification(
                    parsed_err, status, &body,
                ));
            }
            let retryable = is_retryable_status(status);
            return Err(RpcError::network(
                format!("HTTP {}: {}", status, body),
                Some(status),
                retryable,
            ));
        }

        let rpc_response: JsonRpcResponse = serde_json::from_str(&body).map_err(RpcError::Json)?;

        if let Some(error) = rpc_response.error {
            return Err(parse_method_rpc_error(request.method, &error));
        }

        if rpc_response.id.is_none() {
            return Err(RpcError::Json(serde::de::Error::custom(
                "JSON-RPC result without a numeric `id`",
            )));
        }

        let result_value = rpc_response
            .result
            .ok_or_else(|| RpcError::InvalidResponse("Missing result in response".to_string()))?;

        // NEAR's `query` endpoint sometimes returns errors inside the result
        // object (with an "error" field) instead of in the JSON-RPC error
        // envelope. Only check for this on the `query` method to avoid
        // misclassifying legitimate results from other methods.
        if request.method == "query"
            && let Some(error_str) = result_value.get("error").and_then(|e| e.as_str())
        {
            let synthetic = JsonRpcError {
                // Use -32600 (Invalid Request) rather than -32000 (Server Error)
                // so deterministic failures don't get retried.
                code: -32600,
                message: error_str.to_string(),
                data: Some(serde_json::Value::String(error_str.to_string())),
                cause: None,
                name: None,
            };
            return Err(parse_rpc_error(&synthetic));
        }

        serde_json::from_value(result_value).map_err(RpcError::Json)
    }

    /// View account information.
    #[cfg_attr(feature = "tracing", tracing::instrument(skip(self, block), fields(%account_id)))]
    pub async fn view_account(
        &self,
        account_id: &AccountIdRef,
        block: impl Into<BlockReference>,
    ) -> Result<AccountView, RpcError> {
        let params = with_block(
            serde_json::json!({
                "account_id": account_id.to_string(),
            }),
            block.into(),
        );
        self.request("EXPERIMENTAL_view_account", params).await
    }

    /// View access key information.
    #[cfg_attr(feature = "tracing", tracing::instrument(skip(self, block), fields(%account_id, %public_key)))]
    pub async fn view_access_key(
        &self,
        account_id: &AccountIdRef,
        public_key: &PublicKey,
        block: impl Into<BlockReference>,
    ) -> Result<AccessKeyView, RpcError> {
        let params = with_block(
            serde_json::json!({
                "account_id": account_id.to_string(),
                "public_key": public_key.to_string(),
            }),
            block.into(),
        );
        self.request("EXPERIMENTAL_view_access_key", params)
            .await
            .map_err(|mut e| {
                // The EXPERIMENTAL endpoint's UNKNOWN_ACCESS_KEY error omits
                // the account_id from its info payload.
                if let RpcError::AccessKeyNotFound { account_id: id, .. } = &mut e {
                    *id = account_id.to_owned();
                }
                e
            })
    }

    /// View all access keys for an account, transparently following pagination.
    ///
    /// Every request sends a `limit` of 100, so it never hits the node's
    /// [`RpcError::TooManyAccessKeys`] cap, and it follows the
    /// [`last_key`](AccessKeyListView::last_key) cursor with `after_key` until
    /// the node reports no more keys. It also stops on an empty page or a page
    /// that hands back the cursor it was asked from, so a node that doesn't
    /// move the cursor on can't loop it forever.
    ///
    /// The first page is read at `block`; every later page is pinned to that
    /// page's `block_hash`, so a moving reference (`Final`/`Optimistic`) cannot
    /// drift between pages and drop or duplicate keys. The returned view holds
    /// every key, `last_key: None`, and the first page's block fields.
    ///
    /// Use [`RpcClient::view_access_key_list_page`] to drive the cursor
    /// yourself.
    ///
    /// For an account that does not exist, nodes from nearcore 2.15 return
    /// [`RpcError::AccountNotFound`]; older nodes return an empty list.
    #[cfg_attr(feature = "tracing", tracing::instrument(skip(self, block), fields(%account_id)))]
    pub async fn view_access_key_list(
        &self,
        account_id: &AccountIdRef,
        block: impl Into<BlockReference>,
    ) -> Result<AccessKeyListView, RpcError> {
        let block = block.into();
        let limit = Self::DEFAULT_VIEW_ACCESS_KEYS_PAGE_SIZE;
        let mut list = self
            .view_access_key_list_page(account_id, None, Some(limit), block)
            .await?;
        let pinned = BlockReference::Hash(list.block_hash);
        while let Some(cursor) = list.last_key.take() {
            let page = self
                .view_access_key_list_page(account_id, Some(&cursor), Some(limit), pinned)
                .await?;
            let stalled = page.keys.is_empty() || page.last_key.as_ref() == Some(&cursor);
            list.keys.extend(page.keys);
            if !stalled {
                list.last_key = page.last_key;
            }
        }
        Ok(list)
    }

    /// View a single page of an account's access keys.
    ///
    /// `after_key` is the continuation cursor from a previous page's
    /// [`last_key`](AccessKeyListView::last_key) (the listing resumes strictly
    /// after it) and `limit` caps the number of keys returned; the node clamps
    /// it to its own cap (100 by default). When the result's `last_key` is
    /// `Some`, more keys remain — call again with `after_key = last_key`.
    ///
    /// Pin every follow-up page to the first page's `block_hash`. A moving
    /// reference (`Final`/`Optimistic`) re-resolves on every request, so keys
    /// added or deleted between pages can be duplicated or skipped when the
    /// cursor is applied to a different snapshot.
    ///
    /// A request with neither `after_key` nor `limit` is *unpaginated*: the
    /// node returns the whole list only if it fits under the cap, and fails
    /// with [`RpcError::TooManyAccessKeys`] otherwise. Prefer
    /// [`RpcClient::view_access_key_list`] to collect every key without
    /// managing the cursor yourself.
    ///
    /// This uses the stabilized `query` RPC shape with
    /// `request_type: "view_access_key_list"` (like [`view_state`](Self::view_state)):
    /// unlike `EXPERIMENTAL_view_access_key_list`, it reports the cap as a
    /// structured `TOO_MANY_ACCESS_KEYS` error rather than a generic
    /// `INTERNAL_ERROR`.
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// # use std::num::NonZeroU32;
    /// # use near_kit::AccountId;
    /// # use near_kit::rpc::{BlockReference, RpcClient, RpcError};
    /// # async fn example(rpc: &RpcClient, account: &AccountId) -> Result<(), RpcError> {
    /// let page_size = NonZeroU32::new(50);
    /// let mut page = rpc
    ///     .view_access_key_list_page(account, None, page_size, BlockReference::default())
    ///     .await?;
    /// // Later pages read the snapshot the first page was taken at.
    /// let snapshot = BlockReference::Hash(page.block_hash);
    /// let mut keys = page.keys;
    /// while let Some(cursor) = page.last_key {
    ///     page = rpc
    ///         .view_access_key_list_page(account, Some(&cursor), page_size, snapshot)
    ///         .await?;
    ///     keys.extend(page.keys);
    /// }
    /// # Ok(())
    /// # }
    /// ```
    #[cfg_attr(feature = "tracing", tracing::instrument(skip(self, after_key, block), fields(%account_id)))]
    pub async fn view_access_key_list_page(
        &self,
        account_id: &AccountIdRef,
        after_key: Option<&PublicKeyHandle>,
        limit: Option<NonZeroU32>,
        block: impl Into<BlockReference>,
    ) -> Result<AccessKeyListView, RpcError> {
        let mut params = with_block(
            serde_json::json!({
                "request_type": "view_access_key_list",
                "account_id": account_id.to_string(),
            }),
            block.into(),
        );
        if let Some(after) = after_key {
            params["after_key"] = after.to_string().into();
        }
        if let Some(limit) = limit {
            params["limit"] = limit.get().into();
        }
        self.request("query", params).await
    }

    /// View the parallel nonces assigned to a gas key.
    ///
    /// This uses the stabilized `query` RPC shape with
    /// `request_type: "view_gas_key_nonces"`.
    #[cfg_attr(feature = "tracing", tracing::instrument(skip(self, block), fields(%account_id, %public_key)))]
    pub async fn view_gas_key_nonces(
        &self,
        account_id: &AccountIdRef,
        public_key: &PublicKey,
        block: impl Into<BlockReference>,
    ) -> Result<GasKeyNoncesView, RpcError> {
        let params = with_block(
            serde_json::json!({
                "request_type": "view_gas_key_nonces",
                "account_id": account_id.to_string(),
                "public_key": public_key.to_string(),
            }),
            block.into(),
        );
        self.request("query", params).await.map_err(|mut e| {
            // UNKNOWN_GAS_KEY's payload omits the account.
            if let RpcError::GasKeyNotFound { account_id: id, .. } = &mut e {
                *id = account_id.to_owned();
            }
            e
        })
    }

    /// Call a view function on a contract.
    #[cfg_attr(feature = "tracing", tracing::instrument(skip(self, args, block), fields(contract_id = %account_id, method = method_name)))]
    pub async fn view_function(
        &self,
        account_id: &AccountIdRef,
        method_name: &str,
        args: &[u8],
        block: impl Into<BlockReference>,
    ) -> Result<ViewFunctionResult, RpcError> {
        self.call_function(account_id, method_name, args, None, block.into())
            .await
    }

    /// Run `method_name` through `EXPERIMENTAL_call_function`, with a
    /// universal state init if there is one.
    ///
    /// The endpoint's errors leave out the contract and the method, which
    /// the caller knows, so they are filled in here.
    async fn call_function(
        &self,
        account_id: &AccountIdRef,
        method_name: &str,
        args: &[u8],
        state_init: Option<&RawStateInit>,
        block: BlockReference,
    ) -> Result<ViewFunctionResult, RpcError> {
        let mut params = serde_json::json!({
            "account_id": account_id.to_string(),
            "method_name": method_name,
            "args_base64": STANDARD.encode(args),
        });
        if let Some(state_init) = state_init {
            params["state_init"] =
                serde_json::json!({ "universal": STANDARD.encode(&state_init.0) });
        }
        let response: CallFunctionResponse = self
            .request("EXPERIMENTAL_call_function", with_block(params, block))
            .await
            .map_err(|mut e| {
                match &mut e {
                    RpcError::ContractExecution {
                        contract_id,
                        method_name: method,
                        ..
                    } => {
                        *contract_id = account_id.to_owned();
                        *method = Some(method_name.to_string());
                    }
                    RpcError::MethodNotFound {
                        contract_id,
                        method_name: method,
                        ..
                    } => {
                        *contract_id = account_id.to_owned();
                        *method = method_name.to_string();
                    }
                    RpcError::ExternalCallRefused { contract_id, .. } => {
                        *contract_id = account_id.to_owned();
                    }
                    _ => {}
                }
                e
            })?;
        Ok(
            ViewFunctionResult::new(response.result, response.block_height, response.block_hash)
                .with_logs(response.logs),
        )
    }

    /// View the WASM code deployed on an account.
    ///
    /// Uses the stabilized `query` RPC shape with `request_type: "view_code"`.
    #[cfg_attr(feature = "tracing", tracing::instrument(skip(self, block), fields(%account_id)))]
    pub async fn view_code(
        &self,
        account_id: &AccountIdRef,
        block: impl Into<BlockReference>,
    ) -> Result<ContractCodeView, RpcError> {
        let params = with_block(
            serde_json::json!({
                "request_type": "view_code",
                "account_id": account_id.to_string(),
            }),
            block.into(),
        );
        self.request("query", params).await
    }

    /// View a global contract's WASM code.
    ///
    /// Picks the request type from the identifier kind:
    /// `view_global_contract_code` for code-hash identifiers,
    /// `view_global_contract_code_by_account_id` for publisher accounts.
    #[cfg_attr(feature = "tracing", tracing::instrument(skip(self, id, block), fields(id = tracing::field::Empty)))]
    pub async fn view_global_contract_code(
        &self,
        id: impl Into<GlobalContractId>,
        block: impl Into<BlockReference>,
    ) -> Result<ContractCodeView, RpcError> {
        let id = id.into();
        trace::Span::current().record("id", trace::field::debug(&id));
        let params = match &id {
            GlobalContractId::CodeHash(hash) => serde_json::json!({
                "request_type": "view_global_contract_code",
                "code_hash": CryptoHash::from_bytes(*hash).to_string(),
            }),
            GlobalContractId::AccountId(account_id) => serde_json::json!({
                "request_type": "view_global_contract_code_by_account_id",
                "account_id": account_id.to_string(),
            }),
        };
        self.request("query", with_block(params, block.into()))
            .await
            .map_err(|mut e| {
                // Replace the error's best-effort identifier with the one the
                // caller asked for, so it stays accurate whatever the node's
                // serialization shape.
                if let RpcError::GlobalContractNotFound { identifier, .. } = &mut e {
                    *identifier = match &id {
                        GlobalContractId::CodeHash(hash) => {
                            GlobalContractIdentifierView::CodeHash(CryptoHash::from_bytes(*hash))
                        }
                        GlobalContractId::AccountId(account_id) => {
                            GlobalContractIdentifierView::AccountId(account_id.clone())
                        }
                    };
                }
                e
            })
    }

    /// View a single page of a contract's state (raw key/value trie entries).
    ///
    /// Only entries whose key starts with `prefix` are returned (pass an empty
    /// slice for all keys). `after_key` is the continuation cursor from a
    /// previous page's [`ViewStateResult::last_key`], and `limit` caps the
    /// number of entries returned. When the result's `last_key` is `Some`, more
    /// entries remain — call again with `after_key = last_key`.
    ///
    /// Prefer [`RpcClient::view_state_all`] to collect every entry without
    /// managing the cursor yourself.
    #[cfg_attr(feature = "tracing", tracing::instrument(skip(self, prefix, after_key, block), fields(%account_id)))]
    pub async fn view_state(
        &self,
        account_id: &AccountIdRef,
        prefix: &[u8],
        after_key: Option<&[u8]>,
        limit: Option<u32>,
        block: impl Into<BlockReference>,
    ) -> Result<ViewStateResult, RpcError> {
        let mut params = with_block(
            serde_json::json!({
                "request_type": "view_state",
                "account_id": account_id.to_string(),
                "prefix_base64": STANDARD.encode(prefix),
            }),
            block.into(),
        );
        if let Some(after) = after_key {
            params["after_key_base64"] = STANDARD.encode(after).into();
        }
        // nearcore requires a non-zero limit; omit it otherwise.
        if let Some(limit) = limit.filter(|&l| l > 0) {
            params["limit"] = limit.into();
        }
        self.request("query", params).await
    }

    /// Read a contract's entire state, transparently following pagination.
    ///
    /// Repeatedly calls [`RpcClient::view_state`] with `page_size` per request,
    /// following the `last_key` cursor until the node reports no more entries,
    /// and returns all matching [`StateItem`](crate::rpc::StateItem)s as a
    /// [`ViewStateAllResult`] together with the `block_height`/`block_hash`
    /// the state was read at. Pass an empty `prefix` for the whole state.
    /// `page_size` of `0` means the default page size, 10,000 entries
    /// (nearcore's `MAX_VIEW_STATE_PAGE_ITEMS`).
    ///
    /// Every request sends a positive `limit`, so large states don't fail
    /// with [`RpcError::ContractStateTooLarge`]. Use [`RpcClient::view_state`]
    /// with `limit: None` for the unpaginated one-shot query.
    ///
    /// The first page is read at `block`; every later page is pinned to the
    /// `block_hash` that first page reports, so the result is a consistent
    /// snapshot of exactly one block even when `block` is a moving reference
    /// (a finality, a height that could still be reorganized, or a sync
    /// checkpoint). The returned block fields identify that snapshot.
    #[cfg_attr(feature = "tracing", tracing::instrument(skip(self, prefix, block), fields(%account_id)))]
    pub async fn view_state_all(
        &self,
        account_id: &AccountIdRef,
        prefix: &[u8],
        page_size: u32,
        block: impl Into<BlockReference>,
    ) -> Result<ViewStateAllResult, RpcError> {
        let block = block.into();
        let limit = if page_size > 0 {
            page_size
        } else {
            Self::DEFAULT_VIEW_STATE_PAGE_SIZE
        };
        // Read the first page at the caller's reference, then pin every later
        // page to the concrete block hash it reports. A moving reference
        // (`final`/`optimistic`, a height near the tip that can still be
        // reorganized, `earliest_available`) could otherwise resolve to a
        // different block between pages, dropping or duplicating entries
        // across the cursor and leaving the reported block describing only
        // part of the result.
        let first = self
            .view_state(account_id, prefix, None, Some(limit), block)
            .await?;
        let block_height = first.block_height;
        let block_hash = first.block_hash;
        let pinned = BlockReference::Hash(block_hash);
        let mut values = first.values;
        let mut after_key = first.last_key;
        while let Some(cursor) = after_key {
            let page = self
                .view_state(account_id, prefix, Some(&cursor), Some(limit), pinned)
                .await?;
            values.extend(page.values);
            after_key = page.last_key;
        }
        Ok(ViewStateAllResult::new(values, block_height, block_hash))
    }

    /// Get block information.
    #[cfg_attr(feature = "tracing", tracing::instrument(skip(self, block)))]
    pub async fn block(&self, block: impl Into<BlockReference>) -> Result<BlockView, RpcError> {
        self.request("block", block_params(&block.into())).await
    }

    /// Get node status.
    #[cfg_attr(feature = "tracing", tracing::instrument(skip(self)))]
    pub async fn status(&self) -> Result<StatusResponse, RpcError> {
        self.request("status", serde_json::json!([])).await
    }

    /// Get current gas price.
    #[cfg_attr(feature = "tracing", tracing::instrument(skip(self)))]
    pub async fn gas_price(&self, block_hash: Option<&CryptoHash>) -> Result<GasPrice, RpcError> {
        let params = serde_json::json!([block_hash.map(ToString::to_string)]);
        self.request("gas_price", params).await
    }

    /// Get validator information for an epoch.
    ///
    /// Pass `None` for the latest epoch, or a block height/hash to query a
    /// specific epoch. Finality and sync-checkpoint variants are treated as
    /// latest (the `validators` RPC accepts only `block_id` or `null`).
    #[cfg_attr(feature = "tracing", tracing::instrument(skip(self)))]
    pub async fn validators(
        &self,
        block: Option<BlockReference>,
    ) -> Result<EpochValidatorInfo, RpcError> {
        let params = serde_json::json!([block_id_or_null(block.as_ref())]);
        self.request("validators", params).await
    }

    /// Send a signed transaction, a
    /// [`SignedTransaction`](crate::protocol::SignedTransaction) or a
    /// [`SignedTransactionV1`] (a gas key signs only the V1 form).
    ///
    /// The transaction is copied once, into a `SignedTransactionV1`; a V0
    /// one encodes to the same bytes and hash either way.
    pub async fn send_tx<T>(
        &self,
        signed_tx: &T,
        wait_until: TxExecutionStatus,
    ) -> Result<RpcTransactionResponse, RpcError>
    where
        T: Clone + Into<SignedTransactionV1>,
    {
        self.send_versioned_tx(&signed_tx.clone().into(), wait_until)
            .await
    }

    /// [`send_tx`](Self::send_tx) without the copy, for callers that own
    /// the transaction.
    #[cfg_attr(feature = "tracing", tracing::instrument(name = "send_tx", skip(self, signed_tx), fields(
        tx_hash = tracing::field::Empty,
        sender = %signed_tx.transaction.signer_id(),
        receiver = %signed_tx.transaction.receiver_id(),
        ?wait_until,
    )))]
    pub(crate) async fn send_versioned_tx(
        &self,
        signed_tx: &SignedTransactionV1,
        wait_until: TxExecutionStatus,
    ) -> Result<RpcTransactionResponse, RpcError> {
        let tx_hash = signed_tx.get_hash();
        trace::Span::current().record("tx_hash", trace::field::display(&tx_hash));
        let params = serde_json::json!({
            "signed_tx_base64": signed_tx.to_base64(),
            "wait_until": wait_until.as_str(),
        });
        let mut response: RpcTransactionResponse = self
            .request("send_tx", params)
            .await
            .map_err(|e| with_timeout_tx_hash(e, tx_hash))?;
        response.transaction_hash = tx_hash;
        Ok(response)
    }

    /// Send an external call ([NEP-667], nearcore 2.15+) through `send_tx`
    /// and wait for `wait_until`.
    ///
    /// The request is sent once, to the primary endpoint, whatever the
    /// [`RetryConfig`]: a node cannot tell a repeat of an unsigned call from
    /// a new one until the first copy is final, so a second send may be
    /// included again as another copy.
    ///
    /// At [`TxExecutionStatus::None`] the node answers before the call is
    /// included, with no outcome, and `transaction_hash` is all zeros. From
    /// `Included` on, the outcome is the copy's, and `transaction_hash` is
    /// the copy's id: the call's
    /// [`unique_id`](crate::protocol::ExternalCall::unique_id) at the height
    /// of the block that includes it. A copy the contract refused has a
    /// failed transaction outcome. A contract that refuses the call usually
    /// leaves no copy, as chunk producers run the call first, so a send that
    /// waits times out ([`RpcError::Timeout`]); dry-run it with
    /// [`view_external_call`](Self::view_external_call) to see why. A
    /// missing contract fails at once with [`RpcError::InvalidTx`], and so
    /// does an encoding longer than the protocol's `max_call_size`
    /// (`TransactionSizeExceeded`). A node before nearcore 2.15 cannot parse
    /// the request: [`RpcError::ParseError`].
    ///
    /// On a timeout whose cause is [`TimeoutCause::Pending`] with an
    /// outcome, `transaction_hash` is that copy's unique id; wait on it with
    /// [`tx_status`](Self::tx_status), with the contract as the sender.
    ///
    /// # Finding a copy after a failed send
    ///
    /// When a send fails without saying whether the node took the call (a
    /// timeout, a dropped connection), don't send it again: look for its
    /// copy first. Read the final head before the send; a copy is included
    /// above it. Then, once each height is final, ask for the call's unique
    /// id at that height, with the contract as the sender, at
    /// [`TxExecutionStatus::None`]: [`RpcError::TransactionNotFound`] means
    /// there is no copy there. (At a wait level the node waits for an id it
    /// hasn't seen and times out instead.) Wait on a copy you find with
    /// another `tx_status`. A copy the contract refused has a failed
    /// transaction outcome, and doesn't rule out an accepted copy at a later
    /// height, so keep probing past it. Stop at the payload's expiry. A
    /// contract that must run a payload at most once should still record a
    /// nonce.
    ///
    /// Each request goes to whichever endpoint answers it, so with
    /// [fallbacks](super::NearBuilder::fallback) the final head can come from
    /// a fallback that is ahead of a lagging primary, and the primary's miss
    /// at that height is no miss at all. When a miss must be certain, probe
    /// through a client with one endpoint, such as
    /// `Near::custom(url, near.chain_id()).build()`.
    ///
    /// ```rust,no_run
    /// use near_kit::Near;
    /// use near_kit::protocol::ExternalCall;
    /// use near_kit::rpc::{
    ///     ExecutionStatus, Finality, FinalExecutionOutcome, RpcError, TxExecutionStatus,
    /// };
    ///
    /// /// The first accepted copy at `heights`, else the earliest refused one.
    /// async fn find_copy(
    ///     near: &Near,
    ///     call: &ExternalCall,
    ///     heights: std::ops::RangeInclusive<u64>,
    /// ) -> Result<Option<FinalExecutionOutcome>, RpcError> {
    ///     let rpc = near.rpc();
    ///     let mut refused = None;
    ///     for height in heights {
    ///         // Probe a height only once it is final, so a miss is certain
    ///         // (with one endpoint; see above).
    ///         while rpc.block(Finality::Final).await?.header.height < height {
    ///             tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    ///         }
    ///         let id = call.unique_id(height);
    ///         match rpc.tx_status(&id, call.contract_id(), TxExecutionStatus::None).await {
    ///             Ok(_) => {
    ///                 let wait = rpc.tx_status(&id, call.contract_id(), TxExecutionStatus::Final);
    ///                 let Some(copy) = wait.await?.outcome else { continue };
    ///                 match copy.transaction_outcome.outcome.status {
    ///                     ExecutionStatus::Failure(_) | ExecutionStatus::InvalidTx(_) => {
    ///                         refused.get_or_insert(copy);
    ///                     }
    ///                     _ => return Ok(Some(copy)),
    ///                 }
    ///             }
    ///             Err(RpcError::TransactionNotFound(_)) => {}
    ///             Err(error) => return Err(error),
    ///         }
    ///     }
    ///     Ok(refused)
    /// }
    /// ```
    ///
    /// [NEP-667]: https://github.com/near/NEPs/pull/667
    #[cfg_attr(feature = "tracing", tracing::instrument(skip(self, call), fields(
        contract = %call.contract_id(),
        call_hash = %call.call_hash(),
        ?wait_until,
    )))]
    pub async fn send_external_call(
        &self,
        call: &ExternalCall,
        wait_until: TxExecutionStatus,
    ) -> Result<RpcTransactionResponse, RpcError> {
        let params = serde_json::json!({
            "external_call_base64": call.to_base64(),
            "wait_until": wait_until.as_str(),
        });
        let mut response: RpcTransactionResponse = self
            .request_with("send_tx", params, false)
            .await
            .map_err(|mut e| {
                if let RpcError::Timeout {
                    transaction_hash,
                    cause:
                        Some(TimeoutCause::Pending {
                            outcome: Some(outcome),
                            ..
                        }),
                    ..
                } = &mut e
                {
                    *transaction_hash = Some(outcome.transaction_outcome.id);
                }
                e
            })?;
        if let Some(outcome) = &response.outcome {
            response.transaction_hash = outcome.transaction_outcome.id;
        }
        Ok(response)
    }

    /// Dry-run an external call: run the contract's `__external_call` at
    /// `block` as a chunk producer would before including the call, with its
    /// state init if it has one, and return the value and logs.
    ///
    /// Uses `EXPERIMENTAL_call_function`. Nothing is written. A refusal is
    /// [`RpcError::ExternalCallRefused`], with the reason and the run's logs.
    ///
    /// Only a nearcore 2.15+ node (protocol 89) runs it as an external call.
    /// An older node runs `__external_call` as an ordinary view function and
    /// ignores the state init, so its answer says nothing about the call.
    #[cfg_attr(feature = "tracing", tracing::instrument(skip(self, call, block), fields(contract = %call.contract_id())))]
    pub async fn view_external_call(
        &self,
        call: &ExternalCall,
        block: impl Into<BlockReference>,
    ) -> Result<ViewFunctionResult, RpcError> {
        self.call_function(
            call.contract_id(),
            EXTERNAL_CALL_METHOD,
            call.payload(),
            call.state_init(),
            block.into(),
        )
        .await
    }

    /// Get transaction status with full receipt details.
    ///
    /// Uses `EXPERIMENTAL_tx_status` which returns complete receipt information.
    /// When the transaction has been executed, the outcome's `receipts` field
    /// will be populated (unlike `send_tx` which leaves it empty).
    ///
    /// With `wait_until: None` the node answers at once, with
    /// [`RpcError::TransactionNotFound`] if it has no record of the
    /// transaction yet; neither that nor [`RpcError::ShardNotTracked`] is
    /// retried.
    #[cfg_attr(feature = "tracing", tracing::instrument(skip(self), fields(%tx_hash, sender = %sender_id, ?wait_until)))]
    pub async fn tx_status(
        &self,
        tx_hash: &CryptoHash,
        sender_id: &AccountIdRef,
        wait_until: TxExecutionStatus,
    ) -> Result<RpcTransactionResponse, RpcError> {
        let params = serde_json::json!({
            "tx_hash": tx_hash.to_string(),
            "sender_account_id": sender_id.to_string(),
            "wait_until": wait_until.as_str(),
        });
        let mut response: RpcTransactionResponse = self
            .request("EXPERIMENTAL_tx_status", params)
            .await
            .map_err(|e| with_timeout_tx_hash(e, *tx_hash))?;
        response.transaction_hash = response
            .outcome
            .as_ref()
            .map(|o| *o.transaction_hash())
            .unwrap_or(*tx_hash);
        Ok(response)
    }

    /// Look up the transaction that produced a receipt.
    ///
    /// Uses `EXPERIMENTAL_receipt_to_tx`, available on nodes running
    /// nearcore 2.12 or later. Returns [`RpcError::ReceiptNotFound`] if the
    /// node does not know the receipt, and [`RpcError::ReceiptToTx`] if it
    /// cannot resolve it for another reason (neither is retried).
    #[cfg_attr(feature = "tracing", tracing::instrument(skip(self), fields(%receipt_id)))]
    pub async fn receipt_to_tx(
        &self,
        receipt_id: &CryptoHash,
    ) -> Result<ReceiptToTxResponse, RpcError> {
        let params = serde_json::json!({ "receipt_id": receipt_id.to_string() });
        self.request("EXPERIMENTAL_receipt_to_tx", params).await
    }

    /// Get a receipt by its ID: its predecessor, receiver and content (the
    /// actions, or the data it carries).
    ///
    /// Uses `EXPERIMENTAL_receipt`. Returns [`RpcError::ReceiptNotFound`],
    /// which is not retried, if the node doesn't know the receipt: it was
    /// never created, or a non-archival node has garbage-collected it (after
    /// a few epochs). The receipt IDs of a transaction are in its outcome's
    /// [`receipts_outcome`](crate::rpc::FinalExecutionOutcome::receipts_outcome).
    ///
    /// ```rust,no_run
    /// # use near_kit::*;
    /// # async fn example(near: &Near, outcome: &rpc::FinalExecutionOutcome) -> Result<(), Error> {
    /// let receipt_id = &outcome.receipts_outcome[0].id;
    /// let receipt = near.rpc().receipt(receipt_id).await?;
    /// println!("{} -> {}", receipt.predecessor_id, receipt.receiver_id);
    /// # Ok(())
    /// # }
    /// ```
    #[cfg_attr(feature = "tracing", tracing::instrument(skip(self), fields(%receipt_id)))]
    pub async fn receipt(&self, receipt_id: &CryptoHash) -> Result<Receipt, RpcError> {
        let params = serde_json::json!({ "receipt_id": receipt_id.to_string() });
        self.request("EXPERIMENTAL_receipt", params).await
    }
}

impl Clone for RpcClient {
    fn clone(&self) -> Self {
        Self {
            endpoints: self.endpoints.clone(),
            transport: self.transport.clone(),
            retry_config: self.retry_config.clone(),
            request_id: AtomicU64::new(0),
        }
    }
}

impl std::fmt::Debug for RpcClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RpcClient")
            // `RpcEndpoint`'s `Debug` shows only each URL's scheme and host
            // and leaves out header values.
            .field("endpoints", &self.endpoints)
            .field("retry_config", &self.retry_config)
            .finish()
    }
}

/// The JSON-RPC parameters that select `block`.
fn block_params(block: &BlockReference) -> serde_json::Value {
    match block {
        BlockReference::Finality(finality) => serde_json::json!({ "finality": finality.as_str() }),
        BlockReference::Height(height) => serde_json::json!({ "block_id": *height }),
        BlockReference::Hash(hash) => serde_json::json!({ "block_id": hash.to_string() }),
        BlockReference::SyncCheckpoint(checkpoint) => {
            let checkpoint = match checkpoint {
                SyncCheckpoint::Genesis => "genesis",
                SyncCheckpoint::EarliestAvailable => "earliest_available",
            };
            serde_json::json!({ "sync_checkpoint": checkpoint })
        }
    }
}

/// `params` with the parameters that select `block` merged in.
fn with_block(mut params: Value, block: BlockReference) -> Value {
    if let (Value::Object(map), Value::Object(block)) = (&mut params, block_params(&block)) {
        map.extend(block);
    }
    params
}

/// The positional `block_id` for methods that take only a height, a hash or
/// `null` (latest), such as `validators`. Other references become `null`.
fn block_id_or_null(block: Option<&BlockReference>) -> serde_json::Value {
    match block {
        Some(BlockReference::Height(h)) => serde_json::json!(*h),
        Some(BlockReference::Hash(h)) => serde_json::json!(h.to_string()),
        _ => serde_json::Value::Null,
    }
}

/// Delay before retry number `retry` (0-based): `initial_delay_ms` doubled
/// `retry` times, capped at `max_delay_ms`. Saturates instead of overflowing,
/// so any `RetryConfig` is safe.
fn retry_delay_ms(config: &RetryConfig, retry: u32) -> u64 {
    let factor = 1u64.checked_shl(retry).unwrap_or(u64::MAX);
    config
        .initial_delay_ms
        .saturating_mul(factor)
        .min(config.max_delay_ms)
}

/// Whether `method` is safe to send again when the node may already have
/// handled the first attempt (a dropped connection, a timeout, a 5xx).
///
/// Queries are read-only, `send_tx` of a signed transaction re-submits it
/// (the node recognizes its nonce and returns its status), and
/// `sandbox_patch_state` writes absolute values. `sandbox_fast_forward`
/// advances by a relative `delta_height`, so a retry could advance twice.
/// `send_tx` of an external call has no nonce, so a node may include a
/// repeat again; `RpcClient::send_external_call` never retries it.
fn is_idempotent(method: &str) -> bool {
    method != "sandbox_fast_forward"
}

/// Check if an HTTP status code is retryable.
fn is_retryable_status(status: u16) -> bool {
    matches!(status, 408 | 429 | 500..=599)
}

/// Decode nearcore 2.14's `TimeoutErrorCause` from a `TIMEOUT_ERROR` payload.
///
/// The wire shape is internally tagged: `{"cause": "PENDING", "status": {...}}`.
/// Returns `None` when there is no `cause` tag (pre-2.14 nodes). A tag
/// near-kit does not know, or a payload that fails to decode, becomes
/// [`TimeoutCause::Unknown`] holding the raw JSON so nothing is lost.
fn parse_timeout_cause(info: &serde_json::Value) -> Option<TimeoutCause> {
    let tag = info.get("cause")?.as_str();
    let unknown = || TimeoutCause::Unknown(info.clone());
    let cause = match tag {
        Some("NOT_OBSERVED") => TimeoutCause::NotObserved,
        // `status` is nearcore's `RpcTransactionResponse`: the same shape
        // `send_tx` / `tx_status` return on success, so decode it the same way.
        Some("PENDING") => info
            .get("status")
            .and_then(|status| RpcTransactionResponse::deserialize(status).ok())
            .map(|status| TimeoutCause::Pending {
                final_execution_status: status.final_execution_status,
                outcome: status.outcome.map(Box::new),
            })
            .unwrap_or_else(unknown),
        Some("DOES_NOT_TRACK_SHARD") => info
            .get("shard_id")
            .and_then(|s| s.as_u64())
            .map(|shard_id| TimeoutCause::DoesNotTrackShard { shard_id })
            .unwrap_or_else(unknown),
        Some("ERROR") => info
            .get("debug_info")
            .and_then(|d| d.as_str())
            .map(|debug_info| TimeoutCause::Error {
                debug_info: debug_info.to_string(),
            })
            .unwrap_or_else(unknown),
        _ => unknown(),
    };
    Some(cause)
}

/// Read one of nearcore's `RpcReceiptToTxError` causes (other than
/// `UNKNOWN_RECEIPT` and `INTERNAL_ERROR`, which have their own variants).
/// `None` for any other cause, or when the payload doesn't match.
fn parse_receipt_to_tx_error(
    cause: &str,
    info: Option<&serde_json::Value>,
) -> Option<ReceiptToTxError> {
    #[derive(serde::Deserialize)]
    struct DepthExceeded {
        receipt_id: CryptoHash,
        limit: u32,
    }
    #[derive(serde::Deserialize)]
    struct Message {
        error_message: String,
    }
    #[derive(serde::Deserialize)]
    struct WindowTooLarge {
        requested: u64,
        maximum: u64,
    }
    #[derive(serde::Deserialize)]
    struct BudgetExceeded {
        scanned: u64,
        limit: u64,
    }

    fn info_as<T: serde::de::DeserializeOwned>(info: Option<&serde_json::Value>) -> Option<T> {
        T::deserialize(info?).ok()
    }

    Some(match cause {
        "DEPTH_EXCEEDED" => {
            let DepthExceeded { receipt_id, limit } = info_as(info)?;
            ReceiptToTxError::DepthExceeded { receipt_id, limit }
        }
        "UNSUPPORTED" => ReceiptToTxError::Unsupported {
            message: info_as::<Message>(info)?.error_message,
        },
        "OUTCOMES_NOT_STORED" => ReceiptToTxError::OutcomesNotStored,
        "WINDOW_TOO_LARGE" => {
            let WindowTooLarge { requested, maximum } = info_as(info)?;
            ReceiptToTxError::WindowTooLarge { requested, maximum }
        }
        "MALFORMED_HINT" => ReceiptToTxError::MalformedHint {
            message: info_as::<Message>(info)?.error_message,
        },
        "BUDGET_EXCEEDED" => {
            let BudgetExceeded { scanned, limit } = info_as(info)?;
            ReceiptToTxError::BudgetExceeded { scanned, limit }
        }
        _ => return None,
    })
}

/// Fill in the caller-known transaction hash on a timeout.
///
/// nearcore's `TIMEOUT_ERROR` payload never carries the hash, but the caller
/// needs it to poll `tx_status` instead of signing a new transaction.
fn with_timeout_tx_hash(mut err: RpcError, tx_hash: CryptoHash) -> RpcError {
    // The sent tx's hash is authoritative.
    if let RpcError::Timeout {
        transaction_hash, ..
    } = &mut err
    {
        *transaction_hash = Some(tx_hash);
    }
    err
}

/// A catch-all [`RpcError::Rpc`] decoded from a 4xx body becomes a `Network`
/// error that keeps the status's own retry classification (as an undecodable
/// 4xx body would): a 408 or 429 is retried, any other 4xx is a deterministic
/// client error. Typed variants and 5xx errors pass through for
/// `is_retryable` to judge.
///
/// JSON-RPC "method not found" (`-32601`) stays an `Rpc` error at any status
/// (nearcore sends it with HTTP 400, JSON-RPC-over-HTTP with 404), so a
/// backend without `status` still caches nonces by chain id. It is never
/// retried either way.
fn preserve_http_retry_classification(err: RpcError, status: u16, body: &str) -> RpcError {
    match err {
        RpcError::Rpc { code, .. } if code != METHOD_NOT_FOUND && (400..500).contains(&status) => {
            RpcError::network(
                format!("HTTP {}: {}", status, body),
                Some(status),
                is_retryable_status(status),
            )
        }
        other => other,
    }
}

/// JSON-RPC's "method not found" error code.
pub(super) const METHOD_NOT_FOUND: i64 = -32601;

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex, mpsc};

    use crate::reqwest::header::{HeaderMap, HeaderValue};

    use super::*;
    use crate::client::test_rpc::{invalid_tx_body, rpc_error, rpc_result};
    use crate::client::{BoxFuture, TransportResponse};
    use crate::types::Finality;

    /// A `HANDLER_ERROR` with `cause`, as nearcore sends it.
    fn handler_error(cause: &str, info: Option<Value>, data: Option<Value>) -> JsonRpcError {
        JsonRpcError {
            code: -32000,
            message: "Server error".to_string(),
            data,
            cause: Some(ErrorCause {
                name: cause.to_string(),
                info,
            }),
            name: Some("HANDLER_ERROR".to_string()),
        }
    }

    #[test]
    fn block_params_select_each_kind_of_block() {
        assert_eq!(
            block_params(&Finality::Final.into()),
            serde_json::json!({ "finality": "final" })
        );
        assert_eq!(
            block_params(&12345_u64.into()),
            serde_json::json!({ "block_id": 12345 })
        );
        let hash = CryptoHash::hash(b"test block");
        assert_eq!(
            block_params(&hash.into()),
            serde_json::json!({ "block_id": hash.to_string() })
        );
        assert_eq!(
            block_params(&BlockReference::SyncCheckpoint(SyncCheckpoint::Genesis)),
            serde_json::json!({ "sync_checkpoint": "genesis" })
        );
        assert_eq!(
            block_params(&BlockReference::SyncCheckpoint(
                SyncCheckpoint::EarliestAvailable
            )),
            serde_json::json!({ "sync_checkpoint": "earliest_available" })
        );
    }

    /// Transport that answers from a queue of `(status, body)` responses,
    /// repeating the last one, and records each request body, so tests can
    /// assert on retry attempts and what they sent.
    struct CountingTransport {
        responses: Mutex<VecDeque<(u16, Vec<u8>)>>,
        requests: Mutex<Vec<Vec<u8>>>,
    }

    impl CountingTransport {
        /// Answers every request with `status` and `body`.
        fn new(status: u16, body: impl Into<Vec<u8>>) -> Arc<Self> {
            Self::queue([(status, body.into())])
        }

        fn queue(responses: impl IntoIterator<Item = (u16, Vec<u8>)>) -> Arc<Self> {
            Arc::new(Self {
                responses: Mutex::new(responses.into_iter().collect()),
                requests: Mutex::new(Vec::new()),
            })
        }

        /// Answers with each JSON-RPC `result` in turn.
        fn results(results: impl IntoIterator<Item = serde_json::Value>) -> Arc<Self> {
            Self::queue(results.into_iter().map(|result| (200, rpc_result(result))))
        }

        /// A client over this transport that doesn't retry.
        fn client(self: &Arc<Self>) -> RpcClient {
            RpcClient::with_transport_and_retry_config(
                "https://example.com",
                self.clone(),
                RetryConfig::none(),
            )
        }

        fn calls(&self) -> usize {
            self.requests.lock().unwrap().len()
        }

        /// The `params` of each request, in order.
        fn params(&self) -> Vec<serde_json::Value> {
            self.requests
                .lock()
                .unwrap()
                .iter()
                .map(|body| {
                    serde_json::from_slice::<serde_json::Value>(body).unwrap()["params"].clone()
                })
                .collect()
        }

        /// `params.signed_tx_base64` of each request, in order.
        fn sent_signed_txs(&self) -> Vec<String> {
            self.params()
                .iter()
                .map(|params| {
                    params["signed_tx_base64"]
                        .as_str()
                        .expect("request has params.signed_tx_base64")
                        .to_string()
                })
                .collect()
        }
    }

    impl RpcTransport for CountingTransport {
        fn post_json(
            &self,
            _url: &str,
            _headers: &[(String, String)],
            body: Vec<u8>,
        ) -> BoxFuture<'_, Result<TransportResponse, RpcError>> {
            self.requests.lock().unwrap().push(body);
            let mut responses = self.responses.lock().unwrap();
            let (status, body) = if responses.len() > 1 {
                responses.pop_front().unwrap()
            } else {
                responses[0].clone()
            };
            Box::pin(async move { Ok(TransportResponse::new(status, body)) })
        }
    }

    /// An `RpcClient` over the default reqwest transport.
    fn test_client(url: &str, retry_config: RetryConfig) -> RpcClient {
        RpcClient::with_transport_and_retry_config(
            url,
            Arc::new(transport::ReqwestTransport::default()),
            retry_config,
        )
    }

    /// Retry config with `max_retries` retries and negligible backoff, so
    /// retry-loop tests don't sleep for real.
    fn fast_retries(max_retries: u32) -> RetryConfig {
        RetryConfig {
            max_retries,
            initial_delay_ms: 1,
            max_delay_ms: 1,
        }
    }

    fn rpc_with_handler_error(cause_name: &str, info: serde_json::Value) -> RpcClient {
        let body = rpc_error(Some(cause_name), info, "view function failed".into());
        CountingTransport::new(200, body).client()
    }

    #[test]
    fn test_retry_config_default() {
        let config = RetryConfig::default();
        assert_eq!(config.max_retries, 3);
        assert_eq!(config.initial_delay_ms, 500);
        assert_eq!(config.max_delay_ms, 5000);
    }

    #[test]
    fn test_retry_config_none() {
        let config = RetryConfig::none();
        assert_eq!(config.max_retries, 0);
        // Delays are irrelevant with zero retries; keep the defaults so a
        // caller doing `RetryConfig { max_retries: 1, ..RetryConfig::none() }`
        // gets sane backoff.
        assert_eq!(config.initial_delay_ms, 500);
        assert_eq!(config.max_delay_ms, 5000);
    }

    #[tokio::test]
    async fn test_call_does_not_retry_invalid_nonce() {
        // The signed payload is fixed at this layer: re-sending it
        // byte-for-byte can't fix an `InvalidNonce`, so it must be terminal
        // here even though it is transient one layer up (re-sign).
        let transport = CountingTransport::new(
            200,
            invalid_tx_body(
                serde_json::json!({ "InvalidNonce": { "tx_nonce": 6, "ak_nonce": 20 } }),
            ),
        );
        let client = RpcClient::with_transport_and_retry_config(
            "https://example.com",
            transport.clone(),
            fast_retries(3),
        );

        let err = client
            .request::<_, serde_json::Value>(
                "send_tx",
                serde_json::json!({ "signed_tx_base64": "AA==", "wait_until": "NONE" }),
            )
            .await
            .unwrap_err();

        assert!(
            matches!(
                err,
                RpcError::InvalidTx(crate::types::InvalidTxError::InvalidNonce {
                    tx_nonce: 6,
                    ak_nonce: 20,
                    ..
                })
            ),
            "expected InvalidTx(InvalidNonce), got {err:?}"
        );
        assert_eq!(transport.calls(), 1, "InvalidNonce must not be re-sent");
    }

    #[tokio::test]
    async fn test_call_retries_shard_congested() {
        // Congestion can clear while the same signed bytes are re-sent, so
        // this InvalidTx variant keeps the transport-level retry loop.
        let body = invalid_tx_body(serde_json::json!({
            "ShardCongested": { "congestion_level": 1.0, "shard_id": 0 }
        }));
        let transport = CountingTransport::new(200, body);
        let client = RpcClient::with_transport_and_retry_config(
            "https://example.com",
            transport.clone(),
            fast_retries(2),
        );

        let err = client
            .request::<_, serde_json::Value>(
                "send_tx",
                serde_json::json!({ "signed_tx_base64": "AA==", "wait_until": "NONE" }),
            )
            .await
            .unwrap_err();

        assert!(
            matches!(
                err,
                RpcError::InvalidTx(crate::types::InvalidTxError::ShardCongested { .. })
            ),
            "expected InvalidTx(ShardCongested), got {err:?}"
        );
        assert_eq!(transport.calls(), 3, "1 attempt + 2 retries");
    }

    #[tokio::test]
    async fn test_call_retries_server_error_only_without_cause_or_with_a_transient_one() {
        // `(cause, expected attempts)` with 2 retries allowed.
        let cases = [
            // A named cause near-kit doesn't know may well be deterministic.
            (Some("FUTURE_HANDLER_ERROR"), 1),
            (Some("REQUEST_ROUTED"), 1),
            // Indexer causes that don't clear by re-sending the same request.
            (Some("DATA_UNAVAILABLE"), 1),
            (Some("INCOMPLETE_DATA"), 1),
            (Some("LIMIT_EXCEEDED"), 1),
            (Some("UNSUPPORTED"), 1),
            // Older nodes and proxies send no cause.
            (None, 3),
            // Known-transient causes nearcore names.
            (Some("NODE_IS_SYNCING"), 3),
            (Some("BUSY"), 3),
        ];
        for (cause, attempts) in cases {
            let transport = CountingTransport::new(
                200,
                rpc_error(cause, serde_json::json!({}), "details".into()),
            );
            let client = RpcClient::with_transport_and_retry_config(
                "https://example.com",
                transport.clone(),
                fast_retries(2),
            );
            let err = client
                .request::<_, serde_json::Value>("status", serde_json::json!([]))
                .await
                .unwrap_err();
            assert!(
                matches!(err, RpcError::Rpc { code: -32000, .. }),
                "{cause:?}: {err:?}"
            );
            assert_eq!(transport.calls(), attempts, "{cause:?}");
        }
    }

    #[tokio::test]
    async fn test_call_retries_transient_transport_errors() {
        // A retryable transport failure (5xx) is retried `max_retries` times.
        let transport = CountingTransport::new(503, "service unavailable");
        let client = RpcClient::with_transport_and_retry_config(
            "https://example.com",
            transport.clone(),
            fast_retries(2),
        );

        let err = client
            .request::<_, serde_json::Value>("block", serde_json::json!({ "finality": "final" }))
            .await
            .unwrap_err();

        assert!(
            matches!(
                err,
                RpcError::Network {
                    status_code: Some(503),
                    retryable: true,
                    ..
                }
            ),
            "expected retryable Network error, got {err:?}"
        );
        assert_eq!(transport.calls(), 3, "1 attempt + 2 retries");
    }

    #[tokio::test]
    async fn test_retry_config_none_makes_a_single_attempt() {
        // With retries disabled, even a retryable error is returned after one
        // attempt — the caller owns the retry policy.
        let transport = CountingTransport::new(503, "service unavailable");
        let client = RpcClient::with_transport_and_retry_config(
            "https://example.com",
            transport.clone(),
            RetryConfig::none(),
        );

        let err = client
            .request::<_, serde_json::Value>("block", serde_json::json!({ "finality": "final" }))
            .await
            .unwrap_err();

        assert!(err.is_retryable(), "503 is retryable in principle: {err:?}");
        assert_eq!(transport.calls(), 1);
    }

    #[tokio::test]
    async fn test_retry_config_replaces_the_constructor_setting() {
        // `(config set at construction, config set afterwards, attempts)` on
        // a retryable 503: the later setting wins in both directions.
        let cases = [
            (RetryConfig::default(), RetryConfig::none(), 1),
            (RetryConfig::none(), fast_retries(2), 3),
        ];
        for (initial, replacement, attempts) in cases {
            let transport = CountingTransport::new(503, "service unavailable");
            let client = RpcClient::with_transport_and_retry_config(
                "https://example.com",
                transport.clone(),
                initial,
            )
            .retry_config(replacement);

            let err = client
                .request::<_, serde_json::Value>(
                    "block",
                    serde_json::json!({ "finality": "final" }),
                )
                .await
                .unwrap_err();

            assert!(err.is_retryable(), "{err:?}");
            assert_eq!(transport.calls(), attempts);
        }
    }

    #[test]
    fn test_retry_config_keeps_the_url() {
        let client =
            RpcClient::new("https://rpc.testnet.near.org").retry_config(RetryConfig::none());
        assert_eq!(client.url(), "https://rpc.testnet.near.org");
        assert_eq!(client.retry_config.max_retries, 0);
    }

    #[test]
    fn test_retry_delay_saturates_at_the_cap() {
        let config = RetryConfig::default(); // 500 ms doubling, 5 s cap
        let delays: Vec<u64> = [0, 1, 2, 3, 4, 55, 56, 57, 62, 63, 64, 65, u32::MAX - 1]
            .into_iter()
            .map(|retry| retry_delay_ms(&config, retry))
            .collect();
        assert_eq!(
            delays,
            [
                500, 1000, 2000, 4000, 5000, 5000, 5000, 5000, 5000, 5000, 5000, 5000, 5000
            ]
        );

        let uncapped = RetryConfig {
            max_retries: u32::MAX,
            initial_delay_ms: 3,
            max_delay_ms: u64::MAX,
        };
        assert_eq!(retry_delay_ms(&uncapped, 62), 3 << 62);
        assert_eq!(retry_delay_ms(&uncapped, 63), u64::MAX);
        assert_eq!(retry_delay_ms(&uncapped, u32::MAX - 1), u64::MAX);
        let zero = RetryConfig {
            initial_delay_ms: 0,
            ..uncapped
        };
        assert_eq!(retry_delay_ms(&zero, 100), 0);
    }

    #[tokio::test]
    async fn test_retry_forever_config_succeeds() {
        // `u32::MAX` ("retry forever") on a call that succeeds at once.
        let transport = CountingTransport::new(200, rpc_result(serde_json::json!({ "ok": true })));
        let client = RpcClient::with_transport_and_retry_config(
            "https://example.com",
            transport.clone(),
            RetryConfig {
                max_retries: u32::MAX,
                ..RetryConfig::default()
            },
        );

        let result = client
            .request::<_, serde_json::Value>("block", serde_json::json!({ "finality": "final" }))
            .await
            .unwrap();

        assert_eq!(result, serde_json::json!({ "ok": true }));
        assert_eq!(transport.calls(), 1);
    }

    #[tokio::test]
    async fn test_long_retry_runs_return_the_last_error() {
        // Past 64 retries the doubling factor no longer fits in a u64; the
        // backoff must stay at the cap and the last error must come back.
        let transport = CountingTransport::new(503, "service unavailable");
        let client = RpcClient::with_transport_and_retry_config(
            "https://example.com",
            transport.clone(),
            RetryConfig {
                max_retries: 66,
                initial_delay_ms: 1,
                max_delay_ms: 1,
            },
        );

        let err = client
            .request::<_, serde_json::Value>("block", serde_json::json!({ "finality": "final" }))
            .await
            .unwrap_err();

        assert!(
            matches!(
                err,
                RpcError::Network {
                    status_code: Some(503),
                    ..
                }
            ),
            "{err:?}"
        );
        assert_eq!(transport.calls(), 67, "1 attempt + 66 retries");
    }

    #[tokio::test]
    async fn test_view_function_distinguishes_contract_errors() {
        let block_height = 243_803_767;
        let block_hash: CryptoHash = "H33oNAtVZDJjhpncQb5LY6NxYzQLMMVLptq99mwmLmnj"
            .parse()
            .unwrap();
        let missing_account: AccountId = "missing.near".parse().unwrap();
        let error = rpc_with_handler_error(
            "UNKNOWN_ACCOUNT",
            serde_json::json!({
                "requested_account_id": missing_account,
                "block_height": block_height,
                "block_hash": block_hash,
            }),
        )
        .view_function(
            &missing_account,
            "nep413_get_message",
            &[],
            BlockReference::Finality(Finality::Final),
        )
        .await
        .unwrap_err();
        assert!(matches!(
            error,
            RpcError::AccountNotFound {
                account_id,
                block_height: Some(actual_block_height),
                block_hash: Some(actual_block_hash),
            } if account_id == missing_account
                && actual_block_height == block_height
                && actual_block_hash == block_hash
        ));

        let account_without_code: AccountId = "no-code.near".parse().unwrap();
        let error = rpc_with_handler_error(
            "CONTRACT_EXECUTION_ERROR",
            serde_json::json!({
                "vm_error": {
                    "CompilationError": {
                        "CodeDoesNotExist": {
                            "account_id": account_without_code,
                        },
                    },
                },
                "block_height": block_height,
                "block_hash": block_hash,
            }),
        )
        .view_function(
            &account_without_code,
            "nep413_get_message",
            &[],
            BlockReference::Finality(Finality::Final),
        )
        .await
        .unwrap_err();
        assert!(matches!(
            error,
            RpcError::ContractNotDeployed {
                account_id,
                block_height: Some(actual_block_height),
                block_hash: Some(actual_block_hash),
            } if account_id == account_without_code
                && actual_block_height == block_height
                && actual_block_hash == block_hash
        ));

        let contract_id: AccountId = "contract.near".parse().unwrap();
        let missing_method = "nep413_get_message";
        let error = rpc_with_handler_error(
            "CONTRACT_EXECUTION_ERROR",
            serde_json::json!({
                "vm_error": {
                    "MethodResolveError": "MethodNotFound",
                },
                "block_height": block_height,
                "block_hash": block_hash,
            }),
        )
        .view_function(
            &contract_id,
            missing_method,
            &[],
            BlockReference::Finality(Finality::Final),
        )
        .await
        .unwrap_err();
        match error {
            RpcError::MethodNotFound {
                contract_id: actual_contract_id,
                method_name,
                block_height: Some(actual_block_height),
                block_hash: Some(actual_block_hash),
            } => {
                assert_eq!(actual_contract_id, contract_id);
                assert_eq!(method_name, missing_method);
                assert_eq!(actual_block_height, block_height);
                assert_eq!(actual_block_hash, block_hash);
            }
            other => panic!("expected MethodNotFound, got {other:?}"),
        }

        let error = rpc_with_handler_error(
            "CONTRACT_EXECUTION_ERROR",
            serde_json::json!({
                "vm_error": {
                    "ExecutionError": "Smart contract panicked: invalid payload",
                },
                "block_height": block_height,
                "block_hash": block_hash,
            }),
        )
        .view_function(
            &contract_id,
            "verify_nep413",
            &[],
            BlockReference::Finality(Finality::Final),
        )
        .await
        .unwrap_err();
        match error {
            RpcError::ContractPanic {
                message,
                block_height: Some(actual_block_height),
                block_hash: Some(actual_block_hash),
            } => {
                assert_eq!(message, "invalid payload");
                assert_eq!(actual_block_height, block_height);
                assert_eq!(actual_block_hash, block_hash);
            }
            other => panic!("expected ContractPanic, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_near_builder_uses_a_configured_reqwest_client() {
        let (url, server, heads) = scripted_server(vec![Conn::Respond]);
        let secret = "test-provider-secret";
        let mut headers = HeaderMap::new();
        let mut api_key = HeaderValue::from_static(secret);
        api_key.set_sensitive(true);
        headers.insert("x-api-key", api_key);
        let http_client = crate::reqwest::Client::builder()
            .default_headers(headers)
            .build()
            .unwrap();
        let near = crate::Near::custom(url, "test")
            .transport(transport::ReqwestTransport::with_client(http_client))
            .build();
        let debug = format!("{:?}", near.rpc());
        assert!(!debug.contains(secret));
        assert!(!debug.contains("x-api-key"));
        let response: serde_json::Value = near.rpc().request("status", ()).await.unwrap();
        assert_eq!(response, serde_json::json!({ "ok": true }));

        let request = heads.recv().unwrap();
        assert!(request.contains(&format!("x-api-key: {secret}")));
        server.join().unwrap();
    }

    /// What [`scripted_server`] does with each successive connection.
    enum Conn {
        /// Read one byte, then drop the socket with the rest of the request
        /// unread, so the kernel sends a TCP RST ("connection reset").
        Reset,
        /// Read the whole request, then close without answering (hyper's
        /// "connection closed before message completed").
        Close,
        /// Read the whole request and answer `{"ok": true}`.
        Respond,
        /// Read the whole request and answer with bytes that aren't HTTP.
        Garbage,
    }

    /// Serve one connection per `script` entry, in order, then stop
    /// listening. Returns the server's URL and a channel of the lowercased
    /// head of each request it read.
    fn scripted_server(
        script: Vec<Conn>,
    ) -> (String, std::thread::JoinHandle<()>, mpsc::Receiver<String>) {
        /// Read the request head, then its `Content-Length` body, so closing
        /// the socket afterwards sends a FIN rather than a reset.
        fn read_request(stream: &mut std::net::TcpStream) -> String {
            let mut request = Vec::new();
            let mut buffer = [0u8; 1024];
            let head_len = loop {
                if let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                    break end + 4;
                }
                let read = stream.read(&mut buffer).unwrap();
                assert!(read > 0, "connection closed mid-request");
                request.extend_from_slice(&buffer[..read]);
            };
            let head = String::from_utf8_lossy(&request[..head_len]).to_ascii_lowercase();
            let content_length: usize = head
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .expect("request has a Content-Length")
                .trim()
                .parse()
                .unwrap();
            let mut rest = vec![0u8; content_length - (request.len() - head_len)];
            stream.read_exact(&mut rest).unwrap();
            head
        }

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (heads_tx, heads) = mpsc::channel();
        let server = std::thread::spawn(move || {
            for conn in script {
                let (mut stream, _) = listener.accept().unwrap();
                match conn {
                    Conn::Reset => {
                        stream.read_exact(&mut [0u8; 1]).unwrap();
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    Conn::Close => {
                        let _ = heads_tx.send(read_request(&mut stream));
                        stream.shutdown(std::net::Shutdown::Both).unwrap();
                    }
                    Conn::Respond => {
                        let _ = heads_tx.send(read_request(&mut stream));
                        let body = r#"{"jsonrpc":"2.0","id":0,"result":{"ok":true}}"#;
                        write!(
                            stream,
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body,
                        )
                        .unwrap();
                    }
                    Conn::Garbage => {
                        let _ = heads_tx.send(read_request(&mut stream));
                        stream.write_all(b"NOT HTTP AT ALL\r\n\r\n").unwrap();
                    }
                }
            }
        });
        (url, server, heads)
    }

    /// Whether `error` is hyper's "connection closed before message completed".
    fn is_incomplete_message(error: &RpcError) -> bool {
        let mut source: Option<&(dyn std::error::Error + 'static)> = Some(error);
        while let Some(err) = source {
            if err
                .downcast_ref::<hyper::Error>()
                .is_some_and(hyper::Error::is_incomplete_message)
            {
                return true;
            }
            source = err.source();
        }
        false
    }

    /// A transport failure doesn't print the request URL, which may carry an
    /// API key, in `Display`, `Debug` or any source; it stays retryable.
    #[tokio::test]
    async fn test_http_error_omits_url_with_api_key() {
        let port = {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap().port()
        };
        let url = format!("http://127.0.0.1:{port}/?apikey=SECRET");

        let error = test_client(&url, RetryConfig::none())
            .request::<_, serde_json::Value>("status", ())
            .await
            .unwrap_err();
        assert!(matches!(error, RpcError::Http(_)), "{error:?}");
        assert!(error.is_retryable(), "{error:?}");

        let error = crate::Error::from(error);
        let mut shown = vec![error.to_string(), format!("{error:?}")];
        let mut source = std::error::Error::source(&error);
        while let Some(err) = source {
            shown.push(err.to_string());
            shown.push(format!("{err:?}"));
            source = err.source();
        }
        for text in shown {
            assert!(!text.contains("SECRET"), "{text}");
        }
    }

    /// A node that resets the connection under load: the error is retryable,
    /// and a retrying client gets through.
    #[tokio::test]
    async fn test_connection_reset_is_retried() {
        let (url, server, _) = scripted_server(vec![Conn::Reset, Conn::Reset, Conn::Respond]);

        let error = test_client(&url, RetryConfig::none())
            .request::<_, serde_json::Value>("status", ())
            .await
            .unwrap_err();
        assert!(matches!(error, RpcError::Http(_)), "{error:?}");
        assert!(error.is_retryable(), "{error:?}");

        let response: serde_json::Value = test_client(&url, fast_retries(1))
            .request("status", ())
            .await
            .unwrap();
        assert_eq!(response, serde_json::json!({ "ok": true }));
        server.join().unwrap();
    }

    /// A node that reads the request and closes the connection without
    /// answering (a keep-alive race): the error is retryable, and a retrying
    /// client gets through.
    #[tokio::test]
    async fn test_connection_closed_before_response_is_retried() {
        let (url, server, _) = scripted_server(vec![Conn::Close, Conn::Close, Conn::Respond]);

        let error = test_client(&url, RetryConfig::none())
            .request::<_, serde_json::Value>("status", ())
            .await
            .unwrap_err();
        assert!(is_incomplete_message(&error), "{error:?}");
        assert!(error.is_retryable(), "{error:?}");

        let response: serde_json::Value = test_client(&url, fast_retries(1))
            .request("status", ())
            .await
            .unwrap();
        assert_eq!(response, serde_json::json!({ "ok": true }));
        server.join().unwrap();
    }

    /// A transport failure that isn't a refused, dropped or timed-out
    /// connection (here a reply that isn't HTTP) is deterministic: returned
    /// after one attempt.
    #[tokio::test]
    async fn test_malformed_http_response_is_not_retried() {
        // A retry would find the listener gone and fail to connect, which
        // *is* retryable, so a wrong classification shows up either way.
        let (url, server, heads) = scripted_server(vec![Conn::Garbage]);

        let error = test_client(&url, fast_retries(2))
            .request::<_, serde_json::Value>("status", ())
            .await
            .unwrap_err();
        server.join().unwrap();
        assert!(
            matches!(&error, RpcError::Http(e) if !e.is_connect()),
            "{error:?}"
        );
        assert!(!error.is_retryable(), "{error:?}");
        assert_eq!(heads.try_iter().count(), 1);
    }

    /// The testing guide promises that a `-32603` internal error is re-sent.
    #[tokio::test]
    async fn test_internal_error_code_is_retried() {
        let body = serde_json::to_vec(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 0,
            "error": { "code": -32603, "message": "Internal error" },
        }))
        .unwrap();
        let transport = CountingTransport::new(200, body);
        let error = RpcClient::with_transport_and_retry_config(
            "https://example.com",
            transport.clone(),
            fast_retries(2),
        )
        .request::<_, serde_json::Value>("block", serde_json::json!({ "finality": "final" }))
        .await
        .unwrap_err();
        assert!(
            matches!(error, RpcError::Rpc { code: -32603, .. }),
            "{error:?}"
        );
        assert_eq!(transport.calls(), 3);
    }

    /// The `query` endpoint can report an error inside `result`; only a
    /// `query` reads it as one, and it isn't retried.
    #[tokio::test]
    async fn test_query_error_inside_result_is_an_error_for_query_only() {
        let body = rpc_result(serde_json::json!({
            "error": "access key ed25519:11111111111111111111111111111111 does not exist while viewing",
            "logs": [],
            "block_height": 1,
            "block_hash": "11111111111111111111111111111111",
        }));
        let transport = CountingTransport::new(200, body.clone());
        let error = RpcClient::with_transport_and_retry_config(
            "https://example.com",
            transport.clone(),
            fast_retries(2),
        )
        .request::<_, serde_json::Value>("query", serde_json::json!({}))
        .await
        .unwrap_err();
        assert!(!error.is_retryable(), "{error:?}");
        assert!(error.to_string().contains("does not exist"), "{error}");
        assert_eq!(transport.calls(), 1);

        let result: serde_json::Value = CountingTransport::new(200, body)
            .client()
            .request("block", serde_json::json!({}))
            .await
            .unwrap();
        assert!(result["error"].is_string());
    }

    /// `Debug` output (an app's `#[derive(Debug)]` state, `?client` in a log)
    /// never shows the URL's API key or credentials, or the transport's
    /// default headers.
    #[test]
    fn test_debug_output_hides_url_secrets_and_headers() {
        let near = crate::Near::custom(
            "https://user:PASSWORD@rpc.example.com/?apikey=SECRET",
            "mainnet",
        )
        .build();
        let signing = near.clone().with_signer(crate::types::InMemorySigner::new(
            crate::account!("alice.near"),
            crate::types::SecretKey::generate_ed25519(),
        ));
        let mut headers = HeaderMap::new();
        headers.insert("x-api-key", HeaderValue::from_static("HEADERKEY"));
        let client = crate::reqwest::Client::builder()
            .default_headers(headers)
            .build()
            .unwrap();
        let transport = transport::ReqwestTransport::with_client(client);

        for shown in [
            format!("{near:?}"),
            format!("{signing:?}"),
            format!("{:?}", near.rpc()),
            format!("{transport:?}"),
        ] {
            for secret in ["SECRET", "PASSWORD", "user", "HEADERKEY"] {
                assert!(!shown.contains(secret), "{secret} in {shown}");
            }
        }
        assert!(format!("{near:?}").contains("https://rpc.example.com"));
    }

    /// A provider that puts the API key in the path (`/v3/<key>`) shows only
    /// the scheme and host; an unencoded `?` in a password shows neither the
    /// user name nor any of the password.
    #[test]
    fn test_debug_output_hides_path_keys_and_odd_userinfo() {
        for (url, host) in [
            (
                "https://mainnet.infura.io/v3/PATHKEY",
                "\"https://mainnet.infura.io\"",
            ),
            ("https://USER:P?SS@rpc.example.com/", "\"https://…\""),
        ] {
            let shown = format!("{:?}", RpcClient::new(url));
            for secret in ["PATHKEY", "/v3", "USER", "P?SS"] {
                assert!(!shown.contains(secret), "{secret} in {shown}");
            }
            assert!(shown.contains(&format!("url: {host}")), "{shown}");
        }
    }

    /// The node may have handled a request whose connection dropped, so only
    /// idempotent methods are re-sent: `sandbox_fast_forward` (relative, would
    /// advance twice) fails after one attempt, while a query is retried.
    #[tokio::test]
    async fn test_dropped_connection_is_not_retried_for_sandbox_fast_forward() {
        // If fast_forward were retried, it would consume all three
        // connections and succeed.
        let (url, server, _) = scripted_server(vec![Conn::Close, Conn::Close, Conn::Respond]);
        let client = test_client(&url, fast_retries(2));

        let error = client
            .request::<_, serde_json::Value>(
                "sandbox_fast_forward",
                serde_json::json!({ "delta_height": 1 }),
            )
            .await
            .unwrap_err();
        assert!(is_incomplete_message(&error), "{error:?}");

        let response: serde_json::Value = client
            .request(
                "query",
                serde_json::json!({
                    "request_type": "view_account",
                    "finality": "final",
                    "account_id": "alice.near",
                }),
            )
            .await
            .unwrap();
        assert_eq!(response, serde_json::json!({ "ok": true }));
        server.join().unwrap();
    }

    /// What [`UrlTransport`] answers one request with.
    #[derive(Clone)]
    enum Reply {
        /// An HTTP response.
        Http(u16, Vec<u8>),
        /// No response: a transport failure such as a refused connection.
        Fail { retryable: bool },
    }

    /// `{"ok": true}` with HTTP 200.
    fn ok_reply() -> Reply {
        Reply::Http(200, rpc_result(serde_json::json!({ "ok": true })))
    }

    /// A `HANDLER_ERROR` with `cause`, with HTTP 200.
    fn handler_error_reply(cause: &str, info: Value) -> Reply {
        Reply::Http(200, rpc_error(Some(cause), info, Value::Null))
    }

    const PRIMARY: &str = "https://primary.example.com";
    const SECOND: &str = "https://second.example.com";
    const THIRD: &str = "https://third.example.com";

    /// The URL, headers and JSON body of one request.
    type SentRequest = (String, Vec<(String, String)>, Value);

    /// Transport that answers each URL from its own script of replies
    /// (repeating the last one) and records the URL, headers and body of
    /// every request, in order.
    struct UrlTransport {
        scripts: Mutex<std::collections::HashMap<String, VecDeque<Reply>>>,
        requests: Mutex<Vec<SentRequest>>,
    }

    impl UrlTransport {
        fn new(scripts: impl IntoIterator<Item = (&'static str, Vec<Reply>)>) -> Arc<Self> {
            Arc::new(Self {
                scripts: Mutex::new(
                    scripts
                        .into_iter()
                        .map(|(url, replies)| (url.to_string(), replies.into()))
                        .collect(),
                ),
                requests: Mutex::new(Vec::new()),
            })
        }

        /// The URL of each request, in order.
        fn urls(&self) -> Vec<String> {
            let requests = self.requests.lock().unwrap();
            requests.iter().map(|(url, _, _)| url.clone()).collect()
        }

        /// The URL and headers of each request, in order.
        fn headers(&self) -> Vec<(String, Vec<(String, String)>)> {
            let requests = self.requests.lock().unwrap();
            requests
                .iter()
                .map(|(url, headers, _)| (url.clone(), headers.clone()))
                .collect()
        }

        /// The URL and `params.signed_tx_base64` of each request, in order.
        fn signed_txs(&self) -> Vec<(String, String)> {
            let requests = self.requests.lock().unwrap();
            requests
                .iter()
                .map(|(url, _, body)| {
                    let signed = body["params"]["signed_tx_base64"].as_str().unwrap();
                    (url.clone(), signed.to_string())
                })
                .collect()
        }
    }

    impl RpcTransport for UrlTransport {
        fn post_json(
            &self,
            url: &str,
            headers: &[(String, String)],
            body: Vec<u8>,
        ) -> BoxFuture<'_, Result<TransportResponse, RpcError>> {
            let body = serde_json::from_slice(&body).unwrap();
            self.requests
                .lock()
                .unwrap()
                .push((url.to_string(), headers.to_vec(), body));
            let reply = {
                let mut scripts = self.scripts.lock().unwrap();
                let script = scripts
                    .get_mut(url)
                    .unwrap_or_else(|| panic!("no script for {url}"));
                if script.len() > 1 {
                    script.pop_front().unwrap()
                } else {
                    script[0].clone()
                }
            };
            Box::pin(async move {
                match reply {
                    Reply::Http(status, body) => Ok(TransportResponse::new(status, body)),
                    Reply::Fail { retryable } => {
                        Err(RpcError::network("connection refused", None, retryable))
                    }
                }
            })
        }
    }

    /// A client over `transport` for `endpoints`, the first one primary.
    fn failover_client(
        transport: &Arc<UrlTransport>,
        retry_config: RetryConfig,
        endpoints: impl IntoIterator<Item = RpcEndpoint>,
    ) -> RpcClient {
        let mut endpoints = endpoints.into_iter();
        let primary = endpoints.next().unwrap();
        endpoints.fold(
            RpcClient::with_transport_and_retry_config(primary, transport.clone(), retry_config),
            RpcClient::fallback,
        )
    }

    // `RpcError` is large; see the `allow` on `impl RpcClient`.
    #[allow(clippy::result_large_err)]
    fn status_request(client: &RpcClient) -> impl Future<Output = Result<Value, RpcError>> + '_ {
        client.request("status", serde_json::json!({}))
    }

    /// A node that is syncing or busy answers HTTP 200 with a retryable
    /// JSON-RPC error, which only the retry loop can see: it moves on to the
    /// next endpoint at once, even with retries disabled.
    #[tokio::test]
    async fn test_retryable_json_rpc_errors_fail_over_to_the_next_endpoint() {
        for cause in ["NODE_IS_SYNCING", "BUSY"] {
            let transport = UrlTransport::new([
                (PRIMARY, vec![handler_error_reply(cause, Value::Null)]),
                (SECOND, vec![ok_reply()]),
            ]);
            let client = failover_client(
                &transport,
                RetryConfig::none(),
                [PRIMARY.into(), SECOND.into()],
            );

            let result = status_request(&client).await.unwrap();
            assert_eq!(result, serde_json::json!({ "ok": true }), "{cause}");
            assert_eq!(transport.urls(), [PRIMARY, SECOND], "{cause}");
        }
    }

    /// A refused connection, a client timeout and a node `TIMEOUT_ERROR` each
    /// move on to the next endpoint.
    #[tokio::test]
    async fn test_transport_failures_and_timeouts_fail_over() {
        let timeout = rpc_error(Some("TIMEOUT_ERROR"), Value::Null, "Timeout".into());
        let transport = UrlTransport::new([
            (PRIMARY, vec![Reply::Fail { retryable: true }]),
            (SECOND, vec![Reply::Http(408, timeout)]),
            (THIRD, vec![ok_reply()]),
        ]);
        let client = failover_client(
            &transport,
            RetryConfig::none(),
            [PRIMARY.into(), SECOND.into(), THIRD.into()],
        );

        status_request(&client).await.unwrap();
        assert_eq!(transport.urls(), [PRIMARY, SECOND, THIRD]);

        // Over reqwest: a port nothing listens on, then a server that accepts
        // the connection and never answers.
        let refused = {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            format!("http://{}", listener.local_addr().unwrap())
        };
        let silent = TcpListener::bind("127.0.0.1:0").unwrap();
        let hangs = format!("http://{}", silent.local_addr().unwrap());
        let (answers, server, _) = scripted_server(vec![Conn::Respond]);
        let http = crate::reqwest::Client::builder()
            .timeout(Duration::from_millis(300))
            .build()
            .unwrap();
        let client = RpcClient::with_transport_and_retry_config(
            refused,
            Arc::new(transport::ReqwestTransport::with_client(http)),
            RetryConfig::none(),
        )
        .fallback(hangs)
        .fallback(answers);

        let result = status_request(&client).await.unwrap();
        assert_eq!(result, serde_json::json!({ "ok": true }));
        server.join().unwrap();
        drop(silent);
    }

    /// An error that won't change on another node is returned at once.
    #[tokio::test]
    async fn test_non_retryable_errors_do_not_try_the_fallback() {
        let unknown_account = handler_error_reply(
            "UNKNOWN_ACCOUNT",
            serde_json::json!({
                "requested_account_id": "nobody.near",
                "block_height": 1,
                "block_hash": "11111111111111111111111111111111",
            }),
        );
        let transport =
            UrlTransport::new([(PRIMARY, vec![unknown_account]), (SECOND, vec![ok_reply()])]);
        let client = failover_client(&transport, fast_retries(3), [PRIMARY.into(), SECOND.into()]);

        let account: AccountId = "nobody.near".parse().unwrap();
        let error = client
            .view_account(&account, Finality::Final)
            .await
            .unwrap_err();
        assert!(
            matches!(error, RpcError::AccountNotFound { .. }),
            "{error:?}"
        );
        assert_eq!(transport.urls(), [PRIMARY]);
    }

    /// `sandbox_fast_forward` may have been applied by a node that didn't
    /// answer, so it isn't sent to a fallback either.
    #[tokio::test]
    async fn test_sandbox_fast_forward_is_not_sent_to_a_fallback() {
        let transport = UrlTransport::new([
            (PRIMARY, vec![Reply::Fail { retryable: true }]),
            (SECOND, vec![ok_reply()]),
        ]);
        let client = failover_client(&transport, fast_retries(2), [PRIMARY.into(), SECOND.into()]);

        let error = client
            .request::<_, Value>(
                "sandbox_fast_forward",
                serde_json::json!({ "delta_height": 1 }),
            )
            .await
            .unwrap_err();
        assert!(error.is_retryable(), "{error:?}");
        assert_eq!(transport.urls(), [PRIMARY]);
    }

    /// `max_retries` counts rounds over every endpoint: `RetryConfig::none()`
    /// tries each endpoint once, two retries try each three times, always in
    /// order from the primary, and the last endpoint's error is returned.
    #[tokio::test]
    async fn test_each_round_tries_every_endpoint_in_order() {
        for (retry_config, rounds) in [(RetryConfig::none(), 1), (fast_retries(2), 3)] {
            let transport = UrlTransport::new([
                (PRIMARY, vec![Reply::Http(503, b"unavailable".to_vec())]),
                (SECOND, vec![Reply::Fail { retryable: true }]),
                (THIRD, vec![Reply::Http(502, b"bad gateway".to_vec())]),
            ]);
            let client = failover_client(
                &transport,
                retry_config,
                [PRIMARY.into(), SECOND.into(), THIRD.into()],
            );

            let error = status_request(&client).await.unwrap_err();
            assert!(
                matches!(
                    error,
                    RpcError::Network {
                        status_code: Some(502),
                        ..
                    }
                ),
                "{error:?}"
            );
            assert_eq!(transport.urls(), [PRIMARY, SECOND, THIRD].repeat(rounds));
        }
    }

    /// The backoff delay comes once per round, not once per endpoint: two
    /// retries over three endpoints wait twice.
    #[tokio::test]
    async fn test_backoff_comes_only_between_rounds() {
        let transport = UrlTransport::new([
            (PRIMARY, vec![Reply::Fail { retryable: true }]),
            (SECOND, vec![Reply::Fail { retryable: true }]),
            (THIRD, vec![Reply::Fail { retryable: true }]),
        ]);
        let delay_ms = 100;
        let retry_config = RetryConfig {
            max_retries: 2,
            initial_delay_ms: delay_ms,
            max_delay_ms: delay_ms,
        };
        let client = failover_client(
            &transport,
            retry_config,
            [PRIMARY.into(), SECOND.into(), THIRD.into()],
        );

        let started = std::time::Instant::now();
        status_request(&client).await.unwrap_err();
        let elapsed = started.elapsed();

        assert_eq!(transport.urls().len(), 9);
        // Two waits; one per failed attempt would be eight.
        assert!(
            elapsed >= Duration::from_millis(2 * delay_ms),
            "{elapsed:?}"
        );
        assert!(elapsed < Duration::from_millis(6 * delay_ms), "{elapsed:?}");
    }

    /// Every call starts at the primary, even after an earlier call was
    /// answered by a fallback.
    #[tokio::test]
    async fn test_every_call_starts_at_the_primary() {
        let transport = UrlTransport::new([
            (PRIMARY, vec![Reply::Fail { retryable: true }, ok_reply()]),
            (SECOND, vec![ok_reply()]),
        ]);
        let client = failover_client(
            &transport,
            RetryConfig::none(),
            [PRIMARY.into(), SECOND.into()],
        );

        status_request(&client).await.unwrap();
        status_request(&client).await.unwrap();
        assert_eq!(transport.urls(), [PRIMARY, SECOND, PRIMARY]);
    }

    /// Each endpoint's headers go to that endpoint only. Built through
    /// `NearBuilder`, whose `transport` wraps the `Arc` again, so this also
    /// covers the `Arc<T>` forwarding impl.
    #[tokio::test]
    async fn test_endpoint_headers_reach_only_their_endpoint() {
        let transport = UrlTransport::new([
            (PRIMARY, vec![Reply::Http(503, b"unavailable".to_vec())]),
            (SECOND, vec![Reply::Fail { retryable: true }]),
            (THIRD, vec![ok_reply()]),
        ]);
        let near = crate::Near::custom(RpcEndpoint::new(PRIMARY).bearer("primary-token"), "test")
            .fallback(RpcEndpoint::new(SECOND).header("x-api-key", "second-key"))
            .fallback(THIRD)
            .transport(transport.clone())
            .retry_config(RetryConfig::none())
            .build();

        status_request(near.rpc()).await.unwrap();
        let header = |name: &str, value: &str| vec![(name.to_string(), value.to_string())];
        assert_eq!(
            transport.headers(),
            [
                (
                    PRIMARY.to_string(),
                    header("Authorization", "Bearer primary-token")
                ),
                (SECOND.to_string(), header("x-api-key", "second-key")),
                (THIRD.to_string(), vec![]),
            ]
        );
    }

    /// Over reqwest, an endpoint's headers are sent to it alone and replace a
    /// client default header of the same name, which the other endpoints
    /// still get.
    #[tokio::test]
    async fn test_reqwest_sends_endpoint_headers_over_client_defaults() {
        let (primary, primary_server, primary_heads) = scripted_server(vec![Conn::Close]);
        let (fallback, fallback_server, fallback_heads) = scripted_server(vec![Conn::Respond]);
        let mut defaults = HeaderMap::new();
        defaults.insert("x-api-key", HeaderValue::from_static("shared-key"));
        let http = crate::reqwest::Client::builder()
            .default_headers(defaults)
            .build()
            .unwrap();
        let client = RpcClient::with_transport_and_retry_config(
            RpcEndpoint::new(primary)
                .header("X-Api-Key", "primary-key")
                .bearer("primary-token"),
            Arc::new(transport::ReqwestTransport::with_client(http)),
            RetryConfig::none(),
        )
        .fallback(fallback);

        status_request(&client).await.unwrap();
        // The servers lowercase each request head.
        let primary_head = primary_heads.recv().unwrap();
        assert!(
            primary_head.contains("x-api-key: primary-key\r\n"),
            "{primary_head}"
        );
        assert!(
            primary_head.contains("authorization: bearer primary-token\r\n"),
            "{primary_head}"
        );
        assert!(!primary_head.contains("shared-key"), "{primary_head}");
        assert!(
            primary_head.contains("content-type: application/json\r\n"),
            "{primary_head}"
        );
        let fallback_head = fallback_heads.recv().unwrap();
        assert!(
            fallback_head.contains("x-api-key: shared-key\r\n"),
            "{fallback_head}"
        );
        assert!(!fallback_head.contains("primary"), "{fallback_head}");
        primary_server.join().unwrap();
        fallback_server.join().unwrap();
    }

    /// A header HTTP doesn't allow fails the request without retrying, and
    /// the error names the header but not its value.
    #[tokio::test]
    async fn test_reqwest_rejects_an_invalid_endpoint_header() {
        for endpoint in [
            RpcEndpoint::new("http://127.0.0.1:1").header("bad name", "SECRET"),
            RpcEndpoint::new("http://127.0.0.1:1").header("x-api-key", "SECRET\nnext"),
        ] {
            let client = RpcClient::new(endpoint).retry_config(fast_retries(2));
            let error = status_request(&client).await.unwrap_err();
            assert!(
                matches!(
                    error,
                    RpcError::Network {
                        retryable: false,
                        ..
                    }
                ),
                "{error:?}"
            );
            assert!(!error.to_string().contains("SECRET"), "{error}");
        }
    }

    /// `Debug` shows each endpoint's host and header names, never the keys.
    #[test]
    fn test_debug_output_hides_endpoint_header_values() {
        let near = crate::Near::custom(
            RpcEndpoint::new("https://rpc.example.com/v3/PATHKEY").bearer("TOKEN"),
            "mainnet",
        )
        .fallback(RpcEndpoint::new("https://other.example.com").header("x-api-key", "HEADERKEY"))
        .build();

        for shown in [format!("{near:?}"), format!("{:?}", near.rpc())] {
            for secret in ["PATHKEY", "TOKEN", "HEADERKEY"] {
                assert!(!shown.contains(secret), "{secret} in {shown}");
            }
            for shown_part in [
                "https://rpc.example.com",
                "https://other.example.com",
                "Authorization",
                "x-api-key",
            ] {
                assert!(shown.contains(shown_part), "{shown_part} not in {shown}");
            }
        }
    }

    #[test]
    fn test_fallbacks_keep_the_primary_url_and_their_order() {
        let near = crate::Near::custom(PRIMARY, "mainnet")
            .fallback(SECOND)
            .fallback(RpcEndpoint::new(THIRD).bearer("key"))
            .build();
        assert_eq!(near.rpc().url(), PRIMARY);
        let urls: Vec<&str> = near
            .rpc()
            .endpoints()
            .iter()
            .map(RpcEndpoint::url)
            .collect();
        assert_eq!(urls, [PRIMARY, SECOND, THIRD]);

        let rpc = RpcClient::new(PRIMARY);
        assert_eq!(rpc.endpoints().len(), 1);
        let rpc = rpc.fallback(SECOND).retry_config(RetryConfig::none());
        assert_eq!(rpc.clone().endpoints().len(), 2);
    }

    /// A send whose primary timed out goes to the fallback with the same
    /// signed bytes; the fallback's outcome is the answer.
    #[tokio::test]
    async fn test_send_tx_resends_the_same_bytes_to_a_fallback() {
        let pending = rpc_error(
            Some("TIMEOUT_ERROR"),
            serde_json::json!({
                "cause": "PENDING",
                "status": { "final_execution_status": "INCLUDED" }
            }),
            "Timeout".into(),
        );
        let executed = rpc_result(serde_json::json!({ "final_execution_status": "FINAL" }));
        let transport = UrlTransport::new([
            (PRIMARY, vec![Reply::Http(408, pending)]),
            (SECOND, vec![Reply::Http(200, executed)]),
        ]);
        let client = failover_client(&transport, fast_retries(3), [PRIMARY.into(), SECOND.into()]);

        let secret = crate::types::SecretKey::generate_ed25519();
        let signed_tx = crate::types::Transaction::new(
            "alice.testnet".parse().unwrap(),
            secret.public_key(),
            1,
            "bob.testnet".parse().unwrap(),
            CryptoHash::ZERO,
            vec![],
        )
        .sign(&secret);

        let response = client
            .send_tx(&signed_tx, TxExecutionStatus::Final)
            .await
            .unwrap();
        assert_eq!(response.transaction_hash, signed_tx.get_hash());
        let sent = signed_tx.to_base64();
        assert_eq!(
            transport.signed_txs(),
            [
                (PRIMARY.to_string(), sent.clone()),
                (SECOND.to_string(), sent)
            ]
        );
    }

    /// `send_tx` takes a V0 transaction as itself or wrapped in a
    /// `SignedTransactionV1` and sends the same bytes; a gas-key V1 is sent
    /// tagged, and its hash fills in the response and a timeout.
    #[tokio::test]
    async fn test_send_tx_takes_both_signed_transaction_forms() {
        use crate::types::{NonceMode, SignedTransactionV1, Transaction};

        let accepted = || {
            Reply::Http(
                200,
                rpc_result(serde_json::json!({ "final_execution_status": "NONE" })),
            )
        };
        let timeout = Reply::Http(
            408,
            rpc_error(Some("TIMEOUT_ERROR"), Value::Null, "Timeout".into()),
        );
        let transport = UrlTransport::new([(PRIMARY, vec![accepted(), accepted(), timeout])]);
        let client = failover_client(&transport, RetryConfig::none(), [PRIMARY.into()]);

        let secret = crate::types::SecretKey::generate_ed25519();
        let tx = Transaction::new(
            "alice.testnet".parse().unwrap(),
            secret.public_key(),
            7,
            "bob.testnet".parse().unwrap(),
            CryptoHash::ZERO,
            vec![],
        );
        let v0 = tx.clone().sign(&secret);
        let wrapped = SignedTransactionV1::from(v0.clone());
        let gas_key = tx.into_gas_key_v1(2, NonceMode::Monotonic).sign(&secret);

        let status = TxExecutionStatus::None;
        let response = client.send_tx(&v0, status).await.unwrap();
        assert_eq!(response.transaction_hash, v0.get_hash());
        let response = client.send_tx(&wrapped, status).await.unwrap();
        assert_eq!(response.transaction_hash, v0.get_hash());
        let error = client.send_tx(&gas_key, status).await.unwrap_err();
        assert!(
            matches!(error, RpcError::Timeout { transaction_hash: Some(h), .. }
                if h == gas_key.get_hash()),
            "{error:?}"
        );

        let sent: Vec<String> = transport.signed_txs().into_iter().map(|(_, b)| b).collect();
        assert_eq!(sent, [v0.to_base64(), v0.to_base64(), gas_key.to_base64()]);
        assert_ne!(gas_key.get_hash(), v0.get_hash());
    }

    /// One `view_state` page holding `keys` (all with value `b"v"`), with an
    /// optional `last_key` continuation cursor.
    fn view_state_page(keys: &[&[u8]], last_key: Option<&[u8]>) -> serde_json::Value {
        let values: Vec<_> = keys
            .iter()
            .map(|key| {
                serde_json::json!({ "key": STANDARD.encode(key), "value": STANDARD.encode(b"v") })
            })
            .collect();
        let mut page = serde_json::json!({
            "values": values,
            "block_height": 9u64,
            "block_hash": "H33oNAtVZDJjhpncQb5LY6NxYzQLMMVLptq99mwmLmnj",
        });
        if let Some(cursor) = last_key {
            page["last_key"] = STANDARD.encode(cursor).into();
        }
        page
    }

    #[tokio::test]
    async fn test_view_state_all_page_size_zero_still_sends_default_limit() {
        // Regression for #294: an omitted `limit` makes nearcore treat the first
        // request as unpaginated and apply the TOO_LARGE_CONTRACT_STATE gate,
        // so `page_size == 0` must still put a positive `limit` on the wire.
        let transport = CountingTransport::results([
            view_state_page(&[b"sea", b"seb"], Some(b"seb")),
            view_state_page(&[b"sec"], None),
        ]);
        let account: AccountId = "poolv1.near".parse().unwrap();

        let all = transport
            .client()
            .view_state_all(&account, b"se", 0, BlockReference::Height(1))
            .await
            .unwrap();
        let keys: Vec<&[u8]> = all.values.iter().map(|item| item.key.as_slice()).collect();
        assert_eq!(keys, [b"sea", b"seb", b"sec"]);
        // The block fields come from the first page (all pages are pinned to it).
        assert_eq!(all.block_height, 9);
        assert_eq!(
            all.block_hash,
            "H33oNAtVZDJjhpncQb5LY6NxYzQLMMVLptq99mwmLmnj"
                .parse::<CryptoHash>()
                .unwrap()
        );

        let params = transport.params();
        assert_eq!(params.len(), 2, "one request per page");
        assert_eq!(params[0]["limit"], RpcClient::DEFAULT_VIEW_STATE_PAGE_SIZE);
        assert_eq!(params[0]["limit"], 10_000);
        assert_eq!(params[0]["prefix_base64"], STANDARD.encode(b"se"));
        assert!(
            params[0].get("after_key_base64").is_none(),
            "first page has no cursor"
        );
        // The second page continues from `last_key`, stays paginated, and is
        // pinned to the block hash the first page reported rather than
        // re-sending the caller's (possibly moving) reference.
        assert_eq!(params[1]["limit"], RpcClient::DEFAULT_VIEW_STATE_PAGE_SIZE);
        assert_eq!(params[1]["after_key_base64"], STANDARD.encode(b"seb"));
        assert_eq!(params[0]["block_id"], 1);
        assert_eq!(
            params[1]["block_id"],
            "H33oNAtVZDJjhpncQb5LY6NxYzQLMMVLptq99mwmLmnj"
        );
    }

    #[tokio::test]
    async fn test_view_state_all_pins_later_pages_without_resolving_finality_up_front() {
        // A finality reference goes straight to the first `view_state` page (no
        // separate `block` round trip); later pages use that page's hash.
        let transport = CountingTransport::results([
            view_state_page(&[b"a"], Some(b"a")),
            view_state_page(&[b"b"], None),
        ]);
        let account: AccountId = "app.near".parse().unwrap();

        let all = transport
            .client()
            .view_state_all(&account, b"", 1, BlockReference::Finality(Finality::Final))
            .await
            .unwrap();
        assert_eq!(all.values.len(), 2);
        assert_eq!(all.block_height, 9);

        let params = transport.params();
        assert_eq!(params.len(), 2, "two pages, no extra block lookup");
        assert_eq!(params[0]["request_type"], "view_state");
        assert_eq!(params[0]["finality"], "final");
        assert!(params[0].get("block_id").is_none());
        assert!(params[1].get("finality").is_none());
        assert_eq!(
            params[1]["block_id"],
            "H33oNAtVZDJjhpncQb5LY6NxYzQLMMVLptq99mwmLmnj"
        );
    }

    #[tokio::test]
    async fn test_view_state_sends_only_a_positive_limit() {
        // `(limit, expected params.limit)`: nearcore rejects `limit: 0`.
        let cases = [
            (None, None),
            (Some(0), None),
            (Some(1), Some(1)),
            (Some(7), Some(7)),
        ];
        for (limit, expected) in cases {
            let transport = CountingTransport::results([view_state_page(&[b"k"], None)]);
            let account: AccountId = "app.near".parse().unwrap();
            transport
                .client()
                .view_state(&account, b"", Some(b"a"), limit, BlockReference::Height(1))
                .await
                .unwrap();
            let params = &transport.params()[0];
            assert_eq!(
                params.get("limit").and_then(serde_json::Value::as_u64),
                expected,
                "{limit:?}"
            );
            assert_eq!(params["after_key_base64"], STANDARD.encode(b"a"));
        }
    }

    #[tokio::test]
    async fn test_view_state_all_forwards_explicit_page_size() {
        let transport = CountingTransport::results([view_state_page(&[b"k"], None)]);
        let account: AccountId = "app.near".parse().unwrap();

        let all = transport
            .client()
            .view_state_all(&account, b"", 25, BlockReference::Height(1))
            .await
            .unwrap();
        assert_eq!(all.values.len(), 1);
        assert_eq!(all.block_height, 9);

        let params = transport.params();
        assert_eq!(params.len(), 1);
        assert_eq!(params[0]["limit"], 25);
    }

    #[tokio::test]
    async fn test_view_state_all_result_is_ergonomic() {
        // `ViewStateAllResult` holds its entries in `values` and iterates by
        // value and by reference.
        let transport = CountingTransport::results([
            view_state_page(&[b"a"], Some(b"a")),
            view_state_page(&[b"b"], None),
        ]);
        let account: AccountId = "app.near".parse().unwrap();

        let all = transport
            .client()
            .view_state_all(&account, b"", 1, BlockReference::Height(1))
            .await
            .unwrap();
        assert_eq!(all.values.len(), 2);
        assert_eq!(all.values[0].key, b"a");
        assert!(all.values.iter().all(|item| item.value == b"v"));
        let by_ref: Vec<&crate::types::StateItem> = (&all).into_iter().collect();
        assert_eq!(by_ref.len(), 2);
        let mut by_value = Vec::new();
        for item in all.clone() {
            by_value.push(item.key);
        }
        assert_eq!(by_value, [b"a".to_vec(), b"b".to_vec()]);
    }

    const PAGE_ONE_HASH: &str = "H33oNAtVZDJjhpncQb5LY6NxYzQLMMVLptq99mwmLmnj";
    const ED_KEY: &str = "ed25519:6E8sCci9badyRkXb3JoRpBj5p8C6Tw41ELDZoiihKEtp";
    const SECP_KEY: &str = "secp256k1:5r22SrjrDvgY3wdQsnjgxkeAbU1VcM71FYvALEQWihjM3Xk4Be1CpETTqFccChQr4iJwDroSDVmgaWZv2AcXvYeL";

    /// One `view_access_key_list` page listing `keys` (all full-access) with
    /// an optional `last_key` cursor, read at `block_hash`.
    fn access_key_page(
        keys: &[&str],
        last_key: Option<&str>,
        block_hash: &str,
    ) -> serde_json::Value {
        let keys: Vec<_> = keys
            .iter()
            .map(|key| {
                serde_json::json!({
                    "public_key": key,
                    "access_key": { "nonce": 1u64, "permission": "FullAccess" },
                })
            })
            .collect();
        let mut page = serde_json::json!({
            "keys": keys,
            "block_height": 9u64,
            "block_hash": block_hash,
        });
        if let Some(cursor) = last_key {
            page["last_key"] = cursor.into();
        }
        page
    }

    #[tokio::test]
    async fn test_view_access_key_list_single_page_is_one_paginated_request() {
        let transport =
            CountingTransport::results([access_key_page(&[ED_KEY], None, PAGE_ONE_HASH)]);
        let account: AccountId = "alice.near".parse().unwrap();

        let list = transport
            .client()
            .view_access_key_list(&account, BlockReference::Finality(Finality::Final))
            .await
            .unwrap();
        assert_eq!(list.keys.len(), 1);
        assert_eq!(list.keys[0].public_key.to_string(), ED_KEY);
        assert_eq!(list.last_key, None);

        let params = transport.params();
        assert_eq!(params.len(), 1, "no `last_key` means no second request");
        assert_eq!(params[0]["request_type"], "view_access_key_list");
        assert_eq!(params[0]["account_id"], "alice.near");
        assert_eq!(params[0]["finality"], "final");
        // Always paginated: an omitted `limit` would make the node treat the
        // request as unpaginated and fail past 100 keys.
        assert_eq!(
            params[0]["limit"],
            RpcClient::DEFAULT_VIEW_ACCESS_KEYS_PAGE_SIZE.get()
        );
        assert_eq!(params[0]["limit"], 100);
        assert!(
            params[0].get("after_key").is_none(),
            "first page has no cursor"
        );
    }

    #[tokio::test]
    async fn test_view_access_key_list_follows_last_key_pinned_to_first_block() {
        // The second page is read at a later block by a drifting node; the
        // helper must still have asked for the first page's block.
        let transport = CountingTransport::results([
            access_key_page(&[ED_KEY], Some(ED_KEY), PAGE_ONE_HASH),
            access_key_page(&[SECP_KEY], None, "11111111111111111111111111111111"),
        ]);
        let account: AccountId = "relayer.near".parse().unwrap();

        let list = transport
            .client()
            .view_access_key_list(&account, BlockReference::Finality(Finality::Final))
            .await
            .unwrap();
        let keys: Vec<String> = list.keys.iter().map(|k| k.public_key.to_string()).collect();
        assert_eq!(keys, [ED_KEY, SECP_KEY]);
        assert_eq!(list.last_key, None, "the concatenated view is complete");
        assert_eq!(list.block_hash.to_string(), PAGE_ONE_HASH);
        assert_eq!(list.block_height, 9);

        let params = transport.params();
        assert_eq!(params.len(), 2, "one request per page");
        assert_eq!(params[0]["finality"], "final");
        assert!(params[0].get("block_id").is_none());
        // Page 2 resumes after the first page's `last_key`, at its block hash.
        assert_eq!(params[1]["after_key"], ED_KEY);
        assert_eq!(params[1]["block_id"], PAGE_ONE_HASH);
        assert!(params[1].get("finality").is_none());
        assert_eq!(
            params[1]["limit"],
            RpcClient::DEFAULT_VIEW_ACCESS_KEYS_PAGE_SIZE.get()
        );
    }

    #[tokio::test]
    async fn test_view_access_key_list_stops_when_the_cursor_stalls() {
        // A page that hands back the cursor it was asked from, then an empty
        // page with a fresh cursor: each ends the walk instead of looping.
        let account: AccountId = "relayer.near".parse().unwrap();
        let block = || BlockReference::Finality(Finality::Final);

        let repeated = CountingTransport::results([
            access_key_page(&[ED_KEY], Some(ED_KEY), PAGE_ONE_HASH),
            access_key_page(&[SECP_KEY], Some(ED_KEY), PAGE_ONE_HASH),
        ]);
        let list = repeated
            .client()
            .view_access_key_list(&account, block())
            .await
            .unwrap();
        let keys: Vec<String> = list.keys.iter().map(|k| k.public_key.to_string()).collect();
        assert_eq!(keys, [ED_KEY, SECP_KEY]);
        assert_eq!(list.last_key, None);
        assert_eq!(repeated.params().len(), 2);

        let empty = CountingTransport::results([
            access_key_page(&[ED_KEY], Some(ED_KEY), PAGE_ONE_HASH),
            access_key_page(&[], Some(SECP_KEY), PAGE_ONE_HASH),
        ]);
        let list = empty
            .client()
            .view_access_key_list(&account, block())
            .await
            .unwrap();
        assert_eq!(list.keys.len(), 1);
        assert_eq!(list.last_key, None);
        assert_eq!(empty.params().len(), 2);
    }

    #[tokio::test]
    async fn test_view_access_key_list_page_passes_cursor_and_limit_through() {
        let ml_dsa_hash = format!("ml-dsa-65-hash:{}", bs58::encode([7u8; 32]).into_string());
        let transport = CountingTransport::results([access_key_page(
            &[SECP_KEY, &ml_dsa_hash],
            Some(&ml_dsa_hash),
            PAGE_ONE_HASH,
        )]);
        let account: AccountId = "relayer.near".parse().unwrap();
        let after: PublicKeyHandle = ED_KEY.parse().unwrap();

        let page = transport
            .client()
            .view_access_key_list_page(
                &account,
                Some(&after),
                NonZeroU32::new(2),
                BlockReference::Height(1),
            )
            .await
            .unwrap();
        assert_eq!(page.keys.len(), 2);
        // The cursor comes back as a handle, ready to send as `after_key`.
        let last_key = page.last_key.expect("truncated page carries a cursor");
        assert!(last_key.is_ml_dsa65_hash());
        assert_eq!(last_key.to_string(), ml_dsa_hash);

        let params = transport.params();
        assert_eq!(params.len(), 1);
        assert_eq!(params[0]["request_type"], "view_access_key_list");
        assert_eq!(params[0]["after_key"], ED_KEY);
        assert_eq!(params[0]["limit"], 2);
        assert_eq!(params[0]["block_id"], 1);
    }

    #[tokio::test]
    async fn test_view_access_key_list_page_unpaginated_sends_neither_param() {
        let transport = CountingTransport::results([access_key_page(&[], None, PAGE_ONE_HASH)]);
        let account: AccountId = "alice.near".parse().unwrap();

        let page = transport
            .client()
            .view_access_key_list_page(
                &account,
                None,
                None,
                BlockReference::Finality(Finality::Final),
            )
            .await
            .unwrap();
        assert!(page.keys.is_empty());

        let params = transport.params();
        assert!(params[0].get("after_key").is_none());
        assert!(params[0].get("limit").is_none());
    }

    #[tokio::test]
    async fn test_gas_price_sends_the_hash_or_null() {
        let price = serde_json::json!({ "gas_price": "100000000" });
        let transport = CountingTransport::results([price.clone(), price]);
        let client = transport.client();
        let hash = CryptoHash::hash(b"block");
        client.gas_price(Some(&hash)).await.unwrap();
        client.gas_price(None).await.unwrap();
        assert_eq!(
            transport.params(),
            [
                serde_json::json!([hash.to_string()]),
                serde_json::json!([null])
            ]
        );
    }

    #[test]
    fn test_parse_rpc_error_too_many_access_keys() {
        // Wire shape of nearcore's `RpcQueryError::TooManyAccessKeys`.
        let error: JsonRpcError = serde_json::from_value(serde_json::json!({
            "code": -32000,
            "message": "Server error",
            "data": "Account relayer.near has more than 100 access keys; use a paginated view_access_key_list request",
            "name": "HANDLER_ERROR",
            "cause": {
                "name": "TOO_MANY_ACCESS_KEYS",
                "info": {
                    "requested_account_id": "relayer.near",
                    "limit": 100,
                    "block_height": 211889547,
                    "block_hash": PAGE_ONE_HASH,
                }
            }
        }))
        .unwrap();
        let parsed = parse_rpc_error(&error);
        match &parsed {
            RpcError::TooManyAccessKeys {
                account_id,
                limit,
                block_height,
                block_hash,
            } => {
                assert_eq!(account_id.as_str(), "relayer.near");
                assert_eq!(*limit, 100);
                assert_eq!(*block_height, Some(211889547));
                assert_eq!(
                    block_hash.map(|h| h.to_string()).as_deref(),
                    Some(PAGE_ONE_HASH)
                );
            }
            other => panic!("expected TooManyAccessKeys, got {other:?}"),
        }
        // Deterministic: re-sending the same unpaginated request can't help.
        assert!(!parsed.is_retryable());
        assert_eq!(parsed.block_height(), Some(211889547));
        assert_eq!(
            parsed.to_string(),
            "account relayer.near has more than 100 access keys; use a paginated view_access_key_list request"
        );
    }

    #[test]
    fn test_parse_rpc_error_too_many_access_keys_without_limit_falls_through() {
        let error = handler_error(
            "TOO_MANY_ACCESS_KEYS",
            Some(serde_json::json!({ "requested_account_id": "relayer.near" })),
            None,
        );
        let result = parse_rpc_error(&error);
        assert!(
            matches!(result, RpcError::Rpc { code: -32000, .. }),
            "expected generic Rpc error, got {result:?}"
        );
    }

    #[test]
    fn test_redact_url_shows_only_scheme_and_host() {
        for (url, shown) in [
            (
                "https://rpc.mainnet.near.org",
                "https://rpc.mainnet.near.org",
            ),
            (
                "https://user:secret@rpc.provider.com/v1",
                "https://rpc.provider.com",
            ),
            (
                "https://user:p@ss@rpc.provider.com:3030?api_key=secret123",
                "https://rpc.provider.com:3030",
            ),
            ("http://token@127.0.0.1:3030/", "http://127.0.0.1:3030"),
            ("http://[::1]:3030/v1", "http://[::1]:3030"),
            // Keys in the path are hidden too.
            (
                "https://mainnet.infura.io/v3/PATHKEY",
                "https://mainnet.infura.io",
            ),
            ("https://go.getblock.io/PATHKEY/", "https://go.getblock.io"),
            ("https://rpc.ankr.com/near/PATHKEY", "https://rpc.ankr.com"),
            // An `@` in the path is not userinfo.
            (
                "https://rpc.provider.com/v1/@scope",
                "https://rpc.provider.com",
            ),
            (
                "https://rpc.provider.com/v1?api_key=secret123",
                "https://rpc.provider.com",
            ),
            (
                "https://rpc.provider.com?api_key=secret123",
                "https://rpc.provider.com",
            ),
            (
                "https://rpc.provider.com#section",
                "https://rpc.provider.com",
            ),
            (
                "https://rpc.provider.com/v1?key=val#frag",
                "https://rpc.provider.com",
            ),
            // An unencoded `?` or `#` in the password leaves no valid host
            // before it, and can't be told apart from a bad port followed by
            // a query, so neither side is shown.
            ("https://user:p?ss@rpc.provider.com/", "https://…"),
            ("https://user:p#ss@rpc.provider.com", "https://…"),
            (
                "https://user:p?ss@rpc.provider.com:3030?api_key=secret123",
                "https://…",
            ),
            ("https://rpc.provider.com:bad?k=a@SECRET", "https://…"),
            ("https://user:p?apikey=a@SECRET", "https://…"),
            ("https://user:SECRET?", "https://…"),
            // An `@` in the query or fragment is not userinfo.
            (
                "https://rpc.provider.com?email=foo@bar&api_key=SECRET",
                "https://rpc.provider.com",
            ),
            (
                "https://rpc.provider.com?apikey=user@SECRET",
                "https://rpc.provider.com",
            ),
            (
                "https://rpc.provider.com#user@SECRET",
                "https://rpc.provider.com",
            ),
            // A `://` in the query is not the scheme.
            (
                "rpc.provider.com?apikey=SECRET&redirect=https://other.example",
                "rpc.provider.com",
            ),
        ] {
            assert_eq!(redact_url(url), shown, "{url}");
        }
    }

    #[test]
    fn test_is_retryable_status() {
        // Retryable statuses
        assert!(is_retryable_status(408)); // Request Timeout
        assert!(is_retryable_status(429)); // Too Many Requests
        assert!(is_retryable_status(500)); // Internal Server Error
        assert!(is_retryable_status(502)); // Bad Gateway
        assert!(is_retryable_status(503)); // Service Unavailable
        assert!(is_retryable_status(504)); // Gateway Timeout
        assert!(is_retryable_status(599)); // Edge of 5xx range

        // Non-retryable statuses
        assert!(!is_retryable_status(200)); // OK
        assert!(!is_retryable_status(201)); // Created
        assert!(!is_retryable_status(400)); // Bad Request
        assert!(!is_retryable_status(401)); // Unauthorized
        assert!(!is_retryable_status(403)); // Forbidden
        assert!(!is_retryable_status(404)); // Not Found
        assert!(!is_retryable_status(422)); // Unprocessable Entity
    }

    #[test]
    fn test_invalid_transaction_parses_invalid_nonce() {
        use crate::types::InvalidTxError;
        let data = serde_json::json!({
            "TxExecutionError": {
                "InvalidTxError": {
                    "InvalidNonce": {
                        "tx_nonce": 5,
                        "ak_nonce": 10
                    }
                }
            }
        });
        let err = RpcError::invalid_tx("invalid nonce", Some(data));
        match err {
            RpcError::InvalidTx(InvalidTxError::InvalidNonce {
                tx_nonce, ak_nonce, ..
            }) => {
                assert_eq!(tx_nonce, 5);
                assert_eq!(ak_nonce, 10);
            }
            other => panic!("Expected InvalidTx(InvalidNonce), got: {other:?}"),
        }
    }

    #[test]
    fn test_invalid_transaction_parses_top_level_invalid_tx() {
        use crate::types::InvalidTxError;
        // Some RPC versions put InvalidTxError at the top level
        let data = serde_json::json!({
            "InvalidTxError": {
                "NotEnoughBalance": {
                    "signer_id": "alice.near",
                    "balance": "1000000000000000000000000",
                    "cost": "9000000000000000000000000"
                }
            }
        });
        let err = RpcError::invalid_tx("insufficient balance", Some(data));
        assert!(
            matches!(
                err,
                RpcError::InvalidTx(InvalidTxError::NotEnoughBalance { .. })
            ),
            "Expected InvalidTx(NotEnoughBalance), got: {err:?}"
        );
    }

    #[test]
    fn test_invalid_transaction_falls_back_on_unparseable() {
        // When data doesn't contain a parseable InvalidTxError, falls back
        let data = serde_json::json!({ "SomeOtherError": {} });
        let err = RpcError::invalid_tx("some error", Some(data));
        assert!(matches!(err, RpcError::InvalidTxUnparsed { .. }));
    }

    #[test]
    fn test_parse_rpc_error_unknown_account() {
        let error = handler_error(
            "UNKNOWN_ACCOUNT",
            Some(serde_json::json!({
                "requested_account_id": "nonexistent.near",
                "block_height": 243803761,
                "block_hash": "11111111111111111111111111111111"
            })),
            None,
        );
        let result = parse_rpc_error(&error);
        assert!(matches!(
            result,
            RpcError::AccountNotFound {
                block_height: Some(243_803_761),
                block_hash: Some(CryptoHash::ZERO),
                ..
            }
        ));
    }

    #[test]
    fn test_parse_rpc_error_unknown_access_key_legacy() {
        // Legacy `query` endpoint includes requested_account_id in info
        let error = handler_error(
            "UNKNOWN_ACCESS_KEY",
            Some(serde_json::json!({
                "requested_account_id": "alice.near",
                "public_key": "ed25519:6E8sCci9badyRkXb3JoRpBj5p8C6Tw41ELDZoiihKEtp"
            })),
            None,
        );
        let result = parse_rpc_error(&error);
        match result {
            RpcError::AccessKeyNotFound {
                account_id,
                public_key,
                block_height,
                block_hash,
            } => {
                assert_eq!(account_id.as_str(), "alice.near");
                assert!(public_key.to_string().contains("ed25519:"));
                assert_eq!(block_height, None);
                assert_eq!(block_hash, None);
            }
            _ => panic!("Expected AccessKeyNotFound error, got {:?}", result),
        }
    }

    #[test]
    fn test_parse_rpc_error_unknown_access_key_experimental() {
        // EXPERIMENTAL_view_access_key omits requested_account_id from info
        let error = handler_error("UNKNOWN_ACCESS_KEY", Some(serde_json::json!({
                    "public_key": "ed25519:6E8sCci9badyRkXb3JoRpBj5p8C6Tw41ELDZoiihKEtp",
                    "block_height": 243789592,
                    "block_hash": "EC5A7qc6rixfN8T4T9Gkt78H5pAsvdcjAos8Z7kFLJgi"
                })), Some(serde_json::Value::String(
                "Access key for public key ed25519:6E8sCci9badyRkXb3JoRpBj5p8C6Tw41ELDZoiihKEtp does not exist while viewing".to_string()
            )));
        let result = parse_rpc_error(&error);
        match result {
            RpcError::AccessKeyNotFound {
                account_id,
                public_key,
                block_height,
                block_hash,
            } => {
                // account_id falls back to "unknown" — caller enriches it
                assert_eq!(account_id.as_str(), "unknown");
                assert!(public_key.to_string().contains("ed25519:"));
                assert_eq!(block_height, Some(243_789_592));
                assert_eq!(
                    block_hash.map(|h| h.to_string()).as_deref(),
                    Some("EC5A7qc6rixfN8T4T9Gkt78H5pAsvdcjAos8Z7kFLJgi")
                );
            }
            _ => panic!("Expected AccessKeyNotFound error, got {:?}", result),
        }
    }

    #[test]
    fn test_parse_rpc_error_unknown_gas_key() {
        // nearcore's `RpcQueryError::UnknownGasKey { public_key, block_height,
        // block_hash }` as serialized by the `query` endpoint for
        // `view_gas_key_nonces`; the account is not on the wire.
        let error: JsonRpcError = serde_json::from_value(serde_json::json!({
            "code": -32000,
            "message": "Server error",
            "data": "Gas key for public key ed25519:6E8sCci9badyRkXb3JoRpBj5p8C6Tw41ELDZoiihKEtp does not exist while viewing",
            "name": "HANDLER_ERROR",
            "cause": {
                "name": "UNKNOWN_GAS_KEY",
                "info": {
                    "public_key": "ed25519:6E8sCci9badyRkXb3JoRpBj5p8C6Tw41ELDZoiihKEtp",
                    "block_height": 243789592,
                    "block_hash": "EC5A7qc6rixfN8T4T9Gkt78H5pAsvdcjAos8Z7kFLJgi"
                }
            }
        }))
        .unwrap();
        match parse_rpc_error(&error) {
            RpcError::GasKeyNotFound {
                account_id,
                public_key,
                block_height,
                block_hash,
            } => {
                assert_eq!(account_id.as_str(), "unknown");
                assert_eq!(
                    public_key.to_string(),
                    "ed25519:6E8sCci9badyRkXb3JoRpBj5p8C6Tw41ELDZoiihKEtp"
                );
                assert_eq!(block_height, Some(243_789_592));
                assert_eq!(
                    block_hash.map(|h| h.to_string()).as_deref(),
                    Some("EC5A7qc6rixfN8T4T9Gkt78H5pAsvdcjAos8Z7kFLJgi")
                );
            }
            other => panic!("expected GasKeyNotFound, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_view_gas_key_nonces_patches_account_into_gas_key_not_found() {
        let account_id: AccountId = "alice.near".parse().unwrap();
        let public_key: PublicKey = "ed25519:6E8sCci9badyRkXb3JoRpBj5p8C6Tw41ELDZoiihKEtp"
            .parse()
            .unwrap();
        let error = rpc_with_handler_error(
            "UNKNOWN_GAS_KEY",
            serde_json::json!({
                "public_key": public_key,
                "block_height": 100,
                "block_hash": "11111111111111111111111111111111",
            }),
        )
        .view_gas_key_nonces(
            &account_id,
            &public_key,
            BlockReference::Finality(Finality::Final),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(
                &error,
                RpcError::GasKeyNotFound {
                    account_id: actual_account,
                    public_key: actual_key,
                    block_height: Some(100),
                    block_hash: Some(CryptoHash::ZERO),
                } if *actual_account == account_id && *actual_key == public_key
            ),
            "got {error:?}"
        );
    }

    #[tokio::test]
    async fn test_view_access_key_patches_account_into_access_key_not_found() {
        let account_id: AccountId = "alice.near".parse().unwrap();
        let public_key: PublicKey = "ed25519:6E8sCci9badyRkXb3JoRpBj5p8C6Tw41ELDZoiihKEtp"
            .parse()
            .unwrap();
        let error = rpc_with_handler_error(
            "UNKNOWN_ACCESS_KEY",
            serde_json::json!({
                "public_key": public_key,
                "block_height": 100,
                "block_hash": "11111111111111111111111111111111",
            }),
        )
        .view_access_key(
            &account_id,
            &public_key,
            BlockReference::Finality(Finality::Final),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(
                &error,
                RpcError::AccessKeyNotFound {
                    account_id: actual_account,
                    public_key: actual_key,
                    block_height: Some(100),
                    block_hash: Some(CryptoHash::ZERO),
                } if *actual_account == account_id && *actual_key == public_key
            ),
            "got {error:?}"
        );
    }

    /// nearcore's answer to a view of a funded but uninitialized `0u`
    /// account (`RpcQueryError::UninitializedAccount`, or the same variant of
    /// `RpcCallFunctionError`), as both `query` and the `EXPERIMENTAL_*`
    /// methods send it.
    fn uninitialized_account_body(account_id: &AccountId) -> Vec<u8> {
        rpc_error(
            Some("UNINITIALIZED_ACCOUNT"),
            serde_json::json!({
                "requested_account_id": account_id,
                "block_height": 100,
                "block_hash": "11111111111111111111111111111111",
            }),
            format!("account {account_id} exists but is not initialized").into(),
        )
    }

    #[test]
    fn test_parse_rpc_error_uninitialized_account() {
        let account_id: AccountId = "0u5ee2ed2e8fc7e7cbb0bd1e8d7c8e1aa0c33ab43f"
            .parse()
            .unwrap();
        let response: JsonRpcResponse =
            serde_json::from_slice(&uninitialized_account_body(&account_id)).unwrap();
        let error = parse_rpc_error(&response.error.unwrap());
        assert!(
            matches!(
                &error,
                RpcError::UninitializedAccount {
                    account_id: actual,
                    block_height: Some(100),
                    block_hash: Some(CryptoHash::ZERO),
                } if *actual == account_id
            ),
            "got {error:?}"
        );
        assert_eq!(error.block_height(), Some(100));
        assert_eq!(error.block_hash(), Some(CryptoHash::ZERO));
        assert!(!error.is_retryable());
        assert_eq!(
            error.to_string(),
            format!("Account not initialized: {account_id}")
        );
    }

    #[tokio::test]
    async fn test_views_of_an_uninitialized_account_report_it() {
        let account_id: AccountId = "0u5ee2ed2e8fc7e7cbb0bd1e8d7c8e1aa0c33ab43f"
            .parse()
            .unwrap();
        let public_key: PublicKey = "ed25519:6E8sCci9badyRkXb3JoRpBj5p8C6Tw41ELDZoiihKEtp"
            .parse()
            .unwrap();
        let transport = CountingTransport::new(200, uninitialized_account_body(&account_id));
        let rpc = transport.client();
        let block = || BlockReference::Finality(Finality::Final);
        let errors = [
            rpc.view_function(&account_id, "get", b"{}", block())
                .await
                .unwrap_err(),
            rpc.view_code(&account_id, block()).await.unwrap_err(),
            rpc.view_state(&account_id, b"", None, None, block())
                .await
                .unwrap_err(),
            rpc.view_access_key(&account_id, &public_key, block())
                .await
                .unwrap_err(),
            rpc.view_access_key_list(&account_id, block())
                .await
                .unwrap_err(),
            rpc.view_gas_key_nonces(&account_id, &public_key, block())
                .await
                .unwrap_err(),
        ];
        for error in errors {
            assert!(
                matches!(
                    &error,
                    RpcError::UninitializedAccount { account_id: actual, .. }
                        if *actual == account_id
                ),
                "got {error:?}"
            );
        }
        assert_eq!(transport.calls(), 6);
    }

    #[test]
    fn test_parse_rpc_error_invalid_account() {
        let error = handler_error(
            "INVALID_ACCOUNT",
            Some(serde_json::json!({
                "requested_account_id": "invalid@account",
                "block_height": 243803761,
                "block_hash": "11111111111111111111111111111111"
            })),
            None,
        );
        let result = parse_rpc_error(&error);
        assert!(
            matches!(
                &result,
                RpcError::InvalidAccount {
                    account_id,
                    block_height: Some(243_803_761),
                    block_hash: Some(CryptoHash::ZERO),
                } if account_id == "invalid@account"
            ),
            "got {result:?}"
        );
    }

    #[test]
    fn test_parse_rpc_error_maps_simple_causes() {
        type Check = fn(&RpcError) -> bool;
        let cases: [(&str, Option<Value>, Option<Value>, Check); 11] = [
            (
                "UNKNOWN_BLOCK",
                None,
                Some("12345".into()),
                |e| matches!(e, RpcError::BlockNotFound(b) if b == "12345"),
            ),
            (
                "UNKNOWN_CHUNK",
                Some(serde_json::json!({ "chunk_hash": "abc123" })),
                None,
                |e| matches!(e, RpcError::ChunkNotFound(c) if c == "abc123"),
            ),
            (
                "UNKNOWN_EPOCH",
                None,
                Some("epoch123".into()),
                |e| matches!(e, RpcError::EpochNotFound(b) if b == "epoch123"),
            ),
            (
                "UNKNOWN_RECEIPT",
                Some(serde_json::json!({ "receipt_id": "receipt123" })),
                None,
                |e| matches!(e, RpcError::ReceiptNotFound(r) if r == "receipt123"),
            ),
            ("UNAVAILABLE_SHARD", None, None, |e| {
                matches!(e, RpcError::ShardUnavailable(_))
            }),
            ("NO_SYNCED_BLOCKS", None, None, |e| {
                matches!(e, RpcError::NodeNotSynced(_))
            }),
            ("NOT_SYNCED_YET", None, None, |e| {
                matches!(e, RpcError::NodeNotSynced(_))
            }),
            (
                "INVALID_SHARD_ID",
                Some(serde_json::json!({ "shard_id": 99 })),
                None,
                |e| matches!(e, RpcError::InvalidShardId(id) if id == "99"),
            ),
            ("INVALID_TRANSACTION", None, None, |e| {
                matches!(e, RpcError::InvalidTxUnparsed { .. })
            }),
            ("PARSE_ERROR", None, None, |e| {
                matches!(e, RpcError::ParseError(_))
            }),
            ("INTERNAL_ERROR", None, None, |e| {
                matches!(e, RpcError::InternalError(_))
            }),
        ];
        for (cause, info, data, is_expected) in cases {
            let error = parse_rpc_error(&handler_error(cause, info, data));
            assert!(is_expected(&error), "{cause}: {error:?}");
        }
    }

    #[test]
    fn test_parse_rpc_error_garbage_collected_block() {
        // Real wire payload from rpc.mainnet.near.org (`view_account` at
        // `block_id: 100000000`, HTTP 200).
        let error: JsonRpcError = serde_json::from_value(serde_json::json!({
            "name": "HANDLER_ERROR",
            "cause": {
                "name": "GARBAGE_COLLECTED_BLOCK",
                "info": {
                    "block_hash": "GLCuCE2yNJWH2EfWJu7pSM8swd5qd1RG71pwV4YFbUz7",
                    "block_height": 100000000
                }
            },
            "code": -32000,
            "message": "Server error",
            "data": "The data for block #100000000 is garbage collected on this node, use an archival node to fetch historical data"
        }))
        .unwrap();
        let result = parse_rpc_error(&error);
        match &result {
            RpcError::BlockNotFound(block_ref) => {
                assert_eq!(
                    block_ref,
                    "#100000000 (GLCuCE2yNJWH2EfWJu7pSM8swd5qd1RG71pwV4YFbUz7)"
                );
            }
            other => panic!("expected BlockNotFound, got {other:?}"),
        }
        // Deterministic: must not inherit the catch-all's -32000 retry.
        assert!(!result.is_retryable());

        // rpc.testnet.near.org returns the all-zero hash when the header is
        // gone too (`unwrap_or_default()` in nearcore); don't print it.
        let error: JsonRpcError = serde_json::from_value(serde_json::json!({
            "name": "HANDLER_ERROR",
            "cause": {
                "name": "GARBAGE_COLLECTED_BLOCK",
                "info": {
                    "block_hash": "11111111111111111111111111111111",
                    "block_height": 100000000
                }
            },
            "code": -32000,
            "message": "Server error",
            "data": "The data for block #100000000 is garbage collected on this node, use an archival node to fetch historical data"
        }))
        .unwrap();
        match parse_rpc_error(&error) {
            RpcError::BlockNotFound(block_ref) => assert_eq!(block_ref, "#100000000"),
            other => panic!("expected BlockNotFound, got {other:?}"),
        }

        // No usable info: fall back to the descriptive `data` string.
        let error = handler_error(
            "GARBAGE_COLLECTED_BLOCK",
            None,
            Some(serde_json::json!(
                "The data for block #5 is garbage collected"
            )),
        );
        match parse_rpc_error(&error) {
            RpcError::BlockNotFound(block_ref) => {
                assert_eq!(block_ref, "The data for block #5 is garbage collected");
            }
            other => panic!("expected BlockNotFound, got {other:?}"),
        }
    }

    /// nearcore's `send_tx`/`tx_status`/`receipt_to_tx` handler errors that
    /// re-sending the same request can't change, as (cause, info, data).
    fn deterministic_lookup_errors() -> Vec<(&'static str, Option<serde_json::Value>, &'static str)>
    {
        let hash = "H33oNAtVZDJjhpncQb5LY6NxYzQLMMVLptq99mwmLmnj";
        vec![
            (
                "UNKNOWN_TRANSACTION",
                Some(serde_json::json!({ "requested_transaction_hash": hash })),
                "Transaction H33oNAtVZDJjhpncQb5LY6NxYzQLMMVLptq99mwmLmnj doesn't exist",
            ),
            (
                "DOES_NOT_TRACK_SHARD",
                None,
                "Node doesn't track this shard. Cannot determine whether the transaction is valid",
            ),
            (
                "DEPTH_EXCEEDED",
                Some(serde_json::json!({ "receipt_id": hash, "limit": 32 })),
                "depth limit 32 exceeded",
            ),
            (
                "UNSUPPORTED",
                Some(serde_json::json!({ "error_message": "archival only" })),
                "this node does not support receipt-to-tx lookup: archival only",
            ),
            (
                "OUTCOMES_NOT_STORED",
                None,
                "execution outcomes are not stored on this node (save_tx_outcomes=false)",
            ),
            (
                "WINDOW_TOO_LARGE",
                Some(serde_json::json!({ "requested": 5000, "maximum": 1000 })),
                "requested window 5000 exceeds maximum 1000",
            ),
            (
                "MALFORMED_HINT",
                Some(serde_json::json!({ "error_message": "bad hint" })),
                "malformed hint: bad hint",
            ),
            (
                "BUDGET_EXCEEDED",
                Some(serde_json::json!({ "scanned": 10, "limit": 5 })),
                "hint-scan budget exceeded: 10 outcomes scanned, limit 5",
            ),
        ]
    }

    #[tokio::test]
    async fn test_deterministic_lookup_errors_are_not_retried() {
        for (cause, info, data) in deterministic_lookup_errors() {
            let err = lookup_error(cause, info, data, 1).await;
            assert!(!err.is_retryable(), "{cause}: {err:?}");
        }
    }

    /// The error a `tx_status` (or, for receipt-to-tx causes,
    /// `receipt_to_tx`) call returns for this handler error, asserting the
    /// number of attempts it took.
    async fn lookup_error(
        cause: &str,
        info: Option<serde_json::Value>,
        data: &str,
        expected_calls: usize,
    ) -> RpcError {
        let body = rpc_error(Some(cause), info.unwrap_or_default(), data.into());
        let transport = CountingTransport::new(200, body);
        let client = RpcClient::with_transport_and_retry_config(
            "https://example.com",
            transport.clone(),
            fast_retries(3),
        );
        let hash: CryptoHash = "H33oNAtVZDJjhpncQb5LY6NxYzQLMMVLptq99mwmLmnj"
            .parse()
            .unwrap();
        let err = if matches!(cause, "UNKNOWN_TRANSACTION" | "DOES_NOT_TRACK_SHARD") {
            let sender: AccountId = "alice.near".parse().unwrap();
            client
                .tx_status(&hash, &sender, TxExecutionStatus::None)
                .await
                .unwrap_err()
        } else {
            client.receipt_to_tx(&hash).await.unwrap_err()
        };
        assert_eq!(transport.calls(), expected_calls, "{cause}: {err:?}");
        err
    }

    #[tokio::test]
    async fn test_deterministic_lookup_errors_are_typed() {
        let hash: CryptoHash = "H33oNAtVZDJjhpncQb5LY6NxYzQLMMVLptq99mwmLmnj"
            .parse()
            .unwrap();
        let errors = deterministic_lookup_errors();
        let mut typed = Vec::new();
        for (cause, info, data) in errors {
            typed.push(lookup_error(cause, info, data, 1).await);
        }
        let [
            unknown_tx,
            not_tracked,
            depth,
            unsupported,
            not_stored,
            window,
            hint,
            budget,
        ] = &typed[..]
        else {
            panic!("{typed:?}");
        };
        assert!(matches!(unknown_tx, RpcError::TransactionNotFound(h) if *h == hash));
        assert!(matches!(not_tracked, RpcError::ShardNotTracked));
        assert!(matches!(
            depth,
            RpcError::ReceiptToTx(ReceiptToTxError::DepthExceeded { receipt_id, limit: 32 })
                if *receipt_id == hash
        ));
        assert!(matches!(
            unsupported,
            RpcError::ReceiptToTx(ReceiptToTxError::Unsupported { message })
                if message == "archival only"
        ));
        assert!(matches!(
            not_stored,
            RpcError::ReceiptToTx(ReceiptToTxError::OutcomesNotStored)
        ));
        assert!(matches!(
            window,
            RpcError::ReceiptToTx(ReceiptToTxError::WindowTooLarge {
                requested: 5000,
                maximum: 1000
            })
        ));
        assert!(matches!(
            hint,
            RpcError::ReceiptToTx(ReceiptToTxError::MalformedHint { message })
                if message == "bad hint"
        ));
        assert!(matches!(
            budget,
            RpcError::ReceiptToTx(ReceiptToTxError::BudgetExceeded {
                scanned: 10,
                limit: 5
            })
        ));
        assert_eq!(
            unknown_tx.to_string(),
            "Transaction not found: H33oNAtVZDJjhpncQb5LY6NxYzQLMMVLptq99mwmLmnj"
        );
    }

    #[tokio::test]
    async fn test_receipt_to_tx_decodes_success_body() {
        let transport = CountingTransport::results([serde_json::json!({
            "transaction_hash": "9FtHUFBQsZ2MG77K3x3MJ9wjX3UT8zE1TczCrhZEcG8U",
            "sender_account_id": "alice.near"
        })]);
        let receipt_id = CryptoHash::hash(b"receipt");

        let response = transport.client().receipt_to_tx(&receipt_id).await.unwrap();
        assert_eq!(
            response.transaction_hash.to_string(),
            "9FtHUFBQsZ2MG77K3x3MJ9wjX3UT8zE1TczCrhZEcG8U"
        );
        assert_eq!(response.sender_account_id.as_str(), "alice.near");
        assert_eq!(
            transport.params(),
            [serde_json::json!({ "receipt_id": receipt_id.to_string() })]
        );
    }

    #[tokio::test]
    async fn test_receipt_decodes_captured_response() {
        // Verbatim testnet `EXPERIMENTAL_receipt` response: an action receipt
        // carrying a delegate action.
        let body = r#"{"jsonrpc":"2.0","result":{"predecessor_id":"bookerbob-demo.testnet","priority":0,"receipt":{"Action":{"actions":[{"Delegate":{"delegate_action":{"actions":[{"FunctionCall":{"args":"eyJyZWNlaXZlcl9pZCI6ImJvb2tlcmJvYi50ZXN0bmV0IiwiYW1vdW50IjoiMzYwMDAwMDAiLCJtc2ciOiIifQ==","deposit":"1","gas":100000000000000,"method_name":"ft_transfer_call"}}],"max_block_height":276255096,"nonce":276254834000005,"public_key":"ed25519:Ekmd7rQCvDXa2pTW5BVNS9EgexB8b4w5AuXDN2AYyAjE","receiver_id":"bookerbob-dusdc.testnet","sender_id":"t-823cb3.bookerbob-demo.testnet"},"signature":"ed25519:ywMxZiVVn3HAkCJo8xXYm5u7mRA21VxFoHVAFzXPQ8zpArNFEPY1hNeJjFa1TeBMDriAetFxzFnULV3NbbtJeMs"}}],"gas_price":"1000000000","input_data_ids":[],"is_promise_yield":false,"output_data_receivers":[],"signer_id":"bookerbob-demo.testnet","signer_public_key":"ed25519:25TTam42F2scxWqhTRZcnkm6eRamt75FNTmDfHTS9G6b"}},"receipt_id":"Go6QKRsrBjeQCrGEGzEdANhw5ZHjQCsxh38tAQeju3Em","receiver_id":"t-823cb3.bookerbob-demo.testnet"},"id":0}"#;
        let transport = CountingTransport::new(200, body);
        let receipt_id: CryptoHash = "Go6QKRsrBjeQCrGEGzEdANhw5ZHjQCsxh38tAQeju3Em"
            .parse()
            .unwrap();

        let receipt = transport.client().receipt(&receipt_id).await.unwrap();
        assert_eq!(
            transport.params(),
            [serde_json::json!({ "receipt_id": receipt_id.to_string() })]
        );
        assert_eq!(receipt.receipt_id, receipt_id);
        assert_eq!(receipt.predecessor_id.as_str(), "bookerbob-demo.testnet");
        assert_eq!(
            receipt.receiver_id.as_str(),
            "t-823cb3.bookerbob-demo.testnet"
        );
        assert_eq!(receipt.priority, Some(0));
        let crate::types::ReceiptContent::Action(action) = receipt.receipt else {
            panic!("expected an action receipt, got {:?}", receipt.receipt);
        };
        assert_eq!(action.signer_id.as_str(), "bookerbob-demo.testnet");
        assert_eq!(
            action.gas_price,
            crate::NearToken::from_yoctonear(1_000_000_000)
        );
        assert_eq!(action.is_promise_yield, Some(false));
        let [
            crate::types::ActionView::Delegate {
                delegate_action, ..
            },
        ] = action.actions.as_slice()
        else {
            panic!("expected one delegate action, got {:?}", action.actions);
        };
        assert_eq!(
            delegate_action.receiver_id.as_str(),
            "bookerbob-dusdc.testnet"
        );
        assert_eq!(delegate_action.nonce, 276_254_834_000_005);
    }

    #[tokio::test]
    async fn test_receipt_unknown_is_receipt_not_found_and_not_retried() {
        // Verbatim testnet answer for a receipt ID the node has never seen.
        let body = r#"{"jsonrpc":"2.0","error":{"name":"HANDLER_ERROR","cause":{"info":{"receipt_id":"11111111111111111111111111111111"},"name":"UNKNOWN_RECEIPT"},"code":-32000,"message":"Server error","data":{"info":{"receipt_id":"11111111111111111111111111111111"},"name":"UNKNOWN_RECEIPT"}},"id":0}"#;
        let transport = CountingTransport::new(200, body);
        let client = RpcClient::with_transport_and_retry_config(
            "https://example.com",
            transport.clone(),
            fast_retries(3),
        );

        let err = client.receipt(&CryptoHash::ZERO).await.unwrap_err();
        assert!(
            matches!(&err, RpcError::ReceiptNotFound(id) if id == "11111111111111111111111111111111"),
            "{err:?}"
        );
        assert!(!err.is_retryable());
        assert_eq!(transport.calls(), 1);
    }

    #[tokio::test]
    async fn test_clone_shares_the_transport_and_settings() {
        let transport = CountingTransport::results([serde_json::json!(1)]);
        let client = RpcClient::with_transport_and_retry_config(
            "https://example.com",
            transport.clone(),
            fast_retries(4),
        );
        let first: u64 = client
            .request("status", serde_json::json!([]))
            .await
            .unwrap();

        let clone = client.clone();
        assert_eq!(clone.url(), client.url());
        assert_eq!(clone.retry_config.max_retries, 4);
        let second: u64 = clone
            .request("status", serde_json::json!([]))
            .await
            .unwrap();
        assert_eq!((first, second), (1, 1));
        // Both requests went through the one shared transport.
        assert_eq!(transport.calls(), 2);
    }

    #[test]
    fn test_receipt_to_tx_causes_are_specific_to_that_method() {
        // The indexer also sends `UNSUPPORTED`; it is not a receipt-to-tx error.
        let error = handler_error(
            "UNSUPPORTED",
            Some(serde_json::json!({ "error_message": "no indexer" })),
            Some("unsupported indexer request: no indexer".into()),
        );
        assert!(matches!(
            parse_method_rpc_error("EXPERIMENTAL_indexer_block", &error),
            RpcError::Rpc { .. }
        ));
        assert!(matches!(
            parse_method_rpc_error("EXPERIMENTAL_receipt_to_tx", &error),
            RpcError::ReceiptToTx(ReceiptToTxError::Unsupported { .. })
        ));
    }

    #[test]
    fn test_parse_rpc_error_no_contract_code() {
        let error = handler_error(
            "NO_CONTRACT_CODE",
            Some(serde_json::json!({
                "contract_account_id": "no-contract.near",
                "block_height": 243803762,
                "block_hash": "11111111111111111111111111111111"
            })),
            None,
        );
        let result = parse_rpc_error(&error);
        assert!(matches!(
            result,
            RpcError::ContractNotDeployed {
                block_height: Some(243_803_762),
                block_hash: Some(CryptoHash::ZERO),
                ..
            }
        ));
    }

    fn no_global_contract_code_error(identifier: serde_json::Value) -> JsonRpcError {
        let info = serde_json::json!({
            "identifier": identifier,
            "block_height": 100,
            "block_hash": "11111111111111111111111111111111"
        });
        handler_error("NO_GLOBAL_CONTRACT_CODE", Some(info), None)
    }

    #[test]
    fn test_parse_rpc_error_no_global_contract_code() {
        // Account-id identifier
        let error =
            no_global_contract_code_error(serde_json::json!({ "account_id": "publisher.near" }));
        let result = parse_rpc_error(&error);
        match result {
            RpcError::GlobalContractNotFound {
                identifier: GlobalContractIdentifierView::AccountId(id),
                block_height,
                block_hash,
            } => {
                assert_eq!(id.as_str(), "publisher.near");
                assert_eq!(block_height, Some(100));
                assert_eq!(block_hash, Some(CryptoHash::ZERO));
            }
            other => panic!("expected GlobalContractNotFound(AccountId), got {other:?}"),
        }

        // Code-hash identifier
        let error = no_global_contract_code_error(
            serde_json::json!({ "hash": "11111111111111111111111111111111" }),
        );
        let result = parse_rpc_error(&error);
        assert!(matches!(
            result,
            RpcError::GlobalContractNotFound {
                identifier: GlobalContractIdentifierView::CodeHash(_),
                ..
            }
        ));
    }

    #[test]
    fn test_parse_rpc_error_no_global_contract_code_pre_2_12_shape() {
        // Before nearcore#15539 (2.12.0), the identifier serialized with
        // variant names instead of the view field names.
        let error =
            no_global_contract_code_error(serde_json::json!({ "AccountId": "publisher.near" }));
        let result = parse_rpc_error(&error);
        match result {
            RpcError::GlobalContractNotFound {
                identifier: GlobalContractIdentifierView::AccountId(id),
                ..
            } => {
                assert_eq!(id.as_str(), "publisher.near");
            }
            other => panic!("expected GlobalContractNotFound(AccountId), got {other:?}"),
        }

        let error = no_global_contract_code_error(
            serde_json::json!({ "CodeHash": "11111111111111111111111111111111" }),
        );
        let result = parse_rpc_error(&error);
        assert!(matches!(
            result,
            RpcError::GlobalContractNotFound {
                identifier: GlobalContractIdentifierView::CodeHash(_),
                ..
            }
        ));
    }

    #[test]
    fn test_parse_rpc_error_no_global_contract_code_unparseable_identifier() {
        // An unrecognized identifier shape must not demote the error to the
        // generic Rpc variant — the cause name alone identifies it.
        let error = no_global_contract_code_error(serde_json::json!({ "unexpected": 42 }));
        let result = parse_rpc_error(&error);
        assert!(matches!(result, RpcError::GlobalContractNotFound { .. }));

        // Same when the identifier field is missing entirely.
        let error = handler_error("NO_GLOBAL_CONTRACT_CODE", None, None);
        let result = parse_rpc_error(&error);
        assert!(matches!(result, RpcError::GlobalContractNotFound { .. }));
    }

    #[test]
    fn test_parse_rpc_error_too_large_contract_state() {
        // Real wire payload from rpc.mainnet.near.org: nearcore keys the
        // account as `contract_account_id`, not `account_id`.
        let error: JsonRpcError = serde_json::from_value(serde_json::json!({
            "code": -32000,
            "message": "Server error",
            "data": "State of contract wrap.near is too large to be viewed",
            "name": "HANDLER_ERROR",
            "cause": {
                "name": "TOO_LARGE_CONTRACT_STATE",
                "info": {
                    "block_hash": "E83FeM6Z7HDJ1W4VtZyhRHdpP6YYttJQe6T7N9LQNW2S",
                    "block_height": 211889547,
                    "contract_account_id": "wrap.near"
                }
            }
        }))
        .unwrap();
        match parse_rpc_error(&error) {
            RpcError::ContractStateTooLarge {
                account_id,
                block_height,
                block_hash,
            } => {
                assert_eq!(account_id.as_str(), "wrap.near");
                assert_eq!(block_height, Some(211_889_547));
                assert_eq!(
                    block_hash.map(|h| h.to_string()).as_deref(),
                    Some("E83FeM6Z7HDJ1W4VtZyhRHdpP6YYttJQe6T7N9LQNW2S")
                );
            }
            other => panic!("expected ContractStateTooLarge, got {other:?}"),
        }
    }

    #[test]
    fn test_parse_rpc_error_too_large_contract_state_legacy_account_id_key() {
        let error = handler_error(
            "TOO_LARGE_CONTRACT_STATE",
            Some(serde_json::json!({
                "account_id": "large-state.near"
            })),
            None,
        );
        match parse_rpc_error(&error) {
            RpcError::ContractStateTooLarge {
                account_id,
                block_height: None,
                block_hash: None,
            } => {
                assert_eq!(account_id.as_str(), "large-state.near");
            }
            other => panic!("expected ContractStateTooLarge, got {other:?}"),
        }
    }

    #[test]
    fn test_parse_rpc_error_too_large_contract_state_without_account_falls_through() {
        // No recognizable account key: don't invent "unknown", surface the
        // raw handler error instead.
        let error = handler_error(
            "TOO_LARGE_CONTRACT_STATE",
            Some(serde_json::json!({
                "block_height": 211889547
            })),
            None,
        );
        let result = parse_rpc_error(&error);
        assert!(
            matches!(result, RpcError::Rpc { code: -32000, .. }),
            "expected generic Rpc error, got {result:?}"
        );
    }

    #[test]
    fn test_parse_rpc_error_timeout() {
        // Legacy-style payload with a hash but no `cause` tag.
        let hash = "9FtHUFBQsZ2MG77K3x3MJ9wjX3UT8zE1TczCrhZEcG8U";
        let (tx_hash, cause) = parse_timeout(Some(serde_json::json!({ "transaction_hash": hash })));
        assert_eq!(tx_hash, Some(hash.parse().unwrap()));
        assert!(cause.is_none());
    }

    /// Build a `TIMEOUT_ERROR` exactly as nearcore 2.14 serializes it:
    /// `message: "Server error"`, `data: "Timeout"`, cause under `info`.
    fn timeout_error(info: Option<serde_json::Value>) -> JsonRpcError {
        handler_error("TIMEOUT_ERROR", info, Some(serde_json::json!("Timeout")))
    }

    fn parse_timeout(
        info: Option<serde_json::Value>,
    ) -> (Option<CryptoHash>, Option<TimeoutCause>) {
        match parse_rpc_error(&timeout_error(info)) {
            RpcError::Timeout {
                transaction_hash,
                cause,
                ..
            } => (transaction_hash, cause),
            other => panic!("expected Timeout, got {other:?}"),
        }
    }

    #[test]
    fn test_parse_timeout_legacy_bare() {
        // Pre-2.14 nodes: unit `TimeoutError`, so no `info` at all.
        assert!(matches!(parse_timeout(None), (None, None)));
        // Null / empty info are treated the same way.
        assert!(matches!(
            parse_timeout(Some(serde_json::Value::Null)),
            (None, None)
        ));
        assert!(matches!(
            parse_timeout(Some(serde_json::json!({}))),
            (None, None)
        ));
    }

    #[test]
    fn test_parse_timeout_cause_simple_variants() {
        for (info, expected) in [
            (
                serde_json::json!({ "cause": "NOT_OBSERVED" }),
                "NotObserved",
            ),
            (
                serde_json::json!({ "cause": "DOES_NOT_TRACK_SHARD", "shard_id": 3 }),
                "DoesNotTrackShard { shard_id: 3 }",
            ),
            (
                serde_json::json!({
                    "cause": "ERROR",
                    "debug_info": "tx_exists timeout, last error: None"
                }),
                r#"Error { debug_info: "tx_exists timeout, last error: None" }"#,
            ),
        ] {
            let (hash, cause) = parse_timeout(Some(info.clone()));
            assert!(hash.is_none());
            assert_eq!(format!("{:?}", cause.unwrap()), expected, "{info}");
        }
    }

    #[test]
    fn test_parse_timeout_cause_pending_without_outcome() {
        // nearcore's own fixture: observed, only INCLUDED, no outcome yet.
        let (_, cause) = parse_timeout(Some(serde_json::json!({
            "cause": "PENDING",
            "status": { "final_execution_status": "INCLUDED" }
        })));
        match cause {
            Some(TimeoutCause::Pending {
                final_execution_status,
                outcome,
            }) => {
                assert_eq!(final_execution_status, TxExecutionStatus::Included);
                assert!(outcome.is_none());
            }
            other => panic!("expected Pending, got {other:?}"),
        }
    }

    #[test]
    fn test_parse_timeout_cause_pending_with_outcome() {
        // `status` is the flattened `RpcTransactionResponse`, same shape as a
        // successful `send_tx` result.
        let (_, cause) = parse_timeout(Some(serde_json::json!({
            "cause": "PENDING",
            "status": {
                "final_execution_status": "EXECUTED_OPTIMISTIC",
                "status": { "SuccessValue": "" },
                "transaction": {
                    "signer_id": "alice.near",
                    "public_key": "ed25519:6E8sCci9badyRkXb3JoRpBj5p8C6Tw41ELDZoiihKEtp",
                    "nonce": 1,
                    "receiver_id": "bob.near",
                    "actions": [],
                    "signature": "ed25519:3s1dvMqNDCByoMnDnkhB4GPjTSXCRt4nt3Af5n1RX8W7aJ2FC6MfRf5BNXZ52EBifNJnNVBsGvke6GRYuaEYJXt5",
                    "hash": "9FtHUFBQsZ2MG77K3x3MJ9wjX3UT8zE1TczCrhZEcG8U"
                },
                "transaction_outcome": {
                    "id": "9FtHUFBQsZ2MG77K3x3MJ9wjX3UT8zE1TczCrhZEcG8U",
                    "outcome": {
                        "executor_id": "alice.near",
                        "gas_burnt": 223182562500u64,
                        "logs": [],
                        "metadata": { "gas_profile": null, "version": 3 },
                        "receipt_ids": [],
                        "status": { "SuccessValue": "" },
                        "tokens_burnt": "0"
                    },
                    "block_hash": "A6DJpKBhmAMmBuQXtY3dWbo8dGVSQ9yH7BQSJBfn8rBo",
                    "proof": []
                },
                "receipts_outcome": []
            }
        })));
        match cause {
            Some(TimeoutCause::Pending {
                final_execution_status,
                outcome,
            }) => {
                assert_eq!(
                    final_execution_status,
                    TxExecutionStatus::ExecutedOptimistic
                );
                let outcome = outcome.expect("outcome decoded");
                assert!(outcome.is_success());
            }
            other => panic!("expected Pending, got {other:?}"),
        }
    }

    #[test]
    fn test_parse_timeout_cause_unknown_preserves_raw() {
        // A tag from a future nearcore.
        let raw = serde_json::json!({ "cause": "SOMETHING_NEW", "detail": 1 });
        let (_, cause) = parse_timeout(Some(raw.clone()));
        match cause {
            Some(TimeoutCause::Unknown(value)) => assert_eq!(value, raw),
            other => panic!("expected Unknown, got {other:?}"),
        }

        // A known tag whose payload doesn't decode also keeps the raw JSON.
        let raw = serde_json::json!({ "cause": "PENDING", "status": { "bogus": true } });
        let (_, cause) = parse_timeout(Some(raw.clone()));
        match cause {
            Some(TimeoutCause::Unknown(value)) => assert_eq!(value, raw),
            other => panic!("expected Unknown, got {other:?}"),
        }
    }

    #[test]
    fn test_parse_rpc_error_contract_execution_legacy() {
        // Legacy `query` endpoint includes contract_id and method_name in info
        let error = handler_error(
            "CONTRACT_EXECUTION_ERROR",
            Some(serde_json::json!({
                "contract_id": "contract.near",
                "method_name": "my_method"
            })),
            None,
        );
        let result = parse_rpc_error(&error);
        match result {
            RpcError::ContractExecution {
                contract_id,
                method_name,
                ..
            } => {
                assert_eq!(contract_id.as_str(), "contract.near");
                assert_eq!(method_name.as_deref(), Some("my_method"));
            }
            _ => panic!("Expected ContractExecution error, got {:?}", result),
        }
    }

    #[test]
    fn test_parse_rpc_error_method_not_found_current_shape() {
        // EXPERIMENTAL_call_function omits contract_id/method_name from info,
        // but includes vm_error and a data string
        let error = handler_error(
            "CONTRACT_EXECUTION_ERROR",
            Some(serde_json::json!({
                "vm_error": { "MethodResolveError": "MethodNotFound" },
                "block_height": 243803767,
                "block_hash": "H33oNAtVZDJjhpncQb5LY6NxYzQLMMVLptq99mwmLmnj"
            })),
            Some(serde_json::json!(
                "Function call returned an error: MethodResolveError(MethodNotFound)"
            )),
        );
        let result = parse_rpc_error(&error);
        match result {
            RpcError::MethodNotFound {
                contract_id,
                method_name,
                block_height,
                block_hash,
            } => {
                // The high-level view_function caller enriches both fields.
                assert_eq!(contract_id.as_str(), "unknown");
                assert_eq!(method_name, "unknown");
                assert_eq!(block_height, Some(243_803_767));
                assert_eq!(
                    block_hash,
                    Some(
                        "H33oNAtVZDJjhpncQb5LY6NxYzQLMMVLptq99mwmLmnj"
                            .parse()
                            .unwrap()
                    )
                );
            }
            _ => panic!("Expected MethodNotFound error, got {:?}", result),
        }
    }

    #[test]
    fn test_parse_rpc_error_method_not_found_legacy_error_field() {
        let error = handler_error(
            "CONTRACT_EXECUTION_ERROR",
            Some(serde_json::json!({
                // The endpoint's initial structured shape called this
                // field `error`; current nearcore calls it `vm_error`.
                "error": { "MethodResolveError": "MethodNotFound" },
            })),
            None,
        );

        assert!(matches!(
            parse_rpc_error(&error),
            RpcError::MethodNotFound { .. }
        ));
    }

    #[test]
    fn test_parse_rpc_error_contract_panic_current_shape() {
        let error = handler_error(
            "CONTRACT_EXECUTION_ERROR",
            Some(serde_json::json!({
                "vm_error": {
                    "ExecutionError": "Smart contract panicked: invalid signature"
                },
                "block_height": 243803768,
                "block_hash": "11111111111111111111111111111111"
            })),
            None,
        );

        match parse_rpc_error(&error) {
            RpcError::ContractPanic {
                message,
                block_height: Some(243_803_768),
                block_hash: Some(CryptoHash::ZERO),
            } => assert_eq!(message, "invalid signature"),
            other => panic!("Expected ContractPanic error, got {other:?}"),
        }
    }

    #[test]
    fn test_parse_rpc_error_contract_panic_real_testnet_payload() {
        // Verbatim testnet `EXPERIMENTAL_call_function` response for a near-sdk
        // contract that panicked while deserializing its arguments.
        let panic_msg = "panicked at 'Failed to deserialize input from JSON.: Error(\"missing field `keys`\", line: 1, column: 2)', contract/src/api.rs:54:1";
        let error = handler_error(
            "CONTRACT_EXECUTION_ERROR",
            Some(serde_json::json!({
                "vm_error": {
                    "ExecutionError": format!("Smart contract panicked: {panic_msg}"),
                },
                "block_height": 263803636u64,
                "block_hash": "B7UiEhkg1AeXvUoJUEaf8cqEc8Py7XhZ66vt7jJJUHw5",
            })),
            Some(serde_json::json!(format!(
                "Function call returned an error: ExecutionError({:?})",
                format!("Smart contract panicked: {panic_msg}")
            ))),
        );

        match parse_rpc_error(&error) {
            RpcError::ContractPanic {
                message,
                block_height,
                block_hash,
            } => {
                assert_eq!(message, panic_msg);
                assert_eq!(block_height, Some(263_803_636));
                assert_eq!(
                    block_hash,
                    Some(
                        "B7UiEhkg1AeXvUoJUEaf8cqEc8Py7XhZ66vt7jJJUHw5"
                            .parse()
                            .unwrap()
                    )
                );
            }
            other => panic!("Expected ContractPanic error, got {other:?}"),
        }
    }

    #[test]
    fn test_extract_contract_panic_message_preserves_source_casing() {
        // The text after the prefix belongs to the contract author, so it is
        // passed through byte for byte rather than re-cased.
        assert_eq!(
            extract_contract_panic_message("Smart contract panicked: Insufficient balance"),
            Some("Insufficient balance".to_string())
        );
        assert_eq!(
            extract_contract_panic_message("Smart contract panicked: ERR_NOT_ENOUGH_DEPOSIT"),
            Some("ERR_NOT_ENOUGH_DEPOSIT".to_string())
        );
    }

    #[test]
    fn test_extract_contract_panic_message_ignores_non_panic_errors() {
        assert_eq!(
            extract_contract_panic_message("memory access violation"),
            None
        );
        assert_eq!(extract_contract_panic_message("Smart contract"), None);
        assert_eq!(
            extract_contract_panic_message("Smart contract panicked unexpectedly"),
            None
        );
    }

    #[test]
    fn test_extract_contract_panic_message_keeps_prefix_without_a_message() {
        // Stripping would leave nothing to show, so the raw string is kept.
        assert_eq!(
            extract_contract_panic_message("Smart contract panicked"),
            Some("Smart contract panicked".to_string())
        );
        assert_eq!(
            extract_contract_panic_message("Smart contract panicked:   "),
            Some("Smart contract panicked:   ".to_string())
        );
    }

    #[test]
    fn test_parse_rpc_error_non_panic_execution_error_stays_generic() {
        let error = handler_error(
            "CONTRACT_EXECUTION_ERROR",
            Some(serde_json::json!({
                "vm_error": {
                    "ExecutionError": "memory access violation"
                },
                "block_height": 243803769,
                "block_hash": "11111111111111111111111111111111"
            })),
            None,
        );

        match parse_rpc_error(&error) {
            RpcError::ContractExecution {
                message,
                block_height: Some(243_803_769),
                block_hash: Some(CryptoHash::ZERO),
                ..
            } => {
                assert!(message.contains("memory access violation"));
            }
            other => panic!("Expected ContractExecution error, got {other:?}"),
        }
    }

    #[test]
    fn test_parse_rpc_error_contract_panic_legacy_guest_panic_shape() {
        let error = handler_error(
            "CONTRACT_EXECUTION_ERROR",
            Some(serde_json::json!({
                "error": {
                    "HostError": {
                        "GuestPanic": {
                            "panic_msg": "legacy panic"
                        }
                    }
                },
            })),
            None,
        );

        match parse_rpc_error(&error) {
            RpcError::ContractPanic { message, .. } => assert_eq!(message, "legacy panic"),
            other => panic!("Expected ContractPanic error, got {other:?}"),
        }
    }

    #[test]
    fn test_parse_rpc_error_code_does_not_exist_experimental() {
        // EXPERIMENTAL_call_function returns CodeDoesNotExist as CONTRACT_EXECUTION_ERROR
        let error = handler_error(
            "CONTRACT_EXECUTION_ERROR",
            Some(serde_json::json!({
                "vm_error": {
                    "CompilationError": {
                        "CodeDoesNotExist": {
                            "account_id": "nonexistent.testnet"
                        }
                    }
                },
                "block_height": 243803764,
                "block_hash": "H33oNAtVZDJjhpncQb5LY6NxYzQLMMVLptq99mwmLmnj"
            })),
            Some(serde_json::json!(
                "Function call returned an error: CompilationError(CodeDoesNotExist { account_id: AccountId(\"nonexistent.testnet\") })"
            )),
        );
        let result = parse_rpc_error(&error);
        match result {
            RpcError::ContractNotDeployed {
                account_id,
                block_height,
                block_hash,
            } => {
                assert_eq!(account_id.as_str(), "nonexistent.testnet");
                assert_eq!(block_height, Some(243_803_764));
                assert_eq!(
                    block_hash,
                    Some(
                        "H33oNAtVZDJjhpncQb5LY6NxYzQLMMVLptq99mwmLmnj"
                            .parse()
                            .unwrap()
                    )
                );
            }
            _ => panic!("Expected ContractNotDeployed error, got {:?}", result),
        }
    }

    /// Build a `CONTRACT_EXECUTION_ERROR` whose only description of the
    /// failure is the string form: no structured `vm_error` anywhere.
    fn legacy_string_error(data: Option<&str>, info: Option<serde_json::Value>) -> JsonRpcError {
        handler_error("CONTRACT_EXECUTION_ERROR", info, data.map(Value::from))
    }

    #[test]
    fn test_parse_rpc_error_legacy_string_method_not_found() {
        let error = legacy_string_error(
            Some("Function call returned an error: MethodResolveError(MethodNotFound)"),
            None,
        );

        match parse_rpc_error(&error) {
            RpcError::MethodNotFound {
                contract_id,
                method_name,
                block_height: None,
                block_hash: None,
            } => {
                assert_eq!(contract_id.as_str(), "unknown");
                assert_eq!(method_name, "unknown");
            }
            other => panic!("Expected MethodNotFound error, got {other:?}"),
        }
    }

    #[test]
    fn test_parse_rpc_error_legacy_string_method_not_found_with_info_context() {
        // `info` is present (legacy `query` shape with contract/method and
        // block context) but carries no structured `vm_error`.
        let error = legacy_string_error(
            Some("Function call returned an error: MethodResolveError(MethodNotFound)"),
            Some(serde_json::json!({
                "contract_id": "contract.near",
                "method_name": "my_method",
                "block_height": 243803767,
                "block_hash": "H33oNAtVZDJjhpncQb5LY6NxYzQLMMVLptq99mwmLmnj"
            })),
        );

        match parse_rpc_error(&error) {
            RpcError::MethodNotFound {
                contract_id,
                method_name,
                block_height,
                block_hash,
            } => {
                assert_eq!(contract_id.as_str(), "contract.near");
                assert_eq!(method_name, "my_method");
                assert_eq!(block_height, Some(243_803_767));
                assert_eq!(
                    block_hash,
                    Some(
                        "H33oNAtVZDJjhpncQb5LY6NxYzQLMMVLptq99mwmLmnj"
                            .parse()
                            .unwrap()
                    )
                );
            }
            other => panic!("Expected MethodNotFound error, got {other:?}"),
        }
    }

    #[test]
    fn test_parse_rpc_error_legacy_string_code_does_not_exist() {
        let error = legacy_string_error(
            Some(
                "Function call returned an error: CompilationError(CodeDoesNotExist { account_id: AccountId(\"nonexistent.testnet\") })",
            ),
            Some(serde_json::json!({
                "block_height": 243803764,
                "block_hash": "11111111111111111111111111111111"
            })),
        );

        match parse_rpc_error(&error) {
            RpcError::ContractNotDeployed {
                account_id,
                block_height: Some(243_803_764),
                block_hash: Some(CryptoHash::ZERO),
            } => assert_eq!(account_id.as_str(), "nonexistent.testnet"),
            other => panic!("Expected ContractNotDeployed error, got {other:?}"),
        }
    }

    #[test]
    fn test_parse_rpc_error_legacy_string_guest_panic_in_vm_error_string() {
        // Legacy `query` shape: `vm_error` is the Debug rendering as a string,
        // and there is no `data` at all.
        let error = legacy_string_error(
            None,
            Some(serde_json::json!({
                "vm_error": "wasm execution failed with error: HostError(GuestPanic { panic_msg: \"assertion failed: \\\"a\\\" != \\\"b\\\"\" })",
            })),
        );

        match parse_rpc_error(&error) {
            RpcError::ContractPanic { message, .. } => {
                assert_eq!(message, "assertion failed: \"a\" != \"b\"");
            }
            other => panic!("Expected ContractPanic error, got {other:?}"),
        }
    }

    #[test]
    fn test_parse_rpc_error_legacy_string_execution_error_panic() {
        let panic_msg = "panicked at 'Failed to deserialize input from JSON.: Error(\"missing field `keys`\", line: 1, column: 2)', contract/src/api.rs:54:1";
        let error = legacy_string_error(
            Some(&format!(
                "Function call returned an error: ExecutionError({:?})",
                format!("Smart contract panicked: {panic_msg}")
            )),
            None,
        );

        match parse_rpc_error(&error) {
            RpcError::ContractPanic { message, .. } => assert_eq!(message, panic_msg),
            other => panic!("Expected ContractPanic error, got {other:?}"),
        }
    }

    #[test]
    fn test_parse_rpc_error_legacy_string_unknown_stays_generic() {
        for data in [
            "Function call returned an error: WasmTrap(Unreachable)",
            // A non-panic ExecutionError shares the container variant with
            // panics but must not be promoted.
            "Function call returned an error: ExecutionError(\"memory access violation\")",
            // A known token embedded in another variant's free text does not
            // make that variant the outer error.
            "Function call returned an error: LinkError { msg: \"MethodResolveError(MethodNotFound)\" }",
        ] {
            match parse_rpc_error(&legacy_string_error(Some(data), None)) {
                RpcError::ContractExecution { message, .. } => assert_eq!(message, data),
                other => panic!("Expected ContractExecution error for {data:?}, got {other:?}"),
            }
        }
    }

    #[test]
    fn test_parse_rpc_error_structured_vm_error_wins_over_legacy_string() {
        // When both shapes are present the structured field is authoritative,
        // even if the string disagrees.
        let error = legacy_string_error(
            Some("Function call returned an error: MethodResolveError(MethodNotFound)"),
            Some(serde_json::json!({
                "vm_error": { "HostError": { "GuestPanic": { "panic_msg": "structured" } } },
            })),
        );

        match parse_rpc_error(&error) {
            RpcError::ContractPanic { message, .. } => assert_eq!(message, "structured"),
            other => panic!("Expected ContractPanic error, got {other:?}"),
        }
    }

    #[test]
    fn test_parse_debug_str_unescapes_rust_debug_output() {
        let original = "quote \" backslash \\ newline \n tab \t bell \u{7} unicode é 🚀";
        let rendered = format!("{original:?} trailing");
        assert_eq!(parse_debug_str(&rendered).as_deref(), Some(original));
        // Unterminated or non-literal input is rejected rather than guessed.
        assert_eq!(parse_debug_str("\"unterminated"), None);
        assert_eq!(parse_debug_str("not a literal"), None);
    }

    #[test]
    fn test_parse_rpc_error_fallback_account_not_exist() {
        let error = JsonRpcError {
            code: -32000,
            message: "Error".to_string(),
            data: Some(serde_json::json!(
                "account missing.near does not exist while viewing"
            )),
            cause: None,
            name: None,
        };
        let result = parse_rpc_error(&error);
        assert!(matches!(result, RpcError::AccountNotFound { .. }));
    }

    #[test]
    fn test_parse_rpc_error_fallback_uninitialized_account() {
        // The envelope without its `cause`, as a proxy might pass it on.
        let error = JsonRpcError {
            code: -32000,
            message: "Server error".to_string(),
            data: Some(serde_json::json!(
                "account 0u5ee2ed2e8fc7e7cbb0bd1e8d7c8e1aa0c33ab43f exists but is not initialized"
            )),
            cause: None,
            name: None,
        };
        let result = parse_rpc_error(&error);
        assert!(
            matches!(
                &result,
                RpcError::UninitializedAccount { account_id, block_height: None, block_hash: None }
                    if account_id.as_str() == "0u5ee2ed2e8fc7e7cbb0bd1e8d7c8e1aa0c33ab43f"
            ),
            "got {result:?}"
        );
        assert!(!result.is_retryable());
    }

    #[test]
    fn test_parse_rpc_error_unknown_cause_fallback_to_generic() {
        let error = handler_error(
            "UNKNOWN_ERROR_TYPE",
            None,
            Some(serde_json::json!("some data")),
        );
        let result = parse_rpc_error(&error);
        assert!(matches!(result, RpcError::Rpc { .. }));
    }

    /// A handler error whose cause near-kit doesn't map keeps the node's
    /// structured `cause.info` next to the cause name and the plain-string
    /// `data`, so callers can read details no typed variant covers.
    #[tokio::test]
    async fn test_unmapped_cause_keeps_cause_info() {
        let info = serde_json::json!({
            "limit": 100,
            "requested": 500,
            "detail": { "field": "block_range" },
        });
        let data = serde_json::json!("limit exceeded: requested 500, limit 100");
        let transport = CountingTransport::new(
            200,
            rpc_error(Some("FUTURE_HANDLER_ERROR"), info.clone(), data.clone()),
        );

        let err = transport
            .client()
            .request::<_, serde_json::Value>("block", serde_json::json!({ "finality": "final" }))
            .await
            .unwrap_err();

        match err {
            RpcError::Rpc {
                code,
                data: got_data,
                cause,
                info: got_info,
                ..
            } => {
                assert_eq!(code, -32000);
                assert_eq!(cause.as_deref(), Some("FUTURE_HANDLER_ERROR"));
                assert_eq!(got_data, Some(data));
                assert_eq!(got_info, Some(info));
            }
            other => panic!("expected RpcError::Rpc, got {other:?}"),
        }
        assert_eq!(transport.calls(), 1);
    }

    #[test]
    fn test_parse_rpc_error_no_cause_fallback_to_generic() {
        let error = JsonRpcError {
            code: -32600,
            message: "Invalid request".to_string(),
            data: None,
            cause: None,
            name: None,
        };
        let result = parse_rpc_error(&error);
        match result {
            RpcError::Rpc { code, message, .. } => {
                assert_eq!(code, -32600);
                assert_eq!(message, "Invalid request");
            }
            _ => panic!("Expected generic Rpc error"),
        }
    }

    /// Non-2xx responses through the real `request` path: nearcore's typed
    /// errors come through, a 4xx whose cause near-kit doesn't know becomes a
    /// `Network` error with the status's retry classification (#189), a
    /// "method not found" stays an `Rpc` error at any status, and a 5xx keeps
    /// the body's own retry classification.
    #[tokio::test]
    async fn test_non_2xx_responses_decode_and_keep_http_retry_classification() {
        let handler = |cause, info, data: &str| rpc_error(Some(cause), info, data.into());
        fn not_retryable_network(e: &RpcError, status: u16) -> bool {
            matches!(e, RpcError::Network { status_code: Some(s), retryable: false, .. } if *s == status)
        }
        type Check = fn(&RpcError) -> bool;
        // `(status, body, attempts with 2 retries allowed, expected error)`
        // nearcore's "method not found", which it sends with HTTP 400.
        let method_not_found = serde_json::to_vec(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 0,
            "error": {
                "name": "REQUEST_VALIDATION_ERROR",
                "cause": { "name": "METHOD_NOT_FOUND", "info": { "method_name": "block" } },
                "code": -32601,
                "message": "Method not found",
                "data": "block",
            },
        }))
        .unwrap();
        let cases: [(u16, Vec<u8>, usize, Check); 15] = [
            (
                422,
                handler(
                    "UNKNOWN_BLOCK",
                    serde_json::json!({}),
                    "DB Not Found Error: BLOCK HEIGHT: 1",
                ),
                1,
                |e| matches!(e, RpcError::BlockNotFound(_)),
            ),
            (
                422,
                handler(
                    "UNKNOWN_CHUNK",
                    serde_json::json!({ "chunk_hash": "3tMcx4v6hUzN7XeQgEr4kQb8R5rGvmM4Py7o4nP1T8bY" }),
                    "Chunk Missing",
                ),
                1,
                |e| matches!(e, RpcError::ChunkNotFound(_)),
            ),
            // nearcore 2.14's TIMEOUT_ERROR: retryable, so it is re-sent.
            (
                408,
                handler(
                    "TIMEOUT_ERROR",
                    serde_json::json!({ "cause": "NOT_OBSERVED" }),
                    "Timeout",
                ),
                3,
                |e| {
                    matches!(
                        e,
                        RpcError::Timeout { message, transaction_hash: None, cause: Some(TimeoutCause::NotObserved) }
                            if message == "Server error"
                    ) && e.is_retryable()
                },
            ),
            (
                422,
                rpc_error(
                    Some("FUTURE_HANDLER_ERROR"),
                    serde_json::json!({}),
                    "details".into(),
                ),
                1,
                |e| not_retryable_network(e, 422),
            ),
            (
                418,
                rpc_error(
                    Some("SOME_UNMAPPED_CAUSE"),
                    serde_json::json!({}),
                    "details".into(),
                ),
                1,
                |e| not_retryable_network(e, 418),
            ),
            // A 5xx keeps the generic error: a cause near-kit doesn't know
            // isn't retried, a missing one is.
            (
                503,
                rpc_error(
                    Some("FUTURE_HANDLER_ERROR"),
                    serde_json::json!({}),
                    "details".into(),
                ),
                1,
                |e| matches!(e, RpcError::Rpc { .. }),
            ),
            (
                503,
                rpc_error(None, serde_json::json!({}), "details".into()),
                3,
                |e| matches!(e, RpcError::Rpc { .. }),
            ),
            // A rate limiter or gateway timeout that speaks JSON-RPC keeps
            // its status's retry classification.
            (
                429,
                rpc_error(None, serde_json::json!({}), "Too many requests".into()),
                3,
                |e| {
                    matches!(
                        e,
                        RpcError::Network {
                            status_code: Some(429),
                            retryable: true,
                            ..
                        }
                    )
                },
            ),
            (
                429,
                br#"{"jsonrpc":"2.0","id":0,"error":{"code":-32005,"message":"rate limited"}}"#
                    .to_vec(),
                3,
                |e| {
                    matches!(
                        e,
                        RpcError::Network {
                            status_code: Some(429),
                            retryable: true,
                            ..
                        }
                    )
                },
            ),
            (
                408,
                rpc_error(
                    Some("SOME_UNMAPPED_CAUSE"),
                    serde_json::json!({}),
                    "details".into(),
                ),
                3,
                |e| {
                    matches!(
                        e,
                        RpcError::Network {
                            status_code: Some(408),
                            retryable: true,
                            ..
                        }
                    )
                },
            ),
            // "Method not found" stays itself, so the nonce cache can fall
            // back to the chain id; it is never retried.
            (400, method_not_found.clone(), 1, |e| {
                matches!(e, RpcError::Rpc { code: -32601, .. }) && !e.is_retryable()
            }),
            (404, method_not_found, 1, |e| {
                matches!(e, RpcError::Rpc { code: -32601, .. }) && !e.is_retryable()
            }),
            (
                422,
                b"<html><body><h1>422 Unprocessable Entity</h1></body></html>".to_vec(),
                1,
                |e| not_retryable_network(e, 422),
            ),
            // A JSON body without the `jsonrpc`/`id` envelope (a proxy or
            // rate limiter, not nearcore) keeps the status's own retry
            // classification, even if its `error` names a typed cause.
            (
                429,
                br#"{"error":{"code":-32000,"message":"Too many requests"}}"#.to_vec(),
                3,
                |e| {
                    matches!(
                        e,
                        RpcError::Network {
                            status_code: Some(429),
                            retryable: true,
                            ..
                        }
                    )
                },
            ),
            (
                503,
                serde_json::to_vec(&serde_json::json!({
                    "error": {
                        "code": -32000,
                        "message": "Server error",
                        "cause": { "name": "UNKNOWN_BLOCK", "info": {} }
                    }
                }))
                .unwrap(),
                3,
                |e| {
                    matches!(
                        e,
                        RpcError::Network {
                            status_code: Some(503),
                            retryable: true,
                            ..
                        }
                    )
                },
            ),
        ];
        for (status, body, attempts, is_expected) in cases {
            let transport = CountingTransport::new(status, body);
            let client = RpcClient::with_transport_and_retry_config(
                "https://example.com",
                transport.clone(),
                fast_retries(2),
            );
            let error = client
                .request::<_, serde_json::Value>(
                    "block",
                    serde_json::json!({ "finality": "final" }),
                )
                .await
                .unwrap_err();
            assert!(is_expected(&error), "HTTP {status}: {error:?}");
            assert_eq!(transport.calls(), attempts, "HTTP {status}: {error:?}");
        }
    }

    /// A 2xx body must carry the JSON-RPC envelope: without `jsonrpc` and a
    /// numeric `id` it is a JSON decode error (with its serde `source()`),
    /// not a missing result.
    #[tokio::test]
    async fn test_2xx_body_without_envelope_is_a_json_error() {
        let bodies: [&[u8]; 3] = [
            b"{}",
            br#"{"jsonrpc":"2.0","id":null,"result":{}}"#,
            br#"{"result":{}}"#,
        ];
        for body in bodies {
            let transport = CountingTransport::new(200, body);
            let error = transport
                .client()
                .request::<_, serde_json::Value>("status", serde_json::json!([]))
                .await
                .unwrap_err();
            let shown = String::from_utf8_lossy(body);
            assert!(matches!(error, RpcError::Json(_)), "{shown}: {error:?}");
            assert!(
                std::error::Error::source(&error).is_some(),
                "{shown}: {error:?}"
            );
            assert!(!error.is_retryable(), "{shown}: {error:?}");
            assert_eq!(transport.calls(), 1, "{shown}");
        }
    }

    /// JSON-RPC 2.0 servers answer a request they couldn't read with
    /// `"id": null`; the error inside is still decoded, at HTTP 200 and 400.
    #[tokio::test]
    async fn test_error_body_with_null_id_is_decoded() {
        // nearcore's reply to a body that isn't JSON.
        let parse_error = serde_json::to_vec(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": null,
            "error": {
                "name": "REQUEST_VALIDATION_ERROR",
                "cause": { "name": "PARSE_ERROR", "info": { "error_message": "expected value" } },
                "code": -32700,
                "message": "Parse error",
                "data": "expected value",
            },
        }))
        .unwrap();
        // A plain JSON-RPC 2.0 "invalid request", without NEAR's `cause`.
        let invalid_request =
            br#"{"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":"Invalid Request"}}"#;
        for status in [200, 400] {
            let error = CountingTransport::new(status, parse_error.clone())
                .client()
                .request::<_, serde_json::Value>("status", serde_json::json!([]))
                .await
                .unwrap_err();
            assert!(
                matches!(error, RpcError::ParseError(ref m) if m == "Parse error"),
                "HTTP {status}: {error:?}"
            );
        }
        let error = CountingTransport::new(200, invalid_request.as_slice())
            .client()
            .request::<_, serde_json::Value>("status", serde_json::json!([]))
            .await
            .unwrap_err();
        assert!(
            matches!(error, RpcError::Rpc { code: -32600, .. }),
            "{error:?}"
        );
    }

    #[tokio::test]
    async fn test_send_tx_timeout_pending_retries_same_bytes_and_reports_hash() {
        // A PENDING timeout means the tx is already accepted. `request` keeps
        // re-sending the *same* signed bytes (nearcore treats a resubmission
        // of a known tx as "keep waiting"), never re-signs, and the final
        // error carries the caller-known hash so the caller can poll by hash.
        let body = rpc_error(
            Some("TIMEOUT_ERROR"),
            serde_json::json!({
                "cause": "PENDING",
                "status": { "final_execution_status": "INCLUDED" }
            }),
            "Timeout".into(),
        );
        let transport = CountingTransport::new(408, body);
        let client = RpcClient::with_transport_and_retry_config(
            "https://example.com",
            transport.clone(),
            fast_retries(2),
        );

        let secret = crate::types::SecretKey::generate_ed25519();
        let signed_tx = crate::types::Transaction::new(
            "alice.testnet".parse().unwrap(),
            secret.public_key(),
            1,
            "bob.testnet".parse().unwrap(),
            CryptoHash::ZERO,
            vec![],
        )
        .sign(&secret);

        let err = client
            .send_tx(&signed_tx, TxExecutionStatus::Final)
            .await
            .unwrap_err();

        assert_eq!(
            transport.sent_signed_txs(),
            vec![signed_tx.to_base64(); 3],
            "every retry must re-send the original signed bytes"
        );
        match err {
            RpcError::Timeout {
                transaction_hash,
                cause,
                ..
            } => {
                assert_eq!(transaction_hash, Some(signed_tx.get_hash()));
                assert!(matches!(cause, Some(TimeoutCause::Pending { .. })));
            }
            other => panic!("expected Timeout, got {other:?}"),
        }
    }

    #[test]
    fn test_block_id_or_null_keeps_only_heights_and_hashes() {
        let hash = CryptoHash::hash(b"test block");
        assert!(block_id_or_null(None).is_null());
        assert_eq!(
            block_id_or_null(Some(&BlockReference::Height(12345))),
            serde_json::json!(12345)
        );
        assert_eq!(
            block_id_or_null(Some(&BlockReference::Hash(hash))),
            serde_json::json!(hash.to_string())
        );
        for latest in [
            BlockReference::Finality(Finality::Final),
            BlockReference::Finality(Finality::Optimistic),
            BlockReference::SyncCheckpoint(SyncCheckpoint::Genesis),
        ] {
            assert!(block_id_or_null(Some(&latest)).is_null(), "{latest:?}");
        }
    }

    /// The library must not log above DEBUG for errors it hands back to the
    /// caller. These install a capturing subscriber and check the level and
    /// fields of every event `RpcClient::request` emits.
    #[cfg(feature = "tracing")]
    mod tracing_events {
        use tracing::Level;

        use super::*;
        use crate::client::test_rpc::tracing_capture::{CapturedEvent, EventLog};

        fn assert_nothing_above_debug(events: &[CapturedEvent]) {
            let loud: Vec<_> = events
                .iter()
                .filter(|e| matches!(e.level, Level::INFO | Level::WARN | Level::ERROR))
                .collect();
            assert!(
                loud.is_empty(),
                "expected no events above DEBUG, got: {loud:?}"
            );
        }

        #[tokio::test]
        async fn terminal_error_is_debug_and_names_the_variant() {
            let log = EventLog::default();
            let _guard = log.install();

            // The EXPERIMENTAL endpoint omits contract_id/method_name, so the
            // parser produces `unknown::unknown` and `view_function` patches in
            // the real names afterwards.
            let contract_id: AccountId = "contract.near".parse().unwrap();
            let error = rpc_with_handler_error(
                "CONTRACT_EXECUTION_ERROR",
                serde_json::json!({ "vm_error": { "MethodResolveError": "MethodNotFound" } }),
            )
            .view_function(
                &contract_id,
                "no_such_method",
                &[],
                BlockReference::Finality(Finality::Final),
            )
            .await
            .unwrap_err();
            assert!(
                matches!(&error, RpcError::MethodNotFound { method_name, .. } if method_name == "no_such_method"),
                "expected enriched MethodNotFound, got {error:?}"
            );

            let events = log.events();
            assert_nothing_above_debug(&events);

            let failed = events
                .iter()
                .find(|e| e.message() == Some("RPC request failed"))
                .unwrap_or_else(|| panic!("no terminal failure event in {events:?}"));
            assert_eq!(failed.level, Level::DEBUG);
            assert_eq!(failed.field("error.kind"), Some("MethodNotFound"));

            // The pre-enrichment `Display` text must not leak into any event.
            let leaked: Vec<_> = events
                .iter()
                .filter(|e| e.fields.iter().any(|(_, v)| v.contains("unknown::unknown")))
                .collect();
            assert!(
                leaked.is_empty(),
                "pre-enrichment error text leaked: {leaked:?}"
            );
        }

        #[tokio::test]
        async fn retry_is_debug() {
            let log = EventLog::default();
            let _guard = log.install();

            // Fails the first request with a retryable HTTP status, then succeeds.
            let transport = CountingTransport::queue([
                (503, b"upstream unavailable".to_vec()),
                (200, rpc_result(serde_json::json!({ "ok": true }))),
            ]);
            let client = RpcClient::with_transport_and_retry_config(
                "https://example.com",
                transport.clone(),
                RetryConfig {
                    max_retries: 1,
                    initial_delay_ms: 0,
                    max_delay_ms: 0,
                },
            );

            let result: serde_json::Value = client
                .request("status", serde_json::json!({}))
                .await
                .unwrap();
            assert_eq!(result["ok"], true);
            assert_eq!(transport.calls(), 2);

            let events = log.events();
            assert_nothing_above_debug(&events);

            let retry = events
                .iter()
                .find(|e| e.message() == Some("RPC request failed, retrying"))
                .unwrap_or_else(|| panic!("no retry event in {events:?}"));
            assert_eq!(retry.level, Level::DEBUG);
            assert_eq!(retry.field("attempt"), Some("1"));
            assert_eq!(retry.field("max_attempts"), Some("2"));
        }

        /// Moving to the next endpoint is a DEBUG event naming the failed
        /// endpoint (scheme and host only) and the round.
        #[tokio::test]
        async fn failover_is_debug_and_names_the_endpoint_and_round() {
            const KEYED: &str = "https://USER:PASSWORD@primary.example.com/v3/PATHKEY";
            let log = EventLog::default();
            let _guard = log.install();

            let transport = UrlTransport::new([
                (KEYED, vec![Reply::Fail { retryable: true }]),
                (SECOND, vec![Reply::Fail { retryable: true }, ok_reply()]),
            ]);
            let client =
                failover_client(&transport, fast_retries(1), [KEYED.into(), SECOND.into()]);
            status_request(&client).await.unwrap();
            assert_eq!(transport.urls(), [KEYED, SECOND, KEYED, SECOND]);

            let events = log.events();
            assert_nothing_above_debug(&events);
            let summary: Vec<_> = events
                .iter()
                .filter(|e| {
                    e.message()
                        .is_some_and(|m| m.starts_with("RPC request failed"))
                })
                .map(|e| {
                    (
                        e.message().unwrap().to_string(),
                        e.field("endpoint").unwrap().to_string(),
                        e.field("round").unwrap().to_string(),
                        e.field("attempt").unwrap().to_string(),
                        e.field("max_attempts").unwrap().to_string(),
                    )
                })
                .collect();
            let event = |message: &str, endpoint: &str, round: &str, attempt: &str| {
                (
                    message.to_string(),
                    endpoint.to_string(),
                    round.to_string(),
                    attempt.to_string(),
                    "4".to_string(),
                )
            };
            assert_eq!(
                summary,
                [
                    event(
                        "RPC request failed, trying the next endpoint",
                        "https://primary.example.com",
                        "1",
                        "1"
                    ),
                    event("RPC request failed, retrying", SECOND, "1", "2"),
                    event(
                        "RPC request failed, trying the next endpoint",
                        "https://primary.example.com",
                        "2",
                        "3"
                    ),
                ]
            );
        }

        /// The request span's `rpc.url` field shows only the scheme and host,
        /// so a key in the path or userinfo never reaches the logs.
        #[tokio::test]
        async fn request_span_url_shows_only_scheme_and_host() {
            let log = EventLog::default();
            let _guard = log.install();

            let client = RpcClient::with_transport_and_retry_config(
                "https://USER:PASSWORD@rpc.example.com/v3/PATHKEY?apikey=QUERYKEY",
                CountingTransport::results([serde_json::json!({ "ok": true })]),
                RetryConfig::none(),
            );
            let _: serde_json::Value = client
                .request("status", serde_json::json!({}))
                .await
                .unwrap();

            let spans = log.spans();
            let url = spans
                .iter()
                .find_map(|s| s.field("rpc.url"))
                .unwrap_or_else(|| panic!("no rpc.url span field in {spans:?}"));
            assert_eq!(url, "https://rpc.example.com");
        }
    }

    fn rpc_with_result(result: serde_json::Value) -> RpcClient {
        CountingTransport::results([result]).client()
    }

    const QUERY_BLOCK_HASH: &str = "H33oNAtVZDJjhpncQb5LY6NxYzQLMMVLptq99mwmLmnj";

    #[tokio::test]
    async fn test_view_code_keeps_block_metadata() {
        let code_hash = CryptoHash::hash(b"\0asm");
        let rpc = rpc_with_result(serde_json::json!({
            "code_base64": STANDARD.encode(b"\0asm"),
            "hash": code_hash.to_string(),
            "block_height": 42u64,
            "block_hash": QUERY_BLOCK_HASH,
        }));
        let account: AccountId = "app.near".parse().unwrap();

        let view = rpc
            .view_code(&account, BlockReference::Finality(Finality::Final))
            .await
            .unwrap();
        assert_eq!(view.code, b"\0asm");
        assert_eq!(view.hash, code_hash);
        assert_eq!(view.block_height, 42);
        assert_eq!(view.block_hash, QUERY_BLOCK_HASH.parse().unwrap());

        // Same wire shape for the global-contract lookups.
        let global = rpc
            .view_global_contract_code(code_hash, Finality::Final)
            .await
            .unwrap();
        assert_eq!(global, view);
    }

    #[tokio::test]
    async fn test_view_state_keeps_block_metadata() {
        let rpc = rpc_with_result(serde_json::json!({
            "values": [{ "key": STANDARD.encode(b"k"), "value": STANDARD.encode(b"v") }],
            "block_height": 9u64,
            "block_hash": QUERY_BLOCK_HASH,
        }));
        let account: AccountId = "app.near".parse().unwrap();

        let page = rpc
            .view_state(
                &account,
                b"",
                None,
                None,
                BlockReference::Finality(Finality::Final),
            )
            .await
            .unwrap();
        assert_eq!(page.values.len(), 1);
        assert_eq!(page.values[0].key, b"k");
        assert_eq!(page.last_key, None);
        assert_eq!(page.block_height, 9);
        assert_eq!(page.block_hash, QUERY_BLOCK_HASH.parse().unwrap());
    }

    /// `EXTERNAL_CALL_REFUSED` from a nearcore 2.15.0-rc.1 sandbox, for a
    /// contract that logs "checking" and panics.
    fn external_call_refused_body() -> Vec<u8> {
        br#"{"jsonrpc":"2.0","error":{"name":"HANDLER_ERROR","cause":{"info":{"block_hash":"6dCy3jxB25K4xc2xufgCUNKbxcrUuwYYuYYRL74oxGFK","block_height":157,"error":{"ActionError":{"index":0,"kind":{"FunctionCallError":{"ExecutionError":"Smart contract panicked: refused"}}}},"logs":["checking"]},"name":"EXTERNAL_CALL_REFUSED"},"code":-32000,"message":"Server error","data":"The contract refused the external call: ActionError(ActionError { index: Some(0), kind: FunctionCallError(ExecutionError(\"Smart contract panicked: refused\")) })"},"id":1}"#.to_vec()
    }

    #[tokio::test]
    async fn view_external_call_runs_the_reserved_method_with_the_state_init() {
        let transport = CountingTransport::results([serde_json::json!({
            "block_hash": QUERY_BLOCK_HASH,
            "block_height": 156,
            "logs": ["checking", "accepted"],
            "result": [34, 111, 107, 34],
        })]);
        let client = transport.client();
        let call = ExternalCall::new(crate::account!("wallet.near"), b"ok".to_vec())
            .with_state_init(crate::types::RawStateInit(vec![4, 5, 6]));
        let result = client
            .view_external_call(&call, Finality::Optimistic)
            .await
            .unwrap();
        assert_eq!(result.json::<String>().unwrap(), "ok");
        assert_eq!(result.logs, ["checking", "accepted"]);
        assert_eq!(result.block_height, 156);
        assert_eq!(
            transport.params(),
            [serde_json::json!({
                "account_id": "wallet.near",
                "method_name": "__external_call",
                "args_base64": "b2s=",
                "state_init": { "universal": "BAUG" },
                "finality": "optimistic",
            })]
        );

        let without = ExternalCall::new(crate::account!("wallet.near"), b"ok".to_vec());
        let transport = CountingTransport::results([serde_json::json!({
            "block_hash": QUERY_BLOCK_HASH, "block_height": 1, "logs": [], "result": [],
        })]);
        transport
            .client()
            .view_external_call(&without, 7)
            .await
            .unwrap();
        let params = &transport.params()[0];
        assert!(params.get("state_init").is_none(), "{params}");
        assert_eq!(params["block_id"], 7);
    }

    #[tokio::test]
    async fn a_refused_dry_run_is_typed_with_the_reason_and_logs() {
        let transport = CountingTransport::new(200, external_call_refused_body());
        let call = ExternalCall::new(crate::account!("wallet.near"), b"rnope".to_vec());
        let error = transport
            .client()
            .view_external_call(&call, Finality::Optimistic)
            .await
            .unwrap_err();
        assert!(!error.is_retryable());
        #[cfg(feature = "tracing")]
        assert_eq!(error.variant_name(), "ExternalCallRefused");
        assert_eq!(error.block_height(), Some(157));
        assert!(error.block_hash().is_some());
        match &error {
            RpcError::ExternalCallRefused {
                contract_id,
                error: Some(TxExecutionError::ActionError(action)),
                message,
                logs,
                ..
            } => {
                assert_eq!(contract_id, "wallet.near");
                assert!(matches!(
                    &action.kind,
                    crate::types::ActionErrorKind::FunctionCallError(_)
                ));
                assert!(
                    message.contains("Smart contract panicked: refused"),
                    "{message}"
                );
                assert_eq!(logs, &["checking"]);
            }
            other => panic!("{other:?}"),
        }
        assert!(
            error
                .to_string()
                .starts_with("wallet.near refused the external call")
        );
    }

    #[tokio::test]
    async fn a_failed_view_names_its_contract_and_method() {
        // What a node before 2.15 answers a dry run of `__external_call` that
        // writes: the endpoint leaves the contract and the method out.
        let body = rpc_error(
            Some("CONTRACT_EXECUTION_ERROR"),
            serde_json::json!({ "block_height": 47, "block_hash": CryptoHash::hash(b"47") }),
            "Function call returned an error: ExecutionError(\"storage_write is not allowed in view calls\")"
                .into(),
        );
        let transport = CountingTransport::new(200, body);
        let call = ExternalCall::new(crate::account!("wallet.near"), b"ok".to_vec());
        let error = transport
            .client()
            .view_external_call(&call, Finality::Final)
            .await
            .unwrap_err();
        assert!(
            matches!(
                &error,
                RpcError::ContractExecution { contract_id, method_name: Some(method), .. }
                    if contract_id == "wallet.near" && method == EXTERNAL_CALL_METHOD
            ),
            "{error:?}"
        );
    }

    #[tokio::test]
    async fn a_view_of_the_reserved_method_names_the_refusing_contract() {
        let transport = CountingTransport::new(200, external_call_refused_body());
        let error = transport
            .client()
            .view_function(
                crate::account!("wallet.near").as_ref(),
                EXTERNAL_CALL_METHOD,
                b"rnope",
                Finality::Optimistic,
            )
            .await
            .unwrap_err();
        assert!(
            matches!(
                &error,
                RpcError::ExternalCallRefused { contract_id, .. } if contract_id == "wallet.near"
            ),
            "{error:?}"
        );
    }

    #[test]
    fn an_external_call_refusal_keeps_its_cause_when_its_error_does_not_decode() {
        let refused = |info: serde_json::Value| {
            let body = rpc_error(
                Some("EXTERNAL_CALL_REFUSED"),
                info,
                "refused for a new reason".into(),
            );
            let response: JsonRpcResponse = serde_json::from_slice(&body).unwrap();
            parse_rpc_error(&response.error.unwrap())
        };
        let error =
            refused(serde_json::json!({ "error": { "NewKind": {} }, "logs": "not a list" }));
        match &error {
            RpcError::ExternalCallRefused {
                error: None,
                message,
                logs,
                block_height: None,
                ..
            } => {
                assert_eq!(message, "refused for a new reason");
                assert!(logs.is_empty());
            }
            other => panic!("{other:?}"),
        }
        assert!(!error.is_retryable());
        assert!(matches!(
            refused(serde_json::json!(null)),
            RpcError::ExternalCallRefused { .. }
        ));
    }

    #[tokio::test]
    async fn an_external_call_send_carries_only_the_call() {
        let transport = CountingTransport::results([serde_json::json!({
            "final_execution_status": "NONE",
        })]);
        let call = ExternalCall::new(crate::account!("wallet.near"), b"ok".to_vec());
        let response = transport
            .client()
            .send_external_call(&call, TxExecutionStatus::None)
            .await
            .unwrap();
        assert_eq!(response.final_execution_status, TxExecutionStatus::None);
        assert!(response.outcome.is_none());
        assert_eq!(response.transaction_hash, CryptoHash::default());
        assert_eq!(
            transport.params(),
            [serde_json::json!({
                "external_call_base64": call.to_base64(),
                "wait_until": "NONE",
            })]
        );
    }
}
