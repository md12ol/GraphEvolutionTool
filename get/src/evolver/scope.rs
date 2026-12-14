//! Which slice of the population one breeding event may touch.

use rand::Rng;

/// The candidates a single breeding event draws from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// Every individual is a candidate, in a shuffled order.
    Global,
    /// `size` distinct individuals, drawn uniformly without replacement.
    RandomSubset { size: usize },
    // ADD A SCOPE STEP 1 — a variant here, plus whatever it needs to locate a
    // slice:
    //
    //     Neighbourhood { radius: usize },
}

impl Scope {
    /// Fill `out` with the distinct indices this event may touch, in a random
    /// order drawn from `rng`. `out` is cleared first, so any prior contents are
    /// discarded.
    ///
    /// The order matters: selection and replacement keep it among members of
    /// equal fitness, so it is the event's tie-break. An order that is not
    /// random hands every tie to the same members.
    pub(super) fn draw_into<R>(&self, population_len: usize, out: &mut Vec<usize>, rng: &mut R)
    where
        R: Rng + ?Sized,
    {
        assert!(
            population_len > 0,
            "cannot draw a scope from an empty population"
        );
        out.clear();

        match self {
            Scope::Global => {
                for index in 0..population_len {
                    out.push(index);
                }
                // Fisher-Yates: each slot from the back takes a uniform pick
                // of those not yet placed.
                for last in (1..population_len).rev() {
                    let pick = rng.random_range(0..=last);
                    out.swap(last, pick);
                }
            }
            Scope::RandomSubset { size } => {
                assert!(*size > 0, "a scope of no individuals cannot breed");
                assert!(
                    *size <= population_len,
                    "scope of {} exceeds population size {}",
                    size,
                    population_len,
                );

                // Left in the order drawn, which is already uniformly random.
                while out.len() < *size {
                    let candidate = rng.random_range(0..population_len);
                    if !out.contains(&candidate) {
                        out.push(candidate);
                    }
                }
            } // ADD A SCOPE STEP 2 — the arm filling `out` with the indices your
              // scope covers. Push each index once, in a random order.
              //
              //     Scope::Neighbourhood { radius } => { /* push indices around a random centre */ }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use rand::SeedableRng;
    use rand::rngs::StdRng;

    #[test]
    fn a_global_scope_is_every_index_in_a_seeded_random_order() {
        let mut rng = StdRng::seed_from_u64(7);
        let mut out = Vec::new();
        let mut orders = Vec::new();

        for _ in 0..20 {
            Scope::Global.draw_into(5, &mut out, &mut rng);
            let mut members = out.clone();
            members.sort_unstable();
            assert_eq!(members, vec![0, 1, 2, 3, 4]);
            orders.push(out.clone());
        }

        // A tie keeps this order, so an unshuffled scope would hand every tie
        // to the lower index.
        assert!(
            orders.iter().any(|order| order != &vec![0, 1, 2, 3, 4]),
            "the global scope never left index order",
        );

        let mut replay = StdRng::seed_from_u64(7);
        for order in &orders {
            Scope::Global.draw_into(5, &mut out, &mut replay);
            assert_eq!(&out, order, "the same seed drew a different order");
        }
    }

    #[test]
    fn a_random_subset_is_distinct_and_the_size_asked_for() {
        let mut rng = StdRng::seed_from_u64(11);
        let mut out = Vec::new();

        for _ in 0..50 {
            Scope::RandomSubset { size: 4 }.draw_into(10, &mut out, &mut rng);
            assert_eq!(out.len(), 4);

            let mut seen = out.clone();
            seen.sort_unstable();
            seen.dedup();
            assert_eq!(seen.len(), 4, "entrants must be distinct: {out:?}");
        }
    }

    #[test]
    fn the_buffer_is_reused_rather_than_appended_to() {
        let mut rng = StdRng::seed_from_u64(3);
        let mut out = vec![99, 98, 97];

        Scope::RandomSubset { size: 2 }.draw_into(6, &mut out, &mut rng);
        assert_eq!(out.len(), 2, "stale entries must not survive: {out:?}");
    }

    #[test]
    #[should_panic(expected = "scope of 8 exceeds population size 5")]
    fn a_subset_larger_than_the_population_cannot_be_drawn() {
        let mut rng = StdRng::seed_from_u64(1);
        let mut out = Vec::new();
        Scope::RandomSubset { size: 8 }.draw_into(5, &mut out, &mut rng);
    }
}
