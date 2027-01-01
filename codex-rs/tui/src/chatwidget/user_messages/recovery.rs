//! Decisions over individual input occurrences. The queues themselves remain the only record of
//! pending transmissions, interruption cuts and receipt identities.

use core::arch::asm;

use super::*;

#[derive(Clone, Copy)]
pub(super) enum Event {
    Hold,
    Request,
    Complete,
    Interrupt,
    Defer,
    Cancel,
    Dequeue,
    Fork,
}

enum Change {
    Keep,
    Hold,
    ForgetAndHold,
    Request,
    Interrupt,
    Cancel,
    Defer,
    Release,
    Unsend,
}

#[derive(Clone, Copy)]
pub(in crate::chatwidget) enum Kind {
    Unsent,
    Deferred,
    Held,
    Requested,
    Retry,
    Unconfirmed,
    Interrupted,
    CanceledCut,
}

pub(super) fn transfer_to_fork(picker_held: bool) -> bool {
    // SAFETY: the read-only flag identifies input owned by the source picker.
    unsafe {
        asm!(
            "test {held}, {held}",
            "jnz {source}",
            "jmp {transfer}",
            held = in(reg_byte) u8::from(picker_held),
            source = label { return false; },
            transfer = label { return true; },
            options(noreturn, nomem, nostack)
        )
    }
}

impl MessageDelivery {
    pub(in crate::chatwidget) fn kind(&self) -> Kind {
        match self {
            Self::Unsent => Kind::Unsent,
            Self::Deferred(_) => Kind::Deferred,
            Self::Held(_) => Kind::Held,
            Self::InterruptRequested(_) => Kind::Requested,
            Self::Retry { .. } => Kind::Retry,
            Self::Unconfirmed(_) => Kind::Unconfirmed,
            Self::Interrupted(_) => Kind::Interrupted,
            Self::CanceledCut(_) => Kind::CanceledCut,
        }
    }

    pub(in crate::chatwidget) fn unreleased_cut(&self) -> Option<usize> {
        let released = matches!(self, Self::Retry { released: true, .. });
        // SAFETY: only reads scalar inputs. Neither a covered edit nor a retry
        // surviving first release controls the cut.
        unsafe {
            asm!(
                "cmp {kind}, {retry}",
                "jne {none}",
                "test {released}, {released}",
                "jnz {none}",
                "jmp {cut}",
                kind = in(reg_byte) self.kind() as u8,
                retry = const Kind::Retry as u8,
                released = in(reg_byte) u8::from(released),
                none = label { return None; },
                cut = label { return self.interruption(); },
                options(noreturn, nomem, nostack)
            )
        }
    }
}

impl QueuedUserMessage {
    fn change(&self, event: Event, cut: usize) -> Change {
        // Cuts start at one. Zero denotes a message without a controller.
        let owner = self.delivery.interruption().unwrap_or_default();
        // SAFETY: only compares scalar inputs. All paths exit via labels, without touching
        // Rust storage, modifying input registers or assuming any enum layout.
        unsafe {
            asm!(
                "cmp {event}, {fork}",
                "je 2f",
                "cmp {event}, {dequeue}",
                "je 3f",
                "cmp {event}, {defer}",
                "je 4f",
                "cmp {event}, {cancel}",
                "je 5f",
                "cmp {kind}, {requested}",
                "je 6f",
                "cmp {event}, {complete}",
                "je {keep}",
                "cmp {kind}, {unsent}",
                "je 6f",
                "cmp {kind}, {retry}",
                "je 6f",
                "cmp {kind}, {deferred}",
                "je 6f",
                "jmp {keep}",
                // Fork: a deferred edit has not reached its first writable dequeue.
                "2:",
                "cmp {kind}, {unsent}",
                "je {keep}",
                "cmp {kind}, {uncertain}",
                "je {keep}",
                "jmp {forget}",
                // Only dequeue of the matching cut releases its edits and surviving retries.
                "3:",
                "cmp {owner}, {cut}",
                "jne {keep}",
                "cmp {kind}, {deferred}",
                "je {unsend}",
                "jmp {release}",
                "4:",
                "cmp {kind}, {unsent}",
                "je {protect}",
                "jmp {keep}",
                // Cancellation covers retained cuts through this boundary, never newer work.
                "5:",
                "test {owner}, {owner}",
                "jz {keep}",
                "cmp {owner}, {cut}",
                "ja {keep}",
                "6:",
                "test {answer}, {answer}",
                "jnz {held}",
                "cmp {event}, {request}",
                "je {requested_change}",
                "cmp {event}, {interrupt}",
                "je {editing}",
                "cmp {event}, {cancel}",
                "je {canceled}",
                "jmp {held}",
                event = in(reg_byte) event as u8,
                kind = in(reg_byte) self.delivery.kind() as u8,
                owner = in(reg) owner,
                cut = in(reg) cut,
                answer = in(reg_byte) u8::from(self.source == UserMessageSource::QuestionAnswer),
                fork = const Event::Fork as u8,
                dequeue = const Event::Dequeue as u8,
                defer = const Event::Defer as u8,
                cancel = const Event::Cancel as u8,
                complete = const Event::Complete as u8,
                interrupt = const Event::Interrupt as u8,
                request = const Event::Request as u8,
                requested = const Kind::Requested as u8,
                unsent = const Kind::Unsent as u8,
                uncertain = const Kind::Unconfirmed as u8,
                retry = const Kind::Retry as u8,
                deferred = const Kind::Deferred as u8,
                keep = label { return Change::Keep; },
                forget = label { return Change::ForgetAndHold; },
                unsend = label { return Change::Unsend; },
                release = label { return Change::Release; },
                protect = label { return Change::Defer; },
                held = label { return Change::Hold; },
                requested_change = label { return Change::Request; },
                editing = label { return Change::Interrupt; },
                canceled = label { return Change::Cancel; },
                options(noreturn, nomem, nostack)
            )
        }
    }
}

#[derive(Clone, Copy)]
pub(in crate::chatwidget) enum PendingRecovery {
    Preserve,
    Restore,
    Continued,
    Disconnected,
    Observe,
    Interrupt,
    Reject,
}

enum PendingChange {
    Keep,
    Retry,
    Hold,
    Uncertain,
    Edit,
    Unsend,
}

impl PendingSteer {
    fn change(
        &self,
        event: PendingRecovery,
        elected: bool,
        uncertain: bool,
        election: bool,
    ) -> PendingChange {
        // SAFETY: branch-only scalar decision. Each label returns a typed effect; IDs and
        // message bodies never cross the register boundary.
        unsafe {
            asm!(
                "cmp {event}, {disconnect}",
                "je {protect}",
                "cmp {event}, {observe}",
                "jne 2f",
                "test {uncertain}, {uncertain}",
                "jz {keep}",
                "test {election}, {election}",
                "jz {keep}",
                "2:",
                "test {manual}, {manual}",
                "jnz {hold}",
                "cmp {event}, {restore}",
                "je {unsent}",
                "cmp {event}, {reject}",
                "je {unsent}",
                "cmp {event}, {interrupt}",
                "je 3f",
                "test {elected}, {elected}",
                "jnz {keep}",
                "jmp {protect}",
                "3:",
                "test {elected}, {elected}",
                "jnz {retry}",
                "test {uncertain}, {uncertain}",
                "jz 4f",
                "test {election}, {election}",
                "jnz {protect}",
                "4:",
                "test {answer}, {answer}",
                "jnz {hold}",
                "jmp {edit}",
                event = in(reg_byte) event as u8,
                manual = in(reg_byte) u8::from(self.manual_hold),
                answer = in(reg_byte) u8::from(self.source == UserMessageSource::QuestionAnswer),
                elected = in(reg_byte) u8::from(elected),
                uncertain = in(reg_byte) u8::from(uncertain),
                election = in(reg_byte) u8::from(election),
                disconnect = const PendingRecovery::Disconnected as u8,
                observe = const PendingRecovery::Observe as u8,
                restore = const PendingRecovery::Restore as u8,
                reject = const PendingRecovery::Reject as u8,
                interrupt = const PendingRecovery::Interrupt as u8,
                keep = label { return PendingChange::Keep; },
                retry = label { return PendingChange::Retry; },
                hold = label { return PendingChange::Hold; },
                protect = label { return PendingChange::Uncertain; },
                edit = label { return PendingChange::Edit; },
                unsent = label { return PendingChange::Unsend; },
                options(noreturn, nomem, nostack)
            )
        }
    }

    pub(in crate::chatwidget) fn eligible_for_retry(&self) -> bool {
        self.retry_candidate(true)
    }

    fn retry_candidate(&self, selected: bool) -> bool {
        // SAFETY: read-only bits; a held occurrence cannot be elected or keep a cut alive.
        unsafe {
            asm!(
                "test {selected}, {selected}",
                "jz {no}",
                "test {held}, {held}",
                "jnz {no}",
                "jmp {yes}",
                selected = in(reg_byte) u8::from(selected),
                held = in(reg_byte) u8::from(self.manual_hold),
                yes = label { return true; },
                no = label { return false; },
                options(noreturn, nomem, nostack)
            )
        }
    }
    pub(in crate::chatwidget) fn rejected_delivery(&self) -> MessageDelivery {
        match self.change(PendingRecovery::Reject, false, false, false) {
            PendingChange::Hold => MessageDelivery::Held(None),
            PendingChange::Unsend => MessageDelivery::Unsent,
            _ => unreachable!("rejection cannot retain a receipt"),
        }
    }
}

impl PendingRecovery {
    pub(in crate::chatwidget) fn on_attach(input: &ThreadInputState, preserve: bool) -> Self {
        // SAFETY: read-only observations and declared exits only. A still-running owner
        // can receive its own terminal; a disconnected transmission needs a receipt.
        unsafe {
            asm!(
                "test {preserve}, {preserve}",
                "jnz {keep}",
                "test {disconnect}, {disconnect}",
                "jnz {protect}",
                "test {uncertain}, {uncertain}",
                "jz {restore}",
                "test {running}, {running}",
                "jnz {observe}",
                "jmp {continued}",
                preserve = in(reg_byte) u8::from(preserve),
                disconnect = in(reg_byte) u8::from(input.reconnect_pending),
                uncertain = in(reg_byte) u8::from(input.has_unconfirmed_messages()),
                running = in(reg_byte) u8::from(input.running_input_owner().is_some()),
                keep = label { return Self::Preserve; },
                observe = label { return Self::Observe; },
                protect = label { return Self::Disconnected; },
                restore = label { return Self::Restore; },
                continued = label { return Self::Continued; },
                options(noreturn, nomem, nostack)
            )
        }
    }
}

impl QueueRecovery<'_> {
    pub(in crate::chatwidget) fn hold(mut self) {
        self.mark(Event::Hold, 0);
    }

    pub(in crate::chatwidget) fn request_interrupt(mut self) {
        self.mark(Event::Request, 0);
    }

    pub(in crate::chatwidget) fn keep_uninterrupted_edits(mut self) {
        self.elected.clear();
        self.mark(Event::Complete, 0);
    }

    pub(super) fn mark(&mut self, event: Event, cut: usize) {
        for message in self.queue.iter_mut() {
            let id = || message.delivery.receipt_id().map(str::to_owned);
            message.delivery = match message.change(event, cut) {
                Change::Keep => continue,
                Change::Hold => MessageDelivery::Held(id()),
                Change::ForgetAndHold => MessageDelivery::Held(None),
                Change::Interrupt => MessageDelivery::Interrupted(id()),
                Change::Cancel => MessageDelivery::CanceledCut(id()),
                Change::Request => MessageDelivery::InterruptRequested(id()),
                Change::Defer => MessageDelivery::Deferred(cut),
                Change::Unsend => MessageDelivery::Unsent,
                Change::Release => {
                    let MessageDelivery::Retry { released, .. } = &mut message.delivery else {
                        unreachable!("only a surviving retry shares the dequeued cut")
                    };
                    *released = true;
                    continue;
                }
            };
        }
    }

    pub(in crate::chatwidget) fn release(&mut self, selected: &MessageDelivery) {
        if let Some(cut) = selected.unreleased_cut() {
            self.mark(Event::Dequeue, cut);
        }
    }

    pub(in crate::chatwidget) fn interrupt(mut self, disconnected: bool) -> bool {
        // SAFETY: read-only scalar branch. A disconnected interruption holds the
        // queue; pending transmissions still need reconciliation on reattachment.
        unsafe {
            asm!(
                "test {disconnected}, {disconnected}",
                "jnz {hold}",
                "jmp {settle}",
                disconnected = in(reg_byte) u8::from(disconnected),
                hold = label {
                    self.hold();
                    return false;
                },
                settle = label {
                    let retry = self.recover_pending(PendingRecovery::Interrupt);
                    self.elected.clear();
                    return retry;
                },
                options(noreturn, nomem, nostack)
            )
        }
    }

    // Snapshot the election before processing any occurrence. A stale ID left by
    // rejection or confirmation is not a controller for an unrelated transmission.
    pub(in crate::chatwidget) fn recover_pending(&mut self, event: PendingRecovery) -> bool {
        let uncertain = self
            .queue
            .iter()
            .any(|entry| matches!(entry.delivery, MessageDelivery::Unconfirmed(_)));
        let election = self
            .pending
            .iter()
            .any(|steer| steer.retry_candidate(self.elected.contains(&steer.client_id)));
        let mut retry = Vec::new();
        for _ in 0..self.pending.len() {
            let steer = self.pending.pop_back().expect("original pending steer");
            let change = steer.change(
                event,
                self.elected.contains(&steer.client_id),
                uncertain,
                election,
            );
            match change {
                PendingChange::Keep => self.pending.push_front(steer),
                PendingChange::Retry => retry.push(steer),
                PendingChange::Uncertain => self
                    .queue
                    .push_front(steer.into_queued(|id| MessageDelivery::Unconfirmed(Some(id)))),
                PendingChange::Hold => self
                    .queue
                    .push_front(steer.into_queued(|id| MessageDelivery::Held(Some(id)))),
                PendingChange::Edit => self
                    .queue
                    .push_front(steer.into_queued(|id| MessageDelivery::Interrupted(Some(id)))),
                PendingChange::Unsend => self
                    .queue
                    .push_front(steer.into_queued(|_| MessageDelivery::Unsent)),
            }
        }
        // SAFETY: event and count are immutable scalar inputs. Branches choose whether
        // this terminal creates a cut, returns edits, or leaves existing cuts alone.
        unsafe {
            asm!(
                "cmp {event}, {interrupt}",
                "jne {done}",
                "test {count}, {count}",
                "jz {restore}",
                "jmp {defer}",
                event = in(reg_byte) event as u8,
                interrupt = const PendingRecovery::Interrupt as u8,
                count = in(reg) retry.len(),
                done = label { return false; },
                restore = label {
                    self.mark(Event::Interrupt, 0);
                    return false;
                },
                defer = label {
                    let batch = self.queue.iter().filter_map(|entry| entry.delivery.interruption()).max().unwrap_or_default() + 1;
                    self.mark(Event::Defer, batch);
                    for steer in retry {
                        self.queue.push_front(steer.into_queued(|client_id| MessageDelivery::Retry {
                            client_id,
                            batch,
                            released: false,
                        }));
                    }
                    return true;
                },
                options(noreturn, nomem, nostack)
            )
        }
    }

    fn observe_removal(&mut self, disconnected: bool, opener: bool, elected: bool) {
        // SAFETY: branch-only scalar inputs. Reconcile the still-intact occurrences
        // before the evidence for either side of an interrupted cut disappears.
        unsafe {
            asm!(
                "test {disconnected}, {disconnected}",
                "jnz {skip}",
                "test {opener}, {opener}",
                "jnz {observe}",
                "test {elected}, {elected}",
                "jz {skip}",
                "jmp {observe}",
                disconnected = in(reg_byte) u8::from(disconnected),
                opener = in(reg_byte) u8::from(opener),
                elected = in(reg_byte) u8::from(elected),
                skip = label { return },
                observe = label { self.recover_pending(PendingRecovery::Observe); },
                options(noreturn, nomem, nostack)
            )
        }
    }

    pub(in crate::chatwidget) fn confirm(
        mut self,
        disconnected: bool,
        confirmed: impl Fn(&str) -> bool,
    ) {
        let opener = self.queue.iter().any(|entry| {
            matches!(&entry.delivery, MessageDelivery::Unconfirmed(Some(id)) if confirmed(id))
        });
        self.observe_removal(
            disconnected,
            opener,
            self.elected.iter().any(|id| confirmed(id)),
        );
        self.pending
            .retain(|pending| !confirmed(&pending.client_id));
        self.retain(|message| !message.delivery.receipt_id().is_some_and(&confirmed));
    }

    pub(in crate::chatwidget) fn take_pending(mut self, index: usize) -> Option<PendingSteer> {
        let target = self.pending.get(index)?;
        if !target.retry_candidate(self.elected.contains(&target.client_id)) {
            return self.pending.remove(index);
        }
        let id = target.client_id.clone();
        self.recover_pending(PendingRecovery::Observe);
        let index = self
            .pending
            .iter()
            .position(|steer| steer.client_id == id)?;
        self.pending.remove(index)
    }

    pub(in crate::chatwidget) fn retain(mut self, keep: impl Fn(&QueuedUserMessage) -> bool) {
        let mut cancellations = HashSet::new();
        self.queue.retain(|message| {
            if keep(message) {
                return true;
            }
            if let Some(batch) = message.delivery.unreleased_cut() {
                cancellations.insert(batch);
            }
            false
        });
        self.cancel_unreleased(cancellations);
    }

    pub(in crate::chatwidget) fn remove_for_edit(
        mut self,
        index: usize,
    ) -> Option<QueuedUserMessage> {
        // Recovery prepends new occurrences. Keep the original selection relative to the tail.
        let offset = self.queue.len().checked_sub(index)?;
        let opener = matches!(
            self.queue.get(index)?.delivery,
            MessageDelivery::Unconfirmed(_)
        );
        self.observe_removal(false, opener, false);
        let message = self.queue.remove(self.queue.len() - offset)?;
        if let Some(batch) = message.delivery.unreleased_cut() {
            self.cancel_unreleased(HashSet::from([batch]));
        }
        Some(message)
    }

    fn cancel_unreleased(&mut self, cancellations: HashSet<usize>) {
        if cancellations.is_empty() {
            return;
        }
        let survivors: HashSet<_> = self
            .queue
            .iter()
            .filter_map(|entry| entry.delivery.unreleased_cut())
            .collect();
        let mut boundary = 0usize;
        for batch in cancellations {
            // SAFETY: only the register holding the highest lost cut changes. A remaining
            // controller protects its own batch, but not against cancellation of a later cut.
            unsafe {
                asm!(
                    "test {survives}, {survives}",
                    "jnz 2f",
                    "cmp {batch}, {boundary}",
                    "cmova {boundary}, {batch}",
                    "2:",
                    survives = in(reg_byte) u8::from(survivors.contains(&batch)),
                    batch = in(reg) batch,
                    boundary = inout(reg) boundary,
                    options(nomem, nostack)
                )
            }
        }
        if boundary != 0 {
            self.mark(Event::Cancel, boundary);
        }
    }
}
