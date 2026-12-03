//! Planted to prove CI fails on a failing test. Reverted in the next commit.

#[test]
fn planted_failure() {
    assert_eq!(1 + 1, 3, "planted failure");
}
