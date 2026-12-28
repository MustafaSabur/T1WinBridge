//! Only the two cross-platform FDR readers are needed on Windows.
#[rustfmt::skip]
#[path = "../../t1bridge/crates/t1-import/src/xml_fdr.rs"]
pub mod xml_fdr;
#[rustfmt::skip]
#[path = "../../t1bridge/crates/t1-import/src/fdr.rs"]
pub mod fdr;
#[cfg(test)]
#[test]
fn factory_records_stay_redacted() {
    let record = fdr::FdrCalibrationRecord::from_validated_test_bytes(b"synthetic");
    let printed = format!("{record:?}");
    assert!(printed.contains("[redacted]") && !printed.contains("synthetic"));
}
