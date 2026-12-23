//! Sync ranges on the proved rules of [`messaging_rules::held`].
//!
//! The rules work on ranks, so every call here numbers the positions it
//! mentions in order and turns the result back into positions.

use crate::{HeldRange, Position, SyncState};
use messaging_rules::held::{tidy, Held, Range, Walk};

/// Positions in order, without repeats. A rank is an index into it.
struct Ranks(Vec<Position>);

impl Ranks {
    fn new<'a>(state: &'a SyncState, more: impl IntoIterator<Item = &'a Position>) -> Self {
        let mut all: Vec<Position> =
            state.ranges.iter().flat_map(|r| [&r.oldest, &r.newest]).chain(more).cloned().collect();
        all.sort();
        all.dedup();
        Self(all)
    }

    fn of(&self, position: &Position) -> u64 {
        self.0.binary_search(position).unwrap_or_else(|at| at) as u64
    }

    fn held(&self, state: &SyncState) -> Held {
        let ranges = state
            .ranges
            .iter()
            .map(|r| Range { oldest: self.of(&r.oldest), newest: self.of(&r.newest) })
            .collect();
        Held { ranges: tidy(&ranges), from_start: state.history_complete }
    }

    fn write(&self, held: Held, state: &mut SyncState) {
        let at = |rank: u64| self.0[rank as usize].clone();
        state.ranges = held
            .ranges
            .iter()
            .map(|r| HeldRange { oldest: at(r.oldest), newest: at(r.newest) })
            .collect();
        state.history_complete = held.from_start;
    }
}

/// Record a history walk whose messages are being stored: it saw everything
/// from `oldest` (or the start of the conversation) up to `top`.
pub(crate) fn walked(
    state: &mut SyncState,
    oldest: &Position,
    top: &Position,
    reached_start: bool,
) {
    let ranks = Ranks::new(state, [oldest, top]);
    let (oldest, top) = (ranks.of(oldest), ranks.of(top));
    let walk = Walk { oldest: oldest.min(top), top, reached_start };
    ranks.write(ranks.held(state).walked(&walk), state);
}

/// A live message directly after the newest one held.
pub(crate) fn extended(state: &mut SyncState, position: &Position) {
    let ranks = Ranks::new(state, [position]);
    ranks.write(ranks.held(state).extended(ranks.of(position)), state);
}

/// After a prune: nothing older than `oldest_kept` is held any more.
pub(crate) fn pruned(state: &mut SyncState, oldest_kept: Option<&Position>) {
    let ranks = Ranks::new(state, oldest_kept);
    let cut = oldest_kept.map_or(u64::MAX, |p| ranks.of(p));
    ranks.write(ranks.held(state).pruned(cut), state);
}

/// Whether backfill has nothing left to fetch.
pub(crate) fn whole(state: &SyncState) -> bool {
    Ranks::new(state, []).held(state).whole()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{DateTime, Utc};

    fn at(n: i64) -> Position {
        Position::new(DateTime::<Utc>::from_timestamp(n, 0).unwrap(), format!("m{n}"))
    }

    fn state(ranges: &[(i64, i64)], complete: bool) -> SyncState {
        let mut state = SyncState::new("c");
        state.ranges =
            ranges.iter().map(|&(a, b)| HeldRange { oldest: at(a), newest: at(b) }).collect();
        state.history_complete = complete;
        state
    }

    /// (held before, walk, held after); a walk with no oldest reached the start.
    #[test]
    fn a_walk_joins_only_what_it_reaches() {
        for (ranges, walk, after) in [
            (vec![(0, 2), (6, 8)], (2, 6), vec![(0, 8)]),
            (vec![(0, 2)], (3, 4), vec![(0, 2), (3, 4)]),
            (vec![(0, 9)], (3, 4), vec![(0, 9)]),
            (vec![], (3, 4), vec![(3, 4)]),
            // Stored out of order and overlapping: put right.
            (vec![(6, 8), (0, 3), (2, 4)], (9, 9), vec![(0, 4), (6, 8), (9, 9)]),
        ] {
            let mut s = state(&ranges, false);
            walked(&mut s, &at(walk.0), &at(walk.1), false);
            assert_eq!(s, state(&after, false), "{ranges:?} + {walk:?}");
        }
    }

    #[test]
    fn reaching_the_start_covers_only_up_to_where_the_walk_began() {
        let mut s = state(&[(2, 4), (8, 9)], false);
        walked(&mut s, &at(1), &at(5), true);
        assert_eq!(s, state(&[(1, 5), (8, 9)], true));
        assert!(!whole(&s), "6 and 7 are still missing");
        walked(&mut s, &at(5), &at(9), false);
        assert_eq!(s, state(&[(1, 9)], true));
        assert!(whole(&s));
    }

    #[test]
    fn a_known_empty_conversation_is_not_complete_after_a_partial_walk() {
        let mut s = state(&[], true);
        assert!(whole(&s));
        walked(&mut s, &at(5), &at(9), false);
        assert_eq!(s, state(&[(5, 9)], false));
    }

    #[test]
    fn pruning_keeps_what_is_left() {
        let mut s = state(&[(0, 2), (4, 8)], true);
        pruned(&mut s, Some(&at(5)));
        assert_eq!(s, state(&[(5, 8)], false));
        pruned(&mut s, None);
        assert_eq!(s, state(&[], false));
    }
}
