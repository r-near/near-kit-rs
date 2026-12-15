# Changelog

All notable changes to `near-kit-sandbox` are documented in this file.

## [Unreleased]

## [0.36.0-rc.1](https://github.com/r-near/near-kit-rs/compare/near-kit-sandbox-v0.35.0...near-kit-sandbox-v0.36.0-rc.1) - 2026-12-15

### Added

- *(rpc)* [**breaking**] look up ML-DSA keys by handle in view_access_key and view_gas_key_nonces ([#490](https://github.com/r-near/near-kit-rs/pull/490))

## [0.35.0](https://github.com/r-near/near-kit-rs/compare/near-kit-sandbox-v0.35.0-rc.5...near-kit-sandbox-v0.35.0) - 2026-12-09

### Added

- [**breaking**] let views run with a nearcore 2.15 state init ([#481](https://github.com/r-near/near-kit-rs/pull/481))

## [0.35.0-rc.5](https://github.com/r-near/near-kit-rs/compare/near-kit-sandbox-v0.35.0-rc.4...near-kit-sandbox-v0.35.0-rc.5) - 2026-12-07

### Added

- *(sandbox)* default to nearcore 2.15.0 ([#480](https://github.com/r-near/near-kit-rs/pull/480))

### Other

- prune redundant code comments ([#473](https://github.com/r-near/near-kit-rs/pull/473))

## [0.35.0-rc.4](https://github.com/r-near/near-kit-rs/compare/near-kit-sandbox-v0.35.0-rc.3...near-kit-sandbox-v0.35.0-rc.4) - 2026-12-03

### Fixed

- [**breaking**] token clients decode NEP-181 supplies as u128 and stop caching metadata ([#469](https://github.com/r-near/near-kit-rs/pull/469))
- JSON-RPC null ids, nonce retries after chunk rejection, and other audit findings ([#468](https://github.com/r-near/near-kit-rs/pull/468))

### Other

- [**breaking**] cut external-call orchestration, ChainId and duplicate types ([#470](https://github.com/r-near/near-kit-rs/pull/470))
- [**breaking**] one way to read accounts, configure the client and load signers ([#467](https://github.com/r-near/near-kit-rs/pull/467))

## [0.35.0-rc.3](https://github.com/r-near/near-kit-rs/compare/near-kit-sandbox-v0.35.0-rc.2...near-kit-sandbox-v0.35.0-rc.3) - 2026-12-03

### Other

- integration tests for `receipt_failures` after a `DeleteAccount`, the serialized RPC views against a node's raw JSON, and a JSON round trip of a signed transaction

## [0.35.0-rc.2](https://github.com/r-near/near-kit-rs/compare/near-kit-sandbox-v0.35.0-rc.1...near-kit-sandbox-v0.35.0-rc.2) - 2026-11-30

### Other

- [**breaking**] re-export near-global-contracts' UniversalStateInit and UniversalStateInitV1 ([#454](https://github.com/r-near/near-kit-rs/pull/454))

## [0.35.0-rc.1](https://github.com/r-near/near-kit-rs/compare/near-kit-sandbox-v0.34.1...near-kit-sandbox-v0.35.0-rc.1) - 2026-11-25

### Added

- [**breaking**] support nearcore 2.15 and NEP-667 external calls ([#449](https://github.com/r-near/near-kit-rs/pull/449))
- deprecate Action::delegate_v2, which nodes reject from protocol 87 ([#452](https://github.com/r-near/near-kit-rs/pull/452))

## [0.34.1](https://github.com/r-near/near-kit-rs/compare/near-kit-sandbox-v0.34.0...near-kit-sandbox-v0.34.1) - 2026-11-25

Released with near-kit 0.34.1. The global-contract tests now check `AccountView::has_contract` ([#450](https://github.com/r-near/near-kit-rs/pull/450)).

## [0.34.0](https://github.com/r-near/near-kit-rs/compare/near-kit-sandbox-v0.34.0-rc.1...near-kit-sandbox-v0.34.0) - 2026-11-24

The stable release for near-kit 0.34, with no changes since 0.34.0-rc.1, which lists every change since 0.33.1.

## [0.34.0-rc.1](https://github.com/r-near/near-kit-rs/compare/near-kit-sandbox-v0.33.1...near-kit-sandbox-v0.34.0-rc.1) - 2026-11-20

Built on near-kit 0.34.0-rc.1; no changes of its own.

## [0.33.1](https://github.com/r-near/near-kit-rs/compare/near-kit-sandbox-v0.33.0...near-kit-sandbox-v0.33.1) - 2026-11-20

### Added

- RpcError::UninitializedAccount, and the state init bootstrap accepts it ([#442](https://github.com/r-near/near-kit-rs/pull/442))

## [0.30.0](https://github.com/r-near/near-kit-rs/compare/near-kit-sandbox-v0.30.0-rc.9...near-kit-sandbox-v0.30.0) - 2026-11-15

The first stable 0.30 release, for near-kit 0.30. The 0.30.0-rc sections below
list every change since 0.20.1.

### Added

- [**breaking**] mark node-produced types #[non_exhaustive], so nearcore additions can ship as patch releases ([#427](https://github.com/r-near/near-kit-rs/pull/427))

### Other

- point links at the latest docs, so stable readers don't land on the rc.5 guide ([#424](https://github.com/r-near/near-kit-rs/pull/424))

## [0.30.0-rc.5](https://github.com/r-near/near-kit-rs/compare/near-kit-sandbox-v0.30.0-rc.4...near-kit-sandbox-v0.30.0-rc.5) - 2026-11-04

Depends on near-kit 0.30.0-rc.5. No user-facing changes; version bumped with
the workspace.

## [0.30.0-rc.4](https://github.com/r-near/near-kit-rs/compare/near-kit-sandbox-v0.30.0-rc.3...near-kit-sandbox-v0.30.0-rc.4) - 2026-11-04

Depends on near-kit 0.30.0-rc.4. No user-facing changes; version bumped with
the workspace.

## [0.30.0-rc.3](https://github.com/r-near/near-kit-rs/compare/near-kit-sandbox-v0.30.0-rc.2...near-kit-sandbox-v0.30.0-rc.3) - 2026-10-30

Depends on near-kit 0.30.0-rc.3. No user-facing changes; version bumped with
the workspace.

## [0.30.0-rc.2](https://github.com/r-near/near-kit-rs/compare/near-kit-sandbox-v0.30.0-rc.1...near-kit-sandbox-v0.30.0-rc.2) - 2026-10-29

Depends on near-kit 0.30.0-rc.2. No user-facing changes; version bumped with
the workspace.

## [0.30.0-rc.1](https://github.com/r-near/near-kit-rs/compare/near-kit-sandbox-v0.20.1...near-kit-sandbox-v0.30.0-rc.1) - 2026-10-29

Depends on near-kit 0.30.0-rc.1. See
[MIGRATION.md](https://github.com/r-near/near-kit-rs/blob/main/MIGRATION.md#sandbox-near-kit-sandbox).

- [**breaking**] Configure with `Sandbox::builder()` (`.shared()` / `.fresh()`), which replaces `SandboxConfig`.
- [**breaking**] `sandbox.root_account()` returns a `SigningNear`, replacing `client()`, `rpc_url()`, `root_account_id()`, `chain_id()` and `root_signer()`.
- [**breaking**] Account arguments are typed (`impl Into<AccountId>`), and `SANDBOX_ROOT_ACCOUNT` is a `&AccountIdRef`. Removed `SandboxError::InvalidRootAccount`, `InvalidAccount` and `RootSigner`, and `SandboxError` is `#[non_exhaustive]` ([#381](https://github.com/r-near/near-kit-rs/pull/381), [#383](https://github.com/r-near/near-kit-rs/pull/383)).
- `sandbox.patch_state(records)` replaces the `RpcClient` method and no longer sleeps 100 ms afterwards. Poll for the state, or use `set_balance`, which does.
- The free functions `patch_state(&rpc, records)` and `fast_forward(&rpc, n)` work against any sandbox node, including one you started yourself. A `Sandbox` builds one `Near` and shares it ([#383](https://github.com/r-near/near-kit-rs/pull/383)).
- Starting a sandbox returns `SandboxError::Container` instead of panicking when its HTTP client can't be built, and builds it before the container starts ([#385](https://github.com/r-near/near-kit-rs/pull/385)).

## [0.20.0](https://github.com/r-near/near-kit-rs/compare/near-kit-sandbox-v0.20.0-rc.2...near-kit-sandbox-v0.20.0) - 2026-10-27

### Added

- [**breaking**] upgrade to near-account-id 3 and near-global-contracts 0.3 ([#360](https://github.com/r-near/near-kit-rs/pull/360))

### Changed

- The default sandbox image is now the stable nearcore `2.14.0`, replacing `2.14.0-rc.4`.
- The minimum supported Rust version is now 1.95.

## [0.20.0-rc.2] - 2026-10-26

### Fixed

- Refresh the locked Docker transport, TLS and trust-root dependencies to patched
  versions, alongside the near-kit signing dependency security fixes.
- Update the near-kit dependency to 0.20.0-rc.2.

Applications keep independent lockfiles. After selecting this RC, run
`cargo update` and `cargo audit --deny warnings` to refresh and check the
application's resolved dependencies.

## [0.20.0-rc.1](https://github.com/r-near/near-kit-rs/compare/near-kit-sandbox-v0.19.0...near-kit-sandbox-v0.20.0-rc.1) - 2026-10-14

### Added

- *(sandbox)* default to nearcore 2.14.0-rc.4 and cover 2.14 behavior ([#341](https://github.com/r-near/near-kit-rs/pull/341))

### Changed

- bump default image to `2.14.0-rc.4` (protocol v88 / nearcore 2.14). Use `.version("2.13.4")` to keep the previous default

## [0.19.0](https://github.com/r-near/near-kit-rs/compare/near-kit-sandbox-v0.18.3...near-kit-sandbox-v0.19.0) - 2026-10-13

### Fixed

- [**breaking**] restore downstream ergonomics for 0.19 ([#327](https://github.com/r-near/near-kit-rs/pull/327))

## [0.18.3](https://github.com/r-near/near-kit-rs/compare/near-kit-sandbox-v0.18.2...near-kit-sandbox-v0.18.3) - 2026-09-24

### Fixed

- secp256k1 signatures double-hashed, rejected by nearcore ([#324](https://github.com/r-near/near-kit-rs/pull/324))

## [0.18.2](https://github.com/r-near/near-kit-rs/compare/near-kit-sandbox-v0.18.1...near-kit-sandbox-v0.18.2) - 2026-09-23

### Other

- updated the following local packages: near-kit

## [0.18.1](https://github.com/r-near/near-kit-rs/compare/near-kit-sandbox-v0.18.0...near-kit-sandbox-v0.18.1) - 2026-09-23

### Other

- record 0.18.0 release notes under their released versions ([#319](https://github.com/r-near/near-kit-rs/pull/319))

## [0.18.0](https://github.com/r-near/near-kit-rs/releases/tag/near-kit-sandbox-v0.18.0) - 2026-09-09

### Added

- Initial publishable companion crate for Docker-backed NEAR sandbox lifecycle,
  client construction, balance patching, and block fast-forwarding.
