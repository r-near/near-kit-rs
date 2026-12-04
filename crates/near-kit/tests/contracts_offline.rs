#![cfg(all(
    feature = "contracts",
    not(feature = "rpc"),
    not(target_arch = "wasm32")
))]

#[test]
fn offline_contract_bindings() {
    let t = trybuild::TestCases::new();
    t.pass("tests/contracts-offline/pass/*.rs");
    t.compile_fail("tests/contracts-offline/fail/*.rs");
}
