//! JNI signatures. Apple's calls and Android's agree while every argument is in a register; on the
//! stack Apple packs small ones, and Android doesn't.

/// How many of a method's arguments go in general registers, and in floating-point ones.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Arguments {
    pub general: usize,
    pub floating: usize,
}

/// Where in a signature a reader is.
#[derive(Clone, Copy)]
enum SignaturePart {
    /// Before the next argument.
    Next,
    /// After a `[`: the element's type comes next.
    Element,
    /// In a class's name, to its `;`.
    ClassName,
    /// After the `)`.
    Closed,
    /// It isn't well formed.
    Malformed,
}

/// Where the byte `c` leads from `part`.
fn after(part: SignaturePart, c: u8) -> SignaturePart {
    match part {
        SignaturePart::Next => {
            if c == b')' {
                SignaturePart::Closed
            } else {
                started(c)
            }
        }
        SignaturePart::Element => started(c),
        SignaturePart::ClassName => {
            if c == b';' {
                SignaturePart::Next
            } else {
                SignaturePart::ClassName
            }
        }
        SignaturePart::Closed => SignaturePart::Closed,
        SignaturePart::Malformed => SignaturePart::Malformed,
    }
}

/// Where the first byte of a type leads.
fn started(c: u8) -> SignaturePart {
    if c == b'[' {
        SignaturePart::Element
    } else if c == b'L' {
        SignaturePart::ClassName
    } else if fraction(c) || whole(c) {
        SignaturePart::Next
    } else {
        SignaturePart::Malformed
    }
}

/// The arguments of a method with this JNI signature, `(ILjava/lang/String;[F)V`: what is between the
/// parentheses. `None` when they aren't well formed. What follows the `)` isn't looked at.
pub fn arguments(signature: &[u8]) -> Option<Arguments> {
    let len = signature.len();
    if len == 0 || signature[0] != b'(' {
        return None;
    }
    let mut part = SignaturePart::Next;
    let (mut general, mut floating) = (0usize, 0usize);
    let mut i = 1;
    while i < len {
        let c = signature[i];
        // An argument is counted at its first byte.
        if matches!(part, SignaturePart::Next) && c != b')' {
            if fraction(c) {
                floating += 1;
            } else {
                general += 1;
            }
        }
        part = after(part, c);
        i += 1;
    }
    if matches!(part, SignaturePart::Closed) { Some(Arguments { general, floating }) } else { None }
}

/// Whether `c` is the type of a number with a fraction.
fn fraction(c: u8) -> bool {
    c == b'F' || c == b'D'
}

/// Whether `c` is the type of a boolean or a whole number.
fn whole(c: u8) -> bool {
    c == b'Z' || c == b'B' || c == b'C' || c == b'S' || c == b'I' || c == b'J'
}

/// Whether a native method with this signature gets every argument in a register, when `before` of
/// the 8 general ones are taken (2 for the environment and the class). False for a malformed one.
pub fn in_registers(signature: &[u8], before: usize) -> bool {
    match arguments(signature) {
        Some(a) => before <= 8 && a.general <= 8 - before && a.floating <= 8,
        None => false,
    }
}

/// Reads a signature byte by byte, and says where each argument begins.
#[derive(Clone, Copy)]
pub struct Reader {
    part: SignaturePart,
}

impl Reader {
    /// After the `(`.
    pub fn start() -> Reader {
        Reader { part: SignaturePart::Next }
    }

    /// Takes the next byte. The size in bytes of the argument it begins, if it begins one.
    pub fn step(&mut self, c: u8) -> Option<u64> {
        let begins = matches!(self.part, SignaturePart::Next) && c != b')';
        self.part = after(self.part, c);
        if begins { Some(size(c)) } else { None }
    }

    /// Whether the `)` was read, and all before it was well formed.
    pub fn closed(&self) -> bool {
        matches!(self.part, SignaturePart::Closed)
    }
}

/// The bytes Apple gives an argument whose type starts with `c`, on the stack. It is aligned to as many.
fn size(c: u8) -> u64 {
    if c == b'Z' || c == b'B' {
        1
    } else if c == b'C' || c == b'S' {
        2
    } else if c == b'I' || c == b'F' {
        4
    } else {
        8
    }
}

/// The most arguments a Java method has.
pub const MOST_ARGUMENTS: u64 = 255;

/// Where Apple puts an argument of `size` bytes, 1, 2, 4 or 8, when the ones before it end at `end`: its place counted
/// in its size. `None` past what a method can have.
pub fn packed(end: u64, size: u64) -> Option<u64> {
    if size == 0 || end > 8 * MOST_ARGUMENTS {
        return None;
    }
    Some(end / size + if end % size == 0 { 0 } else { 1 })
}
