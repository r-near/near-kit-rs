//! near-kit's node views serialize back to the JSON the node sent.
//!
//! Every fixture here is real node output: `nearcore_2_15.json` from
//! nearcore 2.15's own near-primitives, `sandbox_2_15_views.json` from a
//! nearcore 2.15 sandbox, and the `delegate_*` responses from a 2.14 sandbox.
//! Deserializing one and serializing the result gives the fixture back, with
//! the differences noted where a test makes them.

use near_kit_primitives::CryptoHash;
use near_kit_primitives::protocol::{HostError, TxExecutionError};
use near_kit_primitives::rpc::{
    AccessKeyListView, AccessKeyView, AccountView, ActionView, ExecutionStatus,
    FinalExecutionOutcome, GasKeyNoncesView, Receipt, ReceiptContent, RpcTransactionResponse,
    TransactionEnvelopeView, ViewFunctionResult, ViewStateResult,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

/// Deserialize `json` as a `T`, and serialize it back.
fn round_trip<T: DeserializeOwned + Serialize>(json: &Value) -> Value {
    let typed: T = serde_json::from_value(json.clone()).unwrap();
    serde_json::to_value(&typed).unwrap()
}

#[track_caller]
fn assert_round_trips<T: DeserializeOwned + Serialize>(name: &str, json: &Value) {
    assert_eq!(round_trip::<T>(json), *json, "{name}");
}

fn sandbox() -> Value {
    serde_json::from_str(include_str!("fixtures/sandbox_2_15_views.json")).unwrap()
}

fn nearcore() -> Value {
    serde_json::from_str(include_str!("fixtures/nearcore_2_15.json")).unwrap()
}

/// `EXPERIMENTAL_tx_status` responses: a transaction that created an
/// account, added keys, deployed and called a contract; one that added gas
/// keys, funded one and deleted a key; and a call that failed.
#[test]
fn tx_status_responses() {
    let fixture = sandbox();
    for name in ["create", "keys", "failed"] {
        let response = &fixture[name];
        assert_round_trips::<RpcTransactionResponse>(name, response);

        // The outcome alone, as `FinalExecutionOutcome`.
        let mut outcome = response.clone();
        outcome
            .as_object_mut()
            .unwrap()
            .remove("final_execution_status");
        assert_round_trips::<FinalExecutionOutcome>(name, &outcome);

        // `send_tx`'s answer has no `receipts`, and none come back.
        let mut sent = response.clone();
        sent.as_object_mut().unwrap().remove("receipts");
        assert_round_trips::<RpcTransactionResponse>(name, &sent);
    }

    // `transaction_hash` isn't part of the JSON: it isn't written, and reads
    // back as zeros.
    let mut response: RpcTransactionResponse =
        serde_json::from_value(fixture["create"].clone()).unwrap();
    response.transaction_hash = CryptoHash::hash(b"tx");
    let json = serde_json::to_value(&response).unwrap();
    assert!(json.get("transaction_hash").is_none());
    let back: RpcTransactionResponse = serde_json::from_value(json).unwrap();
    assert_eq!(back.transaction_hash, CryptoHash::ZERO);

    // The fixtures hold what the tests below claim.
    let failed: FinalExecutionOutcome = serde_json::from_value(fixture["failed"].clone()).unwrap();
    assert!(failed.is_failure());
    assert!(
        failed
            .receipts_outcome
            .iter()
            .any(|r| matches!(r.outcome.status, ExecutionStatus::Failure(_)))
    );
    let created: FinalExecutionOutcome = serde_json::from_value(fixture["create"].clone()).unwrap();
    let profiled = created
        .receipts_outcome
        .iter()
        .filter_map(|r| r.outcome.metadata.as_ref()?.gas_profile.as_ref())
        .any(|profile| !profile.is_empty());
    assert!(profiled, "a function call has a gas profile");
    let mut seen = Vec::new();
    for name in ["create", "keys"] {
        let outcome: FinalExecutionOutcome = serde_json::from_value(fixture[name].clone()).unwrap();
        let tx = outcome.transaction.as_signed().unwrap();
        seen.extend(tx.actions.iter().map(|action| {
            serde_json::to_value(action)
                .unwrap()
                .as_object()
                .map_or_else(
                    || "CreateAccount".to_string(),
                    |o| o.keys().next().unwrap().clone(),
                )
        }));
    }
    assert_eq!(
        seen,
        [
            "CreateAccount",
            "Transfer",
            "AddKey",
            "AddKey",
            "AddKey",
            "DeployContract",
            "FunctionCall",
            "AddKey",
            "AddKey",
            "TransferToGasKey",
            "DeleteKey",
        ]
    );
}

#[test]
fn query_views() {
    let fixture = sandbox();
    assert_round_trips::<AccountView>("view_account", &fixture["view_account"]);
    assert_round_trips::<AccessKeyListView>(
        "view_access_key_list",
        &fixture["view_access_key_list"],
    );
    assert_round_trips::<AccessKeyView>("view_access_key", &fixture["view_access_key"]);
    assert_round_trips::<GasKeyNoncesView>("view_gas_key_nonces", &fixture["view_gas_key_nonces"]);
    assert_round_trips::<ViewFunctionResult>("call_function", &fixture["call_function"]);
    assert_round_trips::<ViewStateResult>("view_state", &fixture["view_state"]);
    assert_round_trips::<Receipt>("receipt", &fixture["receipt"]);

    // A function call key and both kinds of gas key are in the list.
    let permissions: Vec<String> = fixture["view_access_key_list"]["keys"]
        .as_array()
        .unwrap()
        .iter()
        .map(|key| match &key["access_key"]["permission"] {
            Value::Object(o) => o.keys().next().unwrap().clone(),
            other => other.as_str().unwrap().to_string(),
        })
        .collect();
    for permission in [
        "FullAccess",
        "FunctionCall",
        "GasKeyFullAccess",
        "GasKeyFunctionCall",
    ] {
        assert!(
            permissions.iter().any(|p| p == permission),
            "{permissions:?}"
        );
    }
}

#[test]
fn nearcore_views() {
    let fixture = nearcore();
    let views = &fixture["views"];
    for name in [
        "transaction signed",
        "transaction external call",
        "transaction external call with state init",
    ] {
        assert_round_trips::<TransactionEnvelopeView>(name, &views[name]);
    }
    // nearcore 2.15 writes the `kind` older nodes leave out.
    assert_eq!(
        round_trip::<TransactionEnvelopeView>(&views["transaction signed without kind"]),
        views["transaction signed"]
    );
    for name in [
        "outcome external call accepted",
        "outcome external call refused in the run",
        "outcome external call refused at execution",
    ] {
        assert_round_trips::<FinalExecutionOutcome>(name, &views[name]);
    }
    for name in ["receipt v3 access key", "receipt v3 external call"] {
        assert_round_trips::<Receipt>(name, &views[name]);
    }
}

#[test]
fn nearcore_errors() {
    let fixture = nearcore();
    let errors = fixture["errors"].as_object().unwrap();
    assert!(errors.len() >= 9);
    for (name, json) in errors {
        if name.starts_with("HostError ") {
            assert_round_trips::<HostError>(name, json);
        } else {
            assert_round_trips::<TxExecutionError>(name, json);
        }
    }
}

/// Relayed transactions from a 2.14 sandbox: a delegate action's inner
/// actions are protocol `Action`s, and the receipts list the delegate.
#[test]
fn delegate_responses_from_2_14() {
    for (name, body) in [
        (
            "state_init",
            include_str!("fixtures/delegate_state_init_send_tx.json"),
        ),
        (
            "use_global_by_hash",
            include_str!("fixtures/delegate_use_global_by_hash_send_tx.json"),
        ),
        (
            "use_global_by_account",
            include_str!("fixtures/delegate_use_global_by_account_send_tx.json"),
        ),
        (
            "create_account",
            include_str!("fixtures/delegate_create_account_send_tx.json"),
        ),
        (
            "create_account_tx_status",
            include_str!("fixtures/delegate_create_account_tx_status.json"),
        ),
        (
            "transfer",
            include_str!("fixtures/delegate_transfer_send_tx.json"),
        ),
    ] {
        let fixture: Value = serde_json::from_str(body).unwrap();
        // 2.14 predates the `kind` that 2.15 writes on a transaction.
        let mut expected = fixture.clone();
        expected["transaction"]["kind"] = "signed".into();
        assert_eq!(
            round_trip::<RpcTransactionResponse>(&fixture),
            expected,
            "{name}"
        );
    }

    // The delegate receipt in the tx_status response.
    let fixture: Value = serde_json::from_str(include_str!(
        "fixtures/delegate_create_account_tx_status.json"
    ))
    .unwrap();
    let receipt: Receipt = serde_json::from_value(fixture["receipts"][0].clone()).unwrap();
    let ReceiptContent::Action(action) = &receipt.receipt else {
        panic!("{receipt:?}");
    };
    assert!(matches!(action.actions[0], ActionView::Delegate { .. }));
}
