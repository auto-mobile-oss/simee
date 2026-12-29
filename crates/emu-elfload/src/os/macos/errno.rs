//! The Mac's error numbers, as Android has them. What Android calls them is in `crate::errno`.

/// Android's number for each of the Mac's, or 0 for one it has no word for.
#[rustfmt::skip]
const ANDROIDS: [u8; 107] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 35, 12, 13, 14, 15, 16, 17, 18, 19,
    20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 11, 115, 114, 88, 89,
    90, 91, 92, 93, 94, 95, 96, 97, 98, 99, 100, 101, 102, 103, 104, 105, 106, 107, 108, 109,
    110, 111, 40, 36, 112, 113, 39, 0, 87, 122, 116, 66, 0, 0, 0, 0, 0, 37, 38, 0,
    0, 0, 0, 0, 75, 0, 0, 0, 0, 125, 43, 42, 84, 61, 74, 0, 61, 0, 0, 0,
    71, 0, 95, 0, 131, 130, 0,
];

/// Android's number for one of the Mac's.
pub fn androids(mac: i32) -> Option<i32> {
    let n = usize::try_from(mac).ok()?;
    ANDROIDS.get(n).filter(|&&a| a != 0 || n == 0).map(|&a| i32::from(a))
}
