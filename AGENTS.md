# near-kit-rs

Run `scripts/check.sh` before you finish; it runs what CI checks. After an
intended public API change, run `scripts/public-api.sh --bless` and commit
`public-api/` with it. Sandbox integration tests need Docker:
`cargo test -p near-kit-sandbox --features integration-tests --test integration`.

Judgment calls no check makes:

- Code that needs no RPC client, async runtime or I/O goes in `near-kit-primitives`;
  `near-kit` re-exports it at the same path.
- One way to do each thing. If it composes from existing pieces, document the
  recipe instead of adding a shortcut. Take typed values (`AccountId`,
  `NearToken`, `Gas`), not strings or bare numbers.
