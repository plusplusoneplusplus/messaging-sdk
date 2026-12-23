//! The offline send queue: when a queued message may go out.
//!
//! Proved for every sequence of flushes, results, restarts and user retries:
//! - A message is never sent again on its own once an earlier attempt may have
//!   reached the network ([`lemma_never_sent_twice`]). Only the user can ask.
//! - Within a conversation, a message goes out only after every earlier one
//!   was sent ([`lemma_in_order`]).

use vstd::prelude::*;

verus! {

/// Where a queued message is.
#[derive(Debug, PartialEq, Eq, Structural)]
pub enum Phase {
    Pending,
    Sending,
    Sent,
    /// Refused; nothing was delivered. Waits for the user.
    Failed,
    /// May have been delivered. Waits for the user.
    Unknown,
}

/// How one send attempt ended.
pub struct Outcome {
    pub accepted: bool,
    /// Refused or cut off, but the network may have delivered it anyway.
    pub maybe_delivered: bool,
    /// Not delivered, and worth trying again later.
    pub temporary: bool,
}

/// What a flush does with one item.
#[derive(Debug, PartialEq, Eq, Structural)]
pub enum Visit {
    /// Already sent.
    Done,
    NeedsUser,
    /// Behind an earlier item that has not gone out.
    Wait,
    Send,
}

pub open spec fn visit_spec(phase: Phase, held_back: bool) -> Visit {
    match phase {
        Phase::Sent => Visit::Done,
        Phase::Failed | Phase::Unknown | Phase::Sending => Visit::NeedsUser,
        Phase::Pending => if held_back { Visit::Wait } else { Visit::Send },
    }
}

/// `held_back`: an earlier item of the same conversation has not gone out.
pub fn visit(phase: &Phase, held_back: bool) -> (r: Visit)
    ensures
        r == visit_spec(*phase, held_back),
        r == Visit::Send ==> *phase == Phase::Pending && !held_back,
{
    match phase {
        Phase::Sent => Visit::Done,
        Phase::Failed | Phase::Unknown | Phase::Sending => Visit::NeedsUser,
        Phase::Pending => if held_back { Visit::Wait } else { Visit::Send },
    }
}

pub open spec fn settle_spec(o: Outcome) -> Phase {
    if o.accepted {
        Phase::Sent
    } else if o.maybe_delivered {
        Phase::Unknown
    } else if o.temporary {
        Phase::Pending
    } else {
        Phase::Failed
    }
}

/// Where an attempt leaves the item.
pub fn settle(o: &Outcome) -> (r: Phase)
    ensures
        r == settle_spec(*o),
        r == Phase::Pending ==> !o.accepted && !o.maybe_delivered,
        o.maybe_delivered && !o.accepted ==> r == Phase::Unknown,
{
    if o.accepted {
        Phase::Sent
    } else if o.maybe_delivered {
        Phase::Unknown
    } else if o.temporary {
        Phase::Pending
    } else {
        Phase::Failed
    }
}

pub open spec fn holds_back_spec(phase: Phase) -> bool {
    phase != Phase::Sent
}

/// Whether an item in this phase holds back the later ones of its conversation.
pub fn holds_back(phase: &Phase) -> (r: bool)
    ensures
        r == holds_back_spec(*phase),
{
    !matches!(phase, Phase::Sent)
}

pub open spec fn recover_spec(phase: Phase) -> Phase {
    if phase == Phase::Sending { Phase::Unknown } else { phase }
}

/// After a restart: whether an interrupted send went out is not known.
pub fn recover(phase: Phase) -> (r: Phase)
    ensures
        r == recover_spec(phase),
{
    match phase {
        Phase::Sending => Phase::Unknown,
        other => other,
    }
}

pub open spec fn may_retry_spec(phase: Phase) -> bool {
    phase == Phase::Failed || phase == Phase::Unknown
}

/// Whether the user may ask for another attempt.
pub fn may_retry(phase: &Phase) -> (r: bool)
    ensures
        r == may_retry_spec(*phase),
{
    matches!(phase, Phase::Failed | Phase::Unknown)
}

/// Everything that can happen to one queued item.
pub enum Event {
    /// A flush reaches it. It is stored as `Sending` before any network call.
    Flush { held_back: bool },
    /// Its attempt ended.
    Finished(Outcome),
    Restart,
    /// The user asked to send it again.
    Retry,
}

/// An item's phase, and whether an attempt since the user last asked for it
/// may have been delivered.
pub struct Life {
    pub phase: Phase,
    pub maybe_out: bool,
}

pub open spec fn step(s: Life, e: Event) -> Life {
    match e {
        Event::Flush { held_back } => if visit_spec(s.phase, held_back) == Visit::Send {
            Life { phase: Phase::Sending, ..s }
        } else {
            s
        },
        Event::Finished(o) => if s.phase == Phase::Sending {
            Life {
                phase: settle_spec(o),
                maybe_out: s.maybe_out || o.accepted || o.maybe_delivered,
            }
        } else {
            s
        },
        Event::Restart => Life {
            phase: recover_spec(s.phase),
            maybe_out: s.maybe_out || s.phase == Phase::Sending,
        },
        Event::Retry => if may_retry_spec(s.phase) {
            Life { phase: Phase::Pending, maybe_out: false }
        } else {
            s
        },
    }
}

pub open spec fn life(events: Seq<Event>) -> Life
    decreases events.len(),
{
    if events.len() == 0 {
        Life { phase: Phase::Pending, maybe_out: false }
    } else {
        step(life(events.drop_last()), events.last())
    }
}

/// Whatever happened before, a flush that sends an item does so only when no
/// earlier attempt may have been delivered, unless the user asked again.
pub proof fn lemma_never_sent_twice(events: Seq<Event>, held_back: bool)
    ensures
        visit_spec(life(events).phase, held_back) == Visit::Send ==> !life(events).maybe_out,
{
    lemma_waiting_is_undelivered(events);
}

proof fn lemma_waiting_is_undelivered(events: Seq<Event>)
    ensures
        life(events).phase == Phase::Pending || life(events).phase == Phase::Sending
            ==> !life(events).maybe_out,
    decreases events.len(),
{
    if events.len() > 0 {
        lemma_waiting_is_undelivered(events.drop_last());
    }
}

/// An item as a flush finds it, and how its attempt would end.
pub struct Queued {
    pub phase: Phase,
    pub outcome: Outcome,
}

/// Its phase once the flush has passed it.
pub open spec fn passed(q: Queued, held_back: bool) -> Phase {
    if visit_spec(q.phase, held_back) == Visit::Send { settle_spec(q.outcome) } else { q.phase }
}

/// Whether the first `n` items of a conversation hold back the next one.
pub open spec fn held_back_at(queue: Seq<Queued>, n: nat) -> bool
    recommends
        n <= queue.len(),
    decreases n,
{
    if n == 0 {
        false
    } else {
        let before = held_back_at(queue, (n - 1) as nat);
        before || holds_back_spec(passed(queue[n - 1], before))
    }
}

/// In one flush, item `n` is sent only when every earlier item of its
/// conversation has been sent.
pub proof fn lemma_in_order(queue: Seq<Queued>, n: nat, i: nat)
    requires
        i < n < queue.len(),
        visit_spec(queue[n as int].phase, held_back_at(queue, n)) == Visit::Send,
    ensures
        passed(queue[i as int], held_back_at(queue, i)) == Phase::Sent,
{
    lemma_open_prefix(queue, n, i);
}

proof fn lemma_open_prefix(queue: Seq<Queued>, n: nat, i: nat)
    requires
        i < n <= queue.len(),
        !held_back_at(queue, n),
    ensures
        passed(queue[i as int], held_back_at(queue, i)) == Phase::Sent,
    decreases n,
{
    if i < n - 1 {
        lemma_open_prefix(queue, (n - 1) as nat, i);
    }
}

} // verus!
