//! Whether live messages may extend the history a store holds.
//!
//! While a conversation is `live`, each message from the event stream directly
//! follows the last one held. That stops being true when the stream misses
//! something, and becomes true again only when a history walk that *began
//! after* the miss completes. A miss during a walk must outlive the walk.
//!
//! Proved for every order of misses and (overlapping) walks: a live
//! conversation has completed a walk that began after its last miss
//! ([`lemma_live_means_caught_up`]).

use vstd::prelude::*;

verus! {

/// One conversation's marks.
pub struct Marks {
    /// Live messages extend the newest held range.
    pub live: bool,
    /// History must be read again.
    pub stale: bool,
    /// Misses so far.
    pub misses: u64,
}

pub open spec fn new_spec() -> Marks {
    Marks { live: false, stale: false, misses: 0 }
}

pub open spec fn missed_spec(m: Marks) -> Marks {
    Marks {
        live: false,
        stale: true,
        misses: if m.misses < u64::MAX { (m.misses + 1) as u64 } else { m.misses },
    }
}

/// `began_at`: [`Marks::misses`] when the walk began. The largest count is
/// never trusted, because a miss could no longer raise it.
pub open spec fn walked_spec(m: Marks, began_at: u64) -> Marks {
    if m.misses == began_at && began_at < u64::MAX {
        Marks { live: true, stale: false, ..m }
    } else {
        m
    }
}

impl Marks {
    #[allow(clippy::new_without_default)]
    pub fn new() -> (r: Self)
        ensures
            r == new_spec(),
    {
        Marks { live: false, stale: false, misses: 0 }
    }

    /// The stream missed something.
    pub fn missed(&mut self)
        ensures
            *final(self) == missed_spec(*old(self)),
    {
        self.live = false;
        self.stale = true;
        if self.misses < u64::MAX {
            self.misses += 1;
        }
    }

    /// A walk that began at `began_at` misses completed.
    pub fn walked(&mut self, began_at: u64)
        ensures
            *final(self) == walked_spec(*old(self), began_at),
    {
        if self.misses == began_at && began_at < u64::MAX {
            self.live = true;
            self.stale = false;
        }
    }
}

pub enum Event {
    Missed,
    /// A walk completed that began after the first `began` events.
    Walked { began: nat },
}

/// Every walk begins before it completes.
pub open spec fn possible(events: Seq<Event>) -> bool {
    forall|i: int| 0 <= i < events.len() ==>
        (#[trigger] events[i] matches Event::Walked { began } ==> began <= i)
}

pub open spec fn marks_after(events: Seq<Event>) -> Marks
    decreases events.len(),
    when possible(events)
    via marks_after_decreases
{
    if events.len() == 0 {
        new_spec()
    } else {
        let before = marks_after(events.drop_last());
        match events.last() {
            Event::Missed => missed_spec(before),
            Event::Walked { began } => walked_spec(
                before,
                marks_after(events.take(began as int)).misses,
            ),
        }
    }
}

#[via_fn]
proof fn marks_after_decreases(events: Seq<Event>) {
}

/// Some walk completed, and nothing was missed after it began.
pub open spec fn caught_up(events: Seq<Event>) -> bool {
    exists|w: int| 0 <= w < events.len() && #[trigger] walk_covers(events, w)
}

pub open spec fn walk_covers(events: Seq<Event>, w: int) -> bool {
    events[w] matches Event::Walked { began } && forall|i: int|
        began <= i < events.len() ==> !(#[trigger] events[i] is Missed)
}

pub proof fn lemma_live_means_caught_up(events: Seq<Event>)
    requires
        possible(events),
    ensures
        marks_after(events).live ==> caught_up(events),
        marks_after(events).live ==> !marks_after(events).stale,
    decreases events.len(),
{
    if events.len() > 0 {
        let before = events.drop_last();
        lemma_live_means_caught_up(before);
        match events.last() {
            Event::Missed => {},
            Event::Walked { began } => {
                let at = marks_after(events.take(began as int)).misses;
                if marks_after(before).misses == at && at < u64::MAX {
                    lemma_same_count_means_no_miss(before, began as int);
                    assert(before.take(began as int) =~= events.take(began as int));
                    assert forall|i: int| began <= i < events.len() implies !(#[trigger] events[i] is Missed) by {
                        if i < before.len() {
                            assert(before[i] == events[i]);
                        }
                    }
                    assert(walk_covers(events, events.len() - 1));
                } else if marks_after(before).live {
                    let w = choose|w: int| 0 <= w < before.len() && #[trigger] walk_covers(before, w);
                    assert(before[w] == events[w]);
                    assert forall|i: int| events[w]->began <= i < events.len() implies !(
                    #[trigger] events[i] is Missed) by {
                        if i < before.len() {
                            assert(before[i] == events[i]);
                        }
                    }
                    assert(walk_covers(events, w));
                }
            },
        }
    }
}

/// The count only grows, and grows on every miss until it is full.
proof fn lemma_same_count_means_no_miss(events: Seq<Event>, from: int)
    requires
        possible(events),
        0 <= from <= events.len(),
    ensures
        marks_after(events.take(from)).misses <= marks_after(events).misses,
        marks_after(events).misses == marks_after(events.take(from)).misses
            && marks_after(events).misses < u64::MAX ==> forall|i: int|
            from <= i < events.len() ==> !(#[trigger] events[i] is Missed),
    decreases events.len(),
{
    if from == events.len() {
        assert(events.take(from) =~= events);
    } else {
        let before = events.drop_last();
        lemma_same_count_means_no_miss(before, from);
        assert(before.take(from) =~= events.take(from));
        assert(forall|i: int| 0 <= i < before.len() ==> #[trigger] events[i] == before[i]);
    }
}

} // verus!
