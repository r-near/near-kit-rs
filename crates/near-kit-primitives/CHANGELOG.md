# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.36.0-rc.1](https://github.com/r-near/near-kit-rs/compare/near-kit-primitives-v0.35.0...near-kit-primitives-v0.36.0-rc.1) - 2026-12-15

### Added

- *(rpc)* [**breaking**] look up ML-DSA keys by handle in view_access_key and view_gas_key_nonces ([#490](https://github.com/r-near/near-kit-rs/pull/490))

## [0.35.0](https://github.com/r-near/near-kit-rs/compare/near-kit-primitives-v0.35.0-rc.5...near-kit-primitives-v0.35.0) - 2026-12-09

### Added

- [**breaking**] let views run with a nearcore 2.15 state init ([#481](https://github.com/r-near/near-kit-rs/pull/481))
- *(primitives)* [**breaking**] type the universal state init action's bytes as RawStateInit ([#482](https://github.com/r-near/near-kit-rs/pull/482))
- *(signer)* InMemorySigner::universal for a key's 0u account ([#483](https://github.com/r-near/near-kit-rs/pull/483))

### Fixed

- *(deps)* move off yanked serde 1.0.229 ([#485](https://github.com/r-near/near-kit-rs/pull/485))

### Other

- *(primitives)* derive the action's 0u id with near-global-contracts 0.3.6 ([#487](https://github.com/r-near/near-kit-rs/pull/487))

## [0.35.0-rc.5](https://github.com/r-near/near-kit-rs/compare/near-kit-primitives-v0.35.0-rc.4...near-kit-primitives-v0.35.0-rc.5) - 2026-12-07

### Added

- *(sandbox)* default to nearcore 2.15.0 ([#480](https://github.com/r-near/near-kit-rs/pull/480))

### Other

- prune redundant code comments ([#473](https://github.com/r-near/near-kit-rs/pull/473))

## [0.35.0-rc.4](https://github.com/r-near/near-kit-rs/compare/near-kit-primitives-v0.35.0-rc.3...near-kit-primitives-v0.35.0-rc.4) - 2026-12-03

### Added

- [**breaking**] decode access-key permissions a newer node adds as Unknown ([#465](https://github.com/r-near/near-kit-rs/pull/465))
- ML-DSA-65 on ml-dsa-lean 0.2.2, with hedged signing ([#461](https://github.com/r-near/near-kit-rs/pull/461), [#471](https://github.com/r-near/near-kit-rs/pull/471))

### Fixed

- [**breaking**] token clients decode NEP-181 supplies as u128 and stop caching metadata ([#469](https://github.com/r-near/near-kit-rs/pull/469))
- JSON-RPC null ids, nonce retries after chunk rejection, and other audit findings ([#468](https://github.com/r-near/near-kit-rs/pull/468))
- end access-key paging on a stalled cursor, and count no storage stake for zero-balance accounts ([#464](https://github.com/r-near/near-kit-rs/pull/464))

### Other

- [**breaking**] cut external-call orchestration, ChainId and duplicate types ([#470](https://github.com/r-near/near-kit-rs/pull/470))
- [**breaking**] NEP-413 verification in one call, with the timestamp nonce ([#466](https://github.com/r-near/near-kit-rs/pull/466))
- [**breaking**] one way to read accounts, configure the client and load signers ([#467](https://github.com/r-near/near-kit-rs/pull/467))
- [**breaking**] one credentials loader and one keyring reader ([#463](https://github.com/r-near/near-kit-rs/pull/463))

## [0.35.0-rc.3](https://github.com/r-near/near-kit-rs/compare/near-kit-primitives-v0.35.0-rc.2...near-kit-primitives-v0.35.0-rc.3) - 2026-12-03

### Added

- `Serialize` for the RPC views and execution outcomes (account and access-key views, call and state results, `FinalExecutionOutcome` with its receipts and outcomes, block, chunk and status views, and the nearcore error types), in nearcore 2.15's RPC JSON; the `rpc` module docs list where it differs from the node's
- `Serialize` for `Transaction` in nearcore's JSON for `TransactionV0`, and `Serialize`/`Deserialize` for `SignedTransaction` and `SignedTransactionV1` as base64 borsh, nearcore's serde for a signed transaction
- `signer::SignRequest`, `SigningBackend::sign_request` and `SigningKey::sign_request`: a backend can receive the whole transaction, delegate action or NEP-413 message instead of its hash, as a hardware wallet that shows what it signs needs. The default signs the hash with `sign`, so existing backends are unchanged

### Fixed

- `FinalExecutionOutcome::receipt_failures` no longer lists the gas refund that the protocol sends to an account the transaction deleted, which always fails with `AccountDoesNotExist`

## [0.35.0-rc.2](https://github.com/r-near/near-kit-rs/compare/near-kit-primitives-v0.35.0-rc.1...near-kit-primitives-v0.35.0-rc.2) - 2026-11-30

### Other

- [**breaking**] re-export near-global-contracts' UniversalStateInit and UniversalStateInitV1 ([#454](https://github.com/r-near/near-kit-rs/pull/454))

## [0.35.0-rc.1](https://github.com/r-near/near-kit-rs/compare/near-kit-primitives-v0.34.1...near-kit-primitives-v0.35.0-rc.1) - 2026-11-25

### Added

- [**breaking**] support nearcore 2.15 and NEP-667 external calls ([#449](https://github.com/r-near/near-kit-rs/pull/449))
- deprecate Action::delegate_v2, which nodes reject from protocol 87 ([#452](https://github.com/r-near/near-kit-rs/pull/452))

## [0.34.1](https://github.com/r-near/near-kit-rs/compare/near-kit-primitives-v0.34.0...near-kit-primitives-v0.34.1) - 2026-11-25

### Fixed

- `AccountView::has_contract` counts global contracts: an account using one by hash or by publisher account has a zero `code_hash`, and was reported as having no contract ([#450](https://github.com/r-near/near-kit-rs/pull/450))

## [0.34.0](https://github.com/r-near/near-kit-rs/compare/near-kit-primitives-v0.34.0-rc.1...near-kit-primitives-v0.34.0) - 2026-11-24

The stable release for near-kit 0.34, with no changes since 0.34.0-rc.1, which lists every change since 0.33.1.

## [0.34.0-rc.1](https://github.com/r-near/near-kit-rs/compare/near-kit-primitives-v0.33.1...near-kit-primitives-v0.34.0-rc.1) - 2026-11-20

Release candidate for 0.34, the one batch of breaking changes for this release. Upgrade notes are in [MIGRATION.md](https://github.com/r-near/near-kit-rs/blob/main/MIGRATION.md#upgrading-from-near-kit-033-to-034).

### Added

- [**breaking**] one Tx builder for every TxSender, typed errors through Call, and TxSender::chain_id as &str (0.34) ([#441](https://github.com/r-near/near-kit-rs/pull/441))

## [0.33.0](https://github.com/r-near/near-kit-rs/compare/near-kit-primitives-v0.32.0...near-kit-primitives-v0.33.0) - 2026-11-19

### Added

- [**breaking**] a TxSender's output names the transaction it sent and the sender names its chain, so code generic over any sender can poll what it sent ([#439](https://github.com/r-near/near-kit-rs/pull/439))

## [0.32.0](https://github.com/r-near/near-kit-rs/compare/near-kit-primitives-v0.31.1...near-kit-primitives-v0.32.0) - 2026-11-18

### Added

- [**breaking**] ActionView decodes its base64 fields, so function-call args and state-init data are bytes, as in nearcore ([#436](https://github.com/r-near/near-kit-rs/pull/436))

## [0.31.1](https://github.com/r-near/near-kit-rs/compare/near-kit-primitives-v0.31.0...near-kit-primitives-v0.31.1) - 2026-11-16

### Fixed

- #[contract] reports unencodable parameters and return types at the parameter or type, not the attribute ([#434](https://github.com/r-near/near-kit-rs/pull/434))

## [0.31.0](https://github.com/r-near/near-kit-rs/compare/near-kit-primitives-v0.30.1...near-kit-primitives-v0.31.0) - 2026-11-16

### Added

- [**breaking**] checked() returns a CheckedOutcome, so an outcome you've already checked doesn't warn as unused ([#430](https://github.com/r-near/near-kit-rs/pull/430))

## [0.30.1](https://github.com/r-near/near-kit-rs/compare/near-kit-primitives-v0.30.0...near-kit-primitives-v0.30.1) - 2026-11-16

### Added

- constructors for outcome and receipt types, so tests outside near-kit can build them again ([#429](https://github.com/r-near/near-kit-rs/pull/429))

## [0.30.0](https://github.com/r-near/near-kit-rs/compare/near-kit-primitives-v0.30.0-rc.9...near-kit-primitives-v0.30.0) - 2026-11-15

The first stable release of near-kit-primitives, the offline core of near-kit.
The 0.30.0-rc sections below list every change since it split out of near-kit.

### Added

- [**breaking**] mark node-produced types #[non_exhaustive], so nearcore additions can ship as patch releases ([#427](https://github.com/r-near/near-kit-rs/pull/427))

### Other

- point links at the latest docs, so stable readers don't land on the rc.5 guide ([#424](https://github.com/r-near/near-kit-rs/pull/424))

## [0.30.0-rc.9](https://github.com/r-near/near-kit-rs/compare/near-kit-primitives-v0.30.0-rc.8...near-kit-primitives-v0.30.0-rc.9) - 2026-11-13

### Added

- read NEP-297 events as typed values, so near-kit-only clients can check them ([#419](https://github.com/r-near/near-kit-rs/pull/419))

## [0.30.0-rc.8](https://github.com/r-near/near-kit-rs/compare/near-kit-primitives-v0.30.0-rc.7...near-kit-primitives-v0.30.0-rc.8) - 2026-11-13

### Added

- [**breaking**] near_kit::json_types are near-sdk's own types, so values pass between contracts and clients ([#414](https://github.com/r-near/near-kit-rs/pull/414))

### Other

- build NEP-297 events with near-sdk-core alone, so near-kit-only clients can check them ([#415](https://github.com/r-near/near-kit-rs/pull/415))

## [0.30.0-rc.7](https://github.com/r-near/near-kit-rs/compare/near-kit-primitives-v0.30.0-rc.6...near-kit-primitives-v0.30.0-rc.7) - 2026-11-06

### Added

- FinalExecutionOutcome::checked, so a failed action is an error and the logs and receipts are still there ([#410](https://github.com/r-near/near-kit-rs/pull/410))

### Other

- show reading NEP-297 events only from the contract that emitted them ([#409](https://github.com/r-near/near-kit-rs/pull/409))

## [0.30.0-rc.6](https://github.com/r-near/near-kit-rs/compare/near-kit-primitives-v0.30.0-rc.5...near-kit-primitives-v0.30.0-rc.6) - 2026-11-05

### Other

- put the existing way to do things in the errors and guides people check first ([#406](https://github.com/r-near/near-kit-rs/pull/406))

## [0.30.0-rc.5](https://github.com/r-near/near-kit-rs/compare/near-kit-primitives-v0.30.0-rc.4...near-kit-primitives-v0.30.0-rc.5) - 2026-11-04

### Added

- **`json_types::{U64, I64, U128, I128, Base64VecU8}`**, near-sdk's JSON
  wrappers with the same names, public tuple field and wire format: decimal
  strings and standard base64 in JSON, the inner value in Borsh. near-kit
  re-exports them as `near_kit::json_types`.
  ([#399](https://github.com/r-near/near-kit-rs/pull/399))

## [0.30.0-rc.4](https://github.com/r-near/near-kit-rs/compare/near-kit-primitives-v0.30.0-rc.3...near-kit-primitives-v0.30.0-rc.4) - 2026-11-04

No user-facing changes; version bumped with the workspace.

## [0.30.0-rc.3](https://github.com/r-near/near-kit-rs/compare/near-kit-primitives-v0.30.0-rc.2...near-kit-primitives-v0.30.0-rc.3) - 2026-10-30

- **With `contracts`, `#[contract]` sends every parameter by name, including a single one.** This changes what a one-parameter method sends, with no compile error: `fn m(&self, args: Args)` used to send `Args` as the whole argument object and now sends `{"args": ..}`. Mark the parameter `#[args]` to keep the old bytes. Methods may now take several parameters, sent as near-sdk encodes them ([#393](https://github.com/r-near/near-kit-rs/pull/393), [MIGRATION](https://github.com/r-near/near-kit-rs/blob/main/MIGRATION.md#one-parameter-is-sent-by-name)).
- `View` is `Clone` when its backend is. `View::fetch_raw` runs it without decoding, and `View::decode` decodes the bytes as `.await` would ([#390](https://github.com/r-near/near-kit-rs/pull/390)).
- `protocol::derive_deterministic_account_id(&StateInit)` derives a `0s` account ID without a deposit; `DeterministicStateInitAction::derive_account_id` calls it ([#391](https://github.com/r-near/near-kit-rs/pull/391)).
- `Viewer` and `TxSender` are implemented for `Box<T>`, as for `&T` and `Arc<T>` ([#394](https://github.com/r-near/near-kit-rs/pull/394)).

## [0.30.0-rc.2](https://github.com/r-near/near-kit-rs/compare/near-kit-primitives-v0.30.0-rc.1...near-kit-primitives-v0.30.0-rc.2) - 2026-10-29

- **`View::json` and `FunctionCall::new` send `{}` until arguments are set**, as a `#[contract]` method without arguments already did. This changes what goes on the wire: they used to send empty bytes, which a near-sdk method whose parameters are all `Option` rejects. `View::borsh` and `#[contract(borsh)]` methods still send nothing; for empty bytes, use `.args_raw(Vec::new())` ([#388](https://github.com/r-near/near-kit-rs/pull/388)).
- With `contracts`, `#[call(gas = .., deposit = ..)]` sets a call's default gas and deposit, which `.gas(..)`/`.deposit(..)` still override ([#389](https://github.com/r-near/near-kit-rs/pull/389)).

## [0.30.0-rc.1](https://github.com/r-near/near-kit-rs/compare/near-kit-primitives-v0.20.1...near-kit-primitives-v0.30.0-rc.1) - 2026-10-29

This is the first supported release of near-kit-primitives. It holds
near-kit's protocol types, keys, signers, the `Viewer`/`TxSender` traits and
(with `contracts`) `#[contract]`, with no RPC client, async runtime or HTTP
stack. near-kit re-exports every item at the same `near_kit::` path, so
depend on this crate directly only where a network stack can't go, such as a
contract crate.

0.20.1 was published by mistake from a commit in the middle of the 0.30
refactor ([#372](https://github.com/r-near/near-kit-rs/pull/372)) and has been
yanked. Don't depend on it. Everything below changed relative to near-kit
0.20.1's types; see
[MIGRATION.md](https://github.com/r-near/near-kit-rs/blob/main/MIGRATION.md#protocol-types).

- Moved here from near-kit ([#366](https://github.com/r-near/near-kit-rs/pull/366)), with client-free error types ([#365](https://github.com/r-near/near-kit-rs/pull/365)) and the 0.30 names ([#371](https://github.com/r-near/near-kit-rs/pull/371)).
- `#[contract]` bindings build with this crate alone ([#367](https://github.com/r-near/near-kit-rs/pull/367)).
- [**breaking**] Keys read and write in the forms nearcore, near-cli-rs and near-api-js use. Adds `ParseKeyError::KeyPairMismatch` ([#374](https://github.com/r-near/near-kit-rs/pull/374)).
- [**breaking**] Outcomes decode as nearcore sends them. Adds `ExecutionStatus::InvalidTx` ([#376](https://github.com/r-near/near-kit-rs/pull/376)).
- [**breaking**] `ValidatorStakeView` is now the stake struct itself. Removed helpers include `CryptoHash::to_vec`, `ChainId`'s `FromStr`/`AsRef<str>`, the `Signature::*_from_bytes` constructors, `TryFrom<u8> for KeyType`, `Transaction::get_hash_and_size` and the `AccessKeyPermission`/`AccessKey` constructors ([#381](https://github.com/r-near/near-kit-rs/pull/381)).
- [**breaking**] `DecodeDelegateError` and `ViewFunctionResult` are `#[non_exhaustive]`. Base64 errors carry a `String` instead of `base64::DecodeError` (`ActionViewConversionError::InvalidBase64`'s field is now `message`), and the delegate `from_bytes` functions return `DecodeDelegateError`. Removed `Default for ChainId`, the `ViewStateAllResult` `Deref`, `UniversalStateInit::from_raw_lenient`, `RotatingSigner::signing_keys` and internal constants such as the signing prefixes and key lengths ([#383](https://github.com/r-near/near-kit-rs/pull/383)).
- Action failures display as "Action #N: …", as nearcore prints them ([#383](https://github.com/r-near/near-kit-rs/pull/383)).
