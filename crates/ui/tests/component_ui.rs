#[test]
fn component_ui() {
    let tests = trybuild::TestCases::new();
    tests.compile_fail("tests/ui/component/fail/*.rs");
}
