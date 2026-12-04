use std::collections::HashSet;

use near_kit::protocol::{Action, SignedTransaction, Transaction};
use near_kit::signer::{InMemorySigner, SecretKey, Signer};
use near_kit::standards::nep413;
use near_kit::transaction::FunctionCall;
use near_kit::{CryptoHash, Gas, NearToken, account};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let secret_key = SecretKey::generate_ed25519();
    let public_key = secret_key.public_key();

    // The two values that need the chain, fetched by whoever is online: the
    // access key's current nonce (`near.rpc().view_access_key(..)`) and a
    // recent block hash (`near.rpc().block(..)`); a transaction expires a
    // fixed number of blocks after its block hash. The transaction's nonce is
    // the key's nonce + 1.
    let access_key_nonce: u64 = 41;
    let block_hash = CryptoHash::ZERO;

    let tx = Transaction::new(
        account!("alice.testnet"),
        public_key.clone(),
        access_key_nonce + 1,
        account!("guestbook.testnet"),
        block_hash,
        vec![
            FunctionCall::new("add_message")
                .args(serde_json::json!({ "text": "signed offline" }))
                .gas(Gas::from_tgas(30))
                .try_into()?,
            Action::transfer(NearToken::from_millinear(10)),
        ],
    );
    let signed = tx.sign(&secret_key);
    println!("transaction hash: {}", signed.get_hash());

    let encoded = signed.to_base64();
    println!("base64: {} chars", encoded.len());

    let decoded = SignedTransaction::from_base64(&encoded)?;
    assert_eq!(decoded, signed);

    let hash = decoded.transaction.get_hash();
    assert!(
        decoded
            .signature
            .verify(hash.as_bytes(), &decoded.transaction.public_key)
    );
    println!(
        "decoded: {} -> {}, {} actions, signature ok",
        decoded.transaction.signer_id,
        decoded.transaction.receiver_id,
        decoded.transaction.actions.len()
    );

    let mut edited = decoded.clone();
    edited.transaction.receiver_id = account!("mallory.testnet");
    let edited_hash = edited.transaction.get_hash();
    assert!(
        !edited
            .signature
            .verify(edited_hash.as_bytes(), &edited.transaction.public_key)
    );
    println!("edited copy: signature rejected");

    // The server issues a nonce: a millisecond timestamp, then random bytes,
    // so verification can reject old signatures. The message and recipient
    // are the server's own; it never takes them from the request. A NEP-413
    // signature can't be replayed as a transaction.
    let challenge = |nonce| nep413::SignMessageParams {
        message: "Sign in to example.com".into(),
        recipient: "example.com".into(),
        nonce,
        callback_url: None,
        state: None,
    };
    let nonce = nep413::generate_nonce();

    let alice = InMemorySigner::new(account!("alice.testnet"), secret_key);
    let signed_message = alice
        .key()
        .sign_nep413(alice.account_id(), &challenge(nonce))
        .await?;

    let body = serde_json::to_string(&signed_message)?;
    println!("signed message: {body}");

    // The server checks the signature over its own challenge and that the
    // nonce is under 5 minutes old. Within that time the same signature
    // verifies again, so it also remembers the nonces it has accepted.
    let mut accepted = HashSet::new();
    let signed_message: nep413::SignedMessage = serde_json::from_str(&body)?;
    let valid =
        nep413::verify_signature(&signed_message, &challenge(nonce), nep413::DEFAULT_MAX_AGE);
    println!("NEP-413 signature valid: {valid}");
    assert!(valid && accepted.insert(nonce));
    assert!(!accepted.insert(nonce));
    println!("same signature again: rejected (nonce already used)");

    let other_site = nep413::SignMessageParams {
        recipient: "other.example".into(),
        ..challenge(nonce)
    };
    assert!(!nep413::verify_signature(
        &signed_message,
        &other_site,
        nep413::DEFAULT_MAX_AGE
    ));
    println!("same signature, other recipient: rejected");

    // `verify_signature` doesn't check that the key belongs to the account.
    // With the `rpc` feature, `nep413::verify(.., &near, ..)` does both in
    // one call: it also requires a full-access key of the account.

    println!("done");
    Ok(())
}
