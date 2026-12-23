#[test]
fn capacity_snapshot_and_dto_construction_are_adapter_private() {
    let tests = trybuild::TestCases::new();
    tests.compile_fail("tests/ui/capacity_snapshots_private.rs");
}
