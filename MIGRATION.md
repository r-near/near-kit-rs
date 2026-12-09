# Upgrading from near-kit 0.34 to 0.35

**nearcore 2.15: external contract calls ([NEP-667](https://github.com/near/NEPs/pull/667)).**
A transaction is now either signed or an external call, which has no
signer, key, nonce or signature, and a receipt an external call starts
has no signer key. Two view fields change type to say so; nothing else in
existing code changes.

| 0.34 | 0.35 |
|---|---|
| `outcome.transaction.signer_id`, `.receiver_id`, `.hash` | `outcome.transaction.sender_id()`, `.receiver_id()`, `.id()`, the same for both kinds (an external call's sender and receiver are its contract) |
| `outcome.transaction.public_key`, `.nonce`, `.actions` (any `TransactionView` field) | `outcome.transaction.as_signed()` gives the `TransactionView` of a signed transaction, or match `TransactionEnvelopeView::Signed(tx)` |
| `action_receipt.signer_public_key: PublicKey` | `Option<PublicKey>`, `None` for a receipt an external call started; `authorization_context` says which (`AuthorizationContext::AccessKey(key)` or `ExternalContractCall`) |

`FinalExecutionOutcome::new` takes `impl Into<TransactionEnvelopeView>`
and `ActionReceiptData::new` takes `impl Into<Option<PublicKey>>`, so
calls that pass a `TransactionView` or a `PublicKey` compile unchanged.

To send an external call, build an `ExternalCall`, dry-run it with
`near.rpc().view_external_call(&call, Finality::Final)` and send it with
`near.rpc().send_external_call(&call, TxExecutionStatus::Final)`. After a
send that failed, look for its copy before sending it again; the
[transactions guide](https://docs.rs/near-kit/latest/near_kit/guide/transactions/index.html#external-calls-nep-667)
has the recipe.

The 0.35 release candidates also had a client-side send that searched for
the copy itself. It is gone; callers on an RC write:

| 0.35.0-rc | 0.35 |
|---|---|
| `near.send_external_call(&call).await?` | `near.rpc().send_external_call(&call, TxExecutionStatus::Final).await?`, an `RpcTransactionResponse`: `response.outcome` is the copy's `FinalExecutionOutcome` and `response.transaction_hash` its id. It fails with an `RpcError` (`?` converts it) |
| `near.send_external_call(&call).wait_until::<ExecutedOptimistic>()` | `near.rpc().send_external_call(&call, TxExecutionStatus::ExecutedOptimistic)` |
| `.search_until(expiry)`, `near.find_external_call(&call, heights)` | For each `height` in `heights` once it is final (`near.rpc().block(Finality::Final).await?.header.height >= height`): `near.rpc().tx_status(&call.unique_id(height), call.contract_id(), TxExecutionStatus::None).await`; `Err(RpcError::TransactionNotFound(_))` means no copy there (at a wait level the node times out on a miss). Wait on a copy it finds with `tx_status(.., TxExecutionStatus::Final)`; a refused copy (a failed transaction outcome) doesn't rule out an accepted one at a later height, so keep probing past it. Probe through a client with one endpoint, so the final head and the probe come from the same node. `RpcClient::send_external_call`'s docs have the loop |
| `Err(Error::ExternalCallNotFound { .. })` | No copy at any probed height |
| `ExternalCallSend` (stored or returned) | The future of `near.rpc().send_external_call(&call, status)`, which borrows the client and the call |
| `ExternalCallResponse` (from `RpcClient::send_external_call`) | `RpcTransactionResponse`, with `transaction_hash` set to the copy's id once there is an outcome |
| `response.transaction_id()` | `response.outcome.as_ref().map(\|o\| o.transaction_outcome.id)`, or `response.transaction_hash` (all zeros at `TxExecutionStatus::None`) |

**A view can run with a state init (nearcore 2.15).** `View::state_init(..)`
runs a view as if a `0s` or `0u` account's state init were installed, so
a view works before the account is initialized or even exists. A state
init the node rejects fails with `RpcError::InvalidStateInit`. The
`Viewer` trait and `RpcClient::view_function` take the state init as a
new argument:

| 0.34 | 0.35 |
|---|---|
| `fn view_function(&self, contract_id, method, args, block)` in a custom `Viewer` (error E0050) | Add `state_init: Option<&ViewStateInit>` (from `near_kit::rpc`) before `block`. Forward it, or fail the view if the backend can't send it |
| `near.rpc().view_function(&id, method, args, block)` | `near.rpc().view_function(&id, method, args, None, block)`, or `Some(&state_init)` |

**`transfer_call` takes a memo on the FT and NFT clients.** Like
`transfer`, and in NEP-141's and NEP-171's argument order.

| 0.34 | 0.35 |
|---|---|
| `token.transfer_call(to, amount, msg)` | `token.transfer_call(to, amount, None, msg)`, or `Some(memo)` |
| `nft.transfer_call(to, token_id, msg)` | `nft.transfer_call(to, token_id, None, msg)`, or `Some(memo)` |

**Token client views return a `View`, read the final block and cache
nothing.** The FT and NFT clients' views read at `Finality::Optimistic`
with no way to pick a block, unlike `near.view(..)` and generated clients.
They now return the same `View`:
`.await` reads the final block, and `.at(..)` reads another. `metadata()`
and `storage_balance_bounds()` read the contract every time instead of
caching, which also takes tokio out of near-kit's wasm graph. NEP-181
supplies are `U128` strings, which the NFT client decoded as `u64`.

| 0.34 | 0.35 |
|---|---|
| `token.balance_of(&id).await?` (and every other token view) reads at optimistic finality | The same code reads the final block; `token.balance_of(&id).at(Finality::Optimistic).await?` for the old read, for instance right after an `ExecutedOptimistic` send |
| `let meta: &FtMetadata = token.metadata().await?;` (cached; also `storage_balance_bounds()` and `NftContractMetadata`) | `let meta: FtMetadata = token.metadata().await?;`, owned and read on every call: keep it if you need it again |
| `let supply: u64 = nft.total_supply().await?;` (also `supply_for_owner`) | `let supply: u128 = nft.total_supply().await?;`, or `u64::try_from(nft.total_supply().await?)?` |
| `token.storage_deposit(&id, deposit)` (always `registration_only: true`) | `token.storage_deposit(&id, deposit, true)`; `false` keeps the deposit, up to the contract's `max`, to top up |
| `nft.transfer_with_approval(to, token_id, approval_id)` | `nft.transfer_with_approval(to, token_id, approval_id, None)`, or `Some(memo)` |
| `token.owner_id: String`, `approved_account_ids: Option<HashMap<String, u64>>` on `NftToken` | `AccountId` and `Option<HashMap<AccountId, u64>>`; `token.owner_id.as_str()` for the text |
| A helper generic over `C: Viewer` that calls token views | `C: Viewer + Clone`, as for a generated client's views (`&B` and `Arc<B>` are `Clone`) |
| A token view passed where a `Future` is required, such as `futures::join!(token.balance_of(&a), token.balance_of(&b))` | `use std::future::IntoFuture;` then `token.balance_of(&a).into_future()` |
| The `ft_balance_of`, `nft_token` and `nft_tokens_for_owner` tracing spans | Removed; the `view_function` span under them names the contract and the method |

**One loader for credentials files, one for the keyring.** `from_credentials`
takes the credentials directory instead of assuming `~/.near-credentials`,
and `read_keyring` replaces `from_keyring`. The `file-signer` feature no
longer pulls in `dirs`.

| 0.34 | 0.35 |
|---|---|
| `signer::from_credentials(network, id)` | `signer::from_credentials(home.join(".near-credentials"), network, id)`, with `home` from `std::env::home_dir()` (an `Option`) |
| `signer::from_keyring(network, id, &public_key)` | `let stored = signer::read_keyring(network, &id, &public_key)?;` then `InMemorySigner::new(id, stored.secret_key)` |

**`UniversalStateInit` and `UniversalStateInitV1` are near-global-contracts' types.**
near-kit re-exports them, as it already did `RawStateInit`, so a state init
built with near-kit is the one near-sdk contracts take, and new builders
upstream reach near-kit without a release here. The bytes and `0u` ids are
the same. With them, the typed value gains serde (snake_case JSON), `Ord`
and `Hash`, and loses `#[non_exhaustive]`.

| 0.34 | 0.35 |
|---|---|
| `UniversalStateInitV1::new()` | `UniversalStateInitV1::default()` |
| `UniversalStateInit::from_raw(&raw)?` (strict decode) | `raw.validate_canonical()?` then `UniversalStateInit::try_from(&raw)?`, or `raw.try_derive_account_id()?` when you only need the id. `try_from` alone is lenient: never derive an id from its result |
| `state_init.has_access_key(&key)` | `state_init.access_keys().contains(&key.clone().into())` |
| `access_keys: BTreeSet<near_kit::signer::PublicKeyHandle>` (field, `access_keys()`) | near-sdk's handle type. `with_access_key` still takes a near-kit `PublicKey` or `PublicKeyHandle` and stores an ML-DSA-65 key as its hash; `PublicKeyHandle::from(handle)` converts a stored one back to near-kit's |
| A `UniversalStateInit` built through near-global-contracts or near-sdk passed to `Action::universal_state_init` | Unchanged; there is now one type |
| `UniversalStateInitAction { state_init: Vec<u8>, .. }` and `ActionView::UniversalStateInit { state_init: Vec<u8>, .. }` | `state_init: RawStateInit`, as in nearcore. Pass it on as is; `.0` is the bytes. The borsh and JSON encodings are unchanged |
| `action.decode_state_init()?` | `UniversalStateInit::try_from(&action.state_init)?` (lenient, as before; the error is now borsh's `std::io::Error`) |

**An access key permission from a newer node decodes as `Unknown`.** A key
list with one permission kind near-kit doesn't know no longer fails to
decode: that key's permission is `AccessKeyPermissionView::Unknown { name,
raw }`, which writes back as the node sent it. Such a key has no wire
permission, so the conversions from the views can fail.

| 0.34 | 0.35 |
|---|---|
| `AccessKey::from(view)`, `AccessKeyPermission::from(view)`, `view.into()` on an `AccessKeyView`, `AccessKeyDetails` or `AccessKeyPermissionView` | `AccessKey::try_from(view)?` (or `.try_into()?`), failing with `ActionViewConversionError::UnknownPermission { name }` for an `Unknown` permission |

**Accounts are read with `view_account`.** `Near::balance`,
`Near::account_exists`, `BalanceQuery`, `AccountExistsQuery` and
`AccountBalance` are gone. `near.rpc().view_account(&id, block)` returns
the `AccountView` they were built from, and fails with an `RpcError`
rather than an `Error` (`?` still converts it). From a `SigningNear`, call
`alice.near().rpc().view_account(..)`.

| 0.34 | 0.35 |
|---|---|
| `near.balance(&id).await?` | `near.rpc().view_account(&id, Finality::Final).await?`, an `AccountView` |
| `near.balance(&id).at(block).await?` | `near.rpc().view_account(&id, block).await?` |
| `balance.total`, `.available`, `.locked`, `.storage_cost`, `.storage_usage` | `account.amount`, `account.available()`, `account.locked`, `account.storage_cost()`, `account.storage_usage` |
| `balance.to_string()` (the available amount) | `account.available().to_string()` |
| `AccountBalance::from(view)` | Read the `AccountView` directly, as above |
| `near.account_exists(&id).await?` | `match near.rpc().view_account(&id, Finality::Final).await { Ok(_) => true, Err(RpcError::AccountNotFound { .. }) => false, Err(e) => return Err(e.into()) }` |
| `Err(Error::Rpc(e))` with `RpcError::AccountNotFound` inside, from `near.balance(..)` | `Err(RpcError::AccountNotFound { .. })`, unboxed |

**A client is configured on `NearBuilder` only.** `RpcClient`'s
constructors and setters are gone, and so is `SigningNear::max_nonce_retries`;
`Near::mainnet()`, `testnet()` and `custom(..)` take every setting, and
`near.rpc()` is the configured `RpcClient`. `RpcTransport` has one method,
`post_json`, which now takes the endpoint's headers.

| 0.34 | 0.35 |
|---|---|
| `RpcClient::new(endpoint)` | `Near::custom(endpoint, chain_id).build()`, then `near.rpc()` |
| `RpcClient::with_transport_and_retry_config(endpoint, transport, retry_config)` | `Near::custom(endpoint, chain_id).transport(transport).retry_config(retry_config).build()` |
| `rpc.fallback(endpoint)`, `rpc.retry_config(config)` | `.fallback(endpoint)`, `.retry_config(config)` on the `NearBuilder` |
| `rpc.url()` | `rpc.endpoints()[0].url()` |
| `alice.max_nonce_retries(n)` | `Near::custom(endpoint, chain_id).max_nonce_retries(n).build().with_signer(alice.signer().clone())`, or the same on `Near::mainnet()` / `testnet()`. It opens its own connection; cached nonces are shared per chain, so its sends and `alice`'s don't collide |
| `fn post_json(&self, url: &str, body: Vec<u8>)` in an `impl RpcTransport` | `fn post_json(&self, url: &str, headers: &[(String, String)], body: Vec<u8>)`; send `headers` with the request, or return a non-retryable `RpcError::Network` when it isn't empty and the transport can't |
| `fn post_json_with_headers(&self, url, headers, body)` | Rename it `post_json` and delete the old `post_json` |
| `transport.post_json(url, body)`, `transport.post_json_with_headers(url, headers, body)` | `transport.post_json(url, &[], body)`, `transport.post_json(url, headers, body)` |

**No environment-variable loaders.** Which variables a program reads is
its own configuration. `SigningNear::from_env`, `signer::from_env` and
`signer::from_env_vars` are gone; read the variables and parse them, with
your own error type (here `Box<dyn std::error::Error>`).

| 0.34 | 0.35 |
|---|---|
| `signer::from_env()?` | `InMemorySigner::new(std::env::var("NEAR_ACCOUNT_ID")?.parse::<AccountId>()?, std::env::var("NEAR_PRIVATE_KEY")?.parse()?)` |
| `signer::from_env_vars(account_var, key_var)?` | The same with `std::env::var(account_var)?` and `std::env::var(key_var)?` |
| `SigningNear::from_env()?` with `NEAR_NETWORK` unset or `testnet` | `Near::testnet().build().with_signer(signer)`, with `signer` built as above |
| `NEAR_NETWORK=mainnet` | `Near::mainnet()` |
| `NEAR_NETWORK=<url>` with `NEAR_CHAIN_ID=<id>` | `Near::custom(url, id)` |
| `NEAR_CHAIN_ID` with `mainnet` or `testnet` | `Near::custom("https://free.rpc.fastnear.com", id)` or `Near::custom("https://test.rpc.fastnear.com", id)`, the presets' endpoints |
| `NEAR_MAX_NONCE_RETRIES=<n>` | `.max_nonce_retries(n)` on the builder, before `.build()` |

**Another account through `near()`.** `SigningNear::with_signer` is gone;
it was `alice.near().with_signer(signer)` at `alice`'s wait level.

| 0.34 | 0.35 |
|---|---|
| `alice.with_signer(signer)` on a `SigningNear` (or `SigningNear<Final>`) | `alice.near().with_signer(signer)` |
| `alice.with_signer(signer)` on a `SigningNear<W>` | `alice.near().with_signer(signer).wait_until::<W>()` |

**NEP-413 verification in one call.** `nep413::verify` and
`verify_signature` take the nonce's maximum age as a `Duration`, as
`verify_signature` already accepted: it checks the timestamp
`generate_nonce()` puts in the nonce, and `Duration::MAX` skips the check.
`Duration::default()` is zero and rejects every signature, so an old
`verify(.., Default::default())` fails closed rather than dropping the
5-minute limit; pass `nep413::DEFAULT_MAX_AGE`. `verify` now returns an
`Err` when the key lookup fails for any reason but a missing account or
key; it used to return `Ok(false)`, so an outage read as a rejected login.
A timestamp up to 30 seconds ahead of the server's clock now passes; any
future timestamp used to fail. `AuthPayload` is gone: the frontend posts
the wallet's `SignedMessage` and the nonce, and the backend builds
`SignMessageParams` from its own message, recipient and callback URL. The
[offline signing guide](https://docs.rs/near-kit/latest/near_kit/guide/offline_signing/index.html#logging-in-on-a-backend)
has the login.

| 0.34 | 0.35 |
|---|---|
| `nep413::verify(&signed, &params, &near, Default::default()).await?` | `nep413::verify(&signed, &params, &near, nep413::DEFAULT_MAX_AGE).await?` |
| `nep413::verify` with `VerifyOptions { nonce_validation: NonceValidation::None, .. }` | `nep413::verify(&signed, &params, &near, Duration::MAX).await?` |
| `nep413::verify` with `require_full_access: false` | `nep413::verify_signature(&signed, &params, max_age)` |
| `nep413::verify_signature(&signed, &params, NonceValidation::default())` | `nep413::verify_signature(&signed, &params, nep413::DEFAULT_MAX_AGE)` |
| `verify_signature(.., max_age)` with a `Duration` (including `Duration::MAX`) | Unchanged |
| `verify_signature(.., NonceValidation::Timestamp { max_age })` | `verify_signature(.., max_age)` |
| `verify_signature(.., NonceValidation::None)` | `verify_signature(.., Duration::MAX)` |
| `NonceValidation`, `VerifyOptions` | Removed; pass the `Duration` |
| `nep413::extract_timestamp_from_nonce(&nonce)` | `u64::from_be_bytes(nonce[..8].try_into().unwrap())` |
| `let payload: AuthPayload = serde_json::from_str(body)?;` then `payload.to_params()` | Your own request type with a `signed_message: SignedMessage` field and the nonce, under `#[serde(rename_all = "camelCase")]`; `#[serde_as(as = "serde_with::hex::Hex")]` on a `nonce: [u8; 32]` field reads the hex `AuthPayload` sent. Then `SignMessageParams { message, recipient, nonce: login.nonce, callback_url, state: None }` with your app's message and recipient, and the `callback_url` your app gave the wallet (`None` if it gave none): the wallet signs it, so it must match |
| Checking `payload.recipient`, `payload.message` and `payload.callback_url` against your app's | Not needed: they come from your app, not the request |
| `AuthPayload::from_signed(signed, &params)` | Post `signed` (`serde_json::to_string(&signed)?` is the wallet's JSON) with `params.nonce` |
| `generate_nonce()` on `wasm32-unknown-unknown` without `js` (with your own `getrandom` backend) | Enable `js` in a JS host; elsewhere there's no clock, so build the nonce yourself. Without `js` there, `verify_signature` and `verify` with any `max_age` but `Duration::MAX` return `false`, and near-kit-primitives no longer imports `wasm-bindgen` |

**Fewer duplicate types and shortcuts.** Items with another way to do the
same thing, or no users, are gone.

| 0.34 | 0.35 |
|---|---|
| `Action::delegate_v2(signed)` | `Action::from(signed)` or `signed.into()`. Nodes reject `DelegateV2` from protocol 87 (nearcore 2.14); the type still decodes |
| `TransactionNonceView` (`DelegateActionV2View::nonce`) | `TransactionNonce`, the same JSON; match `TransactionNonce::Nonce { nonce }` and `TransactionNonce::GasKeyNonce { nonce, nonce_index }` |
| `TransactionNonce::from(view.nonce)` | `view.nonce` |
| `ChainId` | `String` (or `&str`); it was any string. `ChainId::mainnet()` is `"mainnet"`, `ChainId::new(id)` is `id` |
| `near.chain_id()` returning `&ChainId` | Returns `&str`; `near.chain_id().as_str()` is `near.chain_id()`, `.clone()` is `.to_owned()` |
| `near.chain_id().is_mainnet()`, `.is_testnet()` | `near.chain_id() == "mainnet"`, `near.chain_id() == "testnet"` |
| `Near::custom(url, ChainId::new(id))` | `Near::custom(url, id)`; it takes `impl Into<String>` |
| `ChainId::from(sender.chain_id()).is_mainnet()` | `sender.chain_id() == "mainnet"` |
| `DecodeTransactionError`, `DecodeDelegateError` | `near_kit::protocol::DecodeError`, with the same `Base64(String)` and `Borsh(std::io::Error)` variants; `ExternalCall::from_base64` returns it too |
| `Err(Error::DecodeDelegate(e))` | `Err(Error::Decode(e))`, for a delegate action as for a transaction |
| Matching `e.to_string()` on `"Failed to deserialize signed transaction: "` or `"base64 decode error: "` | `"Invalid borsh: "`, `"Invalid base64: "`; better, match the variant |
| `KeyStoreError`, `Error::KeyStore(_)` without the `keyring` feature | Only `read_keyring` returned them, so they exist with `keyring` only; drop the match arm, or enable `keyring` |
| `near_kit_sandbox::patch_state(&rpc, records)` | `sandbox.patch_state(records)` on a `Sandbox`; for a node you started yourself, `rpc.request::<_, serde_json::Value>("sandbox_patch_state", serde_json::json!({ "records": records })).await?`, sent twice as near-kit-sandbox does. It fails with an `RpcError` |
| `near_kit_sandbox::fast_forward(&rpc, n)` | `sandbox.fast_forward(n)` on a `Sandbox`; for a node you started yourself, `rpc.request::<_, serde_json::Value>("sandbox_fast_forward", serde_json::json!({ "delta_height": n })).await?`, which is never retried |
| `near.send_signed(&signed).await` | `near.send_signed::<Final>(&signed).await`; the wait level has no default |
| `near.send_signed(&signed).wait_until::<W>().await` | `near.send_signed::<W>(&signed).await` |
| `SignedTransactionSend<'tx, W>` (a builder you stored or returned) | The future `send_signed::<W>` returns, `BoxFuture<'static, Result<W::Response, Error>>` (`near_kit::rpc::BoxFuture`). It copies the transaction, so it is `'static` and can be spawned |

# Upgrading from near-kit 0.33 to 0.34

**One `Tx` builder for every sender, and one error type per layer.**
`Tx` moved to the crate root as `near_kit::Tx<'a, C>`, generic over any
`TxSender`: a wallet, a gateway or a test double builds transactions with
`sender.transaction(id).add_action(..).await`, just as `SigningNear` does,
and gets back that sender's own output and error. A `#[contract]` call
now fails with the sender's error too (`near_kit::Error` through a
`SigningNear`) instead of `ContractError<_>`, and calls and views `.await`
through a borrowed backend. To let an argument that fails to encode come
back as the sender's error, every `TxSender::SendError` now implements
`From<CodecError>`. `TxSender::chain_id` returns a `&str` instead of a
`&ChainId`, so a sender that keeps its chain ID as a `String` can
implement it.

Code that uses `SigningNear` directly mostly compiles unchanged:
`alice.transaction(id).add_action(..).await`, `.wait_until::<W>()` on a
transaction or a client, typed calls with `?` into `near_kit::Error`, and
`let` bindings without a type annotation all keep working. The rows below
cover what does change.

**Your own `TxSender`**

| 0.33 | 0.34 |
|---|---|
| `type SendError = Infallible` (a test double that never fails) | `type SendError = near_kit::transaction::CodecError` |
| `type SendError = String`, or another type without `From<CodecError>` | Your own error type with `impl From<CodecError> for MyError`; `near_kit::Error`, `anyhow::Error`, `Box<dyn std::error::Error + Send + Sync>` and `CodecError` already qualify. A wrapper sender routes it to its inner sender's error: `MyError::Inner(E::from(error))` |
| `fn chain_id(&self) -> &ChainId { &self.chain_id }` | `fn chain_id(&self) -> &str { self.chain_id.as_str() }`; a field can now be a plain `String`, and a sender built on `SigningNear` returns `self.near().chain_id().as_str()` |
| `fn chain(&self) -> &ChainId` on an object-safe trait in front of `TxSender` | `fn chain(&self) -> &str`. The transactions guide has a complete adapter ("A sender picked at run time") that erases any sender whose error converts into `Box<dyn Error + Send + Sync>`, `SigningNear` at every wait level included, to one `Arc<dyn _>` |
| `impl TxSender for MySender` and nothing else | Unchanged, and `my_sender.transaction(id)` now works on it. Implement `WithWaitLevel` (`type At<L: WaitLevel>`, the same sender waiting for `L`) if it should support `Tx::wait_until` |

Code that reads the chain ID through the trait now gets a `&str`. Compare
it directly (`sender.chain_id() == "mainnet"`) or convert it
(`ChainId::from(sender.chain_id()).is_mainnet()`). On a `SigningNear`,
`alice.near().chain_id()` still returns a `&ChainId`.

**Naming the types**

`Tx`, `Call` and `View` now carry a lifetime: how long their `.await`
future may live. Values built from an owned backend are `'static`; a
borrowed one shrinks to the borrow when awaited. Name the lifetime in
every signature. An `async fn` parameter without it fails with E0726
("implicit elided lifetime not allowed here"), but a return type without
it can compile and borrow `self` (see below the table).

| 0.33 | 0.34 |
|---|---|
| `use near_kit::transaction::Tx` | `use near_kit::Tx` |
| `Tx` or `Tx<W>`, including `let tx: Tx = ..` | `Tx<'static, SigningNear>` or `Tx<'static, SigningNear<W>>`; `Tx` has no default sender |
| `async fn f(tx: Tx)` | `async fn f(tx: Tx<'_, SigningNear>)` |
| `fn f(..) -> Call<C>`, `fn f(..) -> View<C, T>` | `-> Call<'static, C>`, `-> View<'static, C, T>` |
| `fn view(&self) -> View<Self, T>` (or `-> Tx<Self>`) on a backend, returning one over `self.clone()` | `-> View<'static, Self, T>`, `-> Tx<'static, Self>` |
| `async fn f(call: Call<C>)`, `async fn f(view: View<C, T>)` | `Call<'_, C>`, `View<'_, C, T>` |
| A struct field of type `Tx<W>`, `Call<C>` or `View<C, T>` | Add `'static`, or a lifetime parameter on the struct |
| `Tx::wait_until::<W2>()` on `Tx<W>` | Unchanged for `SigningNear`; on another sender it needs `C: WithWaitLevel` |

A return type is where a missing lifetime still compiles: in a method
that takes `&self` (or a function with one borrowed argument), it is that
borrow. So `fn view(&self) -> View<Self, u32>` on a backend means
`View<'_, Self, u32>`, even though the view owns a clone of the backend.
Awaiting it in the same statement works, so the signature looks fine. The
errors show up at callers that keep the view: a `let` binding of
`backend().view()` fails with E0716 ("temporary value dropped while
borrowed"), spawning it with E0597, returning it from a function with
E0515, and storing it in a `View<'static, ..>` field with E0521. Write
`View<'static, Self, u32>`; `Tx<Self>` needs the same. rustc's
`mismatched_lifetime_syntaxes` warning ("hiding a lifetime that's elided
elsewhere is confusing") points at the signature, but only while the crate
otherwise compiles, and the `'_` it suggests keeps the borrow.

**Errors from typed calls**

| 0.33 | 0.34 |
|---|---|
| `Err(ContractError::Backend(e))` from a `#[call]` method or a token call | `Err(e)`: `near_kit::Error` through a `SigningNear`, `C::SendError` in generic code |
| `Err(ContractError::Codec(e))` from a call | `Err(Error::Json(_))` or `Err(Error::Borsh(_))` through a `SigningNear`; `C::SendError::from(codec_error)` in generic code |
| `Result<C::Output, ContractError<C::SendError>>` in a generic helper | `Result<C::Output, C::SendError>` |
| `impl From<ContractError<Error>> for AppError`, used only for calls | Not needed: `From<near_kit::Error>` covers calls. Views still return `ContractError<_>` |

**Spawning and borrowing**

| 0.33 | 0.34 |
|---|---|
| `call.send().await` (`Call::send`), to send through a borrowed backend | `call.await`; `Call::send` is removed |
| `view.with_metadata().await?.result`, to read through a borrowed backend | `view.await`; `with_metadata` stays for the block it was read at |
| `C: 'static`, `C::ViewError: 'static`, `C::Output: 'static` and `C::SendError: 'static` on a helper only so it could `.await` | Drop them, unless the helper spawns the future |
| `tokio::spawn(arc_alice.transaction(id).add_action(a).into_future())` with `arc_alice: Arc<SigningNear>` | `(*arc_alice).transaction(id)`: through an `Arc`, `Box` or `&&SigningNear`, `.transaction` is now `TxSender::transaction`, which borrows the sender, so spawning it fails with E0597. `SigningNear::transaction` still clones the client into an owned `Tx` |
| A generic `sender: &S` couldn't build a `Tx` | `sender.transaction(id)` borrows it and awaits in place. To spawn, use `Tx::new(sender.clone(), id)`; or, for `S: WithWaitLevel`, call `.wait_until::<W>()`, which gives the `Tx` an owned `S::At<W>` |

# Upgrading from near-kit 0.32 to 0.33

**A `TxSender` names the transaction it sent and the chain it sends on.**
`TxSender::Output` now has to convert into a `SendTxResponse` (the
transaction hash and signer), so code generic over any sender can poll what
it sent with `near.tx_status(..)`. The trait also gains a required
`fn chain_id(&self) -> &ChainId`. Only your own `TxSender` impls change;
`SigningNear` at every wait level already satisfies both, and an executed
`FinalExecutionOutcome` or `CheckedOutcome` now converts with `.into()`.

| 0.32 | 0.33 |
|---|---|
| A test double with `type Output = ()` (or a count, or the recorded actions) | Return `SendTxResponse::new(CryptoHash::ZERO, account_id, None)`, or keep your own type and implement `From<YourOutput> for SendTxResponse` with a placeholder hash |
| A `TxSender` impl without `chain_id` | Add `fn chain_id(&self) -> &ChainId` (`near_kit::protocol::ChainId`); a sender built on `SigningNear` returns `self.near().chain_id()` |
| An object-safe trait in front of `TxSender` (`impl TxSender for dyn MySender`) | Give it a method for the chain ID too and forward `chain_id` to it |

# Upgrading from near-kit 0.31 to 0.32

**`ActionView` decodes its base64 fields.**
The actions in a `tx_status` transaction or receipt now hold bytes, as
nearcore's own `ActionView` does, instead of the node's base64 strings:

| 0.31 | 0.32 |
|---|---|
| `FunctionCall { args: String }` (base64) | `args: Vec<u8>`, the raw argument bytes: `serde_json::from_slice(&args)` for JSON args |
| `DeterministicStateInit { data: BTreeMap<String, String> }` | `data: BTreeMap<Vec<u8>, Vec<u8>>` |
| `UniversalStateInit { state_init: String }` | `state_init: Vec<u8>` |
| `DeployContract { code: String }`, same for `DeployGlobalContract` and `DeployGlobalContractByAccountId` (base64 of the code hash) | `code_hash: CryptoHash` |
| `ActionView::deploy_code_hash()` returning `Option<Result<CryptoHash, _>>` | `Option<CryptoHash>` |
| `ActionView::function_call(name, base64_args, gas, deposit)` | `function_call(name, args_bytes, gas, deposit)`: pass the raw bytes, such as `br#"{"text":"hi"}"#.to_vec()` |
| `ActionViewConversionError::InvalidBase64`, `InvalidCodeHash` | Removed: a malformed field now fails deserialization, so `Action::try_from(view)` can't hit them |

# Upgrading from near-kit 0.30 to 0.31

**`checked()` returns a `CheckedOutcome`.**
`FinalExecutionOutcome::checked()` now returns
`Result<CheckedOutcome, OutcomeError>` instead of
`Result<FinalExecutionOutcome, OutcomeError>`. `FinalExecutionOutcome` is
`#[must_use]`, so a helper that checked an outcome and returned it still
warned at every call site that dropped its result. `CheckedOutcome` isn't
`#[must_use]`: return `near_kit::rpc::CheckedOutcome` from such a helper and
`helper().await?;` no longer warns.

Method calls still work through `Deref`: `outcome.logs()`,
`.events(..)`, `.json()`, `.receipt_failures()` and field reads such as
`outcome.receipts_outcome.len()` are unchanged. Where you need the
`FinalExecutionOutcome` itself, to pass it to a function or store it in a
field of that type, or to move a field out
(`for r in outcome.receipts_outcome`), use `.into_inner()` or `.into()`.
The check is the same as before: it reads the top-level status only, so
check `receipt_failures()` for a relayed transaction or a token
`transfer_call`.

# Upgrading from near-kit 0.20.1 to 0.30

## What changed and why

This release is a clean break with no deprecated aliases. `Near` only reads;
`near.with_signer(signer)` returns a `SigningNear` that sends a receiver plus
`Action` values. Arguments are typed (`AccountId`, `NearToken`, `Gas`), and
`account!("..")` checks a literal at compile time. The protocol types moved
into `near-kit-primitives`, re-exported at the same `near_kit::` paths. Each
layer has its own error type that converts into `near_kit::Error` with `?`.
The [guide](https://docs.rs/near-kit/latest/near_kit/guide/index.html)
explains the model.

You can adopt 0.30 as a plain version bump: update your call sites to the
new client API (reads on `Near`, sends on `SigningNear`; the table below maps
each removed method) and stop there. The `Viewer` and `TxSender` traits and
`#[contract]` typed clients are optional and can come later. If you already
have `#[contract]` traits, a method with one parameter now sends it by name,
with no compile error: check each one, and add `#[args]` where the parameter
is the whole argument object (see
[One parameter is sent by name](#one-parameter-is-sent-by-name)).

## Where did this go?

The compiler reports a removed method as ``no method named `x` found`` with no
hint where it went. Look it up here; the sections below have the details. In
the right-hand column `near` is a `Near`, `alice` a `SigningNear`, and
`block` anything that converts into a `BlockReference` (a `Finality`, a block
height, a block hash or a `SyncCheckpoint`).

Some behavior changed without a compile error: sends wait for `Final` by
default, cached nonces are shared per chain, an Ed25519 secret key prints in
its 64-byte form, some RPC errors are no longer retried, and a `#[contract]`
method with one parameter sends it by name
([below](#one-parameter-is-sent-by-name)). The sections after the table
cover each one.

### Clients

| 0.20.1 | This release |
|---|---|
| `Near` (reads and, with a signer, sends) | `Near` reads; `SigningNear` reads and sends |
| `Near::with_signer(s) -> Near` | `near.with_signer(s) -> SigningNear` |
| `NearBuilder::credentials(key, id)`, `NearBuilder::signer(s)` | `near.with_signer(InMemorySigner::new(id, key.parse()?))` after `build()` |
| `Near::from_env()` | `SigningNear::from_env()`; with a URL in `NEAR_NETWORK` it also needs `NEAR_CHAIN_ID` |
| `Near::from_rpc(rpc, chain_id)` | `Near::custom(url, chain_id).transport(t).retry_config(c).build()` |
| `NearBuilder::chain_id(id)` | `Near::custom(url, id)`; a preset's chain ID is fixed, and `near.chain_id()` reads it |
| `NearBuilder::http_client(client)` | `.transport(ReqwestTransport::with_client(client))`, with `client` built from `near_kit::reqwest`; for an API key in its default headers, `Near::custom(RpcEndpoint::new(url).bearer(key), id)` sends it to that endpoint only (see [Several RPC endpoints](#several-rpc-endpoints)) |
| `Near::sandbox(&sandbox)`, `rpc::SandboxNetwork` | `sandbox.root_account()` |
| `Near::account_id()`, `Near::try_account_id()` | `alice.account_id()`; a `Near` has no account |
| `Near::signer()`, `Near::public_key()` | `alice.signer()`, `alice.signer().public_key()` |
| `Near::rpc_url()` | `near.rpc().url()` |
| `Near::from(builder)`, `builder.into()` | `builder.build()` |
| `Near::max_nonce_retries(n)` | `NearBuilder::max_nonce_retries(n)` before `build()`, or `alice.clone().max_nonce_retries(n)` |
| `Near::sign_message(params)` | `alice.signer().key().sign_nep413(alice.account_id(), &params).await?`: the signer's key, signing as the account (see [keys](https://docs.rs/near-kit/latest/near_kit/guide/keys/index.html#signing-a-nep-413-message)) |
| `Near::send(&signed)` | `near.send_signed(&signed)` |
| `Near::balance`, `account_exists`, `view`, `tx_status`, `contract`, `chain_id`, `rpc` called on a signing client | Still on `Near`; from a `SigningNear`, `alice.near().balance(id)` and so on. `alice.contract::<T>(id)` stays. |
| `Near::with_signer(s)` on a client that already had a signer | `alice.with_signer(s)`, which keeps `alice`'s wait level and nonce retries (`alice.near().with_signer(s)` waits for `Final`) |

### Sending transactions

| 0.20.1 | This release |
|---|---|
| `Near::transaction(rx)`, `TransactionBuilder` | `alice.transaction(rx)`, a `Tx` |
| `Near::transfer(id, amount)` | `alice.transaction(id).add_action(Action::transfer(amount))` |
| `Near::call(id, m)` | `alice.transaction(id).add_action(FunctionCall::new(m))`, or a typed contract client |
| `Near::deploy(wasm)`, `Near::publish(code, mode)`, `Near::deploy_from(id)`, `Near::add_full_access_key(pk)`, `Near::delete_key(pk)` | `alice.transaction(alice.account_id()).add_action(Action::deploy_contract(wasm))`, and `Action::publish`, `Action::deploy_from`, `Action::add_full_access_key`, `Action::delete_key` |
| `Near::state_init(si, deposit)` | `alice.transaction(derive_deterministic_account_id(&si)).add_action(Action::state_init(si, deposit))`, with `protocol::derive_deterministic_account_id` (see Platforms and features for why not `si.derive_account_id()`) |
| `Near::universal_state_init(usi, deposit)` | `alice.transaction(usi.derive_account_id()).add_action(Action::universal_state_init(usi, deposit))` for a typed `UniversalStateInit`; for a `RawStateInit`, `raw.try_derive_account_id()` returns a `StateInitError`, which doesn't convert into `Error` |
| `TransactionBuilder::create_account()`, `transfer`, `deploy`, `add_full_access_key`, `add_function_call_key`, `delete_key`, `delete_account`, `stake`, `publish`, `deploy_from`, `state_init`, `universal_state_init` | `Tx::add_action(Action::create_account())` and so on: one `Action::*` constructor per helper (`deploy` is `Action::deploy_contract`) |
| `TransactionBuilder::call(m)`, `CallBuilder` (`args`, `args_borsh`, `args_raw`, `gas`, `deposit`) | `add_action(FunctionCall::new(m).args(a).gas(g).deposit(d))` |
| `near.call(id, m)` or `CallBuilder` without `.args(..)` sent empty bytes | `FunctionCall::new(m)` sends `{}`, as a `#[contract]` call without arguments always did; a `#[contract(borsh)]` call without arguments still sends nothing. For empty bytes, `.args_raw(Vec::new())` |
| `CallBuilder::finish()` | Not needed: `add_action` returns the `Tx` |
| `CallBuilder::into_call()` | Build the `FunctionCall` directly; from a typed `Call`, `FunctionCall::from(call)` |
| `CallBuilder::into_action()` | `function_call.into_action()?`, or `FunctionCall::from(call).into_action()?` |
| `TransactionBuilder::add_actions(iter)` | `add_action` in a loop, or `TxSender::send(&alice, rx, actions)` |
| `TransactionBuilder::send()`, `CallBuilder::send()`, `TransactionSend` | `.await` the `Tx` |
| `TransactionBuilder::wait_until::<W>()`, `TransactionSend::wait_until::<W>()` | `alice.transaction(rx).add_action(a).wait_until::<W>()` for one transaction, `alice.wait_until::<W>()` for every send |
| `TransactionBuilder::max_nonce_retries(n)`, `TransactionSend::max_nonce_retries(n)` | `alice.clone().max_nonce_retries(n).transaction(rx)`: the clone shares `alice`'s connection and signer, and `alice` keeps its own limit (see [nonces](https://docs.rs/near-kit/latest/near_kit/guide/nonces/index.html)) |
| `TransactionBuilder::sign_with(other)` | `alice.with_signer(other).transaction(rx)` |
| `TransactionBuilder::sign()` | `alice.sign(rx, actions).await?` |
| `TransactionBuilder::build()`, `build_offline(..)`, `sign_offline(..)`, `into_parts()` | Keep the receiver and `Vec<Action>` yourself; `Transaction::new(signer_id, public_key, nonce, receiver_id, block_hash, actions).sign(&secret_key)` |
| `Action::deploy_from_hash(hash)`, `Action::deploy_from_account(id)` | `Action::deploy_from(hash)`, `Action::deploy_from(id)` |
| `Transaction::complete(sig)`, `TransactionV1::complete(sig)` | `into_signed(sig)` |

### Meta-transactions

| 0.20.1 | This release |
|---|---|
| `TransactionBuilder::delegate(opts)` | `alice.sign_delegate(rx, actions, opts).await?` |
| `DelegateResult` (`signed_delegate_action`, `payload`, `sender_id()`, `receiver_id()`, `to_bytes()`) | `sign_delegate` returns the `SignedDelegateAction`, which has `sender_id()`, `receiver_id()`, `to_bytes()` and `to_base64()` (the old `payload`) |
| `DelegateOptions::with_offset(n)`, `DelegateOptions::with_max_height(h)` | `DelegateOptions { block_height_offset: Some(n), ..Default::default() }`, `max_block_height: Some(h)` |
| `TransactionBuilder::signed_delegate_action(signed)` | `relayer.transaction(signed.sender_id()).add_action(Action::delegate(signed))` |
| `DelegateAction::sign(sig)`, `VersionedDelegateActionPayload::sign(sig)` | `into_signed(sig)` |
| `protocol::DELEGATE_ACTION_PREFIX`, `protocol::DELEGATE_V2_ACTION_PREFIX` | Crate-private (2^30 + 366 and 2^30 + 611); `DelegateAction::serialize_for_signing()` and `VersionedDelegateActionPayload::serialize_for_signing()` prepend them |
| `protocol::DelegateDecodeError` | `protocol::DecodeDelegateError`, now `#[non_exhaustive]` (a `match` needs a `_` arm); `Base64` holds the message as a `String` |
| `DelegateActionView::actions`, `DelegateActionV2View::actions` as `Vec<ActionView>` | `Vec<Action>` |

### Reads and blocks

| 0.20.1 | This release |
|---|---|
| `.at_block(h)`, `.at_block_hash(hash)`, `.finality(f)`, `.block_reference(r)` on `ViewCall`, `ViewCallBorsh`, `BalanceQuery`, `AccountExistsQuery` and the query builders below | `.at(h)`, `.at(hash)`, `.at(f)`, `.at(r)` |
| `BlockReference::at_height(h)`, `at_hash(hash)`, `final_()`, `near_final()`, `optimistic()` | Pass `h`, `hash` or `Finality::Final` to `.at(..)` or an `RpcClient` read; `BlockReference::from(h)` where a value is needed |
| `BlockReference::genesis()`, `BlockReference::earliest_available()` | `SyncCheckpoint::Genesis`, `SyncCheckpoint::EarliestAvailable` |
| `BlockReference::to_rpc_params()` | Removed; `RpcClient` builds the params |
| `ViewCall<T>`, `ViewCallBorsh<T>` | `View<C, T>` (crate root) |
| `ViewCall::borsh()` | `View::<_, T>::borsh(near.clone(), id, m)` |
| `near.view(id, m)` without `.args(..)` sent empty bytes | It sends `{}`, as a `#[contract]` view without arguments always did, so a method whose parameters are all `Option` parses it. `View::borsh` still sends nothing. For empty bytes, `.args_raw(Vec::new())` |
| `Near::account(id)`, `AccountQuery` | `near.rpc().view_account(&id, block)` |
| `Near::access_keys(id)`, `AccessKeysQuery`, `AccessKeysQuery::page(..)` | `near.rpc().view_access_key_list(&id, block)`, `view_access_key_list_page(..)` |
| `Near::contract_code(id)`, `ContractCodeQuery`, `ContractCodeQuery::exists()` | `near.rpc().view_code(&id, block)`; for `exists`, treat `RpcError::ContractNotDeployed` and `RpcError::AccountNotFound` as `false` |
| `Near::global_contract(id)`, `GlobalContractQuery`, `GlobalContractQuery::exists()` | `near.rpc().view_global_contract_code(id, block)`; for `exists`, treat `RpcError::GlobalContractNotFound` as `false` |
| `Near::validators()` | `near.rpc().validators(None)` |
| `ViewFunctionResult::as_string()` | `ViewFunctionResult::text()` |
| `GasPrice::as_u128()` | `gas_price.gas_price.as_yoctonear()` |
| `rpc::LightClientBlockView`, `LightClientBlockLiteView`, `BlockHeaderInnerLiteView`, `StateChangeWithCauseView`, `StateChangeCauseView`, `StateChangeValueView` | Removed: no method returned them. Use `near.rpc().request::<_, serde_json::Value>(method, params)` or your own serde type |
| `rpc::ValidatorStakeView` (an enum with one `V1` variant: `into_v1()`, `account_id()`, `stake()`), `rpc::ValidatorStakeViewV1` | `rpc::ValidatorStakeView`, now the struct: read `.account_id`, `.public_key` and `.stake` |
| `ChunkHeaderView::proposed_split: Option<Option<TrieSplit>>` | `Option<TrieSplit>`: the inner `None` never occurred (a JSON `null` decoded as the outer `None`) |
| `rpc::TxExecutionStatus::is_executed()`, `is_block_final()`, `is_final()` | `matches!(s, ExecutedOptimistic \| Executed \| Final)`, `matches!(s, IncludedFinal \| Executed \| Final)`, `s == TxExecutionStatus::Final` |
| `PartialOrd for rpc::TxExecutionStatus` (`<`, `partial_cmp`) | `matches!` on the levels you accept, as in the row above |
| `ViewFunctionResult::bytes()` | The `result` field: `&view.result` |
| `ViewFunctionResult { result, logs, block_height, block_hash }` (a struct literal) | `ViewFunctionResult::new(result, block_height, block_hash).with_logs(logs)`: the struct is `#[non_exhaustive]`; its fields stay readable |
| `ViewStateAllResult::into_values()` | The `values` field: `all.values` |
| `Deref<Target = [StateItem]>` for `ViewStateAllResult` (`all.len()`, `all.iter()`, `all[0]`) | The `values` field: `all.values.len()`, `all.values[0]`; `for item in &all` still works |
| `AccountState::is_initialized()` | `view.state == AccountState::Initialized` |
| `ExecutionStatus::success_value()` | `match status { ExecutionStatus::SuccessValue(v) => Some(v), _ => None }` |
| `FinalExecutionStatus::default()` | `FinalExecutionStatus::NotStarted` |
| A struct literal of a type read from the node (`AccountView { .. }`, `FinalExecutionOutcome { .. }`, `ExecutionOutcome { .. }`, `StatusResponse { .. }` and every other `rpc::*View`, response and outcome struct; error E0639), or a pattern that names all its fields | These structs are `#[non_exhaustive]`, so nearcore can add a field in a patch release; their fields stay readable. Build a test fixture from the node's JSON, `serde_json::from_value::<AccountView>(json!({ .. }))?`; `ViewStateAllResult::new(values, block_height, block_hash)`, `SendTxResponse::new(transaction_hash, sender_id, outcome)` and `AccountBalance::from(view)` build the three that aren't decoded from JSON. A pattern needs `..` |
| `rpc::STORAGE_AMOUNT_PER_BYTE` (a `u128` of yoctoNEAR) | A `NearToken`: `STORAGE_AMOUNT_PER_BYTE.saturating_mul(u128::from(bytes))` for a cost, `.as_yoctonear()` for the `u128` |

### RPC client

| 0.20.1 | This release |
|---|---|
| `RpcClient::call(method, params)` | `RpcClient::request(method, params)` |
| `RpcClient::genesis_config()` | `rpc.request::<_, serde_json::Value>("genesis_config", serde_json::json!([]))` |
| `RpcClient::block_effects(block)`, `RpcClient::maintenance_windows(id)`, `rpc::BlockEffects`, `rpc::StateChangeKindView`, `rpc::MaintenanceWindow` | `rpc.request::<_, serde_json::Value>("block_effects", serde_json::json!({ "block_id": hash }))` (or `{ "finality": "final" }`), `rpc.request::<_, serde_json::Value>("maintenance_windows", serde_json::json!({ "account_id": id }))`, or your own serde type in place of `Value` |
| `RpcClient::new(url)`, `RpcClient::with_transport_and_retry_config(url, t, c)`, `Near::custom(url, id)` taking `impl Into<String>` | They take `impl Into<RpcEndpoint>`; `&str`, `String` and `&String` still work. A value of a generic `impl Into<String>` type needs `.into()` to a `String` first |
| `RpcClient::with_retry_config(url, c)` | `RpcClient::new(url).retry_config(c)`, which keeps the default transport, or `Near::custom(url, id).retry_config(c)`; with a custom transport, `RpcClient::with_transport_and_retry_config(url, t, c)` |
| `RpcClient::view_global_contract_code(&id, block)` | `view_global_contract_code(id.clone(), block)`: it takes `impl Into<GlobalContractId>` (a `GlobalContractId`, `AccountId` or `CryptoHash` by value), and a `&GlobalContractId` doesn't convert |
| `RpcClient::sandbox_fast_forward(n)`, `RpcClient::sandbox_patch_state(records)` | `sandbox.fast_forward(n)`, `sandbox.patch_state(records)`; for a sandbox node you started yourself, `near_kit_sandbox::fast_forward(&rpc, n)`, `near_kit_sandbox::patch_state(&rpc, records)` (sends the patch twice, as 0.20.1 did) |
| `TransportResponse { status, body }` (a struct literal in a custom `RpcTransport`, error E0639) | `TransportResponse::new(status, body)`: the struct is `#[non_exhaustive]`; its fields stay readable |
| `RpcClient::DEFAULT_VIEW_STATE_PAGE_SIZE`, `RpcClient::DEFAULT_VIEW_ACCESS_KEYS_PAGE_SIZE` | Crate-private (10,000 and 100) |
| `rpc::RawTransactionResponse` (hidden) | `rpc::RpcTransactionResponse`, documented; `send_tx` and `tx_status` return it |
| `rpc.call::<_, Receipt>("EXPERIMENTAL_receipt", ..)` (no typed method) | `rpc.receipt(&receipt_id)`, returning `rpc::Receipt`; a receipt the node doesn't know (or has garbage-collected) is `RpcError::ReceiptNotFound`, not retried |

### Typed arguments

| 0.20.1 | This release |
|---|---|
| `protocol::TryIntoAccountId` (`"alice.near"`, `String`) | `impl Into<AccountId>` (`AccountId`, `&AccountId`, `&AccountIdRef`): `account!("alice.near")` for a literal, `"alice.near".parse::<AccountId>()?` at run time |
| `protocol::IntoNearToken` (`"5 NEAR"`) | `NearToken`: `NearToken::from_near(5)`, or `"5 NEAR".parse()?` |
| `protocol::IntoGas` (`"30 Tgas"`) | `Gas`: `Gas::from_tgas(30)`, or `"30 Tgas".parse()?` |
| `protocol::TryIntoGlobalContractId` | `impl Into<GlobalContractId>`: an `AccountId`, a `CryptoHash` or a `GlobalContractId` |
| `protocol::ParseGasError`, `protocol::ParseAmountError`, `Error::ParseGas`, `Error::ParseAmount` | Removed |

The same goes for every method that took one of these: the `Near` reads,
`FunctionCall::gas`/`deposit`, the signer constructors and loaders, the token
clients and near-kit-sandbox. `RpcClient` reads take `&AccountIdRef` and
`impl Into<BlockReference>` (see [Reads](#reads)).

### Contracts and tokens

| 0.20.1 | This release |
|---|---|
| `ContractClient`, `ContractClient::new(near, id)`, `<Name>Client::new(near, id)` (generated by `#[contract]`), `Contract::Client: ContractClient` | `Contract::Client<C>`, `Contract::client(backend, id)`; for a generated client, `near.contract::<Name>(id)` (`alice.contract::<Name>(id)` to send calls) or `Name::client(near, id)` (with `near_kit::Contract` imported) |
| A contract client exposed only `contract_id()`, so code that needed the backend took it as a second parameter | Every contract client (generated, `FungibleTokenClient`, `NonFungibleTokenClient`) also has `backend()` and `into_parts()`, which returns `(backend, contract_id)` |
| `near_kit::{call, json, borsh}` attribute re-exports | Removed: `#[contract]` reads the markers itself |
| `#[contract]` method with one parameter `args: Args`, sent as the whole argument object | Sent by name, `{"args": ..}`, with no compile error; `#[args] args: Args` keeps the whole object (see [below](#one-parameter-is-sent-by-name)) |
| `#[contract]` method with several parameters (a compile error) | Each parameter sent by name, as near-sdk encodes them |
| No JSON wrapper types: a contract's `U128`/`U64` passed as `String`, or a wrapper of your own | `near_kit::json_types::{U64, I64, U128, I128, Base64VecU8}`, near-sdk's own types re-exported from `near-sdk-core` (decimal strings and standard base64 in JSON, the inner value in Borsh), so `amount: U128` copies from the contract unchanged and a value passes between near-sdk and near-kit code as is (see [below](#json-wrapper-types-are-near-sdks)) |
| `standards::FungibleToken`, `standards::NonFungibleToken` (the clients) | `FungibleTokenClient<C = Near>`, `NonFungibleTokenClient<C = Near>`; `FungibleToken` and `NonFungibleToken` are now `Contract` markers |
| `Near::ft(id)`, `Near::nft(id)` | `near.contract::<FungibleToken>(id)`, `near.contract::<NonFungibleToken>(id)` |
| `FungibleToken::contract_id`, `is_registered`, `metadata`, `storage_balance_bounds`, `storage_balance_of`, `storage_deposit`, `transfer`, `transfer_call` | Same methods on `FungibleTokenClient<C>`; `transfer` takes a memo `Option` |
| `FungibleToken::transfer(to, amount)`, `transfer_call(to, amount, msg)` with `amount: impl Into<u128>` | `amount: u128`, so an integer literal needs no `_u128` suffix; pass a smaller integer type with `.into()` |
| `FungibleToken::balance_of`, `FungibleToken::total_supply` returning `FtAmount` | Same methods, returning `u128` |
| `FungibleToken::transfer_with_memo(to, amount, memo)`, `NonFungibleToken::transfer_with_memo(..)` | `transfer(to, amount, Some(memo))` |
| `NonFungibleToken::contract_id`, `metadata`, `token`, `tokens_for_owner`, `supply_for_owner`, `total_supply`, `transfer`, `transfer_call`, `transfer_with_approval` | Same methods on `NonFungibleTokenClient<C>`; `transfer` takes a memo `Option` |
| `FungibleToken::with_signer(s)`, `NonFungibleToken::with_signer(s)` | `near.with_signer(s).contract::<FungibleToken>(id)` |
| `<Name>Client::with_signer(s)` (generated by `#[contract]`) | `near.with_signer(s).contract::<Name>(id)`; from an existing client, `client.backend().with_signer(s).contract::<Name>(client.contract_id())`. The result is a `<Name>Client<SigningNear>`: a field or return type written as plain `<Name>Client` is `<Name>Client<Near>`, which can't call |
| `FungibleToken::fmt`, `NonFungibleToken::fmt` (`Debug` on the clients) | `Debug` on `FungibleTokenClient`, `NonFungibleTokenClient` |
| `standards::FtAmount` (and `From<FtAmount> for u128`) | Removed: amounts are `u128`; format with `metadata().await?.decimals` |
| `standards::nep413::serialize_message(&params)` | `standards::nep413::hash_message(&params)` |
| `standards::nep413::NEP413_TAG` | Crate-private (2^31 + 413); `standards::nep413::hash_message(&params)` prepends it |

### Keys and signers

| 0.20.1 | This release |
|---|---|
| `InMemorySigner::new(id, "ed25519:...")?` | `InMemorySigner::new(id, "ed25519:...".parse()?)`: takes a `SecretKey`, can't fail |
| `InMemorySigner::from_secret_key(id, sk)?`, `InMemorySigner::from_parts(id, sk)` | `InMemorySigner::new(id, sk)` |
| `InMemorySigner::generate_implicit()` | `InMemorySigner::implicit(SecretKey::generate_ed25519())?` |
| `InMemorySigner::from_seed_phrase(id, phrase)`, `InMemorySigner::from_seed_phrase_with_path(id, phrase, path)` | `InMemorySigner::new(id, SecretKey::from_seed_phrase(KeyType::Ed25519, phrase, None, None)?)`, `Some(path)` for a path |
| `InMemorySigner::public_key()` (inherent, `&PublicKey`) | The `Signer` trait method (`PublicKey`); import `near_kit::signer::Signer` |
| `SecretKey::from_seed_phrase(phrase)`, `SecretKey::generate_with_seed_phrase()` | Same names, new arguments: `SecretKey::from_seed_phrase(KeyType::Ed25519, phrase, None, None)`, `SecretKey::generate_with_seed_phrase(KeyType::Ed25519, None)` (12 words). The two `None`s in `from_seed_phrase` are the default path `m/44'/397'/0'` and no passphrase, as before |
| `SecretKey::from_seed_phrase_with_path`, `SecretKey::from_seed_phrase_with_path_and_passphrase`, `SecretKey::ml_dsa65_from_seed_phrase`, `ml_dsa65_from_seed_phrase_with_path`, `ml_dsa65_from_seed_phrase_with_path_and_passphrase` | `SecretKey::from_seed_phrase(key_type, phrase, hd_path, passphrase)`, with `KeyType::Ed25519` or `KeyType::MlDsa65`; `None` for the default path or no passphrase |
| `SecretKey::generate_with_seed_phrase_words`, `generate_with_seed_phrase_custom`, `ml_dsa65_generate_with_seed_phrase`, `ml_dsa65_generate_with_seed_phrase_words`, `ml_dsa65_generate_with_seed_phrase_custom`, `signer::generate_seed_phrase` | `SecretKey::generate_with_seed_phrase(key_type, word_count)`; `None` words is 12 (Ed25519) or 24 (ML-DSA-65). For another path or a passphrase, derive again from the returned phrase |
| `signer::DEFAULT_HD_PATH`, `signer::DEFAULT_WORD_COUNT`, `signer::DEFAULT_ML_DSA_65_WORD_COUNT` | Removed; pass `None` |
| `RotatingSigner::from_key_strings(id, &keys)` | `RotatingSigner::new(id, keys.iter().map(\|k\| k.parse()).collect::<Result<_, _>>()?)` |
| `RotatingSigner::key_count()` | `public_keys().len()` |
| `RotatingSigner::signing_keys()` | Removed: `public_keys()` lists the keys, `into_per_key_signers()` gives a signer for each |
| `signer::EnvSigner` (`new()`, `from_env_vars(a, k)`) | `signer::from_env()`, `signer::from_env_vars(a, k)`, returning an `InMemorySigner` |
| `signer::FileSigner` (`new(network, id)`, `from_file(path, id)`) | `signer::from_credentials(network, id)`, `signer::from_credentials_file(path, id)` |
| `signer::KeyringSigner::new(network, id, "ed25519:...")` | `signer::from_keyring(network, id, &public_key)` with a parsed `PublicKey` |
| `.into_inner()` on those signers | Not needed: the loaders return the `InMemorySigner` |
| `PublicKeyHandle::full_pubkey()` | `PublicKeyHandle::as_full()` |
| `signer::SignerError` (exhaustive) | `#[non_exhaustive]`, with new `InvalidKey`, `NoKeys` and `MixedAccounts` variants |
| `PublicKey::ml_dsa65_from_bytes(bytes)` | `PublicKey::MlDsa65(bytes)` |
| `Signature::ed25519_from_bytes(b)`, `Signature::secp256k1_from_bytes(b)`, `Signature::ml_dsa65_from_bytes(b)` | `Signature::Ed25519(b)`, `Signature::Secp256k1(b)`, `Signature::MlDsa65(b)` |
| `KeyType::try_from(u8)` | Match the byte yourself; `key_type as u8` gives the tag |
| `KeyType::public_key_len()`, `KeyType::signature_len()` | Crate-private: public keys are 32 (Ed25519), 64 (secp256k1) and 1952 (ML-DSA-65) bytes, signatures 64, 65 and 3309 |
| `signer::ML_DSA_65_PUBLIC_KEY_LENGTH`, `ML_DSA_65_SEED_LENGTH`, `ML_DSA_65_SECRET_KEY_LENGTH`, `ML_DSA_65_SIGNATURE_LENGTH`, `ML_DSA_65_HASH_LENGTH` | Crate-private (1952, 32, 4032, 3309 and 32); the array types of `PublicKey::MlDsa65`, `PublicKeyHandle::MlDsa65Hash`, `Signature::MlDsa65`, `SecretKey::ml_dsa65_from_seed` and `SecretKey::to_ml_dsa65_expanded_bytes` carry them |

### Error variants

| 0.20.1 | This release |
|---|---|
| `Error::NoSigner` | Removed: sending from a `Near` is a compile error |
| `Error`, `KeyStoreError` (exhaustive) | `#[non_exhaustive]`: a `match` on either needs a `_` arm |
| `Error::InvalidTransaction(String)` | `Error::Validation(String)` for local checks before sending; `Error::Outcome(OutcomeError)` for an outcome with no usable result; `Error::Decode(DecodeTransactionError)` for a signed transaction that fails to decode |
| `Error::DelegateDecode` | `Error::DecodeDelegate`; `?` on `SignedDelegateAction::from_base64` converts into it |
| `Error::InvalidTransaction` text for a local check: `Invalid transaction: …` | `Error::Validation` text: `Refused before signing: …` |
| `TxExecutionError` text (also `failure_message()`): `ActionError: action #0: …`, `InvalidTxError: …` | `Action #0: …`, and the `InvalidTxError` text alone, as nearcore prints them |
| `FinalExecutionOutcome::result()` text for a failed action: `Invalid transaction: Action error: action #0: …` | `OutcomeError::ActionFailed` text: `Action #0: …` |
| `KeyStoreError::Io`, `Json`, `PathError`; `From<io::Error>` and `From<serde_json::Error>` for `KeyStoreError` (`?` in a loader of your own) | Removed: nothing returned them. In your own loader, map the error yourself, for example to `KeyStoreError::InvalidFormat(e.to_string())`, or return `near_kit::Error`, which `serde_json::Error` converts into with `?` (map an `io::Error` to `Error::Config`, as near-kit's loaders do) |
| `Error::is_invalid_tx()` | `matches!(e, Error::InvalidTx(_))` |
| `RpcError::is_account_not_found()`, `is_contract_not_deployed()`, `is_method_not_found()`, `is_contract_panic()`, `is_global_contract_not_found()` | Match the variant: `matches!(e, RpcError::AccountNotFound { .. })` and so on |
| `From<Infallible> for Error` | Removed |
| `RpcError::UnknownBlock`, `UnknownChunk`, `UnknownEpoch`, `UnknownReceipt` | `RpcError::BlockNotFound`, `ChunkNotFound`, `EpochNotFound`, `ReceiptNotFound` |
| `RpcError::RequestTimeout { .. }` | `RpcError::Timeout { .. }` |
| `RpcError::Timeout(u32)` | Removed: nothing returned it |
| `RpcError::InvalidTransaction { message, details }` | `RpcError::InvalidTxUnparsed { message, details }` |
| `RpcError::network(..)`, `RpcError::invalid_transaction(..)` | Crate-private; build the variant (`RpcError::Network { .. }`) in a custom transport |
| `ActionViewConversionError::InvalidBase64 { field, source: base64::DecodeError }` | `InvalidBase64 { field, message: String }`, with the same `Display` text |
| `protocol::UniversalStateInitError` | `protocol::StateInitError` (from near-global-contracts): same `Malformed` and `NonCanonical` variants, different `Display` text |

### Protocol types

| 0.20.1 | This release |
|---|---|
| `protocol::AccountIdRef` | `AccountIdRef` (crate root) |
| `protocol::RawStateInit` (near-kit's own) | Same path, now near-global-contracts' `RawStateInit` (base64 in JSON): `as_bytes()` → `as_ref()`, `into_bytes()` → `Vec::from(raw)`, `derive_account_id()` → `try_derive_account_id()?` |
| `protocol::StateInitExt` (`StateInit::by_hash(hash, data)`, `StateInit::by_publisher(id, data)`) | `StateInitV1::code(hash_or_id).with_data_entry(k, v).into()`, or `StateInit::V1(StateInitV1 { code: hash_or_id.into(), data })` |
| `protocol::MAX_NONCES_FOR_GAS_KEY` | `AccessKeyPermission::MAX_NONCES_FOR_GAS_KEY` |
| `CryptoHash::to_vec()`, `From<&CryptoHash> for [u8; 32]` | `hash.as_bytes().to_vec()`; `<[u8; 32]>::from(hash)` (`CryptoHash` is `Copy`) |
| `ChainId::default()` (mainnet) | `ChainId::mainnet()` |
| `ChainId::from_str(s)` (`s.parse::<ChainId>()`), `AsRef<str> for ChainId` | `ChainId::from(s)` or `ChainId::new(s)`; `chain_id.as_str()` |
| `AccessKeyPermission::function_call(rx, methods, allowance)`, `AccessKeyPermission::full_access()`, `AccessKey::function_call(..)` | `AccessKeyPermission::FunctionCall(FunctionCallPermission { allowance, receiver_id, method_names })`, `AccessKeyPermission::FullAccess`, `AccessKey { nonce: 0, permission }`; or `Action::add_function_call_key(..)` |
| `VersionedDelegateActionPayload::get_actions()` | `let VersionedDelegateActionPayload::V2(d) = payload else { .. };` (the enum is `#[non_exhaustive]`) then `d.actions.iter().cloned().map(Action::from)` |
| `NonDelegateAction::into_inner()`, `NonDelegateAction::try_from(action)` (`Error = ()`) | `Action::from(non_delegate)`; `NonDelegateAction::from_action(action)`, which returns an `Option` |
| `UniversalStateInit::from_raw_lenient(raw)` | `UniversalStateInit::from_raw(raw)`, which rejects a non-canonical encoding as nearcore does; to inspect such bytes, `borsh::from_slice::<UniversalStateInit>(raw.as_ref())` |
| `Transaction::get_hash_and_size()` | `tx.get_hash()`; `borsh::to_vec(&tx)?.len()` for the size |
| An exhaustive `match` on `Action`, `AccessKeyPermission`, `VersionedDelegateActionPayload`, `VersionedTransaction`, `TransactionNonce`, `NonceMode`, `KeyType`, `PublicKey`, `PublicKeyHandle`, `Signature`, the `rpc` view enums (`ActionView`, `AccessKeyPermissionView`, `AccountState`, `ExecutionStatus`, `FinalExecutionStatus`, `ReceiptContent`, ...), `TxExecutionError` or the nearcore error enums (`InvalidTxError`, `ActionErrorKind`, `ActionsValidationError`, `HostError`, ...), or on `ParseKeyError` or `ActionViewConversionError` (error E0004) | These enums are `#[non_exhaustive]`, so a new action, key type or nearcore error ships in a patch release: add a `_` arm. `TxExecutionStatus` stays exhaustive, so a `match` on wait levels still covers them all. A struct-like variant of a view or error enum needs `..` in a pattern (`InvalidTxError::InvalidNonce { tx_nonce, ak_nonce, .. }`, error E0638) and can't be built with a struct expression (E0639): decode it from the node's JSON with `serde_json::from_value` |
| `StorageError::MissingTrieValue(v)`: `v`'s type couldn't be named | `protocol::MissingTrieValue` and `protocol::MissingTrieValueContext` |

### Sandbox (near-kit-sandbox)

| 0.20.1 | This release |
|---|---|
| `SandboxConfig::shared()`, `SandboxConfig::fresh()`, `SandboxConfig::builder()` | `Sandbox::builder().shared()`, `Sandbox::builder().fresh()`, `Sandbox::builder()` |
| `Sandbox::client() -> Near` | `sandbox.root_account() -> SigningNear` |
| `Sandbox::rpc_url()` | `sandbox.root_account().near().rpc().url()` |
| `Sandbox::root_account_id()` | `sandbox.root_account().account_id()` |
| `Sandbox::chain_id()` | `sandbox.root_account().near().chain_id()` |
| `Sandbox::root_signer()` | `sandbox.root_account().signer().clone()` |
| `SandboxError::InvalidRootAccount`, `SandboxError::InvalidAccount` | Removed: account IDs are typed |
| `SandboxError::RootSigner` | Nothing; the root key is a valid constant |
| `SandboxError` (exhaustive) | `#[non_exhaustive]`: a `match` needs a `_` arm |
| `SandboxBuilder::root_account("x")`, `Sandbox::set_balance("x", amount)` | Take `impl Into<AccountId>`: `account!("x")` |
| `SANDBOX_ROOT_ACCOUNT: &str` | `&AccountIdRef` |

## Reads

`Near` keeps the reads that do more than forward one RPC call: `view`,
`balance`, `account_exists` and `tx_status`. For everything else, call the
`RpcClient` method through `near.rpc()`. Reads still default to
`BlockReference::default()`, which is `Final`, and every read builder picks a
block with one method, `.at(..)`.

`RpcClient` reads take the account as `&AccountIdRef` (so `&AccountId` and
`&account!(..)` both work) and the block as `impl Into<BlockReference>`. Pass
the value itself, such as `Finality::Final`. Writing `.into()` or
`Default::default()` there no longer compiles: with a generic parameter rustc
can't infer the target and reports "type annotations needed".

`near.view(..)` now returns a `View<Near, T>` whose error is
`ContractError<RpcError>`, not `Error`. `?` into `near_kit::Error` still works.
Code that matched on `Error` should match `ContractError::Backend(rpc_error)`
and `ContractError::Codec(codec_error)`, or call `.map_err(Error::from)` first.

```rust
// `height` is a recent block height: the default endpoints aren't archival.
let height = near.rpc().block(Finality::Final).await?.header.height;

// 0.20.1
let count: u64 = near.view("counter.testnet", "get_count").at_block(height).await?;
let read = near.view::<u64>("counter.testnet", "get_count").with_metadata().await?;
let account = near.account("alice.testnet").finality(Finality::Optimistic).await?;

// This release
let count: u64 = near.view(account!("counter.testnet"), "get_count").at(height).await?;
let read = near.view::<u64>(account!("counter.testnet"), "get_count").with_metadata().await?;
println!("{} at block {}", read.result, read.block_height);
let account = near
    .rpc()
    .view_account(&account!("alice.testnet"), Finality::Optimistic)
    .await?;
```

If your error enum wraps `near_kit::Error` with `#[from]`, a plain `?` on a
view no longer reaches it: `ContractError<RpcError>` to `Error` to your enum
is two conversions, and `?` does one. Convert first, or add the second `From`
once:

```rust
// MyError has a `Near(#[from] near_kit::Error)` variant.
let count: u64 = near
    .view(account!("counter.testnet"), "get_count")
    .await
    .map_err(near_kit::Error::from)?;

// Or, once, so a plain `?` works:
impl From<ContractError<RpcError>> for MyError {
    fn from(e: ContractError<RpcError>) -> Self {
        MyError::Near(e.into())
    }
}
```

A `View` is `Clone` when its backend is (`Near` is), so a poll can build
the view once and run a clone on every tick. `.fetch_raw()` runs it without
decoding and returns the bytes with the block they were read at;
`.decode(&bytes)` decodes them as `.await` would. The finality guide's
"Polling a view" decodes only when the result changes:

```rust
let view = near.view::<u64>(account!("counter.testnet"), "get_count");
let raw = view.clone().fetch_raw().await?;
let count = view.decode(&raw.result)?;
```

## Signing and sending

### A separate signing client

`near.with_signer(signer)` returns a `SigningNear`. It has no `Deref` to
`Near`: read through `alice.near()`, or take `impl AsRef<Near>` in a helper
that should accept either client. Typed contract views and token views
work on a `SigningNear` directly. `SigningNear::from_env()` replaces
`Near::from_env()` and fails unless both `NEAR_ACCOUNT_ID` and
`NEAR_PRIVATE_KEY` are set; build a `Near` for read-only use. When
`NEAR_NETWORK` is an RPC URL it also fails without `NEAR_CHAIN_ID` (0.20.1 used
the chain ID `"custom"`). To sign as another account with the same settings,
call `alice.with_signer(other)`: it keeps `alice`'s wait level and nonce
retries.

```rust
// 0.20.1
let near = Near::testnet().credentials("ed25519:...", "alice.testnet")?.build();
let balance = near.balance("alice.testnet").await?;

// This release
let near = Near::testnet().build();
let alice = near.with_signer(InMemorySigner::new(account!("alice.testnet"), "ed25519:...".parse()?));
let balance = alice.near().balance(alice.account_id()).await?;
```

### Transactions are a receiver plus actions

`SigningNear::transaction(receiver)` returns a `Tx`. `Tx::add_action` takes
anything that converts into an `Action`, including a `FunctionCall`, and
`.await` signs and sends. An argument-encoding error is returned from
`.await`, as before. The receiver is never filled in for you: a state init
sent to any account but the one it derives, or a delegate action sent to
anyone but its sender, fails with `Error::Validation` before signing.

```rust
// 0.20.1
near.transaction("sub.alice.testnet")
    .create_account()
    .transfer(NearToken::from_near(5))
    .add_full_access_key(key)
    .deploy(wasm)
    .call("new")
        .args(serde_json::json!({ "owner_id": "alice.testnet" }))
    .send()
    .await?;

// This release
use near_kit::protocol::Action;

alice
    .transaction(account!("sub.alice.testnet"))
    .add_action(Action::create_account())
    .add_action(Action::transfer(NearToken::from_near(5)))
    .add_action(Action::add_full_access_key(key))
    .add_action(Action::deploy_contract(wasm))
    .add_action(FunctionCall::new("new").args(serde_json::json!({ "owner_id": "alice.testnet" })))
    .await?
    .result()?;
```

A failed action is still `Ok(outcome)` with `outcome.is_failure()`; `Err`
means the transaction didn't run, or (after a timeout or a dropped
connection) that near-kit couldn't find out whether it did. `FinalExecutionOutcome` is now
`#[must_use]`, so a send whose outcome is dropped (`.await?;`) warns: check
`is_failure()` or `receipt_failures()`, or call `.result()?` to turn a failed
action into an `Err`. `.checked()?` makes the same check and keeps the
outcome, for reading its logs or receipts afterward; it is the counterpart of
near-api's and near-workspaces' `ExecutionFinalResult::into_result()`. For an
FT or NFT `transfer_call`, neither is enough: when the receiver's
`ft_on_transfer` or `nft_on_transfer` fails, the token's resolve callback
handles it and tries to refund the sender, so the transaction succeeds. The
refund can fall short (the receiver may have moved the tokens already), so
check the returned amount (or `bool` for NFTs), and `receipt_failures()` for
why the receiver failed.

### Wait levels: `Final` by default

The wait level is now part of the signing client's type, set once with
`.wait_until::<W>()`. `SigningNear` with no parameter is `SigningNear<Final>`.
One transaction can still pick its own: `Tx::wait_until::<W>()` after the
actions.
**The default changed from `ExecutedOptimistic` to `Final`**, for sends and for
`near.send_signed(..)`. This is not a compile error. Sends take longer, and a
default (final) read afterwards sees the write. To keep the 0.20.1 behavior,
use `.wait_until::<ExecutedOptimistic>()`. See
[finality](https://docs.rs/near-kit/latest/near_kit/guide/finality/index.html).

```rust
// 0.20.1
let response = near
    .transfer("bob.testnet", NearToken::from_near(1))
    .send()
    .wait_until::<Included>()
    .await?;

// This release: for one transaction
let response = alice
    .transaction(account!("bob.testnet"))
    .add_action(Action::transfer(NearToken::from_near(1)))
    .wait_until::<Included>()
    .await?;

// or for every transaction from a client
let alice_fast = alice.wait_until::<Included>();
```

A type of yours that held a `Near` to both view and send should hold a
`SigningNear<W>`, which is both `Viewer` and `TxSender`. If some instances
only ever viewed (built with no signer), give those a `Near` instead: it's
`Viewer` only, has no wait level, and reads at whatever block you pass. Split
your impls the same way: view-only ones for `MyWrapper<Near>`, and viewing
and sending ones for `MyWrapper<SigningNear<W>>`.

### Nonces

See [nonces](https://docs.rs/near-kit/latest/near_kit/guide/nonces/index.html)
for the full picture. What changed:

- **Cached nonces are shared per chain.** The cache is keyed by the chain's
  genesis hash, account and public key, not by RPC URL: each client asks its
  node for the genesis hash (`status`) before its first nonce. Every client
  for one network shares one sequence whatever its endpoint or chain ID, and
  two networks with one chain ID (two sandboxes) don't. A backend that
  answers `status` with "method not found" (code -32601) shares nonces by
  chain ID (`Near::custom`'s second argument), so keep passing the network's
  real one; any other `status` failure fails the send. A test transport that
  panics on methods it doesn't expect needs a `status` reply.
- **More rejections are retried.** `max_nonce_retries` (on `NearBuilder` for
  every `SigningNear` made from that `Near`, or on one `SigningNear`) covers
  `InvalidNonce`, `NonceTooLarge` and `Expired`. A `NonceTooLarge` rejection
  drops the cached nonce and retries from a fresh view. After `InvalidNonce`,
  the retry uses the higher of the reported nonce and the fresh access key
  view.
- **A universal account bootstrap is signed with `bootstrap_nonce + 1`** on
  every attempt, read from the account view rather than the cache.

### Helpers over a signing client

Extension traits implemented for `Near` move to `SigningNear`:

```rust
// 0.20.1
impl Wrap for Near {
    async fn wrap(&self, amount: NearToken) -> Result<(), Error> {
        self.call("wrap.testnet", "near_deposit").deposit(amount).await?;
        Ok(())
    }
}

// This release
impl Wrap for SigningNear {
    async fn wrap(&self, amount: NearToken) -> Result<(), Error> {
        self.transaction(account!("wrap.testnet"))
            .add_action(FunctionCall::new("near_deposit").deposit(amount))
            .await?
            .result()?;
        Ok(())
    }
}
```

## Contracts

### Typed contracts

`#[near_kit::contract]` generates `CounterClient<C = Near>`. Views need
`C: Viewer + Clone` and return a `View`; `#[call]` methods need
`C: TxSender + Clone` and return a `Call`. Both are at the crate root and take
`.at(..)` or `.gas(..)`/`.deposit(..)` before `.await`. Their error is
`ContractError<C::ViewError>` or `ContractError<C::SendError>`.
`near.contract::<Counter>(id)` gives a view-only client; build it from a
`SigningNear` to call. A call resolves to the backend's output, `W::Response`
for `SigningNear<W>` (a `FinalExecutionOutcome` at the default `Final`). For
another wait level, build the client from a re-leveled sender:
`alice.wait_until::<Included>().contract::<Counter>(id)`.

A call still starts from 30 Tgas and no deposit. `#[call(gas = .., deposit = ..)]`,
a compile error in 0.20.1, now sets a method's defaults (for example
`#[call(deposit = NearToken::from_yoctonear(1))]`), and `.gas(..)`/`.deposit(..)`
at the call site still override them.

```rust
// 0.20.1
let counter = near.contract::<Counter>("counter.testnet".parse::<AccountId>()?);
counter.add(AddArgs { value: 1 }).await?;

// This release, with `fn add(&mut self, #[args] args: AddArgs)` (see below)
let counter = alice.contract::<Counter>(account!("counter.testnet"));
counter.add(AddArgs { value: 1 }).gas(Gas::from_tgas(10)).await?.result()?;
let count = counter.get_count().at(Finality::Optimistic).await?;
```

#### One parameter is sent by name

A method's parameters are now the contract method's parameters, by name,
as near-sdk's `#[near]` and `#[ext_contract]` encode them. A method with
several parameters, a compile error in 0.20.1, sends a JSON object with a
key per parameter (or each parameter's Borsh encoding, in order). This
changes what a method with **one** parameter sends, with no compile error:
in 0.20.1 the value was the whole argument object, now it is the value of
a key named after the parameter. Mark the parameter `#[args]` to keep
sending it as the whole object. Borsh methods send the same bytes either
way.

```rust
#[derive(Serialize)]
pub struct AddArgs {
    pub value: u64,
}

#[near_kit::contract]
pub trait Counter {
    // 0.20.1 sent {"value":1}. This release sends {"args":{"value":1}}.
    #[call]
    fn add(&mut self, args: AddArgs);
}

// Keep the struct as the whole argument object: sends {"value":1}.
#[call]
fn add(&mut self, #[args] args: AddArgs);

// Or declare the contract's own parameter: `counter.add(1)` sends {"value":1}.
#[call]
fn add(&mut self, value: u64);
```

The macro now rejects declarations it used to compile into something wrong:

| 0.20.1 | This release |
|---|---|
| `#[call] fn m(&mut self) -> T` (return type ignored) | A compile error; remove the return type and decode the value with `outcome.json::<T>()` |
| Methods named `contract_id`, `backend`, `into_parts`, `client` or `clone`, including as raw identifiers | A compile error; rename them |
| An argument bound to `_` or a pattern (dropped: the method sent `{}`) | A compile error; name the parameter (`value: u64`, or `#[args] args: Args`) |
| An attribute on a parameter, such as `#[serde(rename = "..")] args: Args` (dropped) | A compile error for any attribute but `#[args]`. Mark the parameter `#[args]` to keep sending it as the whole object ([above](#one-parameter-is-sent-by-name)); to rename or reformat a value, put `#[serde(..)]` on the fields of the `#[args]` struct |
| `#[call]` given twice on one method | A compile error; keep one |
| Generic methods, lifetime parameters, `async fn` | A compile error; use `impl Trait` or a concrete type, drop `async` |
| `#[cfg]` / `#[cfg_attr]` on a method (ignored) | Applied to the generated client method and `FunctionCall` constructor; `#[call]`, `#[json]` or `#[borsh]` behind `#[cfg_attr]` is a compile error (declare the method twice, each under `#[cfg]`) |
| `fn r#type(&self)` sent the method name `r#type` | It sends `type` |
| Any method attribute other than doc comments, `#[cfg]`, `#[cfg_attr]`, `#[call]`, `#[json]` and `#[borsh]` (ignored), including near-sdk's `#[payable]`, `#[private]`, `#[init]`, `#[serializer(..)]`, `#[result_serializer(..)]`, `#[handle_result]` and generic ones such as `#[allow]` or `#[deprecated]` | A compile error; near-sdk's say what to write instead (`#[call(deposit = ..)]` for `#[payable]`, `#[borsh]` for the serializers, leaving `#[private]` and `#[init]` methods out of the trait) |

### JSON wrapper types are near-sdk's

`near_kit::json_types::{U64, I64, U128, I128, Base64VecU8}` (and the same
names in `near_kit_primitives::json_types`) are near-sdk's own types,
re-exported from `near-sdk-core`: `near_kit::json_types::U128` and
`near_sdk::json_types::U128` are one type. A crate shared by a contract and
its clients can hold them in its structs (`Vec<U128>`, `Option<U128>`), and
both sides use those values with no conversion. To use near-sdk in the same
build, it must be near-sdk 5.32.x: 5.27 to 5.31 pin an older
`near-sdk-core` and don't resolve with near-kit, and 5.26 and older have
their own `json_types`, a different type.

Coming from 0.20.1, which had no JSON wrapper types, you can skip this
table. It is for anyone who used a 0.30.0 release candidate from rc.5 to
rc.7: those had near-kit's own copies of these types, and the following
changed with no change to the JSON or Borsh:

| 0.30.0-rc.5 to rc.7 | This release |
|---|---|
| `Hash` on `U64`, `I64`, `U128` and `I128` (a `HashMap` key or `HashSet` item) | Gone: key on the inner value, `amount.0` |
| `Default`, `PartialOrd`, `Ord` and `Hash` on `Base64VecU8` | Gone: use the inner `Vec<u8>` (`bytes.0`), and `Base64VecU8(Vec::new())` for an empty one |
| Separate impls of your own trait for near-kit's and near-sdk's `U128` | A conflicting-impl error (E0119): keep one, since it is now one type |
| A bad value's JSON error read ``invalid number "ten": ..`` or ``invalid base64: ..`` | near-sdk's message: the parse error alone (`invalid digit found in string`), without the input or the prefix |

The integers keep `Copy`, `Default`, `Eq`, `Ord`, `Debug`, `From` both ways
and serde and Borsh; `Base64VecU8` keeps `Clone`, `Eq`, `Debug`,
`AsRef<[u8]>`, `From` both ways and serde and Borsh.

### Your own backend

Implement `Viewer`, `TxSender` or both, and typed contract clients, `View`,
`Call` and the token clients run on your type. Build the view result with
`ViewFunctionResult::new(bytes, block_height, block_hash)`. Both traits are
implemented for `&T`, `Box<T>` and `Arc<T>` (with `T: ?Sized`), so
`Arc<dyn MySender>` works once you implement `TxSender for dyn MySender`.
Awaiting a `View` or `Call` needs a `'static` backend; through a shorter
`&T` borrow, use `.with_metadata()` on a view and `.send()` on a call.

If you implemented `Viewer` against an earlier 0.30 release candidate:

| 0.30.0-rc.1 to rc.9 | This release |
|---|---|
| `fn view_function(&self, contract_id: &AccountId, method: &str, args: &[u8], block: BlockReference)` in a custom `Viewer` (error E0053) | `contract_id: &AccountIdRef` (crate root), as `RpcClient::view_function` takes it; `contract_id.to_owned()` gives an `AccountId`. Callers are unchanged: `&AccountId` derefs to `&AccountIdRef` |

### Fungible and non-fungible tokens

FT and NFT clients enter through the same door as any contract:
`near.contract::<FungibleToken>(id)` (import the markers from
`near_kit::standards`). `FungibleToken::client(backend, id)` builds one over
any backend; clones of a client share its metadata cache. `balance_of` and
`total_supply` return `u128` in the token's smallest unit and no longer read
the metadata first. A non-numeric `U128`/`U64` string from a token contract is
now `ContractError::Codec`, not an RPC error. See
[contracts and tokens](https://docs.rs/near-kit/latest/near_kit/guide/contracts_and_tokens/index.html).

```rust
// 0.20.1
near.ft("wrap.near".parse::<AccountId>()?)
    .transfer_with_memo("bob.near", 1_000_u128, "rent")
    .await?;

// This release
use near_kit::standards::FungibleToken;

alice
    .contract::<FungibleToken>(account!("wrap.near"))
    .transfer(account!("bob.near"), 1_000, Some("rent".to_owned()))
    .await?
    .result()?;
```

## Relayers and meta-transactions

`sign_delegate` replaces the builder's `delegate` and returns the
`SignedDelegateAction` itself. The relayer sends it to the delegate's sender;
any other receiver fails with `Error::Validation` before signing (nearcore
would reject it on chain, at the relayer's cost). See
[meta-transactions](https://docs.rs/near-kit/latest/near_kit/guide/meta_transactions/index.html).

```rust
// 0.20.1
let result = near
    .transaction("guestbook.testnet")
    .call("add_message")
        .args(serde_json::json!({ "text": "hi" }))
    .finish()
    .delegate(DelegateOptions::with_offset(200))
    .await?;
let payload = result.payload;

// This release: the user signs
let call = FunctionCall::new("add_message").args(serde_json::json!({ "text": "hi" }));
let signed = alice
    .sign_delegate(
        account!("guestbook.testnet"),
        vec![call.try_into()?],
        DelegateOptions { block_height_offset: Some(200), ..Default::default() },
    )
    .await?;
let payload = signed.to_base64();

// The relayer decodes and sends. A bad payload is `Error::DecodeDelegate`.
let signed = SignedDelegateAction::from_base64(&payload)?;
let outcome = relayer
    .transaction(signed.sender_id())
    .add_action(Action::delegate(signed))
    .await?;
// The relayer's transaction succeeds even when the user's call fails.
if let Some(error) = outcome.receipt_failures().next() {
    println!("inner action failed: {error}");
}
```

Behavior changes:

- **Delegate nonces come from the shared sequence.** Without
  `DelegateOptions::nonce`, `sign_delegate` takes the next nonce from the same
  cache `sign` and sends use (0.20.1 used the access key's nonce + 1). Two
  delegate actions signed before relaying, or one signed while a transaction
  from the same key is pending, no longer share a nonce. An explicit nonce
  still wins.
- **Retry policy belongs to the sender.** A relayer sets
  `relayer.clone().max_nonce_retries(n)` once instead of per transaction.
- **New relayer helpers.** `SignedDelegateAction::verify()` checks the
  signature against the delegate action's public key.
  `FinalExecutionOutcome::receipt_failures()` yields every failed receipt's
  `ActionError` in RPC order: for a relayed transaction `is_failure()` and
  `result()` can both look successful while the user's inner actions failed,
  and only `receipt_failures()` shows it.
- **A delegate's inner actions are `Action`s.** `DelegateActionView::actions`
  and `DelegateActionV2View::actions` are `Vec<Action>` (were
  `Vec<ActionView>`), because the node sends them in the protocol `Action`
  JSON. A relayed state init or `UseGlobalContract` used to be reported as
  "no execution outcome" although it ran; it now decodes. An inner
  `DeployContract` or `DeployGlobalContract` carries the WASM, not a hash.
- **`Action` has serde.** `Action` and its payload types implement
  `Serialize`/`Deserialize` in nearcore's JSON shape. Byte fields such as
  `DeployGlobalContractAction::code` are base64 strings in JSON (were arrays of
  numbers). `NonDelegateAction` rejects a nested delegate when deserializing.

## Keys and signers

The loader types are now functions; the tables above map each one. See
[keys](https://docs.rs/near-kit/latest/near_kit/guide/keys/index.html).

Key parsing and printing changed too, mostly without a compile error:

- **Ed25519 secret keys print in the 64-byte form.** `to_string()`,
  `Display` and serde give `ed25519:<base58(seed ‖ public key)>`, the form
  nearcore, near-cli-rs and neard key files read; 0.20.1 printed the 32-byte
  seed, which they reject. Both forms still parse, and `as_bytes()` still
  returns the 32-byte seed. Code that compares a key's string or JSON with a
  stored 32-byte form needs updating.
- **A 64-byte Ed25519 key is checked.** One whose public half isn't the one
  its seed derives fails to parse with the new
  `ParseKeyError::KeyPairMismatch`; 0.20.1 ignored the public half.
  Exhaustive matches on `ParseKeyError` need an arm for it.
- **More key forms load.** Secp256k1 parsing accepts near-api-js's 96-byte
  `secp256k1:<base58(secret ‖ public key)>` form (`KeyPairMismatch` if the
  halves disagree) and still prints the 32-byte secret. ML-DSA-65 parsing, and
  so `from_credentials`, `from_credentials_file`, `from_keyring` and
  `from_env`, accepts the 4032-byte expanded key nearcore and near-cli-rs
  write, as well as the 32-byte seed; 0.20.1 returned
  `ParseKeyError::InvalidLength`. The seed can't be recovered from an expanded
  key, so its `as_bytes()` and `to_string()` are the 4032-byte form. A
  malformed expanded key returns `InvalidFormat`, one whose parts don't belong
  to one key `KeyPairMismatch`.
- **Credentials files are checked.** `from_credentials` and
  `from_credentials_file` return `Error::Config` for a file whose
  `public_key` names a different key than its `private_key`.
- **Keyring lookups find near-cli-rs entries.** `from_keyring` looks up an
  ML-DSA-65 entry by its `ml-dsa-65-hash:` handle first (as near-cli-rs 0.31
  stores it), then by the full key.
- **NEP-413 messages from any key type read back.** `SignedMessage` and
  `AuthPayload` JSON signed with a secp256k1 or ML-DSA-65 key, and the
  prefixed signature near-cli-rs prints, now deserialize.

## Errors

Each layer returns its own error, and each converts into `near_kit::Error`
with `?`. See [errors](https://docs.rs/near-kit/latest/near_kit/guide/errors/index.html).

| API | Now returns |
|---|---|
| `SignedTransaction(V1)::from_bytes` / `from_base64` | `DecodeTransactionError` (becomes `Error::Decode`) |
| `SignedDelegateAction::from_bytes` / `from_base64`, `VersionedSignedDelegateAction::from_bytes` / `from_base64` | `DecodeDelegateError` (becomes `Error::DecodeDelegate`); `from_bytes` returned `borsh::io::Error` |
| `FinalExecutionOutcome::result` / `json` | `OutcomeError` (becomes `Error::InvalidTx`, `Error::Json` or `Error::Outcome`) |
| `FunctionCall::into_action`, `TryFrom<FunctionCall> for Action`, `TryFrom<FunctionCall> for FunctionCallAction` | `CodecError` |
| `InMemorySigner::implicit`, `SecretKey::from_seed_phrase` / `generate_with_seed_phrase`, `RotatingSigner::new` / `from_signers` | `SignerError` |
| Views and calls (`View`, `Call`, typed clients, token clients) | `ContractError<E>`: `Codec(CodecError)` or `Backend(E)` |

Two patterns need a change. A variant constructor passed to `map_err` needs
the conversion first: `.map_err(|e| MyError::Signer(e.into()))?`. A direct
match on the result matches the new type's variants (for example
`OutcomeError::InvalidTx` instead of `Error::InvalidTx`), or calls
`.map_err(near_kit::Error::from)` first. `ContractError<E>` implements
`std::error::Error` whenever `E` is `Debug + Display`, so `?` into `anyhow`
works.

### RPC errors and retries

- **Unknown transactions and receipt lookups have typed errors.**
  `RpcError::TransactionNotFound(hash)` (from `tx_status` at the default
  `Submitted` level), `RpcError::ShardNotTracked` and
  `RpcError::ReceiptToTx(ReceiptToTxError)` used to be a generic
  `RpcError::Rpc` with code `-32000` that was retried (about 3.5 s with the
  default `RetryConfig`) and reported `is_retryable() == true`. They are
  returned after one attempt and aren't retryable.
- **`RpcError::Rpc` has `cause` and `info` fields**: the node's error cause
  name and its details (`error.cause.info`, as raw JSON) when the response has
  them. A `-32000` server error is retried (and
  `is_retryable()`) only when it has no cause or one that clears with time
  (`NODE_IS_SYNCING`, `NO_NEW_BLOCKS`, `BUSY`, `NOT_CONFIRMED`,
  `CHUNK_NOT_CERTIFIED`); 0.20.1 retried every `-32000` error. Struct patterns
  and literals without `..` need the new fields.
- **Indexer causes are no longer retried.** A `-32000` error with an
  indexer's `DATA_UNAVAILABLE`, `INCOMPLETE_DATA`, `LIMIT_EXCEEDED` or
  `UNSUPPORTED` cause is returned after one attempt and isn't retryable;
  0.20.1 retried it. `BUSY` is still retried. Sent with HTTP status 408 or
  429, any of them comes back as a retryable `RpcError::Network` instead.
- **A node's `TIMEOUT_ERROR` is `RpcError::Timeout { .. }`**, 0.20.1's
  `RpcError::RequestTimeout`. It is still retried.

```rust
// 0.20.1
match err {
    RpcError::UnknownBlock(_) => { /* ... */ }
    RpcError::Rpc { code, message, .. } => println!("{code}: {message}"),
    _ => {}
}

// This release
match err {
    RpcError::BlockNotFound(_) => { /* ... */ }
    RpcError::TransactionNotFound(hash) => { /* ... */ }
    RpcError::Rpc { code, cause: Some(cause), .. } => println!("{code}: {cause}"),
    _ => {}
}
```

### Several RPC endpoints

A client can fail over between providers. near-api's
`NetworkConfig { rpc_endpoints, .. }` and
`RPCEndpoint::new(url).with_api_key(key)` map to a primary
`RpcEndpoint` plus `.fallback(..)`, tried in order:

```rust
// near-api
let network = NetworkConfig {
    rpc_endpoints: vec![
        RPCEndpoint::new(primary_url.parse()?).with_api_key(key),
        RPCEndpoint::mainnet(),
    ],
    ..NetworkConfig::mainnet()
};

// This release
use near_kit::rpc::RpcEndpoint;

let near = Near::custom(RpcEndpoint::new(primary_url).bearer(key), "mainnet")
    .fallback("https://free.rpc.fastnear.com")
    .build();
```

- **Failover happens inside the retry loop.** Every call starts at the
  primary. A retryable error, including a node that answers
  `NODE_IS_SYNCING` or `BUSY` with HTTP 200, moves on to the next endpoint
  at once; the `RetryConfig` delay comes only after every endpoint has
  failed, and `max_retries` counts those rounds. near-api instead retries
  each endpoint `retries` times before moving on. An error that isn't
  retryable, such as an unknown account, is returned without trying
  another endpoint.
- **Keys go on their endpoint.** `.bearer(key)` sends
  `Authorization: Bearer <key>` and `.header(name, value)` any other
  header, to that endpoint only. Default headers on a shared
  `reqwest::Client` reach every endpoint, fallbacks included.
- **A custom `RpcTransport` sends endpoint headers only if it implements
  `post_json_with_headers`.** Without it, a request to an endpoint with
  headers fails with a non-retryable `RpcError::Network`.

### Transaction outcomes

- **`ExecutionStatus::InvalidTx(InvalidTxError)` is new.** A transaction
  that was included in a chunk but rejected when the chunk was applied has an
  outcome with this status. It used to fail to decode and be reported as "no
  execution outcome"; sends now return `Error::InvalidTx` (and
  `FinalExecutionOutcome::result` returns `OutcomeError::InvalidTx`).
  Exhaustive matches on `ExecutionStatus` need an arm for it. `is_failure()`
  is true for it; `failure()` still returns only an `ActionError`.
- **An outcome that fails to decode is an error.** It used to read as
  `outcome: None`, surfacing as "no execution outcome" or as a
  `SendTxResponse` without an outcome. `RpcClient::send_tx`/`tx_status` now
  return `RpcError::Json`, and sends and `Near::tx_status` return it as
  `Error::Rpc`. `outcome` is `None` only when the node sent no outcome.

## Sandbox

`sandbox.patch_state(records)` replaces the `RpcClient` method. It still
sends the patch twice but no longer sleeps 100 ms afterwards, so poll for the
state you wrote, or use `sandbox.set_balance(..)`, which does. See
[testing](https://docs.rs/near-kit/latest/near_kit/guide/testing/index.html).

## Platforms and features

The feature names are unchanged. See
[platforms](https://docs.rs/near-kit/latest/near_kit/guide/platforms/index.html).

- **`near-kit-primitives`** holds the protocol types, signers, `Viewer` and
  `TxSender`, and (with its `contracts` feature) `#[contract]`. It has no RPC
  client or HTTP stack. near-kit re-exports it, so
  depend on it directly only if you want the types without the client, such as
  in a contract crate.
- **`contracts` without `rpc`** now generates the backend-generic
  `CounterClient<C>` as well as the offline `FunctionCall` constructors. With
  no `Near` to default to, name the backend: `CounterClient<MyBackend>`.
- **Write `MaybeSend` and `MaybeSync`** (crate root) instead of `Send` and
  `Sync` in bounds that forward to `Viewer` or `TxSender`. They mean `Send` and
  `Sync` everywhere except `wasm32-unknown-unknown`, where they require
  nothing, so the same code builds there.
- **Derive `0s` ids through near-kit.** near-global-contracts'
  `StateInit::derive_account_id` calls NEAR host functions when any crate in
  your workspace enables `near-sdk/unit-testing` (feature unification turns
  it on for every crate), and a test binary that links near-kit but not
  near-sdk then fails to link (`_keccak256` undefined). near-kit's
  `protocol::derive_deterministic_account_id(&state_init)`, which sends use,
  hashes in pure Rust and gives the same id; it needs no deposit.
- **`near-kit-macros` changed incompatibly** (`Client<C>`, reserved method
  names, the removed standalone `call`/`json`/`borsh` markers). Depend on
  near-kit or near-kit-primitives with `contracts` rather than on
  `near-kit-macros` directly.

## Upgrading from older versions

To upgrade from a release before 0.20.1, start with the
[MIGRATION.md at the `near-kit-v0.20.1` tag](https://github.com/r-near/near-kit-rs/blob/near-kit-v0.20.1/MIGRATION.md),
which covers the 0.18 and 0.19 upgrades, and the 0.20.0 entries in
[near-kit's CHANGELOG](crates/near-kit/CHANGELOG.md). Then follow this guide.
