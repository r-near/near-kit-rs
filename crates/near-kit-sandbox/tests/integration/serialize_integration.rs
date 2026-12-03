//! The node views near-kit returns serialize to the JSON the node sent.
//!
//! Each check reads a view typed and as raw JSON at the same block, then
//! asserts that every key the typed value serializes to is in the raw JSON
//! with an equal value (arrays element by element), and that the raw keys it
//! leaves out are only the ones near-kit doesn't model.
//!
//! It runs against a fresh nearcore 2.15 sandbox: near-kit serializes the
//! current JSON, and 2.14 sends no `kind` on a transaction view. The raw
//! responses are near-kit-primitives' `tests/fixtures/sandbox_2_15_views.json`
//! (all but `view_code`, whose WASM is too large to keep), which its offline
//! tests compare with the serialized views exactly.

use std::collections::BTreeSet;

use near_kit::protocol::{
    AccessKey, AccessKeyPermission, Action, AddKeyAction, FunctionCallPermission, GasKeyInfo,
};
use near_kit::rpc::{BlockReference, Finality, StatusResponse, TxExecutionStatus};
use near_kit::signer::SecretKey;
use near_kit::transaction::{Final, FunctionCall};
use near_kit::{AccountId, CryptoHash, Gas, NearToken, SigningNear};
use near_kit_sandbox::Sandbox;
use serde::Serialize;
use serde_json::{Value, json};

use super::support::{client_for, guestbook_wasm, unique_account};

/// Assert every key `emitted` has is in `raw` with an equal value; arrays
/// must have the same length and match element by element.
fn assert_subset(emitted: &Value, raw: &Value, path: &str) {
    match (emitted, raw) {
        (Value::Object(emitted), Value::Object(raw)) => {
            for (key, value) in emitted {
                let path = format!("{path}.{key}");
                let raw = raw
                    .get(key)
                    .unwrap_or_else(|| panic!("{path} is not in the node's JSON"));
                assert_subset(value, raw, &path);
            }
        }
        (Value::Array(emitted), Value::Array(raw)) => {
            assert_eq!(emitted.len(), raw.len(), "{path}: array length");
            for (i, (emitted, raw)) in emitted.iter().zip(raw).enumerate() {
                assert_subset(emitted, raw, &format!("{path}[{i}]"));
            }
        }
        _ => assert_eq!(emitted, raw, "{path}"),
    }
}

/// The paths of the keys `raw` has and `emitted` doesn't, with array indices
/// written as `[]`.
fn left_out(emitted: &Value, raw: &Value, path: &str, out: &mut BTreeSet<String>) {
    match (emitted, raw) {
        (Value::Object(emitted), Value::Object(raw)) => {
            for (key, raw) in raw {
                let path = format!("{path}.{key}");
                match emitted.get(key) {
                    Some(emitted) => left_out(emitted, raw, &path, out),
                    None => {
                        out.insert(path);
                    }
                }
            }
        }
        (Value::Array(emitted), Value::Array(raw)) => {
            for (emitted, raw) in emitted.iter().zip(raw) {
                left_out(emitted, raw, &format!("{path}[]"), out);
            }
        }
        _ => {}
    }
}

/// `typed` serializes to a subset of `raw` that leaves out exactly the
/// `unmodeled` keys.
#[track_caller]
fn check(name: &str, typed: &impl Serialize, raw: &Value, unmodeled: &[&str]) {
    let emitted = serde_json::to_value(typed).unwrap();
    assert_subset(&emitted, raw, name);
    let mut missing = BTreeSet::new();
    left_out(&emitted, raw, name, &mut missing);
    let expected: BTreeSet<String> = unmodeled.iter().map(|key| format!("{name}{key}")).collect();
    assert_eq!(missing, expected, "{name}: keys left out of the JSON");
}

async fn raw(near: &SigningNear, method: &str, params: Value) -> Value {
    near.near()
        .rpc()
        .request(method, params)
        .await
        .unwrap_or_else(|e| panic!("{method}: {e}"))
}

/// Check the typed `EXPERIMENTAL_tx_status` response for `tx_hash`, and the
/// outcome the send returned, against the raw response.
async fn check_tx(
    near: &SigningNear,
    name: &str,
    tx_hash: &CryptoHash,
    sent: &impl Serialize,
    unmodeled: &[&str],
) {
    let signer = near.account_id();
    let typed = near
        .near()
        .rpc()
        .tx_status(tx_hash, signer, TxExecutionStatus::Final)
        .await
        .unwrap();
    let raw = raw(
        near,
        "EXPERIMENTAL_tx_status",
        json!({
            "tx_hash": tx_hash.to_string(),
            "sender_account_id": signer.to_string(),
            "wait_until": "FINAL",
        }),
    )
    .await;
    check(name, &typed, &raw, unmodeled);
    // The send's outcome is the same, without the receipts.
    let mut without_receipts = raw.clone();
    without_receipts.as_object_mut().unwrap().remove("receipts");
    without_receipts
        .as_object_mut()
        .unwrap()
        .remove("final_execution_status");
    check(
        &format!("{name} (sent)"),
        sent,
        &without_receipts,
        &unmodeled
            .iter()
            .copied()
            .filter(|key| !key.starts_with(".receipts"))
            .collect::<Vec<_>>(),
    );
}

#[tokio::test]
async fn views_and_outcomes_serialize_to_the_nodes_json() {
    let sandbox = Sandbox::builder()
        .version("2.15.0-rc.1")
        .fresh()
        .await
        .expect("2.15 sandbox must start");
    let root = sandbox.root_account();
    let final_ = BlockReference::Finality(Finality::Final);

    // An account with a contract, a function call key, a key it deletes
    // later and a call that logs.
    let account_id: AccountId = unique_account("serde");
    let full_key = SecretKey::generate_ed25519();
    let function_call_key = SecretKey::generate_ed25519();
    let doomed_key = SecretKey::generate_ed25519();
    let created = root
        .wait_until::<Final>()
        .transaction(&account_id)
        .add_action(Action::create_account())
        .add_action(Action::transfer(NearToken::from_near(20)))
        .add_action(Action::add_full_access_key(full_key.public_key()))
        .add_action(Action::AddKey(AddKeyAction {
            public_key: function_call_key.public_key(),
            access_key: AccessKey {
                nonce: 0,
                permission: AccessKeyPermission::FunctionCall(FunctionCallPermission {
                    allowance: Some(NearToken::from_millinear(250)),
                    receiver_id: account_id.clone(),
                    method_names: vec!["add_message".into()],
                }),
            },
        }))
        .add_action(Action::add_full_access_key(doomed_key.public_key()))
        .add_action(Action::deploy_contract(guestbook_wasm()))
        .add_action(
            FunctionCall::new("add_message")
                .args(json!({ "text": "hello" }))
                .gas(Gas::from_tgas(30)),
        )
        .await
        .unwrap();
    assert!(created.is_success(), "{:?}", created.failure_message());
    check_tx(&root, "create", created.transaction_hash(), &created, &[]).await;

    // Gas keys, a transfer to one and a deleted key, signed by the account.
    let account = client_for(&sandbox, &account_id, &full_key);
    let gas_key = SecretKey::generate_ed25519();
    let gas_function_call_key = SecretKey::generate_ed25519();
    let keys = account
        .wait_until::<Final>()
        .transaction(&account_id)
        .add_action(Action::AddKey(AddKeyAction {
            public_key: gas_key.public_key(),
            access_key: AccessKey {
                nonce: 0,
                permission: AccessKeyPermission::GasKeyFullAccess(GasKeyInfo {
                    balance: NearToken::ZERO,
                    num_nonces: 2,
                }),
            },
        }))
        .add_action(Action::AddKey(AddKeyAction {
            public_key: gas_function_call_key.public_key(),
            access_key: AccessKey {
                nonce: 0,
                permission: AccessKeyPermission::GasKeyFunctionCall(
                    GasKeyInfo {
                        balance: NearToken::ZERO,
                        num_nonces: 1,
                    },
                    FunctionCallPermission {
                        allowance: None,
                        receiver_id: account_id.clone(),
                        method_names: vec![],
                    },
                ),
            },
        }))
        .add_action(Action::transfer_to_gas_key(
            gas_key.public_key(),
            NearToken::from_near(1),
        ))
        .add_action(Action::delete_key(doomed_key.public_key()))
        .await
        .unwrap();
    assert!(keys.is_success(), "{:?}", keys.failure_message());
    check_tx(&account, "keys", keys.transaction_hash(), &keys, &[]).await;

    // A call that fails: the method doesn't exist.
    let failed = account
        .wait_until::<Final>()
        .transaction(&account_id)
        .add_action(FunctionCall::new("no_such_method").gas(Gas::from_tgas(10)))
        .await
        .unwrap();
    assert!(failed.is_failure());
    check_tx(&account, "failed", failed.transaction_hash(), &failed, &[]).await;

    let rpc = root.near().rpc();

    let view = rpc.view_account(&account_id, final_).await.unwrap();
    let at = view.block_hash.to_string();
    let raw_view = raw(
        &root,
        "EXPERIMENTAL_view_account",
        json!({ "account_id": account_id, "block_id": at }),
    )
    .await;
    check("view_account", &view, &raw_view, &[]);

    let keys = rpc
        .view_access_key_list_page(&account_id, None, None, final_)
        .await
        .unwrap();
    assert_eq!(keys.keys.len(), 4, "{keys:?}");
    let raw_keys = raw(
        &root,
        "query",
        json!({
            "request_type": "view_access_key_list",
            "account_id": account_id,
            "block_id": keys.block_hash.to_string(),
        }),
    )
    .await;
    check("view_access_key_list", &keys, &raw_keys, &[]);

    for key in [
        &full_key,
        &function_call_key,
        &gas_key,
        &gas_function_call_key,
    ] {
        let typed = rpc
            .view_access_key(&account_id, &key.public_key(), final_)
            .await
            .unwrap();
        let raw_key = raw(
            &root,
            "EXPERIMENTAL_view_access_key",
            json!({
                "account_id": account_id,
                "public_key": key.public_key().to_string(),
                "block_id": typed.block_hash.to_string(),
            }),
        )
        .await;
        check("view_access_key", &typed, &raw_key, &[]);
    }

    let nonces = rpc
        .view_gas_key_nonces(&account_id, &gas_key.public_key(), final_)
        .await
        .unwrap();
    let raw_nonces = raw(
        &root,
        "query",
        json!({
            "request_type": "view_gas_key_nonces",
            "account_id": account_id,
            "public_key": gas_key.public_key().to_string(),
            "block_id": nonces.block_hash.to_string(),
        }),
    )
    .await;
    check("view_gas_key_nonces", &nonces, &raw_nonces, &[]);

    let result = rpc
        .view_function(&account_id, "get_messages", b"{}", final_)
        .await
        .unwrap();
    let raw_result = raw(
        &root,
        "query",
        json!({
            "request_type": "call_function",
            "account_id": account_id,
            "method_name": "get_messages",
            "args_base64": "e30=",
            "block_id": result.block_hash.to_string(),
        }),
    )
    .await;
    check("call_function", &result, &raw_result, &[]);

    let code = rpc.view_code(&account_id, final_).await.unwrap();
    let raw_code = raw(
        &root,
        "query",
        json!({
            "request_type": "view_code",
            "account_id": account_id,
            "block_id": code.block_hash.to_string(),
        }),
    )
    .await;
    check("view_code", &code, &raw_code, &[]);

    let state = rpc
        .view_state(&account_id, b"", None, Some(1), final_)
        .await
        .unwrap();
    assert!(state.last_key.is_some(), "a page of one has a cursor");
    let raw_state = raw(
        &root,
        "query",
        json!({
            "request_type": "view_state",
            "account_id": account_id,
            "prefix_base64": "",
            "limit": 1,
            "block_id": state.block_hash.to_string(),
        }),
    )
    .await;
    check("view_state", &state, &raw_state, &[]);

    let receipt_id = created.transaction_outcome.outcome.receipt_ids[0];
    let receipt = rpc.receipt(&receipt_id).await.unwrap();
    let raw_receipt = raw(
        &root,
        "EXPERIMENTAL_receipt",
        json!({ "receipt_id": receipt_id.to_string() }),
    )
    .await;
    check("receipt", &receipt, &raw_receipt, &[]);

    // The block the transaction landed in, with its chunk headers.
    let block_hash = created.transaction_outcome.block_hash;
    let block = rpc.block(block_hash).await.unwrap();
    let raw_block = raw(
        &root,
        "block",
        json!({ "block_id": block_hash.to_string() }),
    )
    .await;
    check("block", &block, &raw_block, &[]);

    let gas_price = rpc.gas_price(Some(&block_hash)).await.unwrap();
    let raw_gas_price = raw(&root, "gas_price", json!([block_hash.to_string()])).await;
    check("gas_price", &gas_price, &raw_gas_price, &[]);

    // Status moves on between two calls, so this reads one raw response.
    rpc.status().await.unwrap();
    let raw_status = raw(&root, "status", json!([])).await;
    let status: StatusResponse = serde_json::from_value(raw_status.clone()).unwrap();
    check("status", &status, &raw_status, &[]);
}
