//! Signer behaviors that need real access-key and nonce state.

use std::future::IntoFuture;

use near_kit::protocol::Action;
use near_kit::rpc::{BlockReference, Finality, RpcError};
use near_kit::signer::{InMemorySigner, RotatingSigner, SecretKey};
use near_kit::transaction::Final;
use near_kit::{AccountId, Error};
use near_kit::{Near, NearToken};
use near_kit_sandbox::Sandbox;

use super::support::{client_for, funded_account, shared_client, unique_account};

#[tokio::test]
async fn rotating_signer_uses_every_on_chain_key() {
    let (_, root) = shared_client().await;
    let keys = [
        SecretKey::generate_ed25519(),
        SecretKey::generate_ed25519(),
        SecretKey::generate_ed25519(),
    ];
    let account_id = unique_account("rotate");

    root.wait_until::<Final>()
        .transaction(&account_id)
        .add_action(Action::create_account())
        .add_action(Action::transfer(NearToken::from_near(100)))
        .add_action(Action::add_full_access_key(keys[0].public_key()))
        .add_action(Action::add_full_access_key(keys[1].public_key()))
        .add_action(Action::add_full_access_key(keys[2].public_key()))
        .await
        .expect("multi-key account")
        .result()
        .unwrap();

    let signer = RotatingSigner::new(&account_id, keys.to_vec()).expect("rotating signer");
    let account = root.near().with_signer(signer);

    for index in 0..6 {
        let child: AccountId = format!("child{index}.{account_id}").parse().unwrap();
        account
            .wait_until::<Final>()
            .transaction(&child)
            .add_action(Action::create_account())
            .add_action(Action::transfer(NearToken::from_near(1)))
            .add_action(Action::add_full_access_key(
                SecretKey::generate_ed25519().public_key(),
            ))
            .await
            .expect("rotating-key transaction")
            .result()
            .unwrap();
        root.near()
            .rpc()
            .view_account(&child, Finality::Final)
            .await
            .expect("the child account exists");
    }
}

#[tokio::test]
async fn with_signer_replaces_the_client_signer() {
    let (sandbox, root) = shared_client().await;
    let (default_client, _, _) =
        funded_account(&root, sandbox, "defaultsigner", NearToken::from_near(10)).await;
    let (_, override_id, override_key) =
        funded_account(&root, sandbox, "override", NearToken::from_near(10)).await;
    let child: AccountId = format!("child.{override_id}").parse().unwrap();
    let override_signer = InMemorySigner::new(override_id, override_key);

    default_client
        .near()
        .with_signer(override_signer)
        .wait_until::<Final>()
        .transaction(&child)
        .add_action(Action::create_account())
        .add_action(Action::transfer(NearToken::from_near(1)))
        .add_action(Action::add_full_access_key(
            SecretKey::generate_ed25519().public_key(),
        ))
        .await
        .expect("signer override transaction")
        .result()
        .unwrap();

    root.near()
        .rpc()
        .view_account(&child, Finality::Final)
        .await
        .expect("the child account exists");
}

#[tokio::test]
async fn deleted_key_is_rejected() {
    let (sandbox, root) = shared_client().await;
    let key_to_delete = SecretKey::generate_ed25519();
    let deleted_public_key = key_to_delete.public_key();
    let retained_key = SecretKey::generate_ed25519();
    let account_id = unique_account("deletedkey");

    root.wait_until::<Final>()
        .transaction(&account_id)
        .add_action(Action::create_account())
        .add_action(Action::transfer(NearToken::from_near(10)))
        .add_action(Action::add_full_access_key(key_to_delete.public_key()))
        .add_action(Action::add_full_access_key(retained_key.public_key()))
        .await
        .expect("two-key account")
        .result()
        .unwrap();

    let retained_key_client = client_for(sandbox, &account_id, &retained_key);
    retained_key_client
        .wait_until::<Final>()
        .transaction(&account_id)
        .add_action(Action::delete_key(deleted_public_key.clone()))
        .await
        .expect("key deletion")
        .result()
        .unwrap();

    let deleted_key_client = client_for(sandbox, &account_id, &key_to_delete);
    let error = deleted_key_client
        .transaction(near_kit::account!("sandbox"))
        .add_action(Action::transfer(NearToken::from_near(1)))
        .await
        .expect_err("deleted key must be rejected");
    match error {
        Error::Rpc(error) => match error.as_ref() {
            RpcError::AccessKeyNotFound {
                account_id: missing_account,
                public_key: missing_key,
                ..
            } => {
                assert_eq!(missing_account, &account_id);
                assert_eq!(missing_key, &deleted_public_key);
            }
            other => panic!("expected AccessKeyNotFound, got {other:?}"),
        },
        other => panic!("expected RPC access-key error, got {other:?}"),
    }
}

/// The same endpoint spelled two ways (`localhost` / `127.0.0.1`) is one
/// chain: both clients draw from one nonce sequence, so identical concurrent
/// transfers are two transactions, not one signed twice.
#[tokio::test]
async fn clients_on_two_url_spellings_share_one_nonce_sequence() {
    let (sandbox, root) = shared_client().await;
    let (via_name, account_id, key) =
        funded_account(&root, sandbox, "urlspell", NearToken::from_near(5)).await;
    let (_, receiver, _) = funded_account(&root, sandbox, "urlrecv", NearToken::from_near(1)).await;

    let url = via_name.near().rpc().endpoints()[0].url().to_string();
    let other_url = if url.contains("localhost") {
        url.replacen("localhost", "127.0.0.1", 1)
    } else if url.contains("127.0.0.1") {
        url.replacen("127.0.0.1", "localhost", 1)
    } else {
        format!("{url}/")
    };
    assert_ne!(url, other_url);
    let via_ip = Near::custom(other_url, via_name.near().chain_id().clone())
        .build()
        .with_signer(InMemorySigner::new(account_id.clone(), key));

    // Signing alone already shows the shared sequence.
    let first = via_name
        .sign(
            &receiver,
            vec![Action::transfer(NearToken::from_yoctonear(1))],
        )
        .await
        .expect("sign via the first spelling");
    let second = via_ip
        .sign(
            &receiver,
            vec![Action::transfer(NearToken::from_yoctonear(1))],
        )
        .await
        .expect("sign via the second spelling");
    assert_eq!(second.transaction.nonce, first.transaction.nonce + 1);

    // Identical transfers through both at once both land.
    let before = root
        .near()
        .rpc()
        .view_account(&receiver, BlockReference::Finality(Finality::Final))
        .await
        .expect("receiver balance")
        .amount;
    let (a, b) = tokio::join!(
        via_name
            .transaction(&receiver)
            .add_action(Action::transfer(NearToken::from_yoctonear(1)))
            .into_future(),
        via_ip
            .transaction(&receiver)
            .add_action(Action::transfer(NearToken::from_yoctonear(1)))
            .into_future(),
    );
    let (a, b) = (a.expect("first transfer"), b.expect("second transfer"));
    assert_ne!(a.transaction_hash(), b.transaction_hash());
    let after = root
        .near()
        .rpc()
        .view_account(&receiver, BlockReference::Finality(Finality::Final))
        .await
        .expect("receiver balance")
        .amount;
    assert_eq!(
        after.as_yoctonear() - before.as_yoctonear(),
        2,
        "both transfers ran"
    );
}

/// A client whose primary endpoint refuses connections reads, looks up the
/// genesis hash and nonce, and sends through its fallback.
#[tokio::test]
async fn a_refusing_primary_fails_over_to_the_fallback() {
    let (sandbox, root) = shared_client().await;
    let (funded, account_id, key) =
        funded_account(&root, sandbox, "failover", NearToken::from_near(5)).await;
    let (_, receiver, _) =
        funded_account(&root, sandbox, "failrecv", NearToken::from_near(1)).await;

    let refused = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind a free port");
        format!("http://{}", listener.local_addr().expect("local address"))
    };
    let alice = Near::custom(refused.as_str(), funded.near().chain_id().clone())
        .fallback(funded.near().rpc().endpoints()[0].clone())
        .build()
        .with_signer(InMemorySigner::new(account_id.clone(), key));
    assert_eq!(alice.near().rpc().endpoints()[0].url(), refused);

    let before = alice
        .near()
        .rpc()
        .view_account(&receiver, BlockReference::Finality(Finality::Final))
        .await
        .expect("read through the fallback")
        .amount;
    alice
        .transaction(&receiver)
        .add_action(Action::transfer(NearToken::from_yoctonear(1)))
        .await
        .expect("send through the fallback")
        .result()
        .expect("transfer succeeds");
    let after = root
        .near()
        .rpc()
        .view_account(&receiver, BlockReference::Finality(Finality::Final))
        .await
        .expect("receiver balance")
        .amount;
    assert_eq!(after.as_yoctonear() - before.as_yoctonear(), 1);
}

/// Two sandboxes share the chain id `sandbox` and the root key, but not a
/// genesis, so their nonces stay apart: sends alternate between them, the
/// shorter chain first, and every one lands on its first attempt.
///
/// The same account and key exist on both, added on the second chain at a
/// height hundreds of blocks below the first's, so a nonce the first chain
/// hands out is past what the second accepts.
#[tokio::test]
async fn two_sandboxes_with_one_chain_id_keep_separate_nonces() {
    let (tall, short) = tokio::join!(Sandbox::builder().fresh(), Sandbox::builder().fresh());
    let (tall, short) = (tall.expect("first sandbox"), short.expect("second sandbox"));
    let (tall_root, short_root) = (tall.root_account(), short.root_account());
    assert_eq!(tall_root.near().chain_id(), short_root.near().chain_id());
    let (tall_status, short_status) = tokio::join!(
        tall_root.near().rpc().status(),
        short_root.near().rpc().status()
    );
    assert_ne!(
        tall_status.expect("first status").genesis_hash,
        short_status.expect("second status").genesis_hash,
        "two fresh sandboxes are two chains"
    );
    tall.fast_forward(500).await.expect("fast-forward");

    // One account and key on both, created on the short chain first.
    let account_id = unique_account("twochains");
    let key = SecretKey::generate_ed25519();
    for root in [&short_root, &tall_root] {
        root.transaction(&account_id)
            .add_action(Action::create_account())
            .add_action(Action::transfer(NearToken::from_near(5)))
            .add_action(Action::add_full_access_key(key.public_key()))
            .await
            .expect("create the shared account")
            .result()
            .expect("account created");
    }

    // No nonce retries: a nonce from the wrong chain fails the send.
    let strict = |root: &near_kit::SigningNear, signer: InMemorySigner| {
        Near::custom(
            root.near().rpc().endpoints()[0].clone(),
            root.near().chain_id().clone(),
        )
        .max_nonce_retries(0)
        .build()
        .with_signer(signer)
    };
    let short_account = strict(
        &short_root,
        InMemorySigner::new(account_id.clone(), key.clone()),
    );
    let tall_account = strict(&tall_root, InMemorySigner::new(account_id.clone(), key));
    let root_signer = |root: &near_kit::SigningNear| {
        InMemorySigner::new(
            root.account_id().clone(),
            near_kit_sandbox::SANDBOX_ROOT_SECRET_KEY.parse().unwrap(),
        )
    };
    let short_rooted = strict(&short_root, root_signer(&short_root));
    let tall_rooted = strict(&tall_root, root_signer(&tall_root));

    let transfer = |yocto| vec![Action::transfer(NearToken::from_yoctonear(yocto))];
    let send = |near: &near_kit::SigningNear, what: &'static str| {
        let near = near.clone();
        async move {
            near.transaction(near.account_id())
                .add_action(Action::transfer(NearToken::from_yoctonear(1)))
                .await
                .unwrap_or_else(|e| panic!("{what}: {e}"))
                .result()
                .unwrap_or_else(|e| panic!("{what}: {e:?}"));
        }
    };
    for _ in 0..3 {
        // Held on the short chain while the tall one draws: the second
        // signature reads the same view as the first.
        let held = short_account
            .sign(&account_id, transfer(1))
            .await
            .expect("sign on the short chain");
        send(&tall_account, "tall chain").await;
        let next = short_account
            .sign(&account_id, transfer(2))
            .await
            .expect("sign on the short chain again");
        assert_eq!(next.transaction.nonce, held.transaction.nonce + 1);
        send(&short_rooted, "short root").await;
        send(&tall_rooted, "tall root").await;
        for signed in [&held, &next] {
            short_account
                .near()
                .send_signed(signed)
                .await
                .expect("held transaction lands")
                .result()
                .expect("held transaction runs");
        }
    }
}
