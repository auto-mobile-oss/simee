//! Word error rate: how far a transcript is from the words that were spoken (`audio_transcribe`'s
//! acceptance, #2952). Case and punctuation don't count; numbers and words do.

/// The words of `text`, lowercased, with punctuation dropped. An apostrophe or hyphen inside a word
/// stays (`don't`), and a hyphen between two words splits them only if spaced.
pub fn words(text: &str) -> Vec<String> {
    text.split_whitespace()
        .map(|w| w.chars().filter(|c| c.is_alphanumeric() || *c == '\'' || *c == '-').flat_map(char::to_lowercase).collect::<String>())
        .map(|w| w.trim_matches(|c| c == '\'' || c == '-').to_owned())
        .filter(|w| !w.is_empty())
        .collect()
}

/// The word-level edit distance (substitutions, insertions, deletions) from `reference` to `hypothesis`.
pub fn edit_distance(reference: &[String], hypothesis: &[String]) -> usize {
    let mut prev: Vec<usize> = (0..=hypothesis.len()).collect();
    for (i, r) in reference.iter().enumerate() {
        let mut cur = vec![i + 1];
        for (j, h) in hypothesis.iter().enumerate() {
            let sub = prev[j] + usize::from(r != h);
            cur.push(sub.min(prev[j + 1] + 1).min(cur[j] + 1));
        }
        prev = cur;
    }
    prev[hypothesis.len()]
}

/// Errors and reference length summed over a set of (reference, hypothesis) pairs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Tally {
    pub errors: usize,
    pub words: usize,
}

impl Tally {
    pub fn add(&mut self, reference: &str, hypothesis: &str) {
        let (r, h) = (words(reference), words(hypothesis));
        self.errors += edit_distance(&r, &h);
        self.words += r.len();
    }

    /// Errors over reference words (0.0 for no reference words and no errors; infinite when there are errors against none).
    pub fn rate(&self) -> f64 {
        if self.words == 0 {
            return if self.errors == 0 { 0.0 } else { f64::INFINITY };
        }
        self.errors as f64 / self.words as f64
    }
}

/// The word error rate of one transcript against its reference.
pub fn rate(reference: &str, hypothesis: &str) -> f64 {
    let mut t = Tally::default();
    t.add(reference, hypothesis);
    t.rate()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn case_and_punctuation_are_not_errors() {
        assert_eq!(rate("Hello, world!", "hello world"), 0.0);
        assert_eq!(words("It's a well-known 'fact'."), ["it's", "a", "well-known", "fact"]);
    }

    #[test]
    fn a_substitution_an_insertion_and_a_deletion_each_cost_one() {
        assert_eq!(rate("the cat sat", "the dog sat"), 1.0 / 3.0);
        assert_eq!(rate("the cat sat", "the big cat sat"), 1.0 / 3.0);
        assert_eq!(rate("the cat sat", "the sat"), 1.0 / 3.0);
    }

    #[test]
    fn everything_missing_is_a_rate_of_one_and_extra_words_can_pass_it() {
        assert_eq!(rate("a b c d", ""), 1.0);
        assert_eq!(rate("a", "a b c"), 2.0);
    }

    #[test]
    fn empty_references() {
        assert_eq!(rate("", ""), 0.0);
        assert!(rate("", "x").is_infinite());
    }

    #[test]
    fn a_set_is_weighted_by_its_words_not_averaged() {
        let mut t = Tally::default();
        t.add("one two three four five six seven eight nine ten", "one two three four five six seven eight nine ten");
        t.add("go", "no");
        assert_eq!(t, Tally { errors: 1, words: 11 });
        assert!((t.rate() - 1.0 / 11.0).abs() < 1e-12);
    }

    #[test]
    fn a_transposition_is_two_errors() {
        assert_eq!(edit_distance(&words("a b"), &words("b a")), 2);
    }
}
