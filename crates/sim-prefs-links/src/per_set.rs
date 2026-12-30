//! What a session keeps per device set (#409): a bounded, least recently used table.

/// The connection to the simulator service on a device set (`None`: the default set): the simulator
/// service itself, or a test's fake. Input workers and boot threads connect with their session's.
#[cfg(target_os = "macos")]
pub type Opener = std::sync::Arc<dyn Fn(Option<&str>) -> Result<sim_coresim::Context, String> + Send + Sync>;

/// How many device sets a session keeps a connection (or a preferences backend) for (#409): the
/// ones used last. A farm works in a few; a long-lived server asked about many more reconnects to
/// one it let go of.
pub const MAX_SETS: usize = 8;

/// Something kept per device set (`None`: the default set) for the [`MAX_SETS`] sets used last.
pub struct PerSet<T>(Vec<(Option<String>, T)>);

impl<T> Default for PerSet<T> {
    fn default() -> PerSet<T> {
        PerSet(Vec::new())
    }
}

impl<T> PerSet<T> {
    /// `set`'s, made by `make` when it isn't kept; the set used longest ago is let go of first.
    pub fn get_or_try(&mut self, set: &Option<String>, make: impl FnOnce() -> Result<T, String>) -> Result<&mut T, String> {
        match self.0.iter().position(|(s, _)| s == set) {
            // The most recently used set is last.
            Some(i) => {
                let entry = self.0.remove(i);
                self.0.push(entry);
            }
            None => {
                let made = make()?;
                if self.0.len() >= MAX_SETS {
                    self.0.remove(0);
                }
                self.0.push((set.clone(), made));
            }
        }
        Ok(&mut self.0.last_mut().expect("just pushed").1)
    }

    /// Whether `set`'s is kept.
    pub fn has(&self, set: &Option<String>) -> bool {
        self.0.iter().any(|(s, _)| s == set)
    }

    /// How many sets are kept.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #409: what a session keeps per device set is bounded: the sets used last stay, the one used
    /// longest ago goes first and is made again when asked for; a failed make keeps nothing.
    #[test]
    fn per_set_keeps_the_sets_used_last() {
        let mut kept = PerSet::default();
        let made = std::cell::Cell::new(0);
        let get = |kept: &mut PerSet<usize>, n: usize| {
            let set = Some(format!("/s/{n}"));
            *kept.get_or_try(&set, || Ok(made.replace(made.get() + 1))).expect("made")
        };
        for n in 0..MAX_SETS {
            get(&mut kept, n);
        }
        // `/s/0` used again: `/s/1` is now the one used longest ago.
        assert_eq!(get(&mut kept, 0), 0, "kept, not made again");
        get(&mut kept, MAX_SETS);
        assert_eq!(kept.len(), MAX_SETS);
        assert_eq!(get(&mut kept, 0), 0, "still kept");
        assert_eq!(get(&mut kept, 1), MAX_SETS + 1, "let go of, so made again");
        assert!(kept.get_or_try(&None, || Err("refused".into())).is_err());
        assert_eq!(kept.len(), MAX_SETS);
    }
}
