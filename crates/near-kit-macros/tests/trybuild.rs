/// Compares the macro's compile errors with the `.stderr` goldens. rustc
/// rewords diagnostics between releases, so this runs only with
/// `NEAR_KIT_TRYBUILD=1`, on the toolchain CI pins (the `trybuild` job).
/// Regenerate the goldens with `TRYBUILD=overwrite` on that toolchain.
#[test]
fn compile_fail() {
    if std::env::var_os("NEAR_KIT_TRYBUILD").is_none_or(|v| v != "1") {
        eprintln!("skipped: set NEAR_KIT_TRYBUILD=1 to check the .stderr goldens");
        return;
    }
    let t = trybuild::TestCases::new();
    t.compile_fail("tests/compile-fail/*.rs");
}
