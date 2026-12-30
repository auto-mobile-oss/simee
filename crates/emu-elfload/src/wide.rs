//! Android's multibyte characters, which are UTF-8 in every locale, a byte at a time.

/// Android's `mbstate_t`: the bytes of a character that isn't complete.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct State {
    pub seen: [u8; 4],
    unused: [u8; 4],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Read {
    /// A character, and how many of the bytes given were taken for it.
    Is(u32, usize),
    /// Every byte was taken, and it isn't complete.
    More,
    Wrong,
}

impl State {
    pub const START: State = State { seen: [0; 4], unused: [0; 4] };

    pub fn is_start(&self) -> bool {
        self.seen[0] == 0
    }

    /// The next character of a text, of which at least one byte is asked for with `next`.
    pub fn read(&mut self, mut next: impl FnMut(usize) -> Option<u8>) -> Read {
        let mut had = self.seen.iter().take_while(|&&b| b != 0).count();
        let mut took = 0;
        if had == 0 {
            match next(0) {
                None => return Read::More,
                Some(c) if c < 0x80 => return Read::Is(u32::from(c), 1),
                Some(c) => (self.seen[0], had, took) = (c, 1, 1),
            }
        }
        let length = match self.seen[0] {
            0xc0..0xe0 => 2,
            0xe0..0xf0 => 3,
            0xf0..0xf8 => 4,
            _ => return self.wrong(),
        };
        while had < length {
            match next(took) {
                None => return Read::More,
                Some(c) if c & 0xc0 != 0x80 => return self.wrong(),
                Some(c) => self.seen[had] = c,
            }
            had += 1;
            took += 1;
        }
        let first = u32::from(self.seen[0]) & (0x7f >> length);
        let c = self.seen[1..length].iter().fold(first, |c, &b| c << 6 | u32::from(b & 0x3f));
        let least = [0x80, 0x800, 0x1_0000][length - 2];
        if c < least || char::from_u32(c).is_none() {
            return self.wrong();
        }
        *self = State::START;
        Read::Is(c, took)
    }

    fn wrong(&mut self) -> Read {
        *self = State::START;
        Read::Wrong
    }
}

/// A character's bytes, and how many there are. bionic writes what no text may have, too: it looks only at the size.
pub fn write(c: u32) -> Option<([u8; 4], usize)> {
    let low = |shift: u32| 0x80 | (c >> shift) as u8 & 0x3f;
    Some(match c {
        ..0x80 => ([c as u8, 0, 0, 0], 1),
        0x80..0x800 => ([0xc0 | (c >> 6) as u8, low(0), 0, 0], 2),
        0x800..0x1_0000 => ([0xe0 | (c >> 12) as u8, low(6), low(0), 0], 3),
        0x1_0000..0x20_0000 => ([0xf0 | (c >> 18) as u8, low(12), low(6), low(0)], 4),
        _ => return None,
    })
}
