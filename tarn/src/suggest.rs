//! "Did you mean …?" suggestions for misspelled names (fields,
//! built-in functions).

/// Edit distance between `a` and `b` (insertions, deletions,
/// substitutions), counted in chars.
pub fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();

    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut curr = vec![0; b.len() + 1];

    for (i, ca) in a.iter().enumerate() {
        curr[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            curr[j + 1] = (curr[j] + 1).min(prev[j + 1] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }

    prev[b.len()]
}

/// Largest edit distance still worth suggesting for a name this long:
/// short names tolerate one typo, longer ones a few.
pub fn max_distance(name: &str) -> usize {
    match name.chars().count() {
        0..=4 => 1,
        5..=8 => 2,
        _ => 3,
    }
}

/// The candidate closest to `unknown`, if it is within
/// [`max_distance`]. Ties go to the alphabetically first candidate so
/// the suggestion is stable.
pub fn closest<'a>(
    unknown: &str,
    candidates: impl IntoIterator<Item = &'a str>,
) -> Option<&'a str> {
    let (distance, best) = candidates
        .into_iter()
        .map(|candidate| (levenshtein(unknown, candidate), candidate))
        .min()?;
    (distance <= max_distance(unknown)).then_some(best)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levenshtein_counts_edits() {
        assert_eq!(levenshtein("", ""), 0);
        assert_eq!(levenshtein("uuid", "uuid"), 0);
        assert_eq!(levenshtein("uuidd", "uuid"), 1);
        assert_eq!(levenshtein("kitten", "sitting"), 3);
        assert_eq!(levenshtein("", "abc"), 3);
    }

    #[test]
    fn closest_respects_the_distance_budget() {
        let names = ["uuid", "uuid_v4", "email", "timestamp"];
        assert_eq!(closest("uuidd", names), Some("uuid"));
        assert_eq!(closest("emial", names), Some("email"));
        assert_eq!(closest("timestmp", names), Some("timestamp"));
        assert_eq!(closest("zzzz", names), None);
        assert_eq!(closest("x", std::iter::empty()), None);
    }

    #[test]
    fn closest_breaks_ties_alphabetically() {
        assert_eq!(closest("ab", ["ac", "aa"]), Some("aa"));
    }
}
