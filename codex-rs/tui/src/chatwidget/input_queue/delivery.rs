//! Writable handoff and selection. Native branches inspect scalar observations only;
//! the caller continues to own every queue slot, editor draft and user operation.

use core::arch::asm;

use super::*;
use crate::bottom_pane::QueuedInputAction;
use crate::chatwidget::UserMessageSource;
use crate::chatwidget::user_messages::Kind;

impl InputQueueState {
    pub(in crate::chatwidget) fn withdrawal_index(&self) -> Option<usize> {
        let mut fallback = None;
        for (index, entry) in self.queued_user_messages.iter().enumerate().rev() {
            // SAFETY: only scalar observations are tested. Save the tail once in case
            // every occurrence is a rejection; otherwise take the newest ordinary edit.
            unsafe {
                asm!(
                    "test {rejected}, {rejected}",
                    "jz {select}",
                    "test {saved}, {saved}",
                    "jnz {skip}",
                    "jmp {save}",
                    rejected = in(reg_byte) u8::from(entry.active_rejection()),
                    saved = in(reg_byte) u8::from(fallback.is_some()),
                    select = label { return Some(index); },
                    save = label { fallback = Some(index); },
                    skip = label {},
                    options(noreturn, nomem, nostack)
                )
            }
        }
        fallback
    }

    pub(in crate::chatwidget) fn next_input(&self) -> Option<usize> {
        let mut best = None;
        let mut priority = 0u8;
        for (index, entry) in self.queued_user_messages.iter().enumerate() {
            // SAFETY: read-only register inputs and declared exits. A tie keeps the
            // earlier occurrence. A retry outranks even the oldest rejection.
            unsafe {
                asm!(
                    "cmp {kind}, {retry}",
                    "je {first}",
                    "cmp {kind}, {unsent}",
                    "jne {skip}",
                    "test {rejected}, {rejected}",
                    "jnz 2f",
                    "test {priority}, {priority}",
                    "jnz {skip}",
                    "jmp {ordinary}",
                    "2:",
                    "cmp {priority}, 2",
                    "jae {skip}",
                    "jmp {rejection}",
                    kind = in(reg_byte) entry.delivery.kind() as u8,
                    retry = const Kind::Retry as u8,
                    unsent = const Kind::Unsent as u8,
                    rejected = in(reg_byte) u8::from(entry.rejected),
                    priority = in(reg_byte) priority,
                    first = label { return Some(index); },
                    skip = label {},
                    ordinary = label {
                        priority = 1;
                        best = Some(index);
                    },
                    rejection = label {
                        priority = 2;
                        best = Some(index);
                    },
                    options(noreturn, nomem, nostack)
                )
            }
        }
        best
    }
}

impl crate::chatwidget::ChatWidget {
    pub(in crate::chatwidget) fn writable_input(&self) -> Writable {
        // SAFETY: immutable registers and branch exits only. An editor handoff
        // may restore a retired draft during a later turn without sending anything.
        unsafe {
            asm!(
                "test {paused}, {paused}",
                "jnz {wait}",
                "test {uncertain}, {uncertain}",
                "jnz {wait}",
                "test {configured}, {configured}",
                "jz {edit}",
                "test {fork}, {fork}",
                "jnz {edit}",
                "test {violation}, {violation}",
                "jnz {edit}",
                "test {rate_limit}, {rate_limit}",
                "jnz {edit}",
                "test {recourse}, {recourse}",
                "jnz {edit}",
                "test {blocked}, {blocked}",
                "jnz {edit}",
                "test {running}, {running}",
                "jnz {edit}",
                "jmp {send}",
                paused = in(reg_byte) u8::from(self.input_queue.submissions_paused()),
                uncertain = in(reg_byte) u8::from(self.input_queue.has_unconfirmed_messages()),
                configured = in(reg_byte) u8::from(self.is_session_configured()),
                fork = in(reg_byte) u8::from(self.fork_in_progress),
                violation = in(reg_byte) u8::from(self.has_misalignment_policy_violation()),
                rate_limit = in(reg_byte) u8::from(self.input_queue.rate_limit_recovery_pending),
                recourse = in(reg_byte) u8::from(self.safety_recourse.is_some()),
                blocked = in(reg_byte) u8::from(self.blocks_direct_input),
                running = in(reg_byte) u8::from(self.is_user_turn_pending_or_running()),
                wait = label { return Writable::Wait; },
                edit = label { return Writable::Restore; },
                send = label { return Writable::Submit; },
                options(noreturn, nomem, nostack)
            )
        }
    }
}

impl InputQueueState {
    pub(in crate::chatwidget) fn pending_match(
        &self,
        id: Option<&str>,
        legacy: impl FnOnce(&PendingSteer) -> bool,
    ) -> Option<usize> {
        let exact = id.and_then(|id| {
            self.pending_steers
                .iter()
                .position(|pending| pending.client_id == id)
        });
        // SAFETY: only the ID-presence bit is read. A nonmatching exact ID
        // cannot fall through to comparison with a similar prompt.
        unsafe {
            asm!(
                "test {identified}, {identified}",
                "jnz {exact}",
                "jmp {legacy}",
                identified = in(reg_byte) u8::from(id.is_some()),
                exact = label { return exact; },
                legacy = label { return self.pending_steers.front().filter(|steer| legacy(steer)).map(|_| 0); },
                options(noreturn, nomem, nostack)
            )
        }
    }

    pub(in crate::chatwidget) fn elect_on_interrupt(
        &mut self,
        key: bool,
        running: bool,
        unobstructed: bool,
        vim: bool,
    ) -> bool {
        // SAFETY: only input bits are tested; collection and ownership stay in Rust.
        unsafe {
            asm!(
                "test {key}, {key}",
                "jz {skip}",
                "test {running}, {running}",
                "jz {skip}",
                "test {clear}, {clear}",
                "jz {skip}",
                "test {vim}, {vim}",
                "jnz {skip}",
                "test {eligible}, {eligible}",
                "jz {skip}",
                "jmp {elect}",
                eligible = in(reg_byte) u8::from(self.has_retryable_steers()),
                key = in(reg_byte) u8::from(key),
                running = in(reg_byte) u8::from(running),
                clear = in(reg_byte) u8::from(unobstructed),
                vim = in(reg_byte) u8::from(vim),
                skip = label { return false; },
                elect = label {
                    self.retry_steer_ids = self.pending_steers.iter()
                        .filter(|pending| pending.eligible_for_retry())
                        .map(|pending| pending.client_id.clone())
                        .collect();
                    return true;
                },
                options(noreturn, nomem, nostack)
            )
        }
    }
}

pub(in crate::chatwidget) enum Writable {
    Wait,
    Restore,
    Submit,
}

impl QueuedUserMessage {
    pub(in crate::chatwidget) fn blocks_cut_restore(&self, writable: &Writable) -> bool {
        // SAFETY: only reads scalar facts. Before the first writable dequeue a later
        // controller can extend cancellation, or a receipt can still remove a canceled steer.
        unsafe {
            asm!(
                "test {submit}, {submit}",
                "jnz {no}",
                "test {controller}, {controller}",
                "jnz {yes}",
                "cmp {kind}, {canceled}",
                "jne {no}",
                "test {receipt}, {receipt}",
                "jnz {yes}",
                "jmp {no}",
                submit = in(reg_byte) u8::from(matches!(writable, Writable::Submit)),
                controller = in(reg_byte) u8::from(self.delivery.unreleased_cut().is_some()),
                kind = in(reg_byte) self.delivery.kind() as u8,
                canceled = const Kind::CanceledCut as u8,
                receipt = in(reg_byte) u8::from(self.delivery.receipt_id().is_some()),
                yes = label { return true; },
                no = label { return false; },
                options(noreturn, nomem, nostack)
            )
        }
    }

    pub(in crate::chatwidget) fn restore_order(&self, cut_blocked: bool) -> Option<u8> {
        // SAFETY: read-only scalar branches. Only interrupted edits enter the
        // composer; rejected and ordinary occurrences form two stable FIFO runs.
        unsafe {
            asm!(
                "cmp {kind}, {interrupted}",
                "je 2f",
                "cmp {kind}, {canceled}",
                "jne {skip}",
                "test {blocked}, {blocked}",
                "jnz {skip}",
                "2:",
                "test {rejected}, {rejected}",
                "jnz {first}",
                "jmp {second}",
                kind = in(reg_byte) self.delivery.kind() as u8,
                interrupted = const Kind::Interrupted as u8,
                canceled = const Kind::CanceledCut as u8,
                blocked = in(reg_byte) u8::from(cut_blocked),
                rejected = in(reg_byte) u8::from(self.rejected),
                skip = label { return None; },
                first = label { return Some(0); },
                second = label { return Some(1); },
                options(noreturn, nomem, nostack)
            )
        }
    }

    pub(in crate::chatwidget) fn keep_for_picker(&self) -> bool {
        // SAFETY: the two input observations are read only.
        unsafe {
            asm!(
                "test {held}, {held}",
                "jnz {yes}",
                "cmp {kind}, {uncertain}",
                "je {yes}",
                "jmp {no}",
                kind = in(reg_byte) self.delivery.kind() as u8,
                uncertain = const Kind::Unconfirmed as u8,
                held = in(reg_byte) u8::from(self.picker_held),
                yes = label { return true; },
                no = label { return false; },
                options(noreturn, nomem, nostack)
            )
        }
    }

    pub(in crate::chatwidget) fn hold_for_picker(&self) -> bool {
        // SAFETY: input-only scalar branches.
        unsafe {
            asm!(
                "cmp {kind}, {unsent}",
                "je {yes}",
                "cmp {kind}, {deferred}",
                "je {yes}",
                "cmp {kind}, {retry}",
                "je {yes}",
                "jmp {no}",
                kind = in(reg_byte) self.delivery.kind() as u8,
                unsent = const Kind::Unsent as u8,
                deferred = const Kind::Deferred as u8,
                retry = const Kind::Retry as u8,
                yes = label { return true; },
                no = label { return false; },
                options(noreturn, nomem, nostack)
            )
        }
    }

    pub(in crate::chatwidget) fn active_rejection(&self) -> bool {
        // SAFETY: input-only scalar branches.
        unsafe {
            asm!(
                "test {rejected}, {rejected}",
                "jz {no}",
                "cmp {kind}, {unsent}",
                "je {yes}",
                "cmp {kind}, {deferred}",
                "je {yes}",
                "jmp {no}",
                rejected = in(reg_byte) u8::from(self.rejected),
                kind = in(reg_byte) self.delivery.kind() as u8,
                unsent = const Kind::Unsent as u8,
                deferred = const Kind::Deferred as u8,
                yes = label { return true; },
                no = label { return false; },
                options(noreturn, nomem, nostack)
            )
        }
    }

    pub(in crate::chatwidget) fn can_merge_with(&self, next: &Self) -> bool {
        // SAFETY: scalar inputs are only compared. Parsing stays with the typed
        // envelope reader; both typed and legacy answers delimit literal groups.
        unsafe {
            asm!(
                "cmp {left}, {right}",
                "jne {no}",
                "test {same_picker}, {same_picker}",
                "jz {no}",
                "cmp {left}, {retry}",
                "je 2f",
                "cmp {left}, {unsent}",
                "jne {no}",
                "test {rejected}, {other_rejected}",
                "jz {no}",
                "jmp {literal}",
                "2:",
                "test {same_batch}, {same_batch}",
                "jz {no}",
                "jmp {literal}",
                left = in(reg_byte) self.delivery.kind() as u8,
                right = in(reg_byte) next.delivery.kind() as u8,
                same_picker = in(reg_byte) u8::from(self.picker_held == next.picker_held),
                same_batch = in(reg_byte) u8::from(self.delivery.interruption() == next.delivery.interruption()),
                rejected = in(reg_byte) u8::from(self.rejected),
                other_rejected = in(reg_byte) u8::from(next.rejected),
                retry = const Kind::Retry as u8,
                unsent = const Kind::Unsent as u8,
                no = label { return false; },
                literal = label { return [self, next].iter().all(|entry| entry.literal_prompt()); },
                options(noreturn, nomem, nostack)
            )
        }
    }

    fn literal_prompt(&self) -> bool {
        // SAFETY: only scalar facts are tested; no writes to input registers.
        unsafe {
            asm!(
                "test {literal}, {prompt}",
                "jz {no}",
                "test {envelope}, {envelope}",
                "jnz {no}",
                "jmp {yes}",
                literal = in(reg_byte) u8::from(self.action == QueuedInputAction::Literal),
                prompt = in(reg_byte) u8::from(self.source == UserMessageSource::Prompt),
                envelope = in(reg_byte) u8::from(crate::async_question_reply::parse(&self.text).is_some()),
                yes = label { return true; },
                no = label { return false; },
                options(noreturn, nomem, nostack)
            )
        }
    }
}
