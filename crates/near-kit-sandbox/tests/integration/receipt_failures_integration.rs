//! `FinalExecutionOutcome::receipt_failures` leaves out the gas refund that
//! the protocol sends to an account the transaction deleted.

use near_kit::protocol::{Action, ActionErrorKind};
use near_kit::rpc::FinalExecutionOutcome;
use near_kit::signer::{InMemorySigner, SecretKey};
use near_kit::transaction::Final;
use near_kit::*;

use super::support::{funded_account, shared_client};

/// Receipt outcomes that failed, refunds included.
fn failed_receipts(outcome: &FinalExecutionOutcome) -> usize {
    outcome
        .receipts_outcome
        .iter()
        .filter(|r| r.outcome.status.failure().is_some())
        .count()
}

#[tokio::test]
async fn delete_account_refund_is_not_a_failure() {
    let (sandbox, root) = shared_client().await;
    let (owner, owner_id, _) =
        funded_account(&root, sandbox, "refund", NearToken::from_near(10)).await;
    let key = SecretKey::generate_ed25519();
    let doomed: AccountId = format!("doomed.{owner_id}").parse().unwrap();
    owner
        .wait_until::<Final>()
        .transaction(&doomed)
        .add_action(Action::create_account())
        .add_action(Action::transfer(NearToken::from_near(2)))
        .add_action(Action::add_full_access_key(key.public_key()))
        .await
        .unwrap()
        .result()
        .unwrap();

    let doomed_near = root.near().with_signer(InMemorySigner::new(&doomed, key));
    let sent = doomed_near
        .wait_until::<Final>()
        .transaction(&doomed)
        .add_action(Action::delete_account(owner_id.clone()))
        .await
        .unwrap();
    assert!(sent.is_success(), "{:?}", sent.status);
    // The refund to the deleted account is there, and it failed...
    assert_eq!(failed_receipts(&sent), 1);
    // ...but it isn't a failure of the transaction.
    let failures: Vec<_> = sent.receipt_failures().collect();
    assert!(failures.is_empty(), "{failures:?}");

    // The same outcome from tx_status, where the receipts name `system` as
    // the refund's predecessor.
    let status = root
        .near()
        .tx_status(sent.transaction_hash(), &doomed)
        .wait_until::<Final>()
        .await
        .unwrap();
    assert!(
        status
            .receipts
            .iter()
            .any(|r| r.predecessor_id.as_str() == "system" && r.receiver_id == doomed)
    );
    assert_eq!(failed_receipts(&status), 1);
    assert_eq!(status.receipt_failures().count(), 0);
}

#[tokio::test]
async fn transfer_to_missing_account_is_a_failure() {
    let (sandbox, root) = shared_client().await;
    let (owner, owner_id, _) =
        funded_account(&root, sandbox, "refund", NearToken::from_near(10)).await;
    let missing: AccountId = format!("missing.{owner_id}").parse().unwrap();
    let outcome = owner
        .wait_until::<Final>()
        .transaction(&missing)
        .add_action(Action::transfer(NearToken::from_near(1)))
        .await
        .unwrap();
    assert!(outcome.is_failure());
    let failures: Vec<_> = outcome.receipt_failures().collect();
    assert_eq!(failures.len(), 1, "{failures:?}");
    assert!(matches!(
        &failures[0].kind,
        ActionErrorKind::AccountDoesNotExist { account_id, .. } if *account_id == missing
    ));
}
