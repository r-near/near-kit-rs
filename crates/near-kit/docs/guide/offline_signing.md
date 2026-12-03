# Offline signing

A NEAR transaction needs two values from the chain before it can be
signed: a nonce for the access key, and the hash of a recent block. Every
path in this chapter is about where those two values come from.

## Sign now, send later

[`SigningNear::sign`](crate::SigningNear::sign) fetches the nonce and block
hash, signs, and returns a [`SignedTransaction`](crate::protocol::SignedTransaction)
without sending it. Submit it with
[`Near::send_signed`](crate::Near::send_signed), from this process or any
other:

```rust,no_run
use near_kit::protocol::{Action, SignedTransaction};
use near_kit::transaction::Final;
use near_kit::*;

# async fn example(alice: &SigningNear, near: &Near) -> Result<(), Error> {
let signed = alice
    .sign(account!("bob.testnet"), vec![Action::transfer(NearToken::from_near(1))])
    .await?;
println!("will have hash {}", signed.get_hash());

// Base64 of the Borsh bytes: the form `send_tx` takes and wallets exchange.
let wire = signed.to_base64();

// ...elsewhere...
let signed = SignedTransaction::from_base64(&wire)?;
near.send_signed::<Final>(&signed).await?.result()?;
# Ok(())
# }
```

`send_signed::<W>` names the wait level, as `wait_until::<W>()` does on a
client: `Final` here, or `Included` to return once the transaction is in a
block. It copies the transaction, so the future it returns can be spawned.

Three things differ from sending a [`Tx`](crate::Tx):

- **No nonce retry.** The signature fixes the nonce. If another transaction
  from the same key lands first with a higher nonce, this one fails with
  `Error::InvalidTx(InvalidNonce)`, and you sign again.
- **Order matters.** `sign` takes the next nonce from the process-wide
  cache, so transactions signed one after another get increasing nonces.
  Send them in the order you signed them; sending a later one first makes
  the earlier ones invalid.
- **Expiry.** The block hash must be recent when the transaction reaches
  the chain. Once its block is older than the chain's transaction validity
  period (86,400 blocks on mainnet), the node rejects it with `Expired`.

## Fully offline

To sign on a machine with no network access, fetch the nonce and block
hash on a connected machine, carry them over, and build the
[`Transaction`](crate::protocol::Transaction) yourself.
[`view_access_key`](crate::rpc::RpcClient::view_access_key) returns both:
the key's current nonce, and the hash of the block it was read at.

```rust,no_run
use near_kit::rpc::Finality;
use near_kit::signer::PublicKey;
use near_kit::*;

// On the connected machine.
# async fn fetch(near: &Near, public_key: PublicKey) -> Result<(), Error> {
let key = near
    .rpc()
    .view_access_key(&account!("alice.testnet"), &public_key, Finality::Final)
    .await?;
let (nonce, block_hash) = (key.nonce + 1, key.block_hash);
# Ok(())
# }
```

```rust
use near_kit::protocol::{Action, SignedTransaction, Transaction};
use near_kit::signer::SecretKey;
use near_kit::*;

# fn main() -> Result<(), Box<dyn std::error::Error>> {
# let secret_key = SecretKey::generate_ed25519();
# let (nonce, block_hash) = (42, CryptoHash::ZERO);
// On the offline machine: no client, no network.
let tx = Transaction::new(
    account!("alice.testnet"),
    secret_key.public_key(),
    nonce,
    account!("bob.testnet"),
    block_hash,
    vec![Action::transfer(NearToken::from_near(1))],
);
let wire = tx.sign(&secret_key).to_base64();

// Back on the connected machine, `SignedTransaction::from_base64(&wire)?`
// and `near.send_signed::<Final>(&signed)`. Decoding checks nothing but the encoding:
let signed = SignedTransaction::from_base64(&wire)?;
assert_eq!(signed.transaction.receiver_id, "bob.testnet");
# Ok(())
# }
```

The same code runs without near-kit's RPC layer at all, with
`default-features = false` or with near-kit-primitives on its own; see the
[platforms chapter](crate::guide::platforms#offline-builds).

Any [`FunctionCall`](crate::transaction::FunctionCall) becomes an action
with [`into_action`](crate::transaction::FunctionCall::into_action), which
fails only if its arguments failed to encode:

```rust
use near_kit::transaction::FunctionCall;
use near_kit::*;

let call = FunctionCall::new("add_message")
    .args(serde_json::json!({ "text": "signed offline" }))
    .gas(Gas::from_tgas(30))
    .into_action()?;
# Ok::<(), near_kit::transaction::CodecError>(())
```

To hand the unsigned transaction to another program or machine for
signing, build it with the nonce (`nonce + 1` from
[`view_access_key`](crate::rpc::RpcClient::view_access_key)) and block
hash, as above, and send its borsh bytes, base64-encoded for text. It
decodes with `borsh::from_slice` on the other side:

```rust
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use near_kit::protocol::{Action, Transaction};
use near_kit::signer::SecretKey;
use near_kit::*;

# fn main() -> Result<(), Box<dyn std::error::Error>> {
# let public_key = SecretKey::generate_ed25519().public_key();
# let (nonce, block_hash) = (42, CryptoHash::ZERO);
let tx = Transaction::new(
    account!("alice.testnet"),
    public_key,
    nonce,
    account!("bob.testnet"),
    block_hash,
    vec![Action::transfer(NearToken::from_near(1))],
);
let exported = STANDARD.encode(borsh::to_vec(&tx)?);

// Where it gets signed:
let tx: Transaction = borsh::from_slice(&STANDARD.decode(&exported)?)?;
assert_eq!(tx.nonce, 42);
# Ok(())
# }
```

## Keys you can't export

`Transaction::sign` needs a [`SecretKey`](crate::signer::SecretKey). For a
hardware wallet, an HSM or a remote signing service, sign the transaction
through the key's [`sign_request`](crate::signer::SigningKey::sign_request)
and attach the signature with
[`into_signed`](crate::protocol::Transaction::into_signed). Through a
[`Signer`](crate::signer::Signer), claim the key once, since a rotating
signer hands out a different key on each call:

```rust,no_run
use near_kit::protocol::{Action, SignedTransaction, Transaction};
use near_kit::signer::{SignRequest, Signer};
use near_kit::*;

async fn sign_with(
    signer: &dyn Signer,
    nonce: u64,
    block_hash: CryptoHash,
) -> Result<SignedTransaction, Error> {
    let key = signer.key();
    let tx = Transaction::new(
        signer.account_id().clone(),
        key.public_key().clone(),
        nonce,
        account!("bob.testnet"),
        block_hash,
        vec![Action::transfer(NearToken::from_near(1))],
    );
    // Signs `tx.get_hash()`; a backend that overrides `sign_request` also sees the transaction.
    let signature = key.sign_request(SignRequest::Transaction(&tx)).await?;
    Ok(tx.into_signed(signature))
}
```

The [keys chapter](crate::guide::keys) shows how to wrap a remote signer as
a `Signer` with [`SigningKey::from_backend`](crate::signer::SigningKey::from_backend),
so that `SigningNear` uses it for ordinary sends too.

Delegate actions work the same way: build a
[`DelegateAction`](crate::protocol::DelegateAction), sign it with
`SignRequest::DelegateAction` (its
[`get_hash`](crate::protocol::DelegateAction::get_hash)), and call
[`into_signed`](crate::protocol::DelegateAction::into_signed).
[`SigningNear::sign_delegate`](crate::SigningNear::sign_delegate) also
makes no RPC calls when its `DelegateOptions` set both `nonce` and
`max_block_height`.

## Signing messages (NEP-413)

NEP-413 signs a message instead of a transaction, for logging in or proving
that an account holds a key. Nothing goes on chain and no gas is spent. The
signer signs [`SignMessageParams`](crate::standards::nep413::SignMessageParams)
(the message, the recipient app, a 32-byte nonce) with
[`SigningKey::sign_nep413`](crate::signer::SigningKey::sign_nep413):

```rust
use near_kit::signer::{InMemorySigner, SecretKey, Signer};
use near_kit::standards::nep413;

# #[tokio::main(flavor = "current_thread")]
# async fn main() -> Result<(), Box<dyn std::error::Error>> {
let alice = InMemorySigner::implicit(SecretKey::generate_ed25519())?;

let params = nep413::SignMessageParams {
    message: "Log in to example.app".to_string(),
    recipient: "example.app".to_string(),
    nonce: nep413::generate_nonce(),
    callback_url: None,
    state: None,
};
let signed = alice.key().sign_nep413(alice.account_id(), &params).await?;

// Offline: the signature, and that the nonce is under 5 minutes old.
assert!(nep413::verify_signature(&signed, &params, nep413::DEFAULT_MAX_AGE));
# Ok(())
# }
```

From a `SigningNear`, sign with `alice.signer().key()` and
`alice.account_id()`; there is no separate method.

### Logging in on a backend

The backend issues a nonce with
[`generate_nonce`](crate::standards::nep413::generate_nonce) and hands it to
the frontend. The frontend has the user's wallet sign the backend's message
and recipient with that nonce, and posts back what the wallet returns, a
[`SignedMessage`](crate::standards::nep413::SignedMessage), with the nonce,
for example
`{"signedMessage": {"accountId": "alice.near", "publicKey": "ed25519:…", "signature": "…"}, "nonce": "…"}`.
`SignedMessage` deserializes the wallet's part; how the nonce travels is up
to the app.

The backend builds `SignMessageParams` from its own message and recipient,
never from the request, so a signature the user made for another app fails,
and makes one call:

```rust,no_run
use near_kit::standards::nep413::{self, SignMessageParams, SignedMessage};
use near_kit::*;

# async fn example(signed: SignedMessage, nonce: [u8; 32]) -> Result<(), Error> {
let near = Near::mainnet().build();

let params = SignMessageParams {
    message: "Log in to example.app".to_string(),
    recipient: "example.app".to_string(),
    nonce,
    callback_url: None,
    state: None,
};
if nep413::verify(&signed, &params, &near, nep413::DEFAULT_MAX_AGE).await? {
    // Logged in as `signed.account_id`.
}
# Ok(())
# }
```

[`verify`](crate::standards::nep413::verify) checks the signature, that
the nonce's timestamp is under five minutes old (and at most 30 seconds
ahead, for a client clock running fast), and that the key is a full-access
key of `signed.account_id`: without that lookup, anyone could sign as
`alice.near` with a key of their own. A missing account or key, or a
function-call key, gives `Ok(false)`. Any other RPC failure is an `Err`, so
an unreachable node doesn't read as a failed login.

Within five minutes the same signature verifies again. To make a login
one-time, remember the nonces you have accepted until they are older than
`max_age` (after that `verify` rejects them anyway) and turn away a repeat.

The timestamp in the nonce is an ecosystem convention; NEP-413 itself
treats the nonce as opaque. An app that issues opaque nonces of its own
passes `Duration::MAX` as `max_age`, which skips the nonce check, and tracks them itself.
[`verify_signature`](crate::standards::nep413::verify_signature) is the
offline check, without the key lookup, for builds without `rpc`.
