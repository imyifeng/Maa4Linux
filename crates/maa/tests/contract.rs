use std::path::Path;

use maa::Core;

#[test]
fn loading_a_missing_library_reports_the_path() {
    let missing = Path::new("/definitely/not/here/libMaaCore.so");
    let error = Core::load(missing).expect_err("a missing library must not load");
    let message = error.to_string();
    assert!(message.contains("libMaaCore.so"), "{message}");
    assert!(message.contains("/definitely/not/here"), "{message}");
}

/// Smoke test against an unpacked official package.
///
/// Run with:
/// `MAA4LINUX_TEST_RUNTIME=/path/to/maa cargo test -p maa -- --ignored`
#[test]
#[ignore = "requires MAA4LINUX_TEST_RUNTIME pointing at an unpacked MAA Linux package"]
fn loads_the_real_core_and_reads_its_version() {
    let root = std::env::var_os("MAA4LINUX_TEST_RUNTIME")
        .expect("set MAA4LINUX_TEST_RUNTIME to an unpacked MAA Linux package");
    let root = Path::new(&root);

    let lib = [root.join("lib/libMaaCore.so"), root.join("libMaaCore.so")]
        .into_iter()
        .find(|candidate| candidate.is_file())
        .unwrap_or_else(|| panic!("no libMaaCore.so under {}", root.display()));

    let core = Core::load(&lib).expect("the real core should load");
    assert_eq!(core.lib_path(), lib);
    assert!(core.version().starts_with('v'), "{}", core.version());
    assert!(core.version().contains("6.23.3"), "{}", core.version());
}
