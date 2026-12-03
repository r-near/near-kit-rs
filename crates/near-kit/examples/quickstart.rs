//! Quickstart: read from testnet, then write if you give it an account.
//!
//! What it shows:
//!
//! - A read-only `Near` client: an account read through `near.rpc()`, a
//!   missing account as `RpcError::AccountNotFound`, and a contract
//!   view with `view(..).args(..)`, read at `Final` (the default) and at
//!   `Optimistic` with `.at(..)`.
//! - A `SigningNear` from `NEAR_ACCOUNT_ID` and `NEAR_PRIVATE_KEY`, and one transaction with
//!   several actions: it creates a sub-account of your account, funds it and
//!   gives it a key; a second transaction deletes it and returns what's left
//!   to you. Nothing is sent to any other account.
//! - A failed action is `Ok(outcome)` with `outcome.is_failure()`; `Err`
//!   means the transaction didn't run, or (after a timeout) that near-kit
//!   couldn't tell whether it did.
//!
//! Reads only (no account needed):
//!
//! ```text
//! cargo run -p near-kit --example quickstart
//! ```
//!
//! With writes, as your testnet account (costs a little gas):
//!
//! ```text
//! NEAR_ACCOUNT_ID=<you>.testnet NEAR_PRIVATE_KEY=ed25519:... \
//!     cargo run -p near-kit --example quickstart
//! ```
//!
//! To get a testnet account, near-cli-rs can create one paid for by the
//! faucet (`near account create-account sponsor-by-faucet-service
//! <you>.testnet autogenerate-new-keypair save-to-keychain network-config
//! testnet create`), and print its private key (`near account export-account
//! <you>.testnet using-private-key network-config testnet`).
//!
//! `Near::testnet()` uses FastNEAR's free, rate-limited RPC endpoint.

use near_kit::protocol::Action;
use near_kit::rpc::{Finality, RpcError};
use near_kit::signer::{InMemorySigner, SecretKey};
use near_kit::{AccountId, Error, Near, NearToken, SigningNear, account};

async fn reads(near: &Near) -> Result<(), Error> {
    // Balances come back as `NearToken`s; `available()` excludes what's
    // locked for storage.
    let guestbook = near
        .rpc()
        .view_account(
            &account!("guestbook.near-examples.testnet"),
            Finality::Final,
        )
        .await?;
    println!(
        "guestbook balance: {} ({} available)",
        guestbook.amount,
        guestbook.available()
    );

    let exists = match near
        .rpc()
        .view_account(&account!("no-such-account.testnet"), Finality::Final)
        .await
    {
        Ok(_) => true,
        Err(RpcError::AccountNotFound { .. }) => false,
        Err(e) => return Err(e.into()),
    };
    println!("no-such-account.testnet exists: {exists}");

    // A contract view: JSON arguments in, a JSON result decoded into `T`.
    let total: u64 = near
        .view(
            account!("guestbook.near-examples.testnet"),
            "total_messages",
        )
        .await?;
    let latest: Vec<serde_json::Value> = near
        .view(account!("guestbook.near-examples.testnet"), "get_messages")
        .args(
            serde_json::json!({ "from_index": total.saturating_sub(3).to_string(), "limit": "3" }),
        )
        // Reads default to `Final`; `Optimistic` is newer but can still change.
        .at(Finality::Optimistic)
        .await?;
    println!("guestbook has {total} messages; the latest:");
    for message in &latest {
        println!("  {}: {}", message["sender"], message["text"]);
    }
    Ok(())
}

async fn writes(alice: &SigningNear) -> Result<(), Box<dyn std::error::Error>> {
    // A fresh name for each run.
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs();
    let sub_id: AccountId = format!("quickstart-{seconds}.{}", alice.account_id()).parse()?;
    let sub_key = SecretKey::generate_ed25519();

    // Several actions, one transaction: they all apply or none do.
    let outcome = alice
        .transaction(&sub_id)
        .add_action(Action::create_account())
        .add_action(Action::transfer(NearToken::from_millinear(10)))
        .add_action(Action::add_full_access_key(sub_key.public_key()))
        .await?;
    // Past the `?`, the transaction ran, but an action can still have
    // failed (an existing account, too little balance): check.
    if outcome.is_failure() {
        return Err(format!(
            "creating {sub_id} failed: {}",
            outcome.failure_message().unwrap_or_default()
        )
        .into());
    }
    println!("created {sub_id} in {}", outcome.transaction_hash());

    // Sign as the new account over the same connection, and delete it,
    // sending its balance back. `.checked()?` turns a failed action into an
    // error and keeps the outcome.
    let sub = alice
        .near()
        .with_signer(InMemorySigner::new(sub_id.clone(), sub_key));
    let outcome = sub
        .transaction(&sub_id)
        .add_action(Action::delete_account(alice.account_id().clone()))
        .await?
        .checked()?;
    println!("deleted {sub_id} in {}", outcome.transaction_hash());

    // Sends wait for `Final` by default, so this read already sees both.
    let account = alice
        .near()
        .rpc()
        .view_account(alice.account_id(), Finality::Final)
        .await?;
    println!("{} now has {}", alice.account_id(), account.amount);
    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let near = Near::testnet().build();
    reads(&near).await?;

    // Writes need an account and its key.
    let (Ok(account_id), Ok(key)) = (
        std::env::var("NEAR_ACCOUNT_ID"),
        std::env::var("NEAR_PRIVATE_KEY"),
    ) else {
        println!("\nskipping writes: set NEAR_ACCOUNT_ID and NEAR_PRIVATE_KEY");
        return Ok(());
    };
    let alice = near.with_signer(InMemorySigner::new(
        account_id.parse::<AccountId>()?,
        key.parse()?,
    ));
    writes(&alice).await
}
