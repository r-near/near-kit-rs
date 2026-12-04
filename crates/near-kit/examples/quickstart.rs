use near_kit::protocol::Action;
use near_kit::rpc::{Finality, RpcError};
use near_kit::signer::{InMemorySigner, SecretKey};
use near_kit::{AccountId, Error, Near, NearToken, SigningNear, account};

async fn reads(near: &Near) -> Result<(), Error> {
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
        .at(Finality::Optimistic)
        .await?;
    println!("guestbook has {total} messages; the latest:");
    for message in &latest {
        println!("  {}: {}", message["sender"], message["text"]);
    }
    Ok(())
}

async fn writes(alice: &SigningNear) -> Result<(), Box<dyn std::error::Error>> {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs();
    let sub_id: AccountId = format!("quickstart-{seconds}.{}", alice.account_id()).parse()?;
    let sub_key = SecretKey::generate_ed25519();

    let outcome = alice
        .transaction(&sub_id)
        .add_action(Action::create_account())
        .add_action(Action::transfer(NearToken::from_millinear(10)))
        .add_action(Action::add_full_access_key(sub_key.public_key()))
        .await?;
    if outcome.is_failure() {
        return Err(format!(
            "creating {sub_id} failed: {}",
            outcome.failure_message().unwrap_or_default()
        )
        .into());
    }
    println!("created {sub_id} in {}", outcome.transaction_hash());

    let sub = alice
        .near()
        .with_signer(InMemorySigner::new(sub_id.clone(), sub_key));
    let outcome = sub
        .transaction(&sub_id)
        .add_action(Action::delete_account(alice.account_id().clone()))
        .await?
        .checked()?;
    println!("deleted {sub_id} in {}", outcome.transaction_hash());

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
