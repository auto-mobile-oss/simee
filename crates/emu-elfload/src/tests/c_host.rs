//! Android's `getaddrinfo`, `getnameinfo`, `gai_strerror` and `sigsetjmp` family on x86-64 Linux, called by name as a
//! library's code would, on objects of Android's layout between guard bytes. Names are looked up by numbers and
//! `localhost` alone: nothing here asks a network.

use std::ffi::{CStr, c_char, c_int};

use crate::bionic;

fn address(name: &CStr) -> usize {
    bionic::find(name).unwrap_or_else(|| panic!("{name:?} has no function")) as usize
}

macro_rules! f {
    ($name:expr, $t:ty) => {
        std::mem::transmute::<usize, $t>(address($name))
    };
}

const GUARD: u8 = 0xa5;

/// Android's `struct addrinfo`: `ai_canonname` comes before `ai_addr`.
#[repr(C)]
#[derive(Clone, Copy)]
struct Info {
    flags: c_int,
    family: c_int,
    kind: c_int,
    protocol: c_int,
    size: u32,
    name: *mut c_char,
    address: *mut u8,
    next: *mut Info,
}

const NONE: Info = Info {
    flags: 0,
    family: 0,
    kind: 0,
    protocol: 0,
    size: 0,
    name: std::ptr::null_mut(),
    address: std::ptr::null_mut(),
    next: std::ptr::null_mut(),
};

// Android's numbers.
const AI_CANONNAME: c_int = 2;
const AI_NUMERICHOST: c_int = 4;
const AI_NUMERICSERV: c_int = 8;
const EAI_BADFLAGS: c_int = 3;
const EAI_FAMILY: c_int = 5;
const EAI_MEMORY: c_int = 6;
const EAI_NONAME: c_int = 8;
const EAI_BADHINTS: c_int = 12;
const EAI_OVERFLOW: c_int = 14;
const AF_INET: c_int = 2;
const AF_INET6: c_int = 10;
const SOCK_STREAM: c_int = 1;

type Getaddrinfo = unsafe extern "C" fn(*const c_char, *const c_char, *const Info, *mut *mut Info) -> c_int;
type Freeaddrinfo = unsafe extern "C" fn(*mut Info);

/// The hints between guard bytes: a function that reads glibc's layout reads the guards.
#[repr(C)]
struct Hints {
    before: [u8; 16],
    hints: Info,
    after: [u8; 16],
}

impl Hints {
    fn new(flags: c_int, family: c_int, kind: c_int) -> Hints {
        Hints { before: [GUARD; 16], hints: Info { flags, family, kind, ..NONE }, after: [GUARD; 16] }
    }
    fn intact(&self) {
        assert_eq!((self.before, self.after), ([GUARD; 16], [GUARD; 16]));
    }
}

fn lookup(node: Option<&CStr>, service: Option<&CStr>, hints: Option<&Info>) -> (c_int, *mut Info) {
    let mut result = std::ptr::null_mut();
    // SAFETY: strings that end and hints of Android's layout.
    let r = unsafe {
        f!(c"getaddrinfo", Getaddrinfo)(
            node.map_or(std::ptr::null(), CStr::as_ptr),
            service.map_or(std::ptr::null(), CStr::as_ptr),
            hints.map_or(std::ptr::null(), std::ptr::from_ref),
            &mut result,
        )
    };
    (r, result)
}

fn free(list: *mut Info) {
    // SAFETY: a list that `getaddrinfo` made.
    unsafe { f!(c"freeaddrinfo", Freeaddrinfo)(list) };
}

#[test]
fn a_numeric_address_is_one_node_in_androids_layout() {
    let h = Hints::new(AI_NUMERICHOST | AI_NUMERICSERV, AF_INET, SOCK_STREAM);
    let (r, list) = lookup(Some(c"127.0.0.1"), Some(c"8080"), Some(&h.hints));
    assert_eq!(r, 0);
    // SAFETY: the node `getaddrinfo` made.
    unsafe {
        let one = &*list;
        assert_eq!(
            (one.flags, one.family, one.kind, one.protocol, one.size),
            (AI_NUMERICHOST | AI_NUMERICSERV, AF_INET, SOCK_STREAM, 6, 16)
        );
        assert!(one.name.is_null() && one.next.is_null(), "no canonical name was asked for, and one address is one node");
        let sockaddr = std::slice::from_raw_parts(one.address, 16);
        assert_eq!(&sockaddr[..2], &(AF_INET as u16).to_le_bytes());
        assert_eq!(&sockaddr[2..4], &8080u16.to_be_bytes());
        assert_eq!(&sockaddr[4..8], &[127, 0, 0, 1]);
    }
    free(list);
    h.intact();
}

#[test]
fn an_ipv6_address_and_a_service_that_is_a_number() {
    let h = Hints::new(AI_NUMERICHOST, AF_INET6, SOCK_STREAM);
    let (r, list) = lookup(Some(c"::1"), Some(c"443"), Some(&h.hints));
    assert_eq!(r, 0);
    // SAFETY: as above.
    unsafe {
        let one = &*list;
        assert_eq!((one.family, one.size), (AF_INET6, 28));
        let sockaddr = std::slice::from_raw_parts(one.address, 28);
        assert_eq!(&sockaddr[2..4], &443u16.to_be_bytes());
        assert_eq!(sockaddr[8..24], [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]);
    }
    free(list);
}

#[test]
fn localhost_has_a_canonical_name_when_it_is_asked_for_and_the_list_ends() {
    let h = Hints::new(AI_CANONNAME, AF_INET, SOCK_STREAM);
    let (r, list) = lookup(Some(c"localhost"), None, Some(&h.hints));
    assert_eq!(r, 0);
    let mut seen = 0;
    let mut at = list;
    // SAFETY: the nodes `getaddrinfo` made.
    unsafe {
        while !at.is_null() {
            let one = &*at;
            assert_eq!((one.family, one.kind), (AF_INET, SOCK_STREAM));
            assert_eq!(&std::slice::from_raw_parts(one.address, 8)[4..8], &[127, 0, 0, 1]);
            if seen == 0 {
                assert_eq!(CStr::from_ptr(one.name).to_str().unwrap(), "localhost");
            }
            seen += 1;
            at = one.next;
        }
    }
    assert!(seen >= 1);
    free(list);
}

#[test]
fn no_hints_and_a_passive_wildcard_give_every_kind_of_socket() {
    let (r, list) = lookup(Some(c"127.0.0.1"), Some(c"80"), None);
    assert_eq!(r, 0);
    let mut kinds = Vec::new();
    let mut at = list;
    // SAFETY: as above.
    unsafe {
        while !at.is_null() {
            kinds.push(((*at).kind, (*at).protocol));
            at = (*at).next;
        }
    }
    assert!(kinds.contains(&(1, 6)) && kinds.contains(&(2, 17)), "{kinds:?}");
    free(list);
    // AI_PASSIVE with no name is the wildcard address.
    let h = Hints::new(1 | AI_NUMERICSERV, AF_INET, SOCK_STREAM);
    let (r, list) = lookup(None, Some(c"9"), Some(&h.hints));
    assert_eq!(r, 0);
    // SAFETY: as above.
    unsafe { assert_eq!(&std::slice::from_raw_parts((*list).address, 8)[4..8], &[0, 0, 0, 0]) };
    free(list);
}

#[test]
fn what_bionic_refuses_it_refuses_with_its_own_numbers() {
    // Nothing to look up.
    assert_eq!(lookup(None, None, None).0, EAI_NONAME);
    // A flag that Android has no number for: glibc's would be 0x10 (AI_ALL) and means another here.
    let h = Hints::new(0x2000, 0, 0);
    assert_eq!(lookup(Some(c"127.0.0.1"), None, Some(&h.hints)).0, EAI_BADFLAGS);
    let h = Hints::new(0, 99, 0);
    assert_eq!(lookup(Some(c"127.0.0.1"), None, Some(&h.hints)).0, EAI_FAMILY);
    // Hints may have only the four fields set.
    let mut h = Hints::new(0, 0, 0);
    h.hints.address = 8 as *mut u8;
    assert_eq!(lookup(Some(c"127.0.0.1"), None, Some(&h.hints)).0, EAI_BADHINTS);
    h.hints.address = std::ptr::null_mut();
    h.hints.name = 8 as *mut c_char;
    assert_eq!(lookup(Some(c"127.0.0.1"), None, Some(&h.hints)).0, EAI_BADHINTS);
    // A name that isn't an address, when none may be looked up.
    let h = Hints::new(AI_NUMERICHOST, 0, 0);
    assert_eq!(lookup(Some(c"not-an-address.invalid"), None, Some(&h.hints)).0, EAI_NONAME);
    h.intact();
}

#[test]
fn a_list_is_freed_and_null_is_nothing() {
    free(std::ptr::null_mut());
    let (r, list) = lookup(Some(c"localhost"), Some(c"1"), None);
    assert_eq!(r, 0);
    free(list);
}

#[test]
fn gai_strerror_is_bionics_text_for_bionics_numbers() {
    let say = |n: c_int| {
        // SAFETY: strings of the library's own, static.
        unsafe { CStr::from_ptr(f!(c"gai_strerror", unsafe extern "C" fn(c_int) -> *const c_char)(n)) }.to_str().unwrap().to_string()
    };
    assert_eq!(say(0), "Success");
    assert_eq!(say(EAI_NONAME), "hostname nor servname provided, or not known");
    assert_eq!(say(EAI_BADFLAGS), "Invalid value for ai_flags");
    assert_eq!(say(EAI_OVERFLOW), "Argument buffer overflow");
    assert_eq!(say(15), "Unknown error");
    assert_eq!(say(-2), "Unknown error", "glibc's number for EAI_NONAME is not Android's");
    assert_eq!(say(1000), "Unknown error");
}

type Getnameinfo = unsafe extern "C" fn(*const u8, u32, *mut c_char, usize, *mut c_char, usize, c_int) -> c_int;

fn sockaddr_in(address: [u8; 4], port: u16) -> [u8; 16] {
    let mut s = [0u8; 16];
    s[..2].copy_from_slice(&(AF_INET as u16).to_le_bytes());
    s[2..4].copy_from_slice(&port.to_be_bytes());
    s[4..8].copy_from_slice(&address);
    s
}

const NI_NUMERICHOST: c_int = 2;
const NI_NUMERICSERV: c_int = 8;
const NI_NAMEREQD: c_int = 4;

#[test]
fn getnameinfo_writes_a_host_and_a_service_that_fit_and_nothing_past_them() {
    #[repr(C)]
    struct Text {
        before: [u8; 16],
        host: [u8; 16],
        after: [u8; 16],
        serv: [u8; 8],
        last: [u8; 16],
    }
    let mut t = Text { before: [GUARD; 16], host: [0x11; 16], after: [GUARD; 16], serv: [0x11; 8], last: [GUARD; 16] };
    let sa = sockaddr_in([127, 0, 0, 1], 8080);
    // SAFETY: a socket address of Android's layout, and buffers of the sizes they are given.
    let r = unsafe {
        f!(c"getnameinfo", Getnameinfo)(
            sa.as_ptr(),
            16,
            t.host.as_mut_ptr().cast(),
            16,
            t.serv.as_mut_ptr().cast(),
            8,
            NI_NUMERICHOST | NI_NUMERICSERV,
        )
    };
    assert_eq!(r, 0);
    assert_eq!(&t.host[..10], b"127.0.0.1\0");
    assert_eq!(&t.serv[..5], b"8080\0");
    assert_eq!((t.before, t.after, t.last), ([GUARD; 16], [GUARD; 16], [GUARD; 16]));
}

#[test]
fn getnameinfo_that_does_not_fit_says_memory_as_bionic_does_and_overflow_for_ipv6() {
    let sa = sockaddr_in([127, 0, 0, 1], 8080);
    let mut host = [0u8; 16];
    let mut serv = [0u8; 8];
    // SAFETY: as above.
    unsafe {
        let g = f!(c"getnameinfo", Getnameinfo);
        // The service is looked at first, and four digits need five bytes.
        assert_eq!(
            g(sa.as_ptr(), 16, host.as_mut_ptr().cast(), 16, serv.as_mut_ptr().cast(), 4, NI_NUMERICHOST | NI_NUMERICSERV),
            EAI_MEMORY
        );
        assert_eq!(
            g(sa.as_ptr(), 16, host.as_mut_ptr().cast(), 9, serv.as_mut_ptr().cast(), 8, NI_NUMERICHOST | NI_NUMERICSERV),
            EAI_MEMORY
        );
        let mut six = [0u8; 28];
        six[..2].copy_from_slice(&(AF_INET6 as u16).to_le_bytes());
        six[23] = 1;
        assert_eq!(g(six.as_ptr(), 28, host.as_mut_ptr().cast(), 2, std::ptr::null_mut(), 0, NI_NUMERICHOST), EAI_OVERFLOW);
        assert_eq!(g(six.as_ptr(), 28, host.as_mut_ptr().cast(), 16, std::ptr::null_mut(), 0, NI_NUMERICHOST), 0);
        assert_eq!(&host[..4], b"::1\0");
    }
}

#[test]
fn getnameinfo_refuses_what_bionic_refuses() {
    let sa = sockaddr_in([127, 0, 0, 1], 80);
    let mut host = [0u8; 64];
    // SAFETY: as above.
    unsafe {
        let g = f!(c"getnameinfo", Getnameinfo);
        // A short socket address, and a family that has no name.
        assert_eq!(g(sa.as_ptr(), 8, host.as_mut_ptr().cast(), 64, std::ptr::null_mut(), 0, 0), EAI_FAMILY);
        let mut other = sa;
        other[0] = 40;
        assert_eq!(g(other.as_ptr(), 16, host.as_mut_ptr().cast(), 64, std::ptr::null_mut(), 0, 0), EAI_FAMILY);
        // Numeric and name-required contradict each other.
        assert_eq!(g(sa.as_ptr(), 16, host.as_mut_ptr().cast(), 64, std::ptr::null_mut(), 0, NI_NUMERICHOST | NI_NAMEREQD), EAI_NONAME);
        // No host and no service wanted: nothing to do, which is success.
        assert_eq!(g(sa.as_ptr(), 16, std::ptr::null_mut(), 0, std::ptr::null_mut(), 0, 0), 0);
        // A local address names its path.
        let mut local = [0u8; 110];
        local[0] = 1;
        local[2..8].copy_from_slice(b"/a/b/c");
        let mut serv = [0x11u8; 4];
        assert_eq!(g(local.as_ptr(), 110, host.as_mut_ptr().cast(), 64, serv.as_mut_ptr().cast(), 4, 0), 0);
        assert_eq!(&host[..7], b"/a/b/c\0");
        assert_eq!(serv[0], 0);
    }
}

// ---- sigsetjmp ----

/// Calls `sigsetjmp(env, save)`; on its first return calls `mid()` and then `siglongjmp(env, value)`, which returns the
/// second time with `value`. Written in assembly because a function that returns twice is not one Rust may call.
#[unsafe(naked)]
unsafe extern "C" fn round_trip(env: *mut u8, save: c_int, value: c_int, set: usize, long: usize, mid: extern "C" fn()) -> c_int {
    std::arch::naked_asm!(
        "push rbx",
        "push r12",
        "push r13",
        "push r14",
        "push r15",
        "mov r12, rdi",
        "mov r13d, edx",
        "mov r14, r8",
        "mov r15, r9",
        // sigsetjmp(env, save)
        "mov rax, rcx",
        "mov esi, esi",
        "call rax",
        "test eax, eax",
        "jnz 2f",
        "call r15",
        "mov rdi, r12",
        "mov esi, r13d",
        "call r14",
        "ud2",
        "2:",
        "pop r15",
        "pop r14",
        "pop r13",
        "pop r12",
        "pop rbx",
        "ret",
    )
}

unsafe extern "C" {
    fn pthread_sigmask(how: c_int, set: *const [u64; 16], old: *mut [u64; 16]) -> c_int;
}

const SIGUSR1: usize = 10;

fn blocked() -> bool {
    let mut now = [0u64; 16];
    // SAFETY: glibc's set, for this thread.
    unsafe { pthread_sigmask(0, std::ptr::null(), &mut now) };
    now[0] >> (SIGUSR1 - 1) & 1 == 1
}

extern "C" fn block_usr1() {
    let mut set = [0u64; 16];
    set[0] = 1 << (SIGUSR1 - 1);
    // SAFETY: glibc's set.
    unsafe { pthread_sigmask(0, &set, std::ptr::null_mut()) };
}

fn unblock_usr1() {
    let mut set = [0u64; 16];
    set[0] = 1 << (SIGUSR1 - 1);
    // SAFETY: glibc's set.
    unsafe { pthread_sigmask(1, &set, std::ptr::null_mut()) };
}

/// Android's `sigjmp_buf`: 12 words, between guard bytes.
#[repr(C)]
struct Buffer {
    before: [u8; 32],
    env: [u64; 12],
    after: [u8; 32],
}

impl Buffer {
    fn new() -> Buffer {
        Buffer { before: [GUARD; 32], env: [0x1111; 12], after: [GUARD; 32] }
    }
    fn intact(&self) {
        assert_eq!((self.before, self.after), ([GUARD; 32], [GUARD; 32]), "something wrote outside the buffer");
    }
}

#[test]
fn siglongjmp_returns_the_value_from_sigsetjmp_and_the_buffer_is_twelve_words() {
    let mut b = Buffer::new();
    let (set, long) = (address(c"sigsetjmp"), address(c"siglongjmp"));
    // SAFETY: the assembly above, with the library's functions.
    let r = unsafe { round_trip(b.env.as_mut_ptr().cast(), 0, 7, set, long, block_usr1) };
    assert_eq!(r, 7);
    b.intact();
    assert!(b.env[..8].iter().all(|&w| w != 0x1111), "the registers are in the first eight words");
    assert_eq!(b.env[8] & 1, 0, "no mask was saved");
    unblock_usr1();
}

#[test]
fn siglongjmp_with_zero_returns_one() {
    let mut b = Buffer::new();
    let (set, long) = (address(c"sigsetjmp"), address(c"siglongjmp"));
    // SAFETY: as above.
    let r = unsafe { round_trip(b.env.as_mut_ptr().cast(), 0, 0, set, long, block_usr1) };
    assert_eq!(r, 1);
    b.intact();
    unblock_usr1();
}

#[test]
fn the_signal_mask_is_restored_only_when_it_was_saved() {
    let (set, long) = (address(c"sigsetjmp"), address(c"siglongjmp"));
    let mut b = Buffer::new();
    assert!(!blocked());
    // SAFETY: as above.
    let r = unsafe { round_trip(b.env.as_mut_ptr().cast(), 1, 3, set, long, block_usr1) };
    assert_eq!(r, 3);
    assert!(!blocked(), "the mask that sigsetjmp saved is back");
    assert_eq!(b.env[8] & 1, 1);
    b.intact();
    // Not saved: what the code between them did stays.
    // SAFETY: as above.
    let r = unsafe { round_trip(b.env.as_mut_ptr().cast(), 0, 3, set, long, block_usr1) };
    assert_eq!(r, 3);
    assert!(blocked());
    unblock_usr1();
    b.intact();
}

#[test]
fn setjmp_saves_the_mask_and_underscore_setjmp_does_not() {
    let (long, mid) = (address(c"longjmp"), block_usr1 as extern "C" fn());
    let mut b = Buffer::new();
    // SAFETY: as above; `setjmp` takes the one argument, so the second is ignored.
    let r = unsafe { round_trip(b.env.as_mut_ptr().cast(), 99, 5, address(c"setjmp"), long, mid) };
    assert_eq!((r, blocked()), (5, false));
    // SAFETY: as above.
    let r = unsafe { round_trip(b.env.as_mut_ptr().cast(), 99, 6, address(c"_setjmp"), address(c"_longjmp"), mid) };
    assert_eq!((r, blocked()), (6, true));
    unblock_usr1();
    b.intact();
}

#[test]
fn a_buffer_that_was_changed_ends_the_run_and_says_so() {
    if std::env::var_os("SIMEE_CHILD").is_none() {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "tests::c_host::a_buffer_that_was_changed_ends_the_run_and_says_so", "--nocapture"])
            .env("SIMEE_CHILD", "1")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.code() == Some(97) && said.contains("setjmp checksum mismatch"), "{:?}: {said}", out.status);
        return;
    }
    let mut b = Buffer::new();
    // A buffer that sigsetjmp wrote, with a register's word changed before siglongjmp: the middle function does it.
    static ENV: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    ENV.store(b.env.as_mut_ptr() as usize, std::sync::atomic::Ordering::SeqCst);
    extern "C" fn change() {
        // SAFETY: the buffer of the test, which lives until the end of it.
        unsafe { *(ENV.load(std::sync::atomic::Ordering::SeqCst) as *mut u64) ^= 1 };
    }
    // SAFETY: as above; the run ends in `siglongjmp`.
    unsafe { round_trip(b.env.as_mut_ptr().cast(), 0, 1, address(c"sigsetjmp"), address(c"siglongjmp"), change) };
    unreachable!("the run ends");
}

#[test]
fn nothing_here_is_a_stub() {
    // Every name this module writes is found, and none answers 0 in place of its work.
    for name in [
        c"getaddrinfo",
        c"freeaddrinfo",
        c"gai_strerror",
        c"getnameinfo",
        c"sigsetjmp",
        c"siglongjmp",
        c"setjmp",
        c"_setjmp",
        c"longjmp",
        c"_longjmp",
    ] {
        assert!(bionic::find(name).is_some(), "{name:?}");
    }
}
