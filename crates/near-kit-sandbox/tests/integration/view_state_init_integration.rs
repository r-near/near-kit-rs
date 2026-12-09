//! Views with a state init (nearcore 2.15): the node installs it for the
//! call only, on an account that has no state yet.

use near_kit::protocol::{
    Action, ActionsValidationError, GlobalContractId, PublishMode, StateInit, StateInitV1,
    UniversalStateInit, UniversalStateInitV1, derive_deterministic_account_id,
};
use near_kit::rpc::{AccountState, Finality, RpcError, ViewFunctionResult, ViewStateInit};
use near_kit::transaction::Final;
use near_kit::{AccountId, ContractError, CryptoHash, Near, NearToken};

use super::support::sandbox_2_15;

/// A contract whose `read` view returns the value stored under the key it
/// gets as input.
fn state_reader_wasm() -> Vec<u8> {
    include_bytes!("../contracts/state_reader.wasm").to_vec()
}

#[allow(clippy::result_large_err)]
async fn read(
    near: &Near,
    account_id: &AccountId,
    key: &[u8],
    state_init: Option<ViewStateInit>,
) -> Result<ViewFunctionResult, ContractError<RpcError>> {
    let view = near
        .view::<serde_json::Value>(account_id.clone(), "read")
        .args_raw(key);
    match state_init {
        Some(state_init) => view.state_init(state_init).fetch_raw().await,
        None => view.fetch_raw().await,
    }
}

/// Reads `key` with `state_init`, waiting for the global contract it names
/// to reach the account's shard, which takes a block or more after the
/// publish.
async fn read_once_published(
    near: &Near,
    account_id: &AccountId,
    key: &[u8],
    state_init: ViewStateInit,
) -> ViewFunctionResult {
    for _ in 0..50 {
        match read(near, account_id, key, Some(state_init.clone())).await {
            Ok(result) => return result,
            Err(ContractError::Backend(RpcError::GlobalContractNotFound { .. })) => {
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            }
            Err(other) => panic!("{other:?}"),
        }
    }
    panic!("the global contract never reached {account_id}");
}

#[tokio::test]
async fn a_view_runs_on_the_state_init_of_an_account_without_state() {
    let sandbox = sandbox_2_15().await;
    let root = sandbox.root_account();
    let near = root.near();

    let code = state_reader_wasm();
    let code_hash = CryptoHash::hash(&code);
    root.wait_until::<Final>()
        .transaction(root.account_id())
        .add_action(Action::publish(code, PublishMode::Immutable))
        .await
        .expect("publish the contract")
        .result()
        .expect("publish succeeds");

    // A deterministic account nobody has created.
    let deterministic: StateInit = StateInitV1::code(GlobalContractId::from(code_hash))
        .with_data_entry("greeting", "hello from 0s")
        .into();
    let account_id = derive_deterministic_account_id(&deterministic);
    match read(near, &account_id, b"greeting", None).await {
        Err(ContractError::Backend(RpcError::AccountNotFound { .. })) => {}
        other => panic!("without a state init: {other:?}"),
    }
    let result = read_once_published(near, &account_id, b"greeting", deterministic.into()).await;
    assert_eq!(result.result, b"hello from 0s");
    match near.rpc().view_account(&account_id, Finality::Final).await {
        Err(RpcError::AccountNotFound { .. }) => {}
        other => panic!("a view creates nothing: {other:?}"),
    }

    // A universal account that is funded but not initialized.
    let universal: UniversalStateInit = UniversalStateInitV1::default()
        .with_code(GlobalContractId::from(code_hash))
        .with_data_entry("greeting", "hello from 0u")
        .into();
    let account_id = universal.derive_account_id();
    root.wait_until::<Final>()
        .transaction(&account_id)
        .add_action(Action::transfer(NearToken::from_near(1)))
        .await
        .expect("fund the 0u account")
        .result()
        .expect("transfer succeeds");
    match read(near, &account_id, b"greeting", None).await {
        Err(ContractError::Backend(RpcError::UninitializedAccount { .. })) => {}
        other => panic!("without a state init: {other:?}"),
    }
    let result = read_once_published(near, &account_id, b"greeting", (&universal).into()).await;
    assert_eq!(result.result, b"hello from 0u");
    let view = near
        .rpc()
        .view_account(&account_id, Finality::Final)
        .await
        .expect("view the 0u account");
    assert_eq!(
        view.state,
        AccountState::Uninitialized,
        "a view installs nothing"
    );
}

#[tokio::test]
async fn bad_state_inits_are_typed() {
    let sandbox = sandbox_2_15().await;
    let root = sandbox.root_account();
    let near = root.near();
    let code = GlobalContractId::from(CryptoHash::hash(b"never published"));

    let deterministic: StateInit = StateInitV1::code(code.clone()).into();
    let derived = derive_deterministic_account_id(&deterministic);
    let error = match read(
        near,
        root.account_id(),
        b"k",
        Some(deterministic.clone().into()),
    )
    .await
    {
        Err(ContractError::Backend(error)) => error,
        other => panic!("{other:?}"),
    };
    assert!(!error.is_retryable());
    assert!(error.block_height().is_some());
    match error {
        RpcError::InvalidStateInit {
            error:
                Some(ActionsValidationError::InvalidDeterministicStateInitReceiver {
                    derived_id,
                    receiver_id,
                    ..
                }),
            ..
        } => {
            assert_eq!(derived_id, derived);
            assert_eq!(receiver_id, *root.account_id());
        }
        other => panic!("{other:?}"),
    }

    let universal: UniversalStateInit = UniversalStateInitV1::default().with_code(code).into();
    let other: UniversalStateInit = UniversalStateInitV1::default()
        .with_data_entry("k", "v")
        .into();
    let receiver = other.derive_account_id();
    match read(near, &receiver, b"k", Some((&universal).into())).await {
        Err(ContractError::Backend(RpcError::InvalidStateInit {
            error:
                Some(ActionsValidationError::InvalidUniversalStateInitReceiver {
                    derived_id,
                    receiver_id,
                    ..
                }),
            ..
        })) => {
            assert_eq!(derived_id, universal.derive_account_id());
            assert_eq!(receiver_id, receiver);
        }
        other => panic!("{other:?}"),
    }

    // A state init that derives to the account but names a global contract
    // nobody published.
    let cases = [
        (derived, ViewStateInit::from(deterministic)),
        (
            universal.derive_account_id(),
            ViewStateInit::from(&universal),
        ),
    ];
    for (account_id, state_init) in cases {
        match read(near, &account_id, b"k", Some(state_init)).await {
            Err(ContractError::Backend(RpcError::GlobalContractNotFound { .. })) => {}
            other => panic!("{account_id}: {other:?}"),
        }
    }
}
