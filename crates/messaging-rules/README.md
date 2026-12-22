# messaging-rules

The decisions behind message sync and the offline send queue, separated from networks, storage and clocks so that [Verus](https://github.com/verus-lang/verus) can prove them for every input. `messaging-store` calls this crate, so the code that runs is the code that was proved. A normal build erases the proofs.

Check the proofs with `scripts/verus.sh` (CI runs it on every pull request).

## Proved

| Rule | Where |
|---|---|
| A queued message is never sent again on its own once an earlier attempt may have been delivered, across flushes, failures and restarts | `outbox::lemma_never_sent_twice` |
| In a conversation, a message goes out only after every earlier one was sent | `outbox::lemma_in_order` |
| Recording a history walk marks as held exactly what was held before plus what the walk saw, so a gap is never hidden | `held::Held::walked` |
| Pruning keeps exactly the coverage from the oldest kept message on | `held::Held::pruned` |
| Backfill stops only when nothing up to the newest held message is missing | `held::Held::whole` |
| Live messages extend held history only after a walk that began after the last missed event | `marks::lemma_live_means_caught_up` |

## Assumed

The proofs hold as long as the code around them keeps these promises. Tests cover them; nothing proves them.

- The network lists history newest first and leaves nothing out of a page.
- A client reports `Delivery::Unknown` whenever a failed send may have gone out.
- The store saves an item as `Sending` before the network call, commits a batch whole or not at all, and one engine flushes one account's queue.
- `messaging-store` maps its types to these rules correctly (`ranges.rs`, and `phase` and `outcome` in `sync.rs`).
- Verus, its Z3 solver and the Rust compiler are correct.
