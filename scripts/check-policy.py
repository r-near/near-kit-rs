#!/usr/bin/env python3
"""Repo policy checks that rustc, clippy and the public-api snapshot don't make.

Run from the repo root: `python3 scripts/check-policy.py`. CI runs it in the
Lint job. Each failure says what to change; the lists below are the policy, so
a new dependency or a new exhaustive node type is a reviewed edit here.
"""

import json
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
errors: list[str] = []


def fail(msg: str) -> None:
    errors.append(msg)


# --- Dependencies ------------------------------------------------------------
#
# Normal (non-dev) dependencies each crate may declare. Protocol types are
# hand-rolled; the only NEAR crates are the shared value types, plus
# near-sdk-core for `json_types` alone (checked below). A new crypto crate must
# implement a standard primitive the protocol needs. serde_json and
# near-sdk-core types are public API: a major bump of either is a breaking
# near-kit release.
ALLOWED_DEPS = {
    "near-kit": {
        "base64", "keyring", "near-kit-macros", "near-kit-primitives", "serde",
        "serde_json", "thiserror", "tracing", "reqwest", "tokio", "hyper",
        "gloo-timers", "wasi",
    },
    "near-kit-primitives": {
        "base64", "bip39", "borsh", "bs58", "ed25519-dalek", "getrandom", "hex",
        "hmac", "k256", "ml-dsa-lean", "near-account-id", "near-gas",
        "near-global-contracts", "near-kit-macros", "near-sdk-core", "near-token",
        "serde", "serde_json", "serde_with", "sha2", "sha3", "thiserror",
        "tracing", "js-sys",
    },
    "near-kit-macros": {"proc-macro-crate", "proc-macro2", "quote", "syn"},
    "near-kit-sandbox": {
        "libc", "near-kit", "serde_json", "testcontainers", "thiserror", "tokio",
        "tracing",
    },
}

# Platform bindings stand in for reqwest/tokio on wasm, so they may only be
# declared under a wasm32 `[target.'cfg(...)']` table.
WASM_ONLY = {"js-sys", "gloo-timers", "wasi"}

# NEAR-specific crates near-kit replaces. Banned anywhere in the normal graph.
BANNED = {
    "near-primitives", "near-crypto", "near-jsonrpc-client",
    "near-jsonrpc-primitives", "near-sdk", "near-chain-configs",
}


def check_deps() -> None:
    meta = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--format-version", "1", "--no-deps"], cwd=ROOT))
    for pkg in meta["packages"]:
        allowed = ALLOWED_DEPS.get(pkg["name"])
        if allowed is None:
            fail(f"{pkg['name']}: new workspace crate; add it to ALLOWED_DEPS in scripts/check-policy.py")
            continue
        for dep in pkg["dependencies"]:
            if dep["kind"] == "dev":
                continue
            name, target = dep["name"], dep["target"] or ""
            if name not in allowed:
                fail(f"{pkg['name']}: dependency `{name}` is not in the allowed list "
                     "(scripts/check-policy.py ALLOWED_DEPS); hand-roll it or get the policy changed")
            if name in WASM_ONLY and "wasm32" not in target:
                fail(f"{pkg['name']}: `{name}` is a wasm platform binding; declare it only under a wasm32 target table")
            if name == "hyper" and (dep["uses_default_features"] or dep["features"]
                                    or "not(target_arch = \"wasm32\")" not in target):
                fail(f"{pkg['name']}: `hyper` is allowed only as reqwest's HTTP crate: "
                     "native targets, default-features = false, no features")

    tree = subprocess.check_output(
        ["cargo", "tree", "-e", "normal", "--workspace", "--all-features",
         "--target", "all", "--prefix", "none"], cwd=ROOT, text=True)
    found = {line.split()[0] for line in tree.splitlines() if line.strip()} & BANNED
    for name in sorted(found):
        fail(f"`{name}` is in the dependency graph; near-kit hand-rolls the NEAR types instead")


def check_near_sdk_core() -> None:
    """near-sdk-core is used for its json_types re-export alone, by name."""
    reexport = ROOT / "crates/near-kit-primitives/src/json_types.rs"
    for path in ROOT.glob("crates/*/src/**/*.rs"):
        for n, line in enumerate(path.read_text().splitlines(), 1):
            code = line.split("//", 1)[0]
            if "near_sdk_core" not in code:
                continue
            ok = path == reexport and re.fullmatch(
                r"\s*pub use near_sdk_core::json_types::\{[\w, ]+\};\s*", code)
            if not ok:
                fail(f"{path.relative_to(ROOT)}:{n}: near_sdk_core is used only for the "
                     "named json_types re-export in near-kit-primitives (no glob, nothing else)")


def check_error_impls() -> None:
    """Error types derive thiserror::Error rather than implementing it by hand."""
    pat = re.compile(r"impl\b[^{;]*\b(?:std::|core::)?error::Error\s+for\b|impl\b[^{;]*\bError\s+for\b")
    for path in ROOT.glob("crates/*/src/**/*.rs"):
        for n, line in enumerate(path.read_text().splitlines(), 1):
            if pat.search(line.split("//", 1)[0]):
                fail(f"{path.relative_to(ROOT)}:{n}: derive thiserror::Error instead of implementing Error by hand")


# --- Public API ----------------------------------------------------------------
#
# Types decoded from the node are #[non_exhaustive] so nearcore additions ship as
# patch releases. These Deserialize types are exhaustive on purpose; a new one
# needs #[non_exhaustive] or an entry here.
EXHAUSTIVE_OK = {
    # Borsh wire structs: their layout is the protocol, a new field is a new type.
    *(f"protocol::{t}" for t in (
        "AccessKey", "AddKeyAction", "CreateAccountAction", "DelegateAction",
        "DelegateActionV2", "DeleteAccountAction", "DeleteKeyAction",
        "DeployContractAction", "DeployGlobalContractAction",
        "DeterministicStateInitAction", "FunctionCallAction",
        "FunctionCallPermission", "GasKeyInfo", "NonDelegateAction",
        "SignedDelegateAction", "SignedTransaction", "SignedTransactionV1",
        "StakeAction", "TransferAction", "TransferToGasKeyAction",
        "UniversalStateInitAction", "UseGlobalContractAction",
        "VersionedSignedDelegateAction", "WithdrawFromGasKeyAction",
        "ActionError", "UnknownError")),
    # Fixed envelopes and values near-kit itself sends or signs.
    "CryptoHash", "events::Event", "events::RawEvent", "rpc::Finality",
    "rpc::SyncCheckpoint", "rpc::MerkleDirection", "signer::SecretKey",
    "standards::nep413::SignedMessage",
    # A new wait level must force a decision in callers' matches.
    "rpc::TxExecutionStatus",
}


def api_lines(name: str) -> list[str]:
    return (ROOT / "public-api" / f"{name}.txt").read_text().splitlines()


def check_non_exhaustive() -> None:
    types: dict[str, bool] = {}
    deser: set[str] = set()
    for line in api_lines("near-kit-primitives"):
        m = re.match(r"(#\[non_exhaustive\] )?pub (?:struct|enum) near_kit_primitives::([\w:]+)", line)
        if m:
            types[m.group(2)] = bool(m.group(1))
        m = re.match(r"impl<'de[^>]*> serde_core::de::Deserialize<'de> for near_kit_primitives::([\w:]+)", line)
        if m:
            deser.add(m.group(1))
    for t in sorted(deser):
        if t in types and not types[t] and t not in EXHAUSTIVE_OK:
            fail(f"near_kit_primitives::{t} deserializes but isn't #[non_exhaustive]; mark it, or "
                 "add it to EXHAUSTIVE_OK in scripts/check-policy.py with the reason")
    for t in sorted(EXHAUSTIVE_OK - {t for t, ne in types.items() if not ne}):
        fail(f"EXHAUSTIVE_OK lists {t}, which is gone or now #[non_exhaustive]; remove it")


def module_items(name: str, crate: str) -> set[str]:
    out = set()
    for line in api_lines(name):
        line = re.sub(r"^(#\[[^\]]*\] )+", "", line)
        m = re.match(rf"pub (?:use|struct|enum|trait|fn|type|const|static|mod|macro) (?:unsafe )?{crate}::((?:\w+::)*\w+)", line)
        if m and all(seg[:1].islower() for seg in m.group(1).split("::")[:-1]):
            out.add(m.group(1))
    return out


def check_facades() -> None:
    """Every public near-kit-primitives item is also at the same near_kit:: path."""
    missing = module_items("near-kit-primitives", "near_kit_primitives") - module_items("near-kit", "near_kit")
    for item in sorted(missing):
        fail(f"near_kit_primitives::{item} has no near_kit::{item}; add it to near-kit's facade "
             "module too, then run scripts/public-api.sh --bless")


def main() -> int:
    check_near_sdk_core()
    check_error_impls()
    check_non_exhaustive()
    check_facades()
    if "--no-cargo" not in sys.argv:
        check_deps()
    for e in errors:
        print(f"error: {e}", file=sys.stderr)
    if errors:
        return 1
    print("policy: ok")
    return 0


if __name__ == "__main__":
    sys.exit(main())
