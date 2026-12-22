//! Which parts of a conversation's history a store holds without gaps.
//!
//! Positions are ranks: the caller numbers the messages' positions in order.
//! [`Held`] is a list of ranges, oldest first, plus whether the first one
//! reaches back to the start of the conversation.
//!
//! Proved for every input:
//! - Ranges stay ordered and never touch, whatever was stored before.
//! - Recording a walk covers exactly what was covered before plus what the
//!   walk saw ([`Held::walked`]), so a gap can never be marked as held.
//! - Pruning covers exactly what was covered at or after the cut.
//! - If everything covered was stored, that stays true after a walk that
//!   stored what it saw ([`lemma_walk_keeps_held_true`]).
//! - Backfill has nothing left to do only when every position up to the newest
//!   held is covered ([`Held::whole`]).

use vstd::prelude::*;

verus! {

pub struct Range {
    pub oldest: u64,
    pub newest: u64,
}

pub struct Held {
    /// Oldest first.
    pub ranges: Vec<Range>,
    /// Nothing exists before the first range.
    pub from_start: bool,
}

pub open spec fn within(r: Range, p: u64) -> bool {
    r.oldest <= p <= r.newest
}

pub open spec fn in_ranges(rs: Seq<Range>, p: u64) -> bool {
    exists|i: int| 0 <= i < rs.len() && #[trigger] within(rs[i], p)
}

/// Ordered, not inverted, not touching.
pub open spec fn ordered(rs: Seq<Range>) -> bool {
    &&& forall|i: int| 0 <= i < rs.len() ==> (#[trigger] rs[i]).oldest <= rs[i].newest
    &&& forall|i: int, j: int| 0 <= i < j < rs.len() ==>
        (#[trigger] rs[i]).newest < (#[trigger] rs[j]).oldest
}

fn copy(r: &Range) -> (c: Range)
    ensures
        c == *r,
{
    Range { oldest: r.oldest, newest: r.newest }
}

/// Add `run` to ordered ranges, joining the ones it overlaps.
pub fn insert(rs: &Vec<Range>, run: Range) -> (out: Vec<Range>)
    requires
        ordered(rs@),
        run.oldest <= run.newest,
    ensures
        ordered(out@),
        out.len() > 0,
        forall|p: u64| #[trigger] in_ranges(out@, p) <==> in_ranges(rs@, p) || within(run, p),
        // A run at or below the first range starts the result.
        (rs.len() == 0 || run.oldest <= rs@[0].oldest) ==> out@[0].oldest == run.oldest,
        (rs.len() > 0 && run.oldest > rs@[0].oldest) ==> out@[0].oldest == rs@[0].oldest,
{
    let mut out: Vec<Range> = Vec::new();
    let mut i: usize = 0;
    while i < rs.len() && rs[i].newest < run.oldest
        invariant
            i <= rs.len(),
            ordered(rs@),
            out@ =~= rs@.take(i as int),
            forall|j: int| 0 <= j < i ==> (#[trigger] rs@[j]).newest < run.oldest,
        decreases rs.len() - i,
    {
        out.push(copy(&rs[i]));
        i += 1;
    }
    let ghost first = i as int;
    let mut lo = run.oldest;
    let mut hi = run.newest;
    while i < rs.len() && rs[i].oldest <= hi
        invariant
            0 <= first <= i <= rs.len(),
            ordered(rs@),
            lo <= run.oldest,
            run.newest <= hi,
            lo <= hi,
            i == first ==> lo == run.oldest,
            first < rs.len() ==> run.oldest <= rs@[first].newest,
            forall|j: int| 0 <= j < first ==> (#[trigger] rs@[j]).newest < lo,
            forall|p: u64| lo <= p <= hi <==> within(run, p) || exists|j: int|
                first <= j < i && #[trigger] within(rs@[j], p),
            first < i ==> lo == if rs@[first].oldest < run.oldest { rs@[first].oldest } else { run.oldest },
        decreases rs.len() - i,
    {
        let ghost lo0 = lo;
        let ghost hi0 = hi;
        let ghost at = i as int;
        proof {
            assert(rs@[first].oldest <= rs@[first].newest);
            assert(rs@[at].oldest <= rs@[at].newest);
            if first < at {
                assert(rs@[first].newest < rs@[at].oldest);
            }
        }
        if rs[i].oldest < lo {
            lo = rs[i].oldest;
        }
        if rs[i].newest > hi {
            hi = rs[i].newest;
        }
        proof {
            assert forall|p: u64| lo <= p <= hi <==> within(run, p) || exists|j: int|
                first <= j < at + 1 && #[trigger] within(rs@[j], p) by {
                if lo <= p <= hi {
                    if lo0 <= p <= hi0 {
                        if !within(run, p) {
                            let j = choose|j: int| first <= j < at && #[trigger] within(rs@[j], p);
                            assert(within(rs@[j], p));
                        }
                    } else {
                        assert(within(rs@[at], p));
                    }
                }
                if exists|j: int| first <= j < at + 1 && #[trigger] within(rs@[j], p) {
                    let j = choose|j: int| first <= j < at + 1 && #[trigger] within(rs@[j], p);
                    if j < at {
                        assert(within(rs@[j], p));
                    }
                }
            }
        }
        i += 1;
    }
    let ghost after = i as int;
    out.push(Range { oldest: lo, newest: hi });
    let ghost head = out@;
    while i < rs.len()
        invariant
            0 <= first <= after <= i <= rs.len(),
            ordered(rs@),
            head.len() == first + 1,
            out@ =~= head + rs@.subrange(after, i as int),
        decreases rs.len() - i,
    {
        out.push(copy(&rs[i]));
        assert(rs@.subrange(after, i as int + 1) =~= rs@.subrange(after, i as int).push(rs@[i as int]));
        i += 1;
    }
    proof {
        assert(head[first] == Range { oldest: lo, newest: hi });
        assert(forall|j: int| 0 <= j < first ==> out@[j] == rs@[j]);
        assert(forall|j: int| first < j < out.len() ==> out@[j] == rs@[j - first - 1 + after]);
        assert forall|p: u64| #[trigger] in_ranges(out@, p) <==> in_ranges(rs@, p) || within(run, p) by {
            if in_ranges(out@, p) {
                let j = choose|j: int| 0 <= j < out.len() && #[trigger] within(out@[j], p);
                if j < first {
                    assert(within(rs@[j], p));
                } else if j > first {
                    assert(within(rs@[j - first - 1 + after], p));
                } else if !within(run, p) {
                    let k = choose|k: int| first <= k < after && #[trigger] within(rs@[k], p);
                    assert(within(rs@[k], p));
                }
            }
            if within(run, p) {
                assert(within(out@[first], p));
            }
            if in_ranges(rs@, p) {
                let k = choose|k: int| 0 <= k < rs.len() && #[trigger] within(rs@[k], p);
                if k < first {
                    assert(within(out@[k], p));
                } else if k < after {
                    assert(within(rs@[k], p));
                    assert(within(out@[first], p));
                } else {
                    assert(out@[k - after + first + 1] == rs@[k]);
                    assert(within(out@[k - after + first + 1], p));
                }
            }
        }
    }
    out
}

/// Order ranges read from storage and join the overlapping ones. An inverted
/// range covers nothing and is dropped.
pub fn tidy(rs: &Vec<Range>) -> (out: Vec<Range>)
    ensures
        ordered(out@),
        forall|p: u64| #[trigger] in_ranges(out@, p) <==> in_ranges(rs@, p),
{
    let mut out: Vec<Range> = Vec::new();
    let mut i: usize = 0;
    while i < rs.len()
        invariant
            i <= rs.len(),
            ordered(out@),
            forall|p: u64| #[trigger] in_ranges(out@, p) <==> in_ranges(rs@.take(i as int), p),
        decreases rs.len() - i,
    {
        let ghost before = rs@.take(i as int);
        let ghost now = rs@.take(i as int + 1);
        let ghost old_out = out@;
        if rs[i].oldest <= rs[i].newest {
            out = insert(&out, copy(&rs[i]));
        }
        proof {
            assert forall|p: u64| #[trigger] in_ranges(out@, p) <==> in_ranges(now, p) by {
                if in_ranges(now, p) {
                    let j = choose|j: int| 0 <= j < now.len() && #[trigger] within(now[j], p);
                    if j < i {
                        assert(within(before[j], p));
                    }
                }
                if in_ranges(before, p) {
                    let j = choose|j: int| 0 <= j < before.len() && #[trigger] within(before[j], p);
                    assert(within(now[j], p));
                }
                assert(now[i as int] == rs@[i as int]);
                if within(rs@[i as int], p) {
                    assert(within(now[i as int], p));
                }
                assert(in_ranges(old_out, p) <==> in_ranges(before, p));
            }
        }
        i += 1;
    }
    assert(rs@.take(rs.len() as int) =~= rs@);
    out
}

/// What a history walk saw: every message from `oldest` (or from the start of
/// the conversation) up to `top`.
pub struct Walk {
    pub oldest: u64,
    pub top: u64,
    pub reached_start: bool,
}

pub open spec fn saw(w: Walk, p: u64) -> bool {
    p <= w.top && (w.reached_start || w.oldest <= p)
}

impl Held {
    pub open spec fn covers(self, p: u64) -> bool {
        in_ranges(self.ranges@, p) || (self.from_start && self.ranges.len() > 0 && p
            <= self.ranges@[0].oldest)
    }

    /// Record a walk whose messages are now stored.
    pub fn walked(self, w: &Walk) -> (r: Held)
        requires
            ordered(self.ranges@),
            w.oldest <= w.top,
        ensures
            ordered(r.ranges@),
            r.ranges.len() > 0,
            // An empty conversation may have gained messages the walk did not reach.
            r.from_start == ((self.from_start && self.ranges.len() > 0) || w.reached_start),
            forall|p: u64| #[trigger] r.covers(p) <==> self.covers(p) || saw(*w, p),
    {
        let ghost before = self;
        let mut ranges = self.ranges;
        let from_start = (self.from_start && ranges.len() > 0) || w.reached_start;
        let mut oldest = w.oldest;
        if ranges.len() > 0 {
            if w.reached_start && ranges[0].oldest < oldest {
                oldest = ranges[0].oldest;
            }
            if self.from_start && oldest < ranges[0].oldest {
                // Nothing exists between them: the first range may start lower.
                let first = Range { oldest, newest: ranges[0].newest };
                ranges.set(0, first);
            }
        }
        let ghost mid = ranges@;
        assert(ordered(mid));
        let out = insert(&ranges, Range { oldest, newest: w.top });
        let r = Held { ranges: out, from_start };
        proof {
            let run = Range { oldest, newest: w.top };
            assert forall|p: u64| #[trigger] r.covers(p) <==> before.covers(p) || saw(*w, p) by {
                assert(in_ranges(r.ranges@, p) <==> in_ranges(mid, p) || within(run, p));
                assert(forall|i: int| 0 < i < mid.len() ==> #[trigger] mid[i] == before.ranges@[i]);
                if in_ranges(mid, p) {
                    let j = choose|j: int| 0 <= j < mid.len() && #[trigger] within(mid[j], p);
                    if j > 0 {
                        assert(within(before.ranges@[j], p));
                    } else if p >= before.ranges@[0].oldest {
                        assert(within(before.ranges@[0], p));
                    }
                }
                if in_ranges(before.ranges@, p) {
                    let j = choose|j: int|
                        0 <= j < before.ranges.len() && #[trigger] within(before.ranges@[j], p);
                    assert(within(mid[j], p));
                }
                if mid.len() > 0 && mid[0].oldest <= p <= mid[0].newest {
                    assert(within(mid[0], p));
                }
            }
        }
        r
    }

    /// A live message arrived directly after the newest one held.
    pub fn extended(self, p: u64) -> (r: Held)
        requires
            ordered(self.ranges@),
        ensures
            ordered(r.ranges@),
            r.from_start == self.from_start,
            // Only the newest range grows, and only upwards.
            self.ranges.len() > 0 ==> r.ranges.len() == self.ranges.len()
                && forall|q: u64| #[trigger] r.covers(q) <==> self.covers(q) || (
                self.ranges@.last().newest < q <= p),
            // With nothing held, only a conversation known to be empty starts one.
            self.ranges.len() == 0 && !self.from_start ==> r.ranges.len() == 0,
            self.ranges.len() == 0 && self.from_start ==> r.covers(p) && forall|q: u64|
                q > p ==> !#[trigger] r.covers(q),
    {
        let ghost before = self;
        let mut ranges = self.ranges;
        let n = ranges.len();
        if n == 0 {
            if self.from_start {
                ranges.push(Range { oldest: p, newest: p });
                assert(within(ranges@[0], p));
            }
        } else if ranges[n - 1].newest < p {
            let last = Range { oldest: ranges[n - 1].oldest, newest: p };
            ranges.set(n - 1, last);
            proof {
                let r = Held { ranges, from_start: self.from_start };
                assert forall|q: u64| #[trigger] r.covers(q) <==> before.covers(q) || (
                before.ranges@.last().newest < q <= p) by {
                    if in_ranges(r.ranges@, q) {
                        let j = choose|j: int|
                            0 <= j < r.ranges.len() && #[trigger] within(r.ranges@[j], q);
                        if within(before.ranges@[j], q) {
                        }
                    }
                    if in_ranges(before.ranges@, q) {
                        let j = choose|j: int|
                            0 <= j < before.ranges.len() && #[trigger] within(before.ranges@[j], q);
                        assert(within(r.ranges@[j], q));
                    }
                    if before.ranges@.last().newest < q <= p {
                        assert(within(r.ranges@[n - 1], q));
                    }
                }
            }
        }
        Held { ranges, from_start: self.from_start }
    }

    /// Everything older than `cut` was dropped from the store.
    pub fn pruned(self, cut: u64) -> (r: Held)
        requires
            ordered(self.ranges@),
        ensures
            ordered(r.ranges@),
            !r.from_start,
            forall|p: u64| #[trigger] r.covers(p) <==> in_ranges(self.ranges@, p) && p >= cut,
    {
        let rs = self.ranges;
        let mut out: Vec<Range> = Vec::new();
        let mut i: usize = 0;
        while i < rs.len()
            invariant
                i <= rs.len(),
                ordered(rs@),
                ordered(out@),
                forall|j: int, k: int| 0 <= j < out.len() && i <= k < rs.len() ==>
                    (#[trigger] out@[j]).newest < (#[trigger] rs@[k]).oldest,
                forall|p: u64| #[trigger] in_ranges(out@, p) <==> in_ranges(rs@.take(i as int), p)
                    && p >= cut,
            decreases rs.len() - i,
        {
            let ghost before = rs@.take(i as int);
            let ghost now = rs@.take(i as int + 1);
            let ghost old_out = out@;
            if rs[i].newest >= cut {
                let oldest = if rs[i].oldest < cut { cut } else { rs[i].oldest };
                out.push(Range { oldest, newest: rs[i].newest });
            }
            proof {
                assert forall|p: u64| #[trigger] in_ranges(out@, p) <==> in_ranges(now, p) && p
                    >= cut by {
                    assert(now[i as int] == rs@[i as int]);
                    assert(in_ranges(old_out, p) <==> in_ranges(before, p) && p >= cut);
                    if in_ranges(out@, p) {
                        let j = choose|j: int| 0 <= j < out.len() && #[trigger] within(out@[j], p);
                        if j < old_out.len() {
                            assert(within(old_out[j], p));
                            let k = choose|k: int| 0 <= k < before.len() && #[trigger] within(before[k], p);
                            assert(within(now[k], p));
                        } else {
                            assert(within(now[i as int], p));
                        }
                    }
                    if in_ranges(now, p) && p >= cut {
                        let k = choose|k: int| 0 <= k < now.len() && #[trigger] within(now[k], p);
                        if k < i {
                            assert(within(before[k], p));
                            let j = choose|j: int| 0 <= j < old_out.len() && #[trigger] within(old_out[j], p);
                            assert(within(out@[j], p));
                        } else {
                            assert(within(out@[old_out.len() as int], p));
                        }
                    }
                }
            }
            i += 1;
        }
        assert(rs@.take(rs.len() as int) =~= rs@);
        Held { ranges: out, from_start: false }
    }

    /// Whether backfill has nothing left to fetch.
    pub fn whole(&self) -> (r: bool)
        requires
            ordered(self.ranges@),
        ensures
            r ==> self.from_start,
            r && self.ranges.len() > 0 ==> forall|p: u64|
                p <= self.ranges@.last().newest ==> #[trigger] self.covers(p),
    {
        let r = self.from_start && self.ranges.len() <= 1;
        proof {
            if r && self.ranges.len() > 0 {
                assert forall|p: u64| p <= self.ranges@.last().newest implies #[trigger] self.covers(p) by {
                    if p > self.ranges@[0].oldest {
                        assert(within(self.ranges@[0], p));
                    }
                }
            }
        }
        r
    }
}

/// `exists`: the positions of the conversation's messages; `stored`: the ones
/// in the store. Then "covered" really means "nothing is missing here".
pub open spec fn held_is_true(h: Held, exist: Set<u64>, stored: Set<u64>) -> bool {
    forall|p: u64| #[trigger] h.covers(p) && exist.contains(p) ==> stored.contains(p)
}

/// A walk that stores every message it saw keeps the bookkeeping true.
pub proof fn lemma_walk_keeps_held_true(
    before: Held,
    after: Held,
    w: Walk,
    exist: Set<u64>,
    stored: Set<u64>,
    now_stored: Set<u64>,
)
    requires
        held_is_true(before, exist, stored),
        forall|p: u64| stored.contains(p) ==> #[trigger] now_stored.contains(p),
        forall|p: u64| saw(w, p) && exist.contains(p) ==> #[trigger] now_stored.contains(p),
        forall|p: u64| #[trigger] after.covers(p) <==> before.covers(p) || saw(w, p),
    ensures
        held_is_true(after, exist, now_stored),
{
    assert forall|p: u64| #[trigger] after.covers(p) && exist.contains(p) implies now_stored.contains(p) by {
        if before.covers(p) {
            assert(stored.contains(p));
        }
    }
}

} // verus!
