//! The properties `verify/Simee/Aapframe/Proofs.lean` proves, on sampled inputs.

use super::*;

#[test]
fn total_size_follows_only_a_continuing_first_frame() {
    assert!(has_total(1) && has_total(1 | 4 | 8));
    assert!(!has_total(3) && !has_total(2) && !has_total(0));
}

#[test]
fn frames_end_after_header_and_payload() {
    assert_eq!(frame_end(10, 3, 6), AapFrame::Complete { head: 4, end: 10 });
    assert_eq!(frame_end(9, 3, 6), AapFrame::Partial);
    assert_eq!(frame_end(14, 1, 6), AapFrame::Complete { head: 8, end: 14 });
    assert_eq!(frame_end(u64::MAX, 1, u16::MAX), AapFrame::Complete { head: 8, end: 8 + 65535 });
}

#[test]
fn first_frames_are_admitted_within_the_limits() {
    assert_eq!(start(100, 40, 0), Reassembly::Partial { have: 40 });
    assert_eq!(start(100, 101, 0), Reassembly::Refused);
    assert_eq!(start(MAX_MESSAGE as u32 + 1, 0, 0), Reassembly::Refused);
    assert_eq!(start(MAX_MESSAGE as u32, 0, MAX_BUFFERED - MAX_MESSAGE), Reassembly::Partial { have: 0 });
    assert_eq!(start(MAX_MESSAGE as u32, 0, MAX_BUFFERED - MAX_MESSAGE + 1), Reassembly::Refused);
    assert_eq!(start(1, 0, u64::MAX), Reassembly::Refused);
}

#[test]
fn more_frames_never_pass_the_announced_size() {
    assert_eq!(more(40, 30, 100, false), Reassembly::Partial { have: 70 });
    assert_eq!(more(70, 30, 100, true), Reassembly::Complete);
    assert_eq!(more(70, 29, 100, true), Reassembly::Refused);
    assert_eq!(more(70, 31, 100, false), Reassembly::Refused);
    assert_eq!(more(101, 0, 100, false), Reassembly::Refused);
    assert_eq!(more(u64::MAX, u64::MAX, u64::MAX, false), Reassembly::Refused);
}
