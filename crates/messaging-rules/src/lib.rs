//! The decisions behind message sync and the offline send queue, proved with
//! [Verus](https://github.com/verus-lang/verus).
//!
//! Every function is pure: no I/O, no clock, no locks. Its `ensures` clauses
//! say what it guarantees, and Verus proves the code meets them for every
//! input. `messaging-store` calls these functions, so the code that runs is
//! the code that was proved. The README lists what is proved and what is not.
//!
//! Verify with `cargo verus verify -p messaging-rules`. A plain `cargo build`
//! erases the specs and proofs.

// Verus reads `Vec` views directly and has no specs for the std helpers clippy
// would use instead.
#![allow(clippy::ptr_arg, clippy::len_zero, clippy::implicit_saturating_add)]

pub mod held;
pub mod marks;
pub mod outbox;
