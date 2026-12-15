//! How usable a preference store or a database is (#4178), as data: the order the panes list them
//! in and whether they are drawn faded.

/// The groups a pane lists stores and databases in, best first.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Rank {
    /// Readable and has values, or not read yet.
    #[default]
    Usable,
    /// Readable and has nothing in it.
    Empty,
    /// Can't be read (permission, locked, not a database).
    Unreadable,
}

impl Rank {
    /// Drawn faded: everything but the usable ones.
    pub fn faded(self) -> bool {
        self != Rank::Usable
    }
}

/// `items` in the order of their rank, keeping the given order within a rank.
pub fn sort_by_rank<T>(items: &mut [T], rank: impl Fn(&T) -> Rank) {
    items.sort_by_key(|i| rank(i));
}

/// The opacity a faded row's text is drawn at.
pub const FADED: f32 = 0.5;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_order_best_first_and_only_usable_is_solid() {
        assert!(Rank::Usable < Rank::Empty && Rank::Empty < Rank::Unreadable);
        assert!(!Rank::Usable.faded() && Rank::Empty.faded() && Rank::Unreadable.faded());
    }

    #[test]
    fn sorting_keeps_the_given_order_within_a_group() {
        let mut v = [("b", Rank::Empty), ("z", Rank::Usable), ("a", Rank::Empty), ("c", Rank::Unreadable), ("m", Rank::Usable)];
        sort_by_rank(&mut v, |i| i.1);
        assert_eq!(v.map(|i| i.0), ["z", "m", "b", "a", "c"]);
    }
}
