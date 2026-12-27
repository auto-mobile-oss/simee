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
