use super::*;

/// A `waitpid` status of a stop.
fn stop(signal: i32, event: i32) -> i32 {
    event << 16 | signal << 8 | 0x7f
}

#[test]
fn every_vcpu_has_a_mailbox_in_the_channels_second_half() {
    for vcpu in 0..VCPUS_MAX {
        let at = mailbox_at(vcpu).unwrap_or(0);
        assert!(at >= SHARED_LEN && at + (1 << MAILBOX_SHIFT) <= 2 * SHARED_LEN, "{vcpu}");
    }
    assert_eq!(mailbox_at(VCPUS_MAX), None);
    assert_eq!(mailbox_at(u64::MAX), None);
}

#[test]
fn only_positive_numbers_name_threads_and_a_fork_is_not_its_parent() {
    assert_eq!(thread_id(0), None);
    assert_eq!(thread_id(1), Some(1));
    assert_eq!(thread_id(i32::MAX as u32), Some(i32::MAX));
    assert_eq!(thread_id(1 << 31), None);
    assert_eq!(forked_id(7, 7), None);
    assert_eq!(forked_id(8, 7), Some(8));
    assert!(!ready(0) && ready(u32::MAX));
    assert_eq!(acknowledged(-1, 1), None);
    assert_eq!(acknowledged(8, 1), Some(true));
    assert_eq!(acknowledged(8, 1 << 32), Some(false));
}

#[test]
fn a_request_with_no_answer_is_the_last() {
    let open = Requests::default();
    for answer in [Some(true), Some(false)] {
        assert!(open.answered(answer).may_ask());
    }
    let over = open.answered(None);
    assert!(!over.may_ask());
    for answer in [Some(true), Some(false), None] {
        assert_eq!(over.answered(answer), Requests::Over);
    }
}

#[test]
fn a_fork_given_up_ends_the_process_that_said_its_number() {
    for hung_up in [false, true] {
        assert_eq!(given_up(8, 7, hung_up), GivenUp::End(8));
    }
    for word in [0, 7, 1 << 31] {
        assert_eq!(given_up(word, 7, false), GivenUp::Look, "{word}");
        assert_eq!(given_up(word, 7, true), GivenUp::NoProcess, "{word}");
    }
}

#[test]
fn a_stop_is_taken_once_and_resumed_only_after_that() {
    let t = Thread::default().seized().first_stop(stop(5, 128));
    assert_eq!(t, Thread::Stopped);
    let t = t.resumed();
    assert_eq!(t, Thread::Running);
    assert!(!t.may_resume());
    let t = t.heard(report(9, 9, stop(SIGSYS, 0))).thread;
    assert_eq!(t, Thread::Unread(SIGSYS));
    assert!(!t.may_resume());
    assert_eq!(t.resumed(), t);
    let taken = t.take();
    assert_eq!(taken.signal, Some(SIGSYS));
    assert_eq!(taken.thread.take().signal, None);
    assert!(taken.thread.may_resume());
}

#[test]
fn a_group_stop_goes_on_and_an_end_is_final() {
    let heard = Thread::Running.heard(report(9, 9, stop(19, 128)));
    assert_eq!(heard, Heard { thread: Thread::Running, go_on: true });
    assert_eq!(Thread::Running.heard(report(0, 9, 0)).thread, Thread::Running);
    for end in [report(-1, 9, 0), report(9, 9, 9), report(9, 9, 0)] {
        for t in [Thread::Running, Thread::Stopped, Thread::Unread(11)] {
            assert_eq!(t.heard(end).thread, Thread::Gone, "{end:?}");
        }
    }
    assert_eq!(Thread::Running.first_stop(9), Thread::Gone);
    for r in [Report::Nothing, Report::Failed, Report::Status(stop(11, 0))] {
        assert_eq!(Thread::Gone.heard(r).thread, Thread::Gone);
    }
    assert!(!Thread::Gone.traced() && !Thread::Gone.may_resume());
}

#[test]
fn a_calls_number_and_pc_come_from_siginfo_only_for_sigsys() {
    let mut info = [0; 16];
    (info[1], info[2], info[3]) = (1, 0x4000, 0xc000_00b7_0000_00ac);
    let mut general = [0; 34];
    (general[31], general[32], general[33]) = (0x8000, 0x3ffc, 0x6000_0000);
    let call = trapped(SIGSYS, &info, &general);
    assert_eq!((call.syscall, call.pc, call.address, call.code, call.sp), (172, 0x4000, 0x4000, 1, 0x8000));
    let fault = trapped(11, &info, &general);
    assert_eq!((fault.syscall, fault.pc, fault.address, fault.pstate), (0, 0x3ffc, 0x4000, 0x6000_0000));
}

#[test]
fn words_of_the_registers() {
    assert_eq!(el0_pstate(0x6000_03c5), 0x6000_0000);
    assert_eq!(el0_pstate(u64::MAX) & 0x3ff, 0);
    assert!(holds_sve(1 << 32) && !holds_sve(u64::MAX ^ 1 << 32));
    let status = VectorStatus { fpsr: 0x8800_009f, fpcr: 0x07c0_0000 };
    assert_eq!(vector_status(vector_word(status)), status);
}

#[test]
fn a_mapping_never_reaches_the_region() {
    let top = 1 << 48;
    for base in [0x20_0000_0000, 1 << 40] {
        assert!(mappable(base, top, 4096, base - MAP_MAX, MAP_MAX));
        assert!(!mappable(base, top, 4096, base - MAP_MAX + 4096, 4096));
        assert!(!mappable(base, top, 4096, base, 4096));
        assert!(!mappable(base, top, 4096, base + WINDOW - 4096, 4096));
        assert!(mappable(base, top, 4096, base + WINDOW, 4096));
        assert!(mappable(base, top, 4096, top - MAP_MAX, MAP_MAX));
        assert!(!mappable(base, top, 4096, top - 4096, 4096));
        assert!(!mappable(base, top, 4096, 4096, MAP_MAX + 4096));
        assert!(!mappable(base, top, 4096, 4095, 4096));
        assert!(!mappable(base, top, 4096, 4096, 0));
        assert!(!mappable(base, top, 0, 4096, 4096));
    }
    for base in [0, u64::MAX - 4095] {
        assert!(!mappable(base, 0, 4096, u64::MAX - 4095, 4096));
    }
}
