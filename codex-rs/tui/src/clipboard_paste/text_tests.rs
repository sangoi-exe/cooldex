use super::*;
use pretty_assertions::assert_eq;
use std::time::Duration;

#[test]
fn text_preserves_whitespace_and_rejects_late_or_oversized_reads() {
    let deadline = Instant::now() + Duration::from_secs(/*secs*/ 5);
    assert_eq!(
        validate(" café\r\n\t".into(), deadline),
        Ok(" café\r\n\t".into())
    );
    assert!(validate("late".into(), Instant::now()).is_err());
    assert!(validate("x".repeat(MAX_USER_INPUT_TEXT_CHARS + 1), deadline).is_err());
}
