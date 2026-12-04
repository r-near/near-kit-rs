# Contributing to near-kit

## Mission

near-kit gives Rust programs NEAR Protocol as small, typed pieces that compose:
reading chain state (`Near`), signing (`Signer`, `SigningNear`), transactions
(`Tx`, `sign`, `send_signed`), contract clients (`#[near_kit::contract]`) and the
protocol's wire types. When something is hard to do, we go one level deeper and
fix the piece underneath instead of adding a shortcut on top of it.

## What belongs in near-kit

Start every feature request with one question: can it already be built from the
pieces near-kit has?

- **Yes, it composes.** Then the answer is a recipe in the guide or in the item's
  docs, not a new method. A shortcut that saves a line is a second way to do the
  same thing, and each one is more surface to learn, document and keep working.
- **No, a piece is sealed.** If you can't reach something you need (a value a type
  holds but won't hand out, a step you can't run on its own, a type you can't
  build), opening that piece belongs here.
- **The protocol layer is wrong or missing.** A wire format that doesn't match
  nearcore or near-sdk, an RPC method near-kit doesn't cover, a retry that can do
  the wrong thing: fix it here.
- **It would break callers later.** A public name, a return type or a generated
  item that could collide with user code gets settled before a release, because
  changing it afterward is a breaking change.

When we turn down a shortcut, the recipe should be easy to find: in the guide, in
the docs of the item people reach for, and in compile errors that point at it.

### What stays out

near-kit is the protocol layer: nearcore's types and wire formats, RPC coverage,
the send path (signing, nonces, retries), clients for NEP standards, and
read-only loaders for credential formats the ecosystem already uses. These stay
out, even when a CLI or wallet built on near-kit needs them:

- **Parsing what people type and formatting for display.** Amounts with units,
  token decimals, block references typed on a command line.
- **Writing keys or managing them.** Storing keys in a keyring or a file,
  or keeping track of an app's keys.
- **Clients for contracts that aren't NEPs.** Staking pools, DEXes, a project's
  own contracts; `#[near_kit::contract]` builds those.
- **Hardware-device drivers.** A Ledger or HSM plugs in through
  `SigningBackend`.
- **CLI config.** Networks, profiles and defaults files.

## Proposing a change

Open an issue before a pull request. Describe the problem you hit and the code you
have to write today; that's usually enough to tell which of the cases above it
falls into.

## Releases

- **Fixes and additive changes** ship as patch releases whenever they're ready.
  `cargo semver-checks` must agree that nothing breaks.
- **Breaking changes** wait and go out together. They ship first as a release
  candidate (`-rc.N`). The stable release follows once the downstream projects
  that asked for the change build against the candidate, and someone from a second
  downstream project has signed off.
- **`near-kit-primitives`** is meant to reach 1.0, so its traits (`Viewer`,
  `TxSender`) and types change only when the change can't wait for the next
  batch of breaking changes.

## Developing

Run `scripts/check.sh` before opening a pull request; it runs what CI's Lint,
Test, Docs and Public API jobs check. The dependency allowlist and the rules for
`#[non_exhaustive]` node types and facade re-exports live in
`scripts/check-policy.py`, so changing that policy is a reviewed edit there.
Every change to the public API must show up in `public-api/`; run
`scripts/public-api.sh --bless` and commit the diff with the change. Pull request
titles use conventional prefixes (`feat:`, `fix:`, `docs:`, `refactor:`, `test:`;
`!` for breaking), and CI checks them.
