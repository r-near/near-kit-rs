mod common;

use common::create_account;
use near_kit::protocol::Action;
use near_kit::standards::{FungibleToken, NonFungibleToken};
use near_kit::transaction::FunctionCall;
use near_kit::{Gas, NearToken, SigningNear, account};
use near_kit_sandbox::Sandbox;

async fn deploy(
    contract: &SigningNear,
    wasm: &[u8],
    init_args: serde_json::Value,
) -> Result<(), Box<dyn std::error::Error>> {
    contract
        .transaction(contract.account_id())
        .add_action(Action::deploy_contract(wasm.to_vec()))
        .add_action(
            FunctionCall::new("new")
                .args(init_args)
                .gas(Gas::from_tgas(50)),
        )
        .await?
        .result()?;
    Ok(())
}

fn display_amount(amount: u128, decimals: u8) -> String {
    let scale = 10u128.pow(decimals.into());
    let fraction = format!("{:0width$}", amount % scale, width = decimals.into());
    let fraction = fraction.trim_end_matches('0');
    if fraction.is_empty() {
        format!("{}", amount / scale)
    } else {
        format!("{}.{fraction}", amount / scale)
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let sandbox = Sandbox::builder().fresh().await?;
    let root = sandbox.root_account();
    let near = root.near();

    let alice = create_account(&root, account!("alice.sandbox"), NearToken::from_near(10)).await?;
    let bob = create_account(&root, account!("bob.sandbox"), NearToken::from_near(10)).await?;

    let ft_contract =
        create_account(&root, account!("ft.sandbox"), NearToken::from_near(10)).await?;
    deploy(
        &ft_contract,
        include_bytes!("../tests/contracts/fungible_token.wasm"),
        serde_json::json!({
            "owner_id": alice.account_id(),
            "total_supply": "1000000000",
            "metadata": { "spec": "ft-1.0.0", "name": "Example Token", "symbol": "EXT", "decimals": 6 },
        }),
    )
    .await?;

    let token = alice.contract::<FungibleToken>(account!("ft.sandbox"));
    let metadata = token.metadata().await?;
    let decimals = metadata.decimals;
    println!(
        "{} ({}), {decimals} decimals",
        metadata.name, metadata.symbol
    );

    // A receiver must be registered (pay for its storage) before it can hold
    // the token. Anyone can register anyone; here alice pays for bob.
    if !token.is_registered(account!("bob.sandbox")).await? {
        let bounds = token.storage_balance_bounds().await?;
        token
            .storage_deposit(account!("bob.sandbox"), bounds.min, true)
            .await?
            .result()?;
        println!("registered bob for {}", bounds.min);
    }

    token
        .transfer(
            account!("bob.sandbox"),
            12_500_000_u128,
            Some("lunch".into()),
        )
        .await?
        .result()?;

    let token_view = near.contract::<FungibleToken>(account!("ft.sandbox"));
    let alice_balance = token_view.balance_of(alice.account_id()).await?;
    let bob_balance = token_view.balance_of(bob.account_id()).await?;
    println!(
        "alice: {} EXT, bob: {} EXT",
        display_amount(alice_balance, decimals),
        display_amount(bob_balance, decimals)
    );
    assert_eq!(bob_balance, 12_500_000);
    assert_eq!(
        alice_balance + bob_balance,
        token_view.total_supply().await?
    );

    let nft_contract =
        create_account(&root, account!("nft.sandbox"), NearToken::from_near(10)).await?;
    deploy(
        &nft_contract,
        include_bytes!("../tests/contracts/nft.wasm"),
        serde_json::json!({
            "owner_id": nft_contract.account_id(),
            "metadata": { "spec": "nft-1.0.0", "name": "Example Collection", "symbol": "EXC" },
        }),
    )
    .await?;

    // Minting is contract-specific, so it's a plain function call. This
    // contract lets its owner mint, with a deposit to cover storage.
    nft_contract
        .transaction(nft_contract.account_id())
        .add_action(
            FunctionCall::new("nft_mint")
                .args(serde_json::json!({
                    "token_id": "ticket-1",
                    "receiver_id": alice.account_id(),
                    "token_metadata": { "title": "Ticket #1" },
                }))
                .deposit(NearToken::from_millinear(10))
                .gas(Gas::from_tgas(50)),
        )
        .await?
        .result()?;

    let nft = alice.contract::<NonFungibleToken>(account!("nft.sandbox"));
    let ticket = nft
        .token("ticket-1")
        .await?
        .ok_or("ticket-1 was not minted")?;
    println!("ticket-1 belongs to {}", ticket.owner_id);

    // NEP-171 transfers attach 1 yoctoNEAR, which the client adds for you.
    nft.transfer(account!("bob.sandbox"), "ticket-1", None)
        .await?
        .result()?;

    let bobs = near
        .contract::<NonFungibleToken>(account!("nft.sandbox"))
        .tokens_for_owner(account!("bob.sandbox"), None, Some(10))
        .await?;
    let ids: Vec<&str> = bobs.iter().map(|token| token.token_id.as_str()).collect();
    println!("bob owns {ids:?}");
    assert_eq!(ids, ["ticket-1"]);

    println!("done");
    Ok(())
}
