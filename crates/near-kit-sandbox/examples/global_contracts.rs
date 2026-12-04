mod common;

use common::create_account;
use near_kit::protocol::{Action, PublishMode};
use near_kit::transaction::FunctionCall;
use near_kit::{CryptoHash, Gas, NearToken, SigningNear, account};
use near_kit_sandbox::Sandbox;

const GUESTBOOK_WASM: &[u8] = include_bytes!("../tests/contracts/guestbook.wasm");

async fn try_guestbook(app: &SigningNear) -> Result<usize, Box<dyn std::error::Error>> {
    app.transaction(app.account_id())
        .add_action(
            FunctionCall::new("add_message")
                .args(serde_json::json!({ "text": "Hello from a global contract" }))
                .gas(Gas::from_tgas(30)),
        )
        .await?
        .result()?;

    let messages: Vec<serde_json::Value> = app
        .near()
        .view(app.account_id(), "get_messages")
        .args(serde_json::json!({}))
        .await?;
    Ok(messages.len())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let sandbox = Sandbox::builder().fresh().await?;
    let root = sandbox.root_account();

    // Publishing pays for the code's storage, so the publisher needs a balance.
    let publisher = create_account(
        &root,
        account!("publisher.sandbox"),
        NearToken::from_near(50),
    )
    .await?;

    publisher
        .transaction(publisher.account_id())
        .add_action(Action::publish(GUESTBOOK_WASM, PublishMode::Updatable))
        .await?
        .result()?;
    println!("published the guestbook under {}", publisher.account_id());

    let app = create_account(&root, account!("app.sandbox"), NearToken::from_near(10)).await?;
    app.transaction(app.account_id())
        .add_action(Action::deploy_from(publisher.account_id().clone()))
        .await?
        .result()?;
    println!(
        "deployed to {} from {}",
        app.account_id(),
        publisher.account_id()
    );

    let count = try_guestbook(&app).await?;
    println!("{} has {count} message", app.account_id());
    assert_eq!(count, 1);

    let code_hash = CryptoHash::hash(GUESTBOOK_WASM);
    publisher
        .transaction(publisher.account_id())
        .add_action(Action::publish(GUESTBOOK_WASM, PublishMode::Immutable))
        .await?
        .result()?;
    println!("published the guestbook as {code_hash}");

    let app2 = create_account(&root, account!("app2.sandbox"), NearToken::from_near(10)).await?;
    app2.transaction(app2.account_id())
        .add_action(Action::deploy_from(code_hash))
        .await?
        .result()?;
    println!("deployed to {} from {code_hash}", app2.account_id());

    let count = try_guestbook(&app2).await?;
    println!("{} has {count} message", app2.account_id());
    assert_eq!(count, 1);

    println!("done");
    Ok(())
}
