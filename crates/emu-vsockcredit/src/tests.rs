use super::*;

#[test]
fn credit_across_wraparound() {
    assert_eq!(tx_credit(1000, u32::MAX - 99, 100), 800);
    assert_eq!(tx_credit(1000, 0, 0), 1000);
    // A fwd_cnt ahead of what was sent, or a buffer shrunk below what is in flight: no credit.
    assert_eq!(tx_credit(1000, 10, 5), 0);
    assert_eq!(tx_credit(100, 0, 200), 0);
}

#[test]
fn send_len_takes_the_smallest_bound() {
    assert_eq!(send_len(10, 100, 1000, 64), 10);
    assert_eq!(send_len(1000, 100, 1000, 64), 64);
    assert_eq!(send_len(1000, 30, 1000, 64), 30);
    assert_eq!(send_len(1000, 100, 20, 64), 20);
    assert_eq!(send_len(usize::MAX, u32::MAX, usize::MAX, 65536), 65536);
}

#[test]
fn sending_within_credit_stays_inside_the_buffer() {
    let (buf, fwd) = (4096u32, u32::MAX - 1000);
    let mut tx = fwd;
    loop {
        let n = send_len(usize::MAX, tx_credit(buf, fwd, tx), usize::MAX, 1500);
        if n == 0 {
            break;
        }
        tx = tx.wrapping_add(n);
        assert!(in_flight(tx, fwd) <= buf);
    }
    assert_eq!(in_flight(tx, fwd), buf);
}

#[test]
fn rx_fits_is_the_advertised_window() {
    assert!(rx_fits(100, 100, 4096, 4096));
    assert!(!rx_fits(100, 100, 4097, 4096));
    assert!(rx_fits(u32::MAX, u32::MAX - 10, 10, 20));
    assert!(!rx_fits(u32::MAX, u32::MAX - 10, 11, 20));
}

#[test]
fn forwarded_stays_between_fwd_and_rx() {
    assert_eq!(forwarded(100, 40, 10), 90);
    assert_eq!(forwarded(100, 40, 1000), 40);
    assert_eq!(forwarded(5, u32::MAX - 4, 3), 2);
    assert_eq!(forwarded(5, u32::MAX - 4, u64::MAX), u32::MAX - 4);
}
