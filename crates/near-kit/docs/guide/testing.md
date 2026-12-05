# Testing

There are three ways to test code that uses near-kit, from fastest to
most faithful:

- **Mock backends.** Typed contract clients, `View`, `Call` and the token
  clients run on any [`Viewer`](crate::Viewer) or
  [`TxSender`](crate::TxSender). A test backend that answers views from a
  table and records sends needs no network and no async runtime beyond the
  one the test already has.
- **Canned RPC responses.** A [`RpcTransport`](crate::rpc::RpcTransport)
  that answers JSON-RPC requests from the test exercises a real `Near`,
  including its response parsing and error mapping.
- **The sandbox.** The `near-kit-sandbox` crate starts a local NEAR node in
  Docker, so transactions really execute, contracts really run, and nonces,
  gas and receipts behave as they do on a network.

The first two run anywhere `cargo test` runs. The sandbox needs Docker and
takes seconds to start, so most projects keep it for a smaller set of
integration tests.

## Write code against the traits

Code is easy to mock when it takes a contract client or a sender as a
parameter, generic over its backend, instead of building a `Near` itself.
Production passes a client over `Near` or `SigningNear`; tests pass the same
client over a mock:

```rust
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
use near_kit::*;

/// How many of the latest 100 messages are premium.
async fn premium_count<C>(guestbook: &GuestbookClient<C>) -> Result<usize, ContractError<C::ViewError>>
where
    C: Viewer + Clone,
{
    let messages = guestbook
        .get_messages(Some("0"), Some("100"))
        .await?;
    Ok(messages.iter().filter(|m| m.premium).count())
}

// In production:
# async fn example(near: &Near) -> Result<(), ContractError<near_kit::rpc::RpcError>> {
let guestbook = near.contract::<Guestbook>(account!("guestbook.testnet"));
let count = premium_count(&guestbook).await?;
# Ok(())
# }
```

The bounds come from the generated client: view methods need
`C: Viewer + Clone` and `#[call]` methods need `C: TxSender + Clone`. The
returned [`View`](crate::View) and [`Call`](crate::Call) `.await` through a
borrowed backend too, so a helper like this one needs no `'static` bounds;
add them only to spawn the future.

Code that sends transactions without a contract client can still be
generic: [`TxSender::send`](crate::TxSender::send) takes a receiver and a
list of actions, and on a `SigningNear` it is the same as
`alice.transaction(receiver)` with those actions, including nonce retries:

```rust
use near_kit::protocol::Action;
use near_kit::*;

/// Pays a fixed fee to the treasury.
async fn pay_fee<S: TxSender>(sender: &S) -> Result<S::Output, S::SendError> {
    sender
        .send(account!("treasury.testnet"), vec![Action::transfer(NearToken::from_millinear(100))])
        .await
}
```

Code that calls `alice.transaction(..)` or `alice.sign(..)` directly takes a
`SigningNear` and is tested with canned RPC responses or the sandbox.

## Mock views

A [`Viewer`](crate::Viewer) gets the contract, the method name, the encoded
arguments and the block, and returns the bytes the contract would have
returned, with the block they were read at. This one answers from a table of
JSON values and records each call. It is `Clone`, so it can back a
generated client, and the clones share the record:

```rust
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
# async fn premium_count<C>(guestbook: &GuestbookClient<C>) -> Result<usize, ContractError<C::ViewError>>
# where C: Viewer + Clone {
#     let messages = guestbook.get_messages(Some("0"), Some("100")).await?;
#     Ok(messages.iter().filter(|m| m.premium).count())
# }
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use near_kit::rpc::{BlockReference, ViewFunctionResult, ViewStateInit};
use near_kit::*;
use serde_json::{Value, json};

#[derive(Clone, Default)]
struct MockViewer {
    replies: Arc<HashMap<&'static str, Value>>,
    calls: Arc<Mutex<Vec<(String, Value)>>>,
}

impl MockViewer {
    fn new(replies: impl IntoIterator<Item = (&'static str, Value)>) -> Self {
        Self { replies: Arc::new(replies.into_iter().collect()), ..Default::default() }
    }

    fn calls(&self) -> Vec<(String, Value)> {
        self.calls.lock().unwrap().clone()
    }
}

impl Viewer for MockViewer {
    type ViewError = String;

    async fn view_function(
        &self,
        _contract_id: &AccountIdRef,
        method: &str,
        args: &[u8],
        _state_init: Option<&ViewStateInit>,
        _block: BlockReference,
    ) -> Result<ViewFunctionResult, String> {
        let args = serde_json::from_slice(args).unwrap_or(Value::Null);
        self.calls.lock().unwrap().push((method.to_string(), args));
        let reply = self.replies.get(method).ok_or(format!("no reply for {method}"))?;
        Ok(ViewFunctionResult::new(reply.to_string().into_bytes(), 1, CryptoHash::ZERO))
    }
}

# #[tokio::main(flavor = "current_thread")]
# async fn main() -> Result<(), Box<dyn std::error::Error>> {
// In a #[tokio::test]:
let mock = MockViewer::new([(
    "get_messages",
    json!([
        { "premium": true, "sender": "alice.testnet", "text": "hi" },
        { "premium": false, "sender": "bob.testnet", "text": "hello" },
    ]),
)]);
let guestbook = Guestbook::client(mock.clone(), account!("guestbook.testnet"));

assert_eq!(premium_count(&guestbook).await?, 1);
assert_eq!(
    mock.calls(),
    [("get_messages".to_string(), json!({ "from_index": "0", "limit": "100" }))],
);

// A method without a reply fails as the backend's error.
let error = guestbook.total_messages().await.unwrap_err();
assert!(matches!(error, ContractError::Backend(message) if message.contains("total_messages")));
# Ok(())
# }
```

A JSON method without arguments sends `{}`, and a view whose reply
doesn't decode fails with `ContractError::Codec`, so tests can cover both.

[`View::json`](crate::View::json) works on the same mock for code that
calls views by name rather than through a typed client:

```rust
# use std::sync::Arc;
# use near_kit::rpc::{BlockReference, ViewFunctionResult, ViewStateInit};
# use near_kit::*;
# #[derive(Clone)]
# struct MockViewer;
# impl Viewer for MockViewer {
#     type ViewError = String;
#     async fn view_function(&self, _: &AccountIdRef, _: &str, _: &[u8], _: Option<&ViewStateInit>, _: BlockReference) -> Result<ViewFunctionResult, String> {
#         Ok(ViewFunctionResult::new(b"3".to_vec(), 1, CryptoHash::ZERO))
#     }
# }
# #[tokio::main(flavor = "current_thread")]
# async fn main() -> Result<(), Box<dyn std::error::Error>> {
let total: u32 = View::json(MockViewer, account!("guestbook.testnet"), "total_messages").await?;
assert_eq!(total, 3);
# Ok(())
# }
```

## Record sends

A [`TxSender`](crate::TxSender) picks its own
[`Output`](crate::TxSender::Output), as long as it converts into a
[`SendTxResponse`](crate::rpc::SendTxResponse): the hash and signer of the
transaction it sent. A recorder sends nothing, so it returns a placeholder
hash and keeps the receiver and actions of each transaction for the test to
inspect:

```rust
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
use std::sync::{Arc, Mutex};

use near_kit::protocol::Action;
use near_kit::rpc::SendTxResponse;
use near_kit::standards::FungibleToken;
use near_kit::*;
use serde_json::json;

#[derive(Clone)]
struct Recorder {
    account_id: AccountId,
    sent: Arc<Mutex<Vec<(AccountId, Vec<Action>)>>>,
}

impl Recorder {
    fn new(account_id: AccountId) -> Self {
        Self { account_id, sent: Default::default() }
    }

    fn sent(&self) -> Vec<(AccountId, Vec<Action>)> {
        self.sent.lock().unwrap().clone()
    }
}

impl TxSender for Recorder {
    type Output = SendTxResponse;
    type SendError = near_kit::transaction::CodecError;

    fn account_id(&self) -> &AccountId {
        &self.account_id
    }

    fn chain_id(&self) -> &str {
        "testnet"
    }

    async fn send(
        &self,
        receiver_id: AccountId,
        actions: Vec<Action>,
    ) -> Result<SendTxResponse, Self::SendError> {
        self.sent.lock().unwrap().push((receiver_id, actions));
        Ok(SendTxResponse::new(CryptoHash::ZERO, self.account_id.clone(), None))
    }
}

# #[tokio::main(flavor = "current_thread")]
# async fn main() -> Result<(), Box<dyn std::error::Error>> {
let alice = Recorder::new(account!("alice.testnet"));

FungibleToken::client(alice.clone(), account!("usdc.testnet"))
    .transfer(account!("bob.testnet"), 1_500_000, None)
    .await?;
Guestbook::client(alice.clone(), account!("guestbook.testnet"))
    .add_message("hi")
    .deposit(NearToken::from_millinear(10))
    .await?;

let sent = alice.sent();
assert_eq!(sent.len(), 2);

let (receiver, actions) = &sent[0];
assert_eq!(receiver, "usdc.testnet");
let [Action::FunctionCall(call)] = actions.as_slice() else { panic!("one function call") };
assert_eq!(call.method_name, "ft_transfer");
assert_eq!(call.deposit, NearToken::from_yoctonear(1));
assert_eq!(call.gas, Gas::from_tgas(30));
let args: serde_json::Value = serde_json::from_slice(&call.args)?;
assert_eq!(args, json!({ "receiver_id": "bob.testnet", "amount": "1500000" }));

let [Action::FunctionCall(call)] = sent[1].1.as_slice() else { panic!("one function call") };
assert_eq!(call.method_name, "add_message");
assert_eq!(call.deposit, NearToken::from_millinear(10));
# Ok(())
# }
```

The assertions check exactly what would reach the chain: the method name,
the encoded arguments, the gas and the deposit. That's where most mistakes
in calling code are, such as a missing 1 yoctoNEAR deposit or an amount
sent as a number instead of a string.

To test failure handling, return an error from `send`. The caller sees that
same error from a typed call, from awaiting a `Tx` and from
`TxSender::send`.

A recorder that stands in for a real sender can return a
[`FinalExecutionOutcome`](crate::rpc::FinalExecutionOutcome) instead, for
code that reads logs or checks for failed receipts. Build it with
[`FinalExecutionOutcome::new`](crate::rpc::FinalExecutionOutcome::new) and
the `new` constructors of its parts. Its docs build a complete successful
outcome, and the docs of
[`ExecutionOutcome::new`](crate::rpc::ExecutionOutcome::new) build a receipt
that failed.

## Shared and borrowed backends

Both traits are implemented for `&T`, `Box<T>` and `Arc<T>` whenever `T`
implements them, including unsized `T`. Two consequences:

- A backend that isn't `Clone` can back a generated client through
  `Arc<T>` or `&T` (see the bounds [above](#write-code-against-the-traits)).
  A `Box<T>` is a backend too, and `Clone` when `T` is; a field that holds
  one needs no unboxing.
- `Viewer` and `TxSender` have `async` methods, so `dyn TxSender` isn't a
  type. To choose a sender at run time, such as a recorder in tests and a
  `SigningNear` otherwise, erase both into the `ArcTxSender` from the
  [transactions chapter](crate::guide::transactions#a-sender-picked-at-run-time).
  Their outputs and errors needn't match, and every client accepts the
  result:

```rust
# use std::future::Future;
# use std::sync::Mutex;
# use near_kit::protocol::Action;
# use near_kit::rpc::{BoxFuture, SendTxResponse};
# pub type DynSendError = Box<dyn std::error::Error + Send + Sync>;
# pub trait DynTxSender: MaybeSend + MaybeSync {
#     fn dyn_account_id(&self) -> &AccountId;
#     fn dyn_chain_id(&self) -> &str;
#     fn dyn_send(&self, receiver_id: AccountId, actions: Vec<Action>)
#         -> BoxFuture<'_, Result<SendTxResponse, DynSendError>>;
# }
# impl<S> DynTxSender for S where S: TxSender, S::SendError: Into<DynSendError> {
#     fn dyn_account_id(&self) -> &AccountId { self.account_id() }
#     fn dyn_chain_id(&self) -> &str { self.chain_id() }
#     fn dyn_send(&self, receiver_id: AccountId, actions: Vec<Action>)
#         -> BoxFuture<'_, Result<SendTxResponse, DynSendError>> {
#         Box::pin(async move {
#             match self.send(receiver_id, actions).await {
#                 Ok(output) => Ok(output.into()),
#                 Err(error) => Err(error.into()),
#             }
#         })
#     }
# }
# impl TxSender for dyn DynTxSender + '_ {
#     type Output = SendTxResponse;
#     type SendError = DynSendError;
#     fn account_id(&self) -> &AccountId { self.dyn_account_id() }
#     fn chain_id(&self) -> &str { self.dyn_chain_id() }
#     fn send(&self, receiver_id: AccountId, actions: Vec<Action>)
#         -> impl Future<Output = Result<SendTxResponse, DynSendError>> + MaybeSend {
#         self.dyn_send(receiver_id, actions)
#     }
# }
# pub type ArcTxSender = std::sync::Arc<dyn DynTxSender>;
# #[derive(Clone)]
# struct Recorder { account_id: AccountId, sent: std::sync::Arc<Mutex<Vec<(AccountId, Vec<Action>)>>> }
# impl Recorder {
#     fn new(account_id: AccountId) -> Self { Self { account_id, sent: Default::default() } }
#     fn sent(&self) -> Vec<(AccountId, Vec<Action>)> { self.sent.lock().unwrap().clone() }
# }
# impl TxSender for Recorder {
#     type Output = SendTxResponse;
#     type SendError = near_kit::transaction::CodecError;
#     fn account_id(&self) -> &AccountId { &self.account_id }
#     fn chain_id(&self) -> &str { "testnet" }
#     async fn send(&self, receiver_id: AccountId, actions: Vec<Action>) -> Result<SendTxResponse, Self::SendError> {
#         self.sent.lock().unwrap().push((receiver_id, actions));
#         Ok(SendTxResponse::new(CryptoHash::ZERO, self.account_id.clone(), None))
#     }
# }
use std::sync::Arc;

use near_kit::standards::FungibleToken;
use near_kit::transaction::Included;
use near_kit::*;

// `ArcTxSender` and `Recorder` are the ones from the transactions chapter
// and from "Record sends" above.
fn sender(alice: Option<SigningNear>, recorder: &Recorder) -> ArcTxSender {
    match alice {
        Some(alice) => Arc::new(alice.wait_until::<Included>()),
        None => Arc::new(recorder.clone()),
    }
}

# #[tokio::main(flavor = "current_thread")]
# async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
let recorder = Recorder::new(account!("alice.testnet"));
FungibleToken::client(sender(None, &recorder), account!("usdc.testnet"))
    .transfer(account!("bob.testnet"), 1_000_000, None)
    .await?;
assert_eq!(recorder.sent().len(), 1);
# Ok(())
# }
```

## Canned RPC responses

A mock backend skips near-kit's RPC layer. To test code that takes a `Near`
or `SigningNear`, or to test how your code handles a particular RPC error,
give a real client a transport that answers from the test.
[`RpcTransport`](crate::rpc::RpcTransport) has one method: it gets the
JSON-RPC request body and returns an HTTP status and a response body.

```rust
use std::sync::{Arc, Mutex};

use near_kit::rpc::{BoxFuture, RetryConfig, RpcError, RpcTransport, TransportResponse};
use near_kit::*;
use serde_json::{Value, json};

type Handler = dyn Fn(&str, &Value) -> Value + Send + Sync;

/// Answers each request with `{"result": ..}` or `{"error": ..}` from a closure.
struct Canned {
    handler: Box<Handler>,
    requests: Mutex<Vec<Value>>,
}

impl RpcTransport for Canned {
    fn post_json(&self, _url: &str, _headers: &[(String, String)], body: Vec<u8>) -> BoxFuture<'_, Result<TransportResponse, RpcError>> {
        let request: Value = serde_json::from_slice(&body).unwrap();
        let mut reply = (self.handler)(request["method"].as_str().unwrap(), &request["params"]);
        reply["jsonrpc"] = json!("2.0");
        reply["id"] = request["id"].clone();
        self.requests.lock().unwrap().push(request);
        let body = serde_json::to_vec(&reply).unwrap();
        Box::pin(async move { Ok(TransportResponse::new(200, body)) })
    }
}

# #[tokio::main(flavor = "current_thread")]
# async fn main() -> Result<(), Box<dyn std::error::Error>> {
let transport = Arc::new(Canned {
    handler: Box::new(|method, params| match (method, params["account_id"].as_str()) {
        ("EXPERIMENTAL_view_account", Some("alice.testnet")) => json!({ "result": {
            "amount": NearToken::from_near(5),
            "locked": NearToken::ZERO,
            "code_hash": CryptoHash::ZERO,
            "storage_usage": 182,
            "block_height": 100,
            "block_hash": CryptoHash::ZERO,
        }}),
        ("EXPERIMENTAL_view_account", Some(other)) => json!({ "error": {
            "code": -32000,
            "message": "Server error",
            "name": "HANDLER_ERROR",
            "cause": { "name": "UNKNOWN_ACCOUNT", "info": { "requested_account_id": other } },
        }}),
        ("EXPERIMENTAL_call_function", _) => json!({ "result": {
            "result": b"3".to_vec(),
            "logs": [],
            "block_height": 100,
            "block_hash": CryptoHash::ZERO,
        }}),
        _ => json!({ "error": { "code": -32601, "message": format!("unexpected {method}") } }),
    }),
    requests: Mutex::default(),
});

let near = Near::custom("http://mock", "mocknet")
    .transport(transport.clone())
    .retry_config(RetryConfig::none())
    .build();

// Parsing: the account view decodes the node's JSON.
let account = near.rpc().view_account(&account!("alice.testnet"), near_kit::rpc::Finality::Final).await?;
assert_eq!(account.amount, NearToken::from_near(5));

// Error mapping: UNKNOWN_ACCOUNT becomes a typed error.
let error = near.rpc().view_account(&account!("ghost.testnet"), near_kit::rpc::Finality::Final).await.unwrap_err();
assert!(matches!(error, near_kit::rpc::RpcError::AccountNotFound { .. }));

// Views go through `EXPERIMENTAL_call_function`, with base64 arguments.
let total: u32 = near.view(account!("guestbook.testnet"), "total_messages").await?;
assert_eq!(total, 3);
let requests = transport.requests.lock().unwrap();
assert_eq!(requests.last().unwrap()["params"]["method_name"], "total_messages");
assert_eq!(requests.last().unwrap()["params"]["finality"], "final");
# Ok(())
# }
```

Some details that matter when writing replies:

- **Which method.** near-kit calls `EXPERIMENTAL_view_account` for account
  reads, `EXPERIMENTAL_view_access_key` for a single key and
  `EXPERIMENTAL_call_function` for views; reads such as code, state and key
  lists use `query` with a `request_type`. Record the requests, as above,
  to see what a code path sends.
- **Errors.** A reply with an `error` object whose `cause.name` nearcore
  uses (`UNKNOWN_ACCOUNT`, `UNKNOWN_ACCESS_KEY`, `INVALID_TRANSACTION`, ...)
  becomes the matching typed [`RpcError`](crate::rpc::RpcError), as it
  would from a node. The [errors chapter](crate::guide::errors) lists the
  variants.
- **Retries.** Turn them off with
  [`RetryConfig::none`](crate::rpc::RetryConfig::none). Otherwise a reply
  the client treats as transient, such as an HTTP 503 or an error with
  code -32603, is re-sent with backoff, and the test waits. To test the
  retries themselves, keep a retry config with short delays and count the
  requests.
- **Nonces.** A `SigningNear` over a canned transport uses the
  process-wide nonce cache like any other, keyed by the genesis hash its
  `status` reply reports, or by chain ID when `status` gets "method not
  found" (code -32601). Give
  each test its own genesis hash (or chain ID), or its own account or key,
  so tests running in parallel don't share nonce sequences.

A send through a canned transport also needs replies for
`EXPERIMENTAL_view_access_key` (the nonce and a recent block hash) and
`send_tx`. For testing what is sent, a recording `TxSender` is less work;
for how a send behaves on chain, use the sandbox.

## The sandbox

[`near-kit-sandbox`](https://docs.rs/near-kit-sandbox) runs
`nearprotocol/sandbox` in Docker and hands back a `SigningNear` for its root
account, so a sandbox test reads like production code. Docker must be
running.

```sh
cargo add --dev near-kit-sandbox
```

`Sandbox::builder().shared()` starts one node for the whole test process;
tests sharing it must use distinct account names, such as a counter in the
name. `fresh()` starts a node with clean state. The crate docs cover
creating accounts, patching state, fast-forwarding and choosing a nearcore
version.

A test that should fail when an action fails, and then assert on what the
transaction did, can end the send with
[`.checked()?`](crate::rpc::FinalExecutionOutcome::checked): it returns
the same error as `.result()?` for a failed action, and the outcome as a
[`CheckedOutcome`](crate::rpc::CheckedOutcome) otherwise:

```rust,no_run
use near_kit::transaction::FunctionCall;
use near_kit::*;

# async fn example(alice: &SigningNear) -> Result<(), Error> {
let outcome = alice
    .transaction(account!("counter.test.near"))
    .add_action(FunctionCall::new("increment").gas(Gas::from_tgas(10)))
    .await?
    .checked()?;
assert!(outcome.logs().any(|log| log.contains("count")));
assert_eq!(outcome.receipt_failures().count(), 0);
# Ok(())
# }
```

## Checking NEP-297 events

A contract built with near-sdk declares its events with
`#[near(event_json(standard = ".."))]` and logs each one as an
`EVENT_JSON:` line. [`near_kit::events::Event`](crate::events::Event) is
that line's JSON, so a client can build the events it expects and read the
ones a transaction logged as values, with no near-sdk.

Write the event enum as near-sdk's derive does: `tag = "event"`,
`content = "data"`, snake_case names. Each variant's version (what
`#[event_version(..)]` sets under near-sdk) goes in
[`Event::new`](crate::events::Event::new) with the standard. The enum can
live in a crate the contract and its clients share:

```rust
use near_kit::events::Event;
use near_kit::json_types::U128;
use near_kit::rpc::CheckedOutcome;
use near_kit::transaction::FunctionCall;
use near_kit::*;
use serde::{Deserialize, Serialize};

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", content = "data", rename_all = "snake_case")]
pub enum VaultEvent {
    Deposited { account_id: AccountId, amount: U128 },
    Paused,
}

let deposited = VaultEvent::Deposited { account_id: account!("alice.test.near"), amount: U128(10) };
assert_eq!(
    Event::new("vault", "1.1.0", deposited).to_log(),
    r#"EVENT_JSON:{"standard":"vault","version":"1.1.0","event":"deposited","data":{"account_id":"alice.test.near","amount":"10"}}"#
);

/// Deposits 10 yoctoNEAR in the vault, failing if the deposit failed.
async fn deposit(alice: &SigningNear, vault: &AccountId) -> Result<CheckedOutcome, Error> {
    Ok(alice
        .transaction(vault.clone())
        .add_action(FunctionCall::new("deposit").deposit(NearToken::from_yoctonear(10)))
        .await?
        .checked()?)
}

/// Sends a deposit and checks that the vault logged the event.
async fn deposit_logs_the_event(alice: &SigningNear) -> Result<(), Box<dyn std::error::Error>> {
    let vault = account!("vault.test.near");
    let events = deposit(alice, &vault)
        .await?
        .events(&vault)
        .filter(|e| e.as_ref().map_or(true, |e| e.standard == "vault"))
        .map(|e| e?.decode::<VaultEvent>())
        .collect::<Result<Vec<_>, _>>()?;
    let expected = VaultEvent::Deposited { account_id: alice.account_id().clone(), amount: U128(10) };
    assert_eq!(events, [Event::new("vault", "1.1.0", expected)]);
    Ok(())
}

/// A test that needs two deposits to go through and reads neither outcome.
async fn deposit_twice(alice: &SigningNear) -> Result<(), Box<dyn std::error::Error>> {
    let vault = account!("vault.test.near");
    deposit(alice, &vault).await?;
    deposit(alice, &vault).await?;
    Ok(())
}
# let _ = (deposit_logs_the_event, deposit_twice);
# Ok::<(), Box<dyn std::error::Error>>(())
```

The `deposit` helper returns the
[`CheckedOutcome`](crate::rpc::CheckedOutcome) that `checked()` gives,
which reads like the outcome (`events`, `logs`, `receipt_failures`). Unlike
the `FinalExecutionOutcome` a send returns, it isn't `#[must_use]`: the
outcome is checked, so `deposit(..).await?;` drops it without a warning.

[`events(&vault)`](crate::rpc::FinalExecutionOutcome::events) keeps the
receipts the vault executed that succeeded: any contract can log an
`EVENT_JSON:` line with any `standard`, and a failed receipt's logs stay
although its changes were rolled back. The events come undecoded, since one
transaction can carry several standards; the filter keeps the vault's, and
a malformed event line stays an `Err` so the `collect` fails on it.

Comparing values doesn't depend on how the contract orders its JSON keys.
For a near-sdk contract, comparing strings works too:
[`to_log()`](crate::events::Event::to_log) is byte for byte the line
near-sdk 5.30 logs for the same enum (near-kit's tests check it).

The payload must write the `event` key itself, so use a tag/content enum:
`Event::new("nep999", "1.0.0", Plain { amount: 5 })` with a plain struct
serializes to `{"standard":"nep999","version":"1.0.0","amount":5}`, with no
`event` or `data`, as near-sdk-core's `Nep297Event` does
([near/near-sdk-rs#1680](https://github.com/near/near-sdk-rs/issues/1680)).

A shared crate that already implements near-sdk-core's
[`AsNep297Event`](https://docs.rs/near-sdk-core/4.4/near_sdk_core/events/trait.AsNep297Event.html)
can keep it: `to_nep297_event().to_event_log()` logs the same line as
`Event::new(..).to_log()`.
