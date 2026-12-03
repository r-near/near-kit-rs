# Typed contracts and tokens

`#[near_kit::contract]` turns a Rust trait that describes a contract's
interface into a client, and near-kit ships two such clients for the
fungible (NEP-141) and non-fungible (NEP-171) token standards. The macro
needs the `contracts` feature; the token clients need only `rpc`, which is
on by default.

## Declaring a contract

```rust
use near_kit::AccountId;
use serde::Deserialize;

#[near_kit::contract]
pub trait Guestbook {
    /// The newest messages. The contract takes `U128`/`U64` numbers, which
    /// are strings in JSON.
    fn get_messages(&self, from_index: Option<&str>, limit: Option<&str>) -> Vec<Message>;

    fn total_messages(&self) -> u32;

    #[call]
    fn add_message(&mut self, text: &str);
}

#[derive(Debug, Deserialize)]
pub struct Message {
    pub premium: bool,
    pub sender: AccountId,
    pub text: String,
}
```

A method that takes `&self` is a view; one that takes `&mut self` and is
marked `#[call]` is a change method. Its parameters are the contract
method's, by name, as in near-sdk: `add_message("hello")` sends
`{"text":"hello"}` (see [Parameters](#parameters)). For `trait Guestbook`
the macro generates:

- a unit struct `Guestbook`, with a `FunctionCall` constructor for each
  `#[call]` method (`Guestbook::add_message(text)`);
- `GuestbookClient<C>`, a client over a backend `C` (`C` defaults to
  `Near`), with one method per trait method, `contract_id()`, and
  `backend()` and `into_parts()` for the backend it was built from;
- `impl Contract for Guestbook`, which is how
  [`Near::contract`](crate::Near::contract) and
  [`SigningNear::contract`](crate::SigningNear::contract) build the client.

## Calling it

```rust,no_run
# use serde::Deserialize;
# #[near_kit::contract]
# pub trait Guestbook {
#     fn get_messages(&self, from_index: Option<&str>, limit: Option<&str>) -> Vec<Message>;
#     fn total_messages(&self) -> u32;
#     #[call]
#     fn add_message(&mut self, text: &str);
# }
# #[derive(Debug, Deserialize)]
# pub struct Message { pub premium: bool, pub sender: near_kit::AccountId, pub text: String }
use near_kit::rpc::Finality;
use near_kit::*;

# async fn example(near: &Near, alice: &SigningNear) -> Result<(), Error> {
let id = account!("guestbook.testnet");

// Read-only: a client over a Near has the views.
let guestbook = near.contract::<Guestbook>(&id);
let total = guestbook.total_messages().await?;
let latest = guestbook
    .get_messages(None, Some("10"))
    .at(Finality::Optimistic)
    .await?;

// Over a SigningNear it has the calls too, sent as alice.
let guestbook = alice.contract::<Guestbook>(&id);
guestbook
    .add_message("hello")
    .gas(Gas::from_tgas(10))
    .deposit(NearToken::from_millinear(10))
    .await?
    .result()?;
# Ok(())
# }
```

Views return a [`View`](crate::View), the same type as
[`Near::view`](crate::Near::view): `.at(..)` picks the block (final by
default), `.with_metadata()` also returns the block height and hash.
Calls return a [`Call`](crate::Call): `.gas(..)` (30 Tgas by default) and
`.deposit(..)` (zero by default), then `.await`. A method can declare its
own defaults instead, so callers don't have to remember them (see
[below](#default-gas-and-deposit)). A call resolves to the
backend's [`Output`](crate::TxSender::Output): for a `SigningNear` at the
default level that is a [`FinalExecutionOutcome`](crate::rpc::FinalExecutionOutcome),
which can hold a failed action, as with any send (see the
[errors chapter](crate::guide::errors)). To decode a call's return value,
use `outcome.json::<T>()`. Whatever the backend, its output converts into a
[`SendTxResponse`](crate::rpc::SendTxResponse), the transaction's hash and
signer, for polling with [`Near::tx_status`](crate::Near::tx_status).

A client over a `Near` has no call methods: calling one is a compile error
saying the backend "cannot send transactions". For another wait level, build
the client from a re-leveled sender:
`alice.wait_until::<Included>().contract::<Guestbook>(&id)`.

### A call's return value

A `#[call]` method has no return type (declaring one is a compile error),
because it resolves to the sender's outcome rather than to the contract's
value. Decode the value from the outcome: `.json::<T>()` for a JSON result,
or [`result()`](crate::rpc::FinalExecutionOutcome::result) for the raw bytes
of a Borsh one. Both are `Err` when the call failed, so they also replace
`.result()?`:

```rust,no_run
use near_kit::json_types::U128;
use near_kit::*;

#[near_kit::contract]
pub trait Vault {
    /// Returns the shares minted, as JSON.
    #[call]
    fn mint(&mut self, amount: U128);

    /// Returns the new total, Borsh-encoded (`#[result_serializer(borsh)]`).
    #[call]
    #[borsh]
    fn compound(&mut self);
}

# async fn example(alice: &SigningNear) -> Result<(), Box<dyn std::error::Error>> {
let vault = alice.contract::<Vault>(account!("vault.testnet"));

let shares: U128 = vault.mint(U128(100)).await?.json()?;

let outcome = vault.compound().await?;
let total: u128 = borsh::from_slice(&outcome.result()?)?;
# let _ = (shares, total);
# Ok(())
# }
```

Only a sender that waits for execution has a value to decode: the default
`Final`, `ExecutedOptimistic` and `Executed` resolve to a
`FinalExecutionOutcome`, while `Submitted`, `Included` and `IncludedFinal`
return before the call runs.

## Default gas and deposit

Most token methods require exactly 1 yoctoNEAR attached, and a call that
fans out to other contracts needs more than 30 Tgas. Setting those at every
call site is easy to get wrong: a forgotten `.deposit(..)` fails on chain,
and a forgotten `.gas(..)` compiles and quietly sends 30 Tgas.
`#[call(gas = .., deposit = ..)]` declares them once, on the method. Take
NEP-245 multi-tokens. This trait covers the standard's core methods, with
its parameter names, so it can be copied as is:

```rust,no_run
use near_kit::json_types::U128;
use near_kit::*;
use serde::Deserialize;

/// NEP-245 requires exactly 1 yoctoNEAR on every transfer.
const ONE_YOCTO: NearToken = NearToken::from_yoctonear(1);
/// Gas for the `*_transfer_call` methods, which call the receiver's
/// `mt_on_transfer` and then resolve.
const TRANSFER_CALL_GAS: Gas = Gas::from_tgas(300);

/// A token as `mt_token` returns it.
#[derive(Debug, Deserialize)]
pub struct Token {
    pub token_id: String,
    pub owner_id: Option<AccountId>,
}

/// An approval: the owner and the approval ID (NEP-245's Approval
/// Management extension). `None` without one.
pub type Approval = Option<(AccountId, u64)>;

#[near_kit::contract]
pub trait MultiToken {
    #[call(deposit = ONE_YOCTO)]
    fn mt_transfer(
        &mut self,
        receiver_id: &AccountId,
        token_id: &str,
        amount: U128,
        approval: Approval,
        memo: Option<&str>,
    );

    #[call(deposit = ONE_YOCTO)]
    fn mt_batch_transfer(
        &mut self,
        receiver_id: &AccountId,
        token_ids: &[&str],
        amounts: &[U128],
        approvals: Option<&[Approval]>,
        memo: Option<&str>,
    );

    /// Resolves to the amounts the receiver used (`Vec<U128>`).
    #[call(gas = TRANSFER_CALL_GAS, deposit = ONE_YOCTO)]
    fn mt_transfer_call(
        &mut self,
        receiver_id: &AccountId,
        token_id: &str,
        amount: U128,
        approval: Approval,
        memo: Option<&str>,
        msg: &str,
    );

    /// Resolves to the amounts the receiver used (`Vec<U128>`).
    #[call(gas = TRANSFER_CALL_GAS, deposit = ONE_YOCTO)]
    fn mt_batch_transfer_call(
        &mut self,
        receiver_id: &AccountId,
        token_ids: &[&str],
        amounts: &[U128],
        approvals: Option<&[Approval]>,
        memo: Option<&str>,
        msg: &str,
    );

    /// `None` for a token that doesn't exist.
    fn mt_token(&self, token_ids: &[&str]) -> Vec<Option<Token>>;

    fn mt_balance_of(&self, account_id: &AccountId, token_id: &str) -> U128;

    fn mt_batch_balance_of(&self, account_id: &AccountId, token_ids: &[&str]) -> Vec<U128>;

    /// `None` for a token that doesn't exist.
    fn mt_supply(&self, token_id: &str) -> Option<U128>;

    fn mt_batch_supply(&self, token_ids: &[&str]) -> Vec<Option<U128>>;
}

# async fn example(alice: &SigningNear) -> Result<(), Error> {
let mt = alice.contract::<MultiToken>(account!("mt.testnet"));
let bob = account!("bob.testnet");
// 30 Tgas and 1 yoctoNEAR, with nothing set here.
mt.mt_transfer(&bob, "nep141:wrap.testnet", U128(10), None, None)
    .await?
    .result()?;
// The call site still overrides either one.
mt.mt_transfer(&bob, "nep141:wrap.testnet", U128(10), None, Some("rent"))
    .gas(Gas::from_tgas(50))
    .await?
    .result()?;
// 300 Tgas and 1 yoctoNEAR; the receiver's answer is in the outcome.
let used: Vec<U128> = mt
    .mt_batch_transfer_call(&bob, &["a", "b"], &[U128(1), U128(2)], None, None, "")
    .await?
    .json()?;
let balances = mt
    .mt_batch_balance_of(alice.account_id(), &["a", "b"])
    .await?;
# let _ = (used, balances);
# Ok(())
# }
```

Either key can be left out, and a plain `#[call]` keeps 30 Tgas and no
deposit. Each value is any Rust expression of the right type (`Gas` for
`gas`, `NearToken` for `deposit`): a `const`, `Gas::from_tgas(300)` or a
function call. Its names resolve where the trait is declared, and it's
evaluated each time a call is built. It can't use the method's parameters:
when gas depends on the arguments, set `.gas(..)` at the call site. Options
on a view, unknown or repeated keys, and a second `#[call]` are compile
errors.

The defaults go into the `FunctionCall` constructor too, so a batched call
carries them, and `.gas(..)`/`.deposit(..)` on the `FunctionCall` override
them there (next section).

## Parameters

A method's parameters are the contract method's parameters, by name, the
way near-sdk's `#[near]` reads them and its `#[ext_contract]` sends them,
so the trait can copy the contract's signature:

```rust
use near_kit::json_types::U128;
use near_kit::{AccountId, NearToken};

#[near_kit::contract]
pub trait TokenLedger {
    // {"account_id":"alice.near","token_id":"nep141:wrap.near"}
    fn mt_balance_of(&self, account_id: &AccountId, token_id: &str) -> U128;

    // {"receiver_id":..,"token_id":..,"amount":"10","approval":null,"memo":null}
    #[call(deposit = NearToken::from_yoctonear(1))]
    fn mt_transfer(
        &mut self,
        receiver_id: AccountId,
        token_id: String,
        amount: U128,
        approval: Option<(AccountId, u64)>,
        memo: Option<String>,
    );

    // {"account_id":"alice.near"}
    fn storage_balance_of(&self, account_id: &AccountId) -> Option<serde_json::Value>;
}
```

In JSON that is an object with a key per parameter, in order, for one
parameter as for several; `None` is `null` (near-sdk reads a missing key
and `null` alike), and `fn f(&self, r#type: u8)` sends the key `type`. A
method without parameters sends `{}`. In Borsh it is each parameter's
encoding in order (the encoding of a struct with those fields), and nothing
without parameters.

near-sdk's `json_types` are in [`near_kit::json_types`](crate::json_types):
`U128`, `U64`, `I128` and `I64` are decimal strings in JSON, `Base64VecU8`
is a base64 string. They are near-sdk's own types, re-exported from
`near-sdk-core`, so `amount: U128` and `-> U128` copy over from the
contract unchanged, and `near_kit::json_types::U128` and
`near_sdk::json_types::U128` are one type. A crate shared by a contract and
its clients can put `U128`, `Vec<U128>` or `Option<U128>` in its structs
(naming it through `near-sdk-core` or `near-kit-primitives`), and both sides
use those values as they are.

When you already have a struct whose fields are the contract's parameters,
mark the parameter `#[args]` to send the struct as the whole argument
object. It must be the method's only parameter:

```rust
use near_kit::AccountId;
use serde::Serialize;

#[derive(Serialize)]
pub struct DerivationArgs {
    pub path: String,
    pub predecessor: Option<AccountId>,
}

#[near_kit::contract]
pub trait Signer {
    // {"path":"m/44","predecessor":null}
    fn derived_public_key(&self, #[args] args: DerivationArgs) -> String;
}
```

Without `#[args]`, that method would send `{"args":{"path":..}}`. In Borsh
a single parameter encodes like the bare value, so `#[args]` changes
nothing there.

### Choosing how a value is serialized

A parameter takes no attributes other than `#[args]`, so `#[serde(..)]` on
a parameter is a compile error. Choose the encoding through the type
instead: a wire type such as `U128` for a parameter, or an `#[args]` struct
whose fields carry the serde attributes. Both send
`{"receiver_id":"bob.testnet","amount":"10"}`:

```rust
use near_kit::AccountId;
use near_kit::json_types::U128;
use serde::Serialize;

/// `u128` as a decimal string, the way `U128` sends it.
mod u128_string {
    pub fn serialize<S: serde::Serializer>(value: &u128, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(value)
    }
}

#[derive(Serialize)]
pub struct TransferArgs {
    pub receiver_id: AccountId,
    #[serde(with = "u128_string")]
    pub amount: u128,
}

#[near_kit::contract]
pub trait Token {
    #[call]
    fn ft_transfer(&mut self, receiver_id: AccountId, amount: U128);

    #[call]
    fn ft_transfer_raw(&mut self, #[args] args: TransferArgs);
}

let typed = Token::ft_transfer("bob.testnet".parse()?, U128(10));
let raw = Token::ft_transfer_raw(TransferArgs { receiver_id: "bob.testnet".parse()?, amount: 10 });
# let typed = near_kit::protocol::FunctionCallAction::try_from(typed)?;
# let raw = near_kit::protocol::FunctionCallAction::try_from(raw)?;
# assert_eq!(typed.args, br#"{"receiver_id":"bob.testnet","amount":"10"}"#);
# assert_eq!(raw.args, typed.args);
# Ok::<(), Box<dyn std::error::Error>>(())
```

With `serde_with`, `#[serde_as(as = "DisplayFromStr")] amount: u128` on the
struct (marked `#[serde_as]`) does the same as the module.

## Batching typed calls

The generated constructors return a
[`FunctionCall`](crate::transaction::FunctionCall) without sending, so a
typed call can share a transaction with other actions:

```rust,no_run
use near_kit::*;

#[near_kit::contract]
pub trait Guestbook {
    #[call(gas = Gas::from_tgas(10))]
    fn add_message(&mut self, text: &str);
}

# async fn example(alice: &SigningNear) -> Result<(), Error> {
alice
    .transaction(account!("guestbook.testnet"))
    // 10 Tgas each, from the declaration.
    .add_action(Guestbook::add_message("one"))
    // `.gas(..)` and `.deposit(..)` on the `FunctionCall` override it.
    .add_action(Guestbook::add_message("two").deposit(NearToken::from_millinear(10)))
    .await?.result()?;
# Ok(())
# }
```

`FunctionCall::from(call)` does the same for a `Call` you already have,
keeping the gas and deposit set on it.

## Rules for the trait

The macro rejects, with a compile error, what it can't generate correctly:

- **Receivers.** Every method takes `&self` (a view) or `&mut self` with
  `#[call]`. `#[call]` on `&self`, or `&mut self` without it, is an error.
- **Parameters.** Each is bound to a plain name (`text: String`, or
  `mut text`) and sent under that name (see [Parameters](#parameters)).
  Borrowed (`&str`) and `impl Trait` types work; generic methods, lifetime
  parameters, `where` clauses, patterns such as `_` or `(a, b)`, a repeated
  name, attributes other than `#[args]` on a parameter (see
  [Choosing how a value is serialized](#choosing-how-a-value-is-serialized)),
  and `#[args]` next to other parameters don't. A type that can't be
  encoded is reported at its parameter.
- **Return types.** A view's return type is what its result decodes into
  (`()` when there is none; an empty result decodes as `null`, so `()` and
  `Option<_>` work), and a type that can't be decoded is reported at the
  return type. A `#[call]` can't declare one, since it resolves to the
  sender's output; decode the outcome with `.json::<T>()` instead (see
  [A call's return value](#a-calls-return-value)).
- **Not supported:** `async fn`, default method bodies, generic or
  `unsafe` traits, supertraits, and items other than methods.
- **Reserved names.** `client`, `contract_id`, `backend`, `into_parts`
  and `clone` collide with the generated items and are rejected; rename
  the method.
- **Method attributes.** Only doc comments, `#[cfg]`, `#[cfg_attr]`,
  `#[call]`, `#[json]` and `#[borsh]`; near-sdk's `#[payable]`,
  `#[private]`, `#[init]`, `#[serializer]`, `#[result_serializer]` and
  `#[handle_result]` are errors that say what to write instead.

Two attributes carry through:

- **Raw identifiers** name the method without `r#`: `fn r#type(&self)`
  calls the contract method `type`.
- **`#[cfg]` and `#[cfg_attr]`** on a method apply to everything generated
  for it, the client method and the constructor. Doc comments are copied
  onto both.

```rust
#[near_kit::contract]
pub trait Registry {
    /// Calls the contract method `type`.
    fn r#type(&self) -> String;

    /// Only generated for native builds.
    #[cfg(not(target_arch = "wasm32"))]
    #[call]
    fn reindex(&mut self);
}
```

### Borsh

Arguments and results are JSON by default. `#[near_kit::contract(borsh)]`
makes Borsh the default for the whole trait, and `#[borsh]` or `#[json]`
on a method overrides it for that method:

```rust
use borsh::{BorshDeserialize, BorshSerialize};

#[near_kit::contract(borsh)]
pub trait Counter {
    fn get(&self) -> u64;

    // The Borsh encoding of `value`, as near-sdk's
    // `fn set(&mut self, #[serializer(borsh)] value: u64)` reads it.
    #[call]
    fn set(&mut self, value: u64);

    #[call]
    fn set_range(&mut self, #[args] args: Range);

    #[json]
    fn metadata(&self) -> serde_json::Value;
}

#[derive(BorshSerialize)]
pub struct Range {
    pub start: u64,
    pub end: u64,
}
```

## Clients over other backends

The client is generic over its backend: views need
[`Viewer`](crate::Viewer) + `Clone`, calls [`TxSender`](crate::TxSender) +
`Clone`. Build one over any backend with
[`Contract::client`](crate::Contract::client), as `near.contract` does:

```rust
# #[near_kit::contract]
# pub trait Guestbook { fn total_messages(&self) -> u32; }
use near_kit::{Contract, Near, account};

let guestbook = Guestbook::client(Near::testnet().build(), account!("guestbook.testnet"));
assert_eq!(guestbook.contract_id(), "guestbook.testnet");
```

`backend()` borrows the backend back and `into_parts()` returns it with the
contract account, so a helper can take just the client:

```rust,no_run
# #[near_kit::contract]
# pub trait Guestbook {
#     fn total_messages(&self) -> u32;
#     #[call]
#     fn add_message(&mut self, text: &str);
# }
use near_kit::*;

async fn sign_guestbook(guestbook: &GuestbookClient<SigningNear>) -> Result<(), Error> {
    let alice = guestbook.backend();
    let text = format!("hello from {}", alice.account_id());
    guestbook.add_message(&text).await?.result()?;
    Ok(())
}
```

A backend that isn't `Clone` works through `&T` or `Arc<T>`. The
[testing chapter](crate::guide::testing) runs generated clients over mock
backends, and the [platforms chapter](crate::guide::platforms) uses the
macro inside a smart contract through near-kit-primitives.

## Fungible tokens

[`FungibleToken`](crate::standards::FungibleToken) is a marker like the
ones the macro generates. `near.contract::<FungibleToken>(id)` gives a
read-only [`FungibleTokenClient`](crate::standards::FungibleTokenClient),
and `alice.contract::<FungibleToken>(id)` one that also transfers.

Amounts are `u128` in the token's smallest unit, as the contract stores
them. [`metadata`](crate::standards::FungibleTokenClient::metadata) has the
`decimals` to scale by. Each view reads the contract when awaited; nothing
is cached, so keep the metadata if you need it again.

```rust,no_run
use near_kit::standards::FungibleToken;
use near_kit::*;

# async fn example(alice: &SigningNear) -> Result<(), Error> {
let usdc = alice.contract::<FungibleToken>(account!("usdc.testnet"));

let meta = usdc.metadata().await?;
let raw = usdc.balance_of(alice.account_id()).await?;
let scale = 10u128.pow(meta.decimals.into());
println!("{}.{:0width$} {}", raw / scale, raw % scale, meta.symbol, width = meta.decimals as usize);

// A receiver must be registered (NEP-145 storage) before it can hold tokens.
let bob = account!("bob.testnet");
if !usdc.is_registered(&bob).await? {
    let bounds = usdc.storage_balance_bounds().await?;
    usdc.storage_deposit(&bob, bounds.min, true).await?.result()?;
}

// 2.5 tokens, with a memo.
usdc.transfer(&bob, 25 * scale / 10, Some("invoice 42".into())).await?.result()?;
# Ok(())
# }
```

| Method | Sends | Gas, deposit |
|---|---|---|
| [`transfer(to, amount, memo)`](crate::standards::FungibleTokenClient::transfer) | `ft_transfer` | 30 Tgas, 1 yoctoNEAR |
| [`transfer_call(to, amount, memo, msg)`](crate::standards::FungibleTokenClient::transfer_call) | `ft_transfer_call`, which calls `ft_on_transfer` on the receiver | 100 Tgas, 1 yoctoNEAR |
| [`storage_deposit(account, deposit, registration_only)`](crate::standards::FungibleTokenClient::storage_deposit) | `storage_deposit` (NEP-145): `true` registers and refunds the rest, `false` keeps the deposit (up to the bounds' `max`), to top up | 30 Tgas, `deposit` |

The 1 yoctoNEAR deposit is what NEP-141 requires, so that a function-call
access key can't move tokens. Each method returns a `Call`, so `.gas(..)`
overrides the default, and `FunctionCall::from(call)` batches it.

`.result()?` (or `.checked()?`) on a `transfer_call` doesn't tell you the
receiver took the tokens. If `ft_on_transfer` fails, the token's `ft_resolve_transfer`
callback handles the failure and tries to refund the sender, so the
transaction still succeeds. The refund is capped at what the receiver still
holds, so check the amount the call returns (what the receiver kept, as a
JSON string);
[`receipt_failures`](crate::rpc::FinalExecutionOutcome::receipt_failures)
shows why `ft_on_transfer` failed:

```rust,no_run
use near_kit::standards::FungibleToken;
use near_kit::*;

# async fn example(alice: &SigningNear) -> Result<(), Box<dyn std::error::Error>> {
let usdc = alice.contract::<FungibleToken>(account!("usdc.testnet"));
let outcome = usdc
    .transfer_call(account!("dex.testnet"), 1_000_000, None, r#"{"action":"deposit"}"#)
    .await?;
let used: u128 = outcome.json::<String>()?.parse()?;
if used < 1_000_000 {
    let reason = outcome.receipt_failures().next().map(|e| e.to_string());
    return Err(format!("the receiver kept only {used} ({reason:?})").into());
}
# Ok(())
# }
```

Token views return a [`View`](crate::View), like `near.view(..)` and the
views of a generated client: they read the final block, and `.at(..)` reads
another, such as `usdc.balance_of(&bob).at(Finality::Optimistic)` right
after an `ExecutedOptimistic` send (see the
[finality chapter](crate::guide::finality#reading-at-a-block)). A
contract that returns a non-numeric string for a `U128` field gives
`ContractError::Codec`.

## Non-fungible tokens

[`NonFungibleToken`](crate::standards::NonFungibleToken) works the same
way:

```rust,no_run
use near_kit::standards::NonFungibleToken;
use near_kit::*;

# async fn example(alice: &SigningNear) -> Result<(), Error> {
let nft = alice.contract::<NonFungibleToken>(account!("nft.testnet"));

let owned = nft.tokens_for_owner(alice.account_id(), None, Some(50)).await?;
for token in &owned {
    let title = token.metadata.as_ref().and_then(|m| m.title.as_deref());
    println!("{} {}", token.token_id, title.unwrap_or("(untitled)"));
}

if let Some(token) = nft.token("token-1").await? {
    nft.transfer(account!("bob.testnet"), &token.token_id, None).await?.result()?;
}
# Ok(())
# }
```

Views: `metadata`, `token`, `tokens_for_owner(owner, from_index,
limit)`, and NEP-181's `total_supply` and `supply_for_owner`, which return a
`u128` (the standard's `U128` string). `owner_id` on a token is an
`AccountId`. Calls: `transfer`, `transfer_with_approval(to, token_id,
approval_id, memo)` (for an approved account sending someone else's
token), and `transfer_call(to, token_id, memo, msg)`, with the same gas
and 1 yoctoNEAR deposit as the FT equivalents. The same caveat applies to `transfer_call`: after a
failed `nft_on_transfer` the contract tries to return the token and the
transaction succeeds. It can't return a token the receiver already moved,
so check the `bool` the call returns: `false` means the token went back to
the sender.
