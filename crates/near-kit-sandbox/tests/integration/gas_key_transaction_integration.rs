//! Integration test for gas-key transacting (protocol 2.13, `GasKeys` feature).
//!
//! Exercises the full RS-2 path on a real 2.13 sandbox:
//! 1. Create a funded account with an ordinary full-access key.
//! 2. Add a gas key (`AddKey` with `GasKeyFullAccess`) and fund it
//!    (`TransferToGasKey`).
//! 3. Read the gas key's parallel nonce via `view_gas_key_nonces`.
//! 4. Build a `TransactionV1` whose nonce is a `GasKeyNonce { nonce, nonce_index }`,
//!    sign it with the gas key, and submit it with `send_signed`.
//! 5. Assert the transfer landed and the gas key's nonce advanced.
//!
//! Pins the sandbox to stable `2.13.4`, in a fresh container of its own.

use near_kit::protocol::Action;
use near_kit::*;
use near_kit::{protocol::*, rpc::*, signer::*, transaction::Final};

use super::support::{funded_account, sandbox_2_13, shared_client, unique_account};

/// Read a gas key's parallel nonces via the stabilized `query` RPC shape.
async fn view_gas_key_nonces(
    near: &SigningNear,
    account_id: &AccountId,
    public_key: &PublicKey,
) -> Vec<u64> {
    near.near()
        .rpc()
        .view_gas_key_nonces(
            account_id,
            public_key,
            BlockReference::Finality(Finality::Final),
        )
        .await
        .expect("view_gas_key_nonces query failed")
        .nonces
}

#[tokio::test]
async fn test_gas_key_signed_transaction() {
    let sandbox = sandbox_2_13().await;
    let root_near = sandbox.root_account();

    let owner_key = SecretKey::generate_ed25519();
    let owner_id = unique_account("gkowner");
    root_near
        .wait_until::<Final>()
        .transaction(&owner_id)
        .add_action(Action::create_account())
        .add_action(Action::transfer(NearToken::from_near(20)))
        .add_action(Action::add_full_access_key(owner_key.public_key()))
        .await
        .expect("create owner account")
        .result()
        .unwrap();

    let owner_near = root_near
        .near()
        .with_signer(InMemorySigner::new(owner_id.clone(), owner_key.clone()));

    let gas_key = SecretKey::generate_ed25519();
    let gas_pk = gas_key.public_key();
    const NUM_NONCES: u16 = 4;
    const NONCE_INDEX: u16 = 0;

    let add_gas_key = Action::AddKey(AddKeyAction {
        public_key: gas_pk.clone(),
        access_key: AccessKey {
            nonce: 0,
            permission: AccessKeyPermission::GasKeyFullAccess(GasKeyInfo {
                balance: NearToken::ZERO,
                num_nonces: NUM_NONCES,
            }),
        },
    });

    owner_near
        .wait_until::<Final>()
        .transaction(&owner_id)
        .add_action(add_gas_key)
        .add_action(Action::transfer_to_gas_key(
            gas_pk.clone(),
            NearToken::from_near(5),
        ))
        .await
        .expect("add + fund gas key")
        .result()
        .unwrap();

    let nonces = view_gas_key_nonces(&root_near, &owner_id, &gas_pk).await;
    assert_eq!(
        nonces.len(),
        NUM_NONCES as usize,
        "gas key should expose {NUM_NONCES} parallel nonces, got {nonces:?}"
    );
    let start_nonce = nonces[NONCE_INDEX as usize];

    // A recent block hash. view_access_key on the gas key returns one.
    let ak = root_near
        .near()
        .rpc()
        .view_access_key(
            &owner_id,
            &gas_pk,
            BlockReference::Finality(Finality::Final),
        )
        .await
        .expect("view gas key access key");
    let block_hash = ak.block_hash;

    let recipient_id = unique_account("gkrecipient");
    let recipient_key = SecretKey::generate_ed25519();
    root_near
        .wait_until::<Final>()
        .transaction(&recipient_id)
        .add_action(Action::create_account())
        .add_action(Action::transfer(NearToken::from_near(1)))
        .add_action(Action::add_full_access_key(recipient_key.public_key()))
        .await
        .expect("create recipient")
        .result()
        .unwrap();

    let recipient_before = root_near
        .near()
        .rpc()
        .view_account(&recipient_id, Finality::Final)
        .await
        .expect("recipient balance before")
        .amount;

    let transfer_amount = NearToken::from_near(2);
    let v1 = TransactionV1 {
        signer_id: owner_id.clone(),
        public_key: gas_pk.clone(),
        nonce: TransactionNonce::from_nonce_and_index(start_nonce + 1, NONCE_INDEX),
        receiver_id: recipient_id.clone(),
        block_hash,
        actions: vec![Action::transfer(transfer_amount)],
        nonce_mode: NonceMode::Monotonic,
    };
    let signed = v1.sign(&gas_key);

    // Sanity: it really is a tagged V1 on the wire.
    assert_eq!(
        signed.to_bytes()[0],
        1,
        "gas-key transaction must serialize as a tagged V1"
    );

    // `send_signed` takes the V1 form as it takes a V0 `SignedTransaction`.
    let outcome = root_near
        .near()
        .send_signed::<Final>(&signed)
        .await
        .expect("send gas-key signed transaction");
    assert_eq!(outcome.transaction_hash(), &signed.get_hash());

    // The transaction must have actually executed and succeeded.
    assert!(
        outcome.is_success(),
        "gas-key transaction did not succeed on-chain: status={:?}, failure={:?}",
        outcome.status,
        outcome.failure_message(),
    );
    // Every receipt outcome must also be a success (no failed sub-receipt).
    for r in &outcome.receipts_outcome {
        assert!(
            !matches!(r.outcome.status, ExecutionStatus::Failure(_)),
            "a gas-key transaction receipt failed: {:?}",
            r.outcome.status,
        );
    }

    let recipient_after = root_near
        .near()
        .rpc()
        .view_account(&recipient_id, Finality::Final)
        .await
        .expect("recipient balance after")
        .amount;
    assert!(
        recipient_after.as_yoctonear()
            >= recipient_before.as_yoctonear() + transfer_amount.as_yoctonear(),
        "recipient should have received the transfer: before={recipient_before}, after={recipient_after}"
    );

    let nonces_after = view_gas_key_nonces(&root_near, &owner_id, &gas_pk).await;
    assert_eq!(
        nonces_after[NONCE_INDEX as usize],
        start_nonce + 1,
        "gas key nonce at the used index must have advanced to start+1"
    );
    // Other parallel nonces are untouched.
    for i in 0..NUM_NONCES as usize {
        if i != NONCE_INDEX as usize {
            assert_eq!(nonces_after[i], nonces[i], "untouched nonce {i} changed");
        }
    }
}

/// Sign a transfer of `yocto` from `account_id` to `receiver_id` with
/// `gas_key` on nonce `index`, as the guide's gas-key recipe does.
fn gas_key_transfer(
    account_id: &AccountId,
    gas_key: &SecretKey,
    index: NonceIndex,
    nonce: u64,
    receiver_id: &AccountId,
    block_hash: CryptoHash,
    yocto: u128,
) -> SignedTransactionV1 {
    Transaction::new(
        account_id.clone(),
        gas_key.public_key(),
        nonce,
        receiver_id.clone(),
        block_hash,
        vec![Action::transfer(NearToken::from_yoctonear(yocto))],
    )
    .into_gas_key_v1(index, NonceMode::Monotonic)
    .sign(gas_key)
}

/// The guide's recipe on the default sandbox: a gas key sends through
/// `send_signed` on one index twice and on another index, a reused nonce
/// comes back as `InvalidNonce` with the index's nonce, and `sign_delegate`
/// refuses the gas key before signing.
#[tokio::test]
async fn test_gas_key_recipe_and_delegate_refusal() {
    let (sandbox, root) = shared_client().await;
    let (owner, owner_id, _) =
        funded_account(&root, sandbox, "gkrecipe", NearToken::from_near(20)).await;

    let gas_key = SecretKey::generate_ed25519();
    owner
        .transaction(&owner_id)
        .add_action(Action::AddKey(AddKeyAction {
            public_key: gas_key.public_key(),
            access_key: AccessKey {
                nonce: 0,
                permission: AccessKeyPermission::GasKeyFullAccess(GasKeyInfo {
                    balance: NearToken::ZERO,
                    num_nonces: 4,
                }),
            },
        }))
        .add_action(Action::transfer_to_gas_key(
            gas_key.public_key(),
            NearToken::from_near(5),
        ))
        .await
        .expect("add and fund the gas key")
        .result()
        .expect("gas key added");

    let near = owner.near();
    let view = near
        .rpc()
        .view_gas_key_nonces(&owner_id, &gas_key.public_key(), Finality::Final)
        .await
        .expect("view gas key nonces");
    let receiver = root.account_id();
    let send = |signed: SignedTransactionV1| async move {
        near.send_signed::<Final>(&signed).await.map(|outcome| {
            outcome.result().expect("gas-key transfer runs");
            assert_eq!(outcome.transaction_hash(), &signed.get_hash());
        })
    };

    let first = view.nonces[0] + 1;
    for (index, nonce) in [(0, first), (0, first + 1), (1, view.nonces[1] + 1)] {
        send(gas_key_transfer(
            &owner_id,
            &gas_key,
            index,
            nonce,
            receiver,
            view.block_hash,
            1,
        ))
        .await
        .unwrap_or_else(|e| panic!("index {index}, nonce {nonce}: {e:?}"));
    }

    // A nonce index 0 already used, on another transaction (the same bytes
    // would be the same transaction): re-sign past the reported nonce.
    let reused = send(gas_key_transfer(
        &owner_id,
        &gas_key,
        0,
        first,
        receiver,
        view.block_hash,
        2,
    ))
    .await
    .expect_err("a used nonce is rejected");
    let Error::InvalidTx(e) = &reused else {
        panic!("expected InvalidNonce, got {reused:?}");
    };
    let InvalidTxError::InvalidNonce { ak_nonce, .. } = **e else {
        panic!("expected InvalidNonce, got {reused:?}");
    };
    assert_eq!(ak_nonce, first + 1);
    send(gas_key_transfer(
        &owner_id,
        &gas_key,
        0,
        ak_nonce + 1,
        receiver,
        view.block_hash,
        2,
    ))
    .await
    .expect("re-signed past ak_nonce");

    let after = near
        .rpc()
        .view_gas_key_nonces(&owner_id, &gas_key.public_key(), Finality::Final)
        .await
        .expect("view gas key nonces after")
        .nonces;
    assert_eq!(after[0], first + 2);
    assert_eq!(after[1], view.nonces[1] + 1);
    assert_eq!(after[2..], view.nonces[2..]);

    let gas_key_signer = near.with_signer(InMemorySigner::new(owner_id.clone(), gas_key));
    let error = gas_key_signer
        .sign_delegate(
            receiver,
            vec![Action::transfer(NearToken::from_yoctonear(1))],
            Default::default(),
        )
        .await
        .expect_err("a gas key can't sign a delegate action");
    assert!(
        matches!(&error, Error::Validation(message) if message.contains("gas key")),
        "{error:?}"
    );
}
