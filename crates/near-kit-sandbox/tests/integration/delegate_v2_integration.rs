//! Integration test for `Action::DelegateV2` (gas-key meta-transactions, NEP-611).
//!
//! nearcore 2.14 removed the action: a well-formed, correctly signed
//! `DelegateActionV2` relayed in `Action::DelegateV2` is rejected as a
//! removed protocol feature. The wire type stays so older blocks decode.

use near_kit::protocol::Action;
use near_kit::*;
use near_kit::{protocol::*, rpc::*, signer::*, transaction::Final};

use super::support::{funded_account, shared_client};

/// Protocol version at which nearcore 2.14 rejects `Action::DelegateV2`
/// (`ProtocolFeature::RejectDelegateV2`).
const REJECT_DELEGATE_V2_PROTOCOL_VERSION: u32 = 87;

/// A `DelegateActionV2` transferring `amount` from `sender` to `receiver`,
/// signed with `key`'s next plain nonce.
async fn sign_delegate_v2(
    near: &Near,
    key: &SecretKey,
    sender: &AccountId,
    receiver: &AccountId,
    amount: NearToken,
    max_block_height: u64,
) -> VersionedSignedDelegateAction {
    let ak = near
        .rpc()
        .view_access_key(
            sender,
            &key.public_key(),
            BlockReference::Finality(Finality::Final),
        )
        .await
        .expect("view sender access key");
    let delegate_v2 = DelegateActionV2 {
        sender_id: sender.clone(),
        receiver_id: receiver.clone(),
        actions: vec![
            NonDelegateAction::from_action(Action::transfer(amount))
                .expect("transfer is not a delegate"),
        ],
        // Ordinary full-access key → plain nonce (ak.nonce + 1).
        nonce: TransactionNonce::from_nonce(ak.nonce + 1),
        max_block_height,
        public_key: key.public_key(),
    };
    let payload: VersionedDelegateActionPayload = delegate_v2.into();
    let signature = key.sign(payload.get_hash().as_bytes());
    payload.into_signed(signature)
}

#[tokio::test]
async fn test_delegate_v2_rejected_as_removed_protocol_feature() {
    let (sandbox, root_near) = shared_client().await;

    let status = root_near.near().rpc().status().await.expect("status");
    assert!(
        status.protocol_version >= REJECT_DELEGATE_V2_PROTOCOL_VERSION,
        "default sandbox runs protocol v{}, but DelegateV2 is only rejected from \
         v{REJECT_DELEGATE_V2_PROTOCOL_VERSION} (nearcore 2.14)",
        status.protocol_version,
    );

    let (_, sender_id, sender_key) =
        funded_account(&root_near, sandbox, "dv2rmsender", NearToken::from_near(10)).await;
    let (relayer_near, relayer_id, _) = funded_account(
        &root_near,
        sandbox,
        "dv2rmrelayer",
        NearToken::from_near(10),
    )
    .await;

    // A well-formed, correctly signed DelegateActionV2: the only reason for the
    // node to reject it is that the action itself was removed.
    let signed = sign_delegate_v2(
        root_near.near(),
        &sender_key,
        &sender_id,
        &relayer_id,
        NearToken::from_near(1),
        status.sync_info.latest_block_height + 200,
    )
    .await;

    let error = relayer_near
        .wait_until::<Final>()
        .transaction(&sender_id)
        .add_action(Action::from(signed))
        .await
        .expect_err("a 2.14 node must reject Action::DelegateV2");

    match error {
        Error::InvalidTx(invalid_tx) => match *invalid_tx {
            InvalidTxError::ActionsValidation(ActionsValidationError::RemovedProtocolFeature {
                protocol_feature,
                version,
                ..
            }) => {
                assert_eq!(protocol_feature, "DelegateV2");
                assert_eq!(version, status.protocol_version);
            }
            other => panic!("expected RemovedProtocolFeature, got {other:?}"),
        },
        other => panic!("expected Error::InvalidTx, got {other:?}"),
    }
}
