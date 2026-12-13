//! Module root for `genomes`: re-exports the [`Genome`] trait, both
//! representations, and the context, mutation and configuration types each of
//! them needs, so callers name them from `crate::genomes` rather than from the
//! module each is declared in.

use rand::Rng;

// ADD A GENOME STEP 3 — declare your module, then add your types to the
// re-exports below: your genome and its helpers on a line of their own, your
// context and mutation kind onto the end of the existing `genome::` line.
//
//     pub mod my_genome;
//     pub use my_genome::{MyGenome, MyOperators};
//     pub use genome::{..., MyContext, MyMutation};

pub mod edge_edit;
pub mod genome;
pub mod sda;

pub use edge_edit::{
    EdgeEditGene, EdgeEditGenome, EdgeEditOperation, EdgeEditOperationWeights, EdgeEditOperators,
};
pub use genome::{
    EdgeEditContext, EdgeEditMutation, Genome, NecroticBounds, SdaContext, SdaMutation,
};
pub use sda::{SdaDimensions, SdaGenome};

/// Draw two distinct cut points in `0..=shared_length` and return them in
/// ascending order, for a two-point crossover that swaps the half-open
/// segment `[start, end)`.
///
/// Never `(0, shared_length)`: for parents of equal length that pair swaps
/// them whole and changes nothing. `None` below a shared length of 2, where no
/// other pair exists.
fn two_distinct_cut_points<R: Rng + ?Sized>(
    shared_length: usize,
    rng: &mut R,
) -> Option<(usize, usize)> {
    if shared_length < 2 {
        return None;
    }
    loop {
        let a = rng.random_range(0..=shared_length);
        let b = rng.random_range(0..=shared_length);
        let (start, end) = (a.min(b), a.max(b));
        if start != end && (start, end) != (0, shared_length) {
            return Some((start, end));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::two_distinct_cut_points;
    use rand::SeedableRng;
    use rand::rngs::StdRng;

    /// Every pair of cut points but the whole span has to be equally likely,
    /// and the obvious simplification is not: drawing `start` first and `end`
    /// somewhere above it reaches the same pairs but weights them
    /// `1 / (L * (L - start))`, piling short segments up at the end of the
    /// genome. Neither genome's crossover test can see the difference, since
    /// both check *which* segment moved and never how often, so this is the
    /// only thing standing between the two samplers.
    #[test]
    fn every_pair_of_cut_points_but_the_whole_span_is_drawn_equally_often() {
        const LENGTH: usize = 4;
        const DRAWS: usize = 20_000;
        // Pairs (start, end) with start < end over 0..=LENGTH, less (0, LENGTH): 9 of them.
        const PAIRS: usize = (LENGTH + 1) * LENGTH / 2 - 1;

        // Flat, indexed by `start * width + end`, so the counts can be read
        // back by a pair of plain loops without indexing a slice by the loop
        // variable itself.
        let width = LENGTH + 1;
        let mut counts = vec![0usize; width * width];
        let mut rng = StdRng::seed_from_u64(2026);

        for _ in 0..DRAWS {
            let (start, end) = two_distinct_cut_points(LENGTH, &mut rng).unwrap();
            assert!(
                start < end,
                "({start}, {end}) is not distinct and ascending"
            );
            assert!(end <= LENGTH, "({start}, {end}) leaves the shared prefix");
            counts[start * width + end] += 1;
        }

        assert_eq!(counts[LENGTH], 0, "(0, {LENGTH}) swaps the whole genome");
        let expected = DRAWS / PAIRS;
        for start in 0..=LENGTH {
            for end in (start + 1)..=LENGTH {
                if (start, end) == (0, LENGTH) {
                    continue;
                }
                let seen = counts[start * width + end];
                assert!(
                    seen.abs_diff(expected) < expected / 5,
                    "({start}, {end}) drawn {seen} times, expected about {expected}"
                );
            }
        }
    }

    /// Below two the only pair, if any, is the whole span, so the draw must
    /// decline rather than spin looking for another.
    #[test]
    fn a_shared_length_below_two_has_no_pair_to_draw() {
        let mut rng = StdRng::seed_from_u64(7);
        assert_eq!(two_distinct_cut_points(0, &mut rng), None);
        assert_eq!(two_distinct_cut_points(1, &mut rng), None);
    }
}
