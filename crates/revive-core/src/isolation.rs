//! Finds the mods responsible for a failure with delta debugging (Zeller's
//! ddmin): roughly log2(n) tests for a single culprit, and it also finds failures
//! that need several mods together.

use anyhow::Result;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// The original failure happened.
    Fail,
    Pass,
    /// Something else went wrong, so this test says nothing.
    Unresolved,
}

#[derive(Debug, PartialEq)]
pub enum Search<T> {
    /// Smallest set found that still fails; `minimal` is false if the test budget ran out.
    Found { set: Vec<T>, minimal: bool },
}

/// `items` must fail as a whole. `test` receives the subset that is switched on.
pub fn ddmin<T: Clone + PartialEq>(items: Vec<T>, budget: &mut usize, mut test: impl FnMut(&[T]) -> Result<Verdict>) -> Result<Search<T>> {
    let mut cur = items;
    let mut n = 2usize;
    let mut seen: Vec<(Vec<T>, Verdict)> = vec![];
    let mut run = |s: &[T], budget: &mut usize| -> Result<Option<Verdict>> {
        if let Some((_, v)) = seen.iter().find(|(k, _)| k == s) {
            return Ok(Some(*v));
        }
        if *budget == 0 {
            return Ok(None);
        }
        *budget -= 1;
        let v = test(s)?;
        seen.push((s.to_vec(), v));
        Ok(Some(v))
    };
    // Usually one item is to blame. Then testing one half also tells about the other,
    // which takes half as many tests. The last test checks that assumption.
    let mut guess = cur.clone();
    while guess.len() > 1 {
        let (a, b) = guess.split_at(guess.len().div_ceil(2));
        match run(a, budget)? {
            None => return Ok(Search::Found { set: cur, minimal: false }),
            Some(Verdict::Fail) => guess = a.to_vec(),
            Some(Verdict::Pass) => guess = b.to_vec(),
            Some(Verdict::Unresolved) => break,
        }
    }
    if guess.len() == 1 && cur.len() > 1 {
        match run(&guess, budget)? {
            None => return Ok(Search::Found { set: cur, minimal: false }),
            Some(Verdict::Fail) => return Ok(Search::Found { set: guess, minimal: true }),
            _ => {}
        }
    }
    'outer: while cur.len() > 1 {
        let chunks: Vec<Vec<T>> = cur.chunks(cur.len().div_ceil(n)).map(<[T]>::to_vec).collect();
        for c in &chunks {
            match run(c, budget)? {
                None => return Ok(Search::Found { set: cur, minimal: false }),
                Some(Verdict::Fail) => {
                    cur = c.clone();
                    n = 2;
                    continue 'outer;
                }
                _ => {}
            }
        }
        if chunks.len() > 2 {
            for c in &chunks {
                let rest: Vec<T> = cur.iter().filter(|x| !c.contains(x)).cloned().collect();
                match run(&rest, budget)? {
                    None => return Ok(Search::Found { set: cur, minimal: false }),
                    Some(Verdict::Fail) => {
                        cur = rest;
                        n = (n - 1).max(2);
                        continue 'outer;
                    }
                    _ => {}
                }
            }
        }
        if n >= cur.len() {
            break;
        }
        n = (n * 2).min(cur.len());
    }
    Ok(Search::Found { set: cur, minimal: true })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn go(n: u32, bad: &[u32], budget: usize) -> (Vec<u32>, bool, usize) {
        let mut b = budget;
        let Search::Found { set, minimal } =
            ddmin((0..n).collect(), &mut b, |s| Ok(if bad.iter().all(|x| s.contains(x)) { Verdict::Fail } else { Verdict::Pass })).unwrap();
        (set, minimal, budget - b)
    }
    #[test]
    fn single_culprit_takes_logarithmic_tests() {
        let (s, m, used) = go(256, &[201], 100);
        assert_eq!((s, m), (vec![201], true));
        assert!(used <= 9, "{used}");
    }
    #[test]
    fn pair_conflict_is_found() {
        let (s, m, _) = go(40, &[3, 37], 200);
        assert_eq!((s, m), (vec![3, 37], true));
    }
    #[test]
    fn budget_is_respected() {
        let (s, m, used) = go(40, &[3, 37], 5);
        assert!(!m && used == 5 && s.contains(&3) && s.contains(&37));
    }
    #[test]
    fn unresolved_is_not_failure() {
        let mut b = 100;
        // Without its dependency (0), item 5 breaks differently.
        let r = ddmin((0..8).collect(), &mut b, |s: &[u32]| Ok(match (s.contains(&5), s.contains(&0)) { (true, true) => Verdict::Fail, (true, false) => Verdict::Unresolved, _ => Verdict::Pass })).unwrap();
        assert_eq!(r, Search::Found { set: vec![0, 5], minimal: true });
    }
}
