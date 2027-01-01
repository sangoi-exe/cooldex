//! Request-local sampling policy. Rust owns response payloads, signals, and I/O;
//! native branches select the action before those effects are applied.

use super::SamplingFailure;
use super::SamplingRequestResult;
use crate::client_common::ResponseStream;
use crate::stream_events_utils::ToolDispatch;
use core::arch::asm;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SamplingContinuation {
    InspectPending,
    Independent,
    MailboxCutoff,
}

impl SamplingContinuation {
    pub(super) fn needs_request(self, pending: bool) -> bool {
        // SAFETY: read-only scalars; both exits return a typed result.
        unsafe {
            asm!(
                "cmp {mode}, {inspect}",
                "jne {yes}",
                "test {pending}, {pending}",
                "jnz {yes}",
                "jmp {no}",
                mode = in(reg_byte) self as u8,
                inspect = const Self::InspectPending as u8,
                pending = in(reg_byte) pending as u8,
                yes = label { return true; },
                no = label { return false; },
                options(noreturn, nomem, nostack)
            )
        }
    }

    // Merge-safety anchor: mail-only cutoff must deliver on the first ordinary
    // request. Only independent work can run ahead, and not ahead of a steer.
    pub(super) fn check_human_after_compaction(self, preempted: bool) -> bool {
        // SAFETY: only read scalar observations and branch to declared exits.
        unsafe {
            asm!(
                "cmp {mode}, {independent}",
                "jne {drain}",
                "test {preempted}, {preempted}",
                "jnz {drain}",
                "jmp {check}",
                mode = in(reg_byte) self as u8,
                independent = const Self::Independent as u8,
                preempted = in(reg_byte) preempted as u8,
                drain = label { return false; },
                check = label { return true; },
                options(noreturn, nomem, nostack)
            )
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum AttemptExit {
    Completed,
    Interrupted,
    MapperEof,
    Cutoff,
    RetryWithGuidance,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum ResponseDrain {
    #[default]
    Open,
    Lite,
    MapperStopped,
}

#[derive(Clone, Copy)]
pub(super) enum Trigger {
    Poll,
    Scheduled,
    Mail,
}

#[derive(PartialEq, Eq)]
pub(super) enum Read {
    Listen,
    AwaitAdmission,
    Draining,
    Cutoff,
}

// Merge-safety anchor: a Lite drain describes the transport, not who needs another
// request. Mail can interrupt an attempt that already owes a tool result.
#[derive(Default)]
pub(super) struct AttemptContinuation {
    drain: ResponseDrain,
    scheduled: bool,
    pub(super) draining_for_mailbox: bool,
    independent: bool,
    retained_final: bool,
    last_agent_message: Option<String>,
}

impl AttemptContinuation {
    // Merge-safety anchor: consume the Lite sender once and join any existing
    // drain. Stop mapper reads, not delivery of already observed errors and usage.
    pub(super) fn read(
        &mut self,
        trigger: Trigger,
        stream: &mut ResponseStream,
        lite: bool,
        empty: bool,
        human: bool,
    ) -> Read {
        enum Action {
            Stop,
            Interrupt,
            Join,
            Cutoff,
        }
        // SAFETY: no memory or stack operands. Effect code runs after the branch.
        let action = 'decision: {
            unsafe {
                asm!(
                    "cmp {trigger}, {mail}",
                    "je 4f",
                    "cmp {state}, {open}",
                    "jne {join}",
                    "cmp {trigger}, {scheduled}",
                    "je 3f",
                    "test {empty}, {empty}",
                    "jz {wait}",
                    "test {human}, {human}",
                    "jz {listen}",
                    "test {lite}, {lite}",
                    "jz {stop}",
                    "test {sender}, {sender}",
                    "jz {stop}",
                    "jmp {interrupt}",
                    "3:",
                    "test {human}, {human}",
                    "jnz {wait}",
                    "test {sender}, {sender}",
                    "jz {stop}",
                    "test {lite}, {lite}",
                    "jz {listen}",
                    "jmp {interrupt}",
                    "4:",
                    "cmp {state}, {draining}",
                    "je {join}",
                    "test {lite}, {lite}",
                    "jz {cutoff}",
                    "test {sender}, {sender}",
                    "jz {cutoff}",
                    "jmp {interrupt}",
                    trigger = in(reg_byte) trigger as u8,
                    state = in(reg_byte) self.drain as u8,
                    empty = in(reg_byte) empty as u8,
                    human = in(reg_byte) human as u8,
                    lite = in(reg_byte) lite as u8,
                    sender = in(reg_byte) stream.interrupt.is_some() as u8,
                    mail = const Trigger::Mail as u8,
                    scheduled = const Trigger::Scheduled as u8,
                    open = const ResponseDrain::Open as u8,
                    draining = const ResponseDrain::Lite as u8,
                    wait = label { return Read::AwaitAdmission; },
                    listen = label { return Read::Listen; },
                    stop = label { break 'decision Action::Stop; },
                    interrupt = label { break 'decision Action::Interrupt; },
                    join = label { break 'decision Action::Join; },
                    cutoff = label { break 'decision Action::Cutoff; },
                    options(noreturn, nomem, nostack)
                )
            }
        };
        self.draining_for_mailbox |= matches!(trigger, Trigger::Mail);
        self.scheduled |= matches!(trigger, Trigger::Scheduled);
        match action {
            Action::Stop => {
                stream.consumer_dropped.cancel();
                self.drain = ResponseDrain::MapperStopped;
            }
            Action::Interrupt => {
                let interrupt = stream.interrupt.take().expect("observed interrupt sender");
                // The receiver can already have buffered completion.
                let _ = interrupt.send(codex_api::ResponseInterrupt::Drain);
                self.drain = ResponseDrain::Lite;
            }
            Action::Join => {}
            Action::Cutoff => return Read::Cutoff,
        }
        Read::Draining
    }

    pub(super) fn mapper_stopped(&self) -> bool {
        self.drain == ResponseDrain::MapperStopped
    }

    // Merge-safety anchor: do not consume the original peer-close error when
    // a Lite drain lost an admitted item. Mapper EOF is a separate event.
    pub(super) fn close(&self, peer: bool, empty: bool) -> Option<AttemptExit> {
        // SAFETY: only read scalar inputs and exit via declared labels.
        unsafe {
            asm!(
                "test {peer}, {peer}",
                "jnz 2f",
                "cmp {state}, {stopped}",
                "je {eof}",
                "jmp {failure}",
                "2:",
                "cmp {state}, {lite}",
                "jne {failure}",
                "test {empty}, {empty}",
                "jnz {cutoff}",
                "jmp {failure}",
                state = in(reg_byte) self.drain as u8,
                peer = in(reg_byte) peer as u8,
                empty = in(reg_byte) empty as u8,
                stopped = const ResponseDrain::MapperStopped as u8,
                lite = const ResponseDrain::Lite as u8,
                eof = label { return Some(AttemptExit::MapperEof); },
                cutoff = label { return Some(AttemptExit::Cutoff); },
                failure = label { return None; },
                options(noreturn, nomem, nostack)
            )
        }
    }

    pub(super) fn tool_dispatch(&self, post_hook: bool) -> ToolDispatch {
        // SAFETY: only read scalar inputs and return a typed dispatch.
        unsafe {
            asm!(
                "test {mail}, {mail}",
                "jnz {abort}",
                "test {hook}, {hook}",
                "jnz {wait}",
                "jmp {now}",
                mail = in(reg_byte) self.draining_for_mailbox as u8,
                hook = in(reg_byte) post_hook as u8,
                abort = label { return ToolDispatch::AbortForMailbox; },
                wait = label { return ToolDispatch::AfterPostRequestHook; },
                now = label { return ToolDispatch::Immediate; },
                options(noreturn, nomem, nostack)
            )
        }
    }

    pub(super) fn observe_item(
        &mut self,
        output: crate::stream_events_utils::OutputItemResult,
        reasoning: bool,
        assistant: bool,
        intermediate: bool,
        human: bool,
        defer_mail: bool,
    ) -> bool {
        // SAFETY: read-only observations; outputs have independent registers. The
        // final bit clears earlier text even when this message has no visible text.
        let mut retained = self.retained_final as u8;
        let mut independent = self.independent as u8;
        let replace: u8;
        let inspect: u8;
        unsafe {
            asm!(
                "or {retained}, {final_item}",
                "or {independent}, {work}",
                "or {replace}, {final_item}",
                "and {inspect}, {intermediate}",
                "or {inspect}, {reasoning}",
                "test {mail}, {mail}",
                "jnz 2f",
                "test {human}, {human}",
                "jnz 2f",
                "test {defer}, {defer}",
                "jz 3f",
                "2:",
                "xor {inspect}, {inspect}",
                "3:",
                retained = inout(reg_byte) retained,
                independent = inout(reg_byte) independent,
                replace = inout(reg_byte) output.last_agent_message.is_some() as u8 => replace,
                inspect = inout(reg_byte) assistant as u8 => inspect,
                work = in(reg_byte) output.needs_follow_up as u8,
                final_item = in(reg_byte) output.retained_final as u8,
                mail = in(reg_byte) self.draining_for_mailbox as u8,
                human = in(reg_byte) human as u8,
                defer = in(reg_byte) defer_mail as u8,
                reasoning = in(reg_byte) reasoning as u8,
                intermediate = in(reg_byte) intermediate as u8,
                options(nomem, nostack)
            )
        }
        self.independent = independent != 0;
        self.retained_final = retained != 0;
        if replace != 0 {
            self.last_agent_message = output.last_agent_message;
        }
        inspect != 0
    }

    // Merge-safety anchor: an interrupted terminal also carries end_turn=false.
    // Only actual completion can ask for continuation via that field.
    pub(super) fn completed(&mut self, interrupted: bool, end_turn: Option<bool>) -> AttemptExit {
        // SAFETY: only read scalar inputs and jump to declared labels.
        unsafe {
            asm!(
                "test {interrupted}, {interrupted}",
                "jnz {cutoff}",
                "test {more}, {more}",
                "jnz {follow}",
                "jmp {done}",
                interrupted = in(reg_byte) interrupted as u8,
                more = in(reg_byte) (end_turn == Some(false)) as u8,
                cutoff = label { return AttemptExit::Interrupted; },
                follow = label {
                    self.independent = true;
                    return AttemptExit::Completed;
                },
                done = label { return AttemptExit::Completed; },
                options(noreturn, nomem, nostack)
            )
        }
    }

    // Merge-safety anchor: reduce actual loss before a late steer can end retry
    // backoff. An interrupted mailbox-only response is not a failed request.
    pub(super) fn settle(
        &mut self,
        result: &Result<AttemptExit, SamplingFailure>,
        discarded: bool,
        empty: bool,
        human: bool,
    ) -> bool {
        let mut independent = self.independent as u8;
        let invalidate: u8;
        // SAFETY: all operands are scalar observations or declared byte outputs.
        // A scheduled drain supersedes a final only on interruption or stopped EOF,
        // not just because the attempt failed or returned a normal completion.
        unsafe {
            asm!(
                "mov {invalidate}, {human}",
                "cmp {drain}, {open}",
                "jne 2f",
                "xor {invalidate}, {invalidate}",
                "2:",
                "test {interrupted}, {interrupted}",
                "jnz 3f",
                "test {eof}, {eof}",
                "jz 4f",
                "3:",
                "or {independent}, {scheduled}",
                "4:",
                "test {discarded}, {discarded}",
                "jnz 6f",
                "test {empty}, {empty}",
                "jnz 7f",
                "test {scheduled}, {scheduled}",
                "jnz 6f",
                "test {failed}, {failed}",
                "jnz 6f",
                // A steer joining a successful mailbox interruption invalidates the
                // socket prefix above, but has not yet passed prompt admission.
                "test {interrupted}, {interrupted}",
                "jz 5f",
                "test {mail}, {mail}",
                "jnz 7f",
                "jmp 6f",
                "5:",
                "test {human}, {human}",
                "jnz 6f",
                "test {mail}, {mail}",
                "jnz 7f",
                "test {eof}, {eof}",
                "jnz 6f",
                "test {cutoff}, {cutoff}",
                "jz 7f",
                "6:",
                "mov {independent}, 1",
                "mov {invalidate}, 1",
                "7:",
                independent = inout(reg_byte) independent,
                invalidate = out(reg_byte) invalidate,
                human = in(reg_byte) human as u8,
                scheduled = in(reg_byte) self.scheduled as u8,
                mail = in(reg_byte) self.draining_for_mailbox as u8,
                drain = in(reg_byte) self.drain as u8,
                open = const ResponseDrain::Open as u8,
                discarded = in(reg_byte) discarded as u8,
                empty = in(reg_byte) empty as u8,
                interrupted = in(reg_byte) matches!(result, Ok(AttemptExit::Interrupted)) as u8,
                eof = in(reg_byte) matches!(result, Ok(AttemptExit::MapperEof)) as u8,
                cutoff = in(reg_byte) matches!(result, Ok(AttemptExit::Cutoff)) as u8,
                failed = in(reg_byte) matches!(result, Err(SamplingFailure::Request(_))) as u8,
                options(nomem, nostack)
            )
        }
        self.independent = independent != 0;
        invalidate != 0
    }

    // The async retry owner has already granted this retry and honored its deadline.
    pub(super) fn after_retry(&self, signalled: bool, guidance: bool) -> Option<AttemptExit> {
        // SAFETY: only read scalar inputs and exit via declared labels.
        unsafe {
            asm!(
                "test {signal}, {signal}",
                "jnz 2f",
                "test {mail}, {mail}",
                "jnz 2f",
                "test {retained}, {retained}",
                "jz {retry}",
                "test {work}, {work}",
                "jnz {retry}",
                "test {guidance}, {guidance}",
                "jnz {retry}",
                "jmp {cutoff}",
                "2:",
                "test {guidance}, {guidance}",
                "jnz {guided}",
                "jmp {cutoff}",
                signal = in(reg_byte) signalled as u8,
                mail = in(reg_byte) self.draining_for_mailbox as u8,
                retained = in(reg_byte) self.retained_final as u8,
                work = in(reg_byte) self.independent as u8,
                guidance = in(reg_byte) guidance as u8,
                retry = label { return None; },
                guided = label { return Some(AttemptExit::RetryWithGuidance); },
                cutoff = label { return Some(AttemptExit::Cutoff); },
                options(noreturn, nomem, nostack)
            )
        }
    }

    // Merge-safety anchor: a signal joining a drain has not yet survived its hook.
    pub(super) fn finish(self, exit: AttemptExit) -> SamplingRequestResult {
        // SAFETY: read-only registers, no stack or memory access, declared exits.
        let continuation = 'choice: {
            unsafe {
                asm!(
                    "test {work}, {work}",
                    "jnz {independent}",
                    "cmp {exit}, {completed}",
                    "je {inspect}",
                    "cmp {exit}, {guidance}",
                    "je 2f",
                    "test {retained}, {retained}",
                    "jnz {inspect}",
                    "2:",
                    "test {mail}, {mail}",
                    "jnz {mailbox}",
                    "jmp {independent}",
                    exit = in(reg_byte) exit as u8,
                    completed = const AttemptExit::Completed as u8,
                    guidance = const AttemptExit::RetryWithGuidance as u8,
                    work = in(reg_byte) self.independent as u8,
                    retained = in(reg_byte) self.retained_final as u8,
                    mail = in(reg_byte) self.draining_for_mailbox as u8,
                    independent = label { break 'choice SamplingContinuation::Independent; },
                    inspect = label { break 'choice SamplingContinuation::InspectPending; },
                    mailbox = label { break 'choice SamplingContinuation::MailboxCutoff; },
                    options(noreturn, nomem, nostack)
                )
            }
        };
        SamplingRequestResult {
            continuation,
            last_agent_message: self.last_agent_message,
        }
    }
}
