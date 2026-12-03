//! RPC error shapes that are observable only against a real node.

use near_kit::ContractError;
use near_kit::protocol::Action;
use near_kit::rpc::{BlockReference, Finality, RpcError};
use near_kit::transaction::Final;
use near_kit::{AccountId, CryptoHash, NearToken};
use near_kit_sandbox::SANDBOX_ROOT_ACCOUNT;

use super::support::{funded_account, guestbook_wasm, shared_client};

#[tokio::test]
async fn missing_account_returns_typed_error() {
    let (_, near) = shared_client().await;
    let account_id: AccountId = "definitely-does-not-exist.sandbox"
        .parse()
        .expect("valid missing account ID");

    let error = near
        .near()
        .rpc()
        .view_account(&account_id, Finality::Final)
        .await
        .expect_err("missing account must fail");
    assert!(matches!(
        &error,
        RpcError::AccountNotFound { account_id: actual, .. } if *actual == account_id
    ));
}

#[tokio::test]
async fn missing_account_access_keys() {
    let (_, near) = shared_client().await;
    let account_id: AccountId = "missing-access-keys.sandbox"
        .parse()
        .expect("valid missing account ID");

    // Nodes before 2.15 list no keys for a missing account; 2.15 (protocol
    // 89 on the sandbox) answers that the account does not exist.
    let node = near.near().rpc().status().await.expect("status");
    let keys = near
        .near()
        .rpc()
        .view_access_key_list(&account_id, near_kit::rpc::Finality::Final)
        .await;
    if node.protocol_version >= 89 {
        assert!(
            matches!(
                &keys,
                Err(RpcError::AccountNotFound { account_id: actual, .. }) if *actual == account_id
            ),
            "{} {keys:?}",
            node.version.version
        );
    } else {
        let keys = keys.expect("the node lists no keys for a missing account");
        assert!(keys.keys.is_empty());
    }
    let account = near
        .near()
        .rpc()
        .view_account(&account_id, Finality::Final)
        .await;
    assert!(
        matches!(account, Err(RpcError::AccountNotFound { .. })),
        "{account:?}"
    );
}

#[tokio::test]
async fn account_without_code_returns_contract_not_deployed() {
    let (_, near) = shared_client().await;

    let error = near
        .near()
        .view::<serde_json::Value>(AccountId::from(SANDBOX_ROOT_ACCOUNT), "get_greeting")
        .args(())
        .await
        .expect_err("root account has no contract");
    assert!(matches!(
        error,
        ContractError::Backend(RpcError::ContractNotDeployed { .. })
    ));
}

#[tokio::test]
async fn missing_contract_method_returns_typed_error() {
    let (sandbox, root) = shared_client().await;
    let (contract, contract_id, _) =
        funded_account(&root, sandbox, "errmethod", NearToken::from_near(10)).await;
    contract
        .wait_until::<Final>()
        .transaction(contract.account_id())
        .add_action(Action::deploy_contract(guestbook_wasm()))
        .await
        .expect("guestbook deployment")
        .result()
        .unwrap();

    let error = root
        .near()
        .view::<serde_json::Value>(&contract_id, "this_method_does_not_exist")
        .args(())
        .await
        .expect_err("missing method must fail");
    assert!(matches!(
        error,
        ContractError::Backend(RpcError::MethodNotFound { contract_id: actual, method_name, .. })
            if actual == contract_id && method_name == "this_method_does_not_exist"
    ));
}

#[tokio::test]
async fn invalid_block_hash_returns_unknown_block() {
    let (_, near) = shared_client().await;

    let error = near
        .near()
        .rpc()
        .block(BlockReference::from(CryptoHash::default()))
        .await
        .expect_err("zero block hash must not exist");
    assert!(matches!(error, RpcError::BlockNotFound(_)));
}
