//! Foreground decisions use register-only observations; no Rust object layout crosses into asm.

use super::*;
use core::arch::asm;

#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    None,
    Depart,
    Fork,
    SubmitSide,
    CloseSide,
    DashboardCheckout,
    Release,
    Retry,
}

#[repr(u8)]
enum Trigger {
    Other,
    Release,
    Retry,
    SubmitSide,
    CloseSide,
    DashboardCheckout,
    ForkCurrent,
    ForkOverview,
    ForkReady,
    SelectOverview,
    NewOverview,
    NewOverviewWorktree,
    ResumePicker,
    ResumeNamed,
    New,
    Clear,
    ChooseCheckout,
    NewInWorktree,
    Directory,
    StartWorktree,
    Created,
    Agent,
    Toggle,
    StartSide,
}

// Merge-safety anchor: classify the first event that can commit a departure,
// before selecting a fork source or posting a higher-priority continuation.
pub(super) fn classify(event: &AppEvent, offline: bool, displayed: bool) -> Action {
    let trigger = match event {
        AppEvent::ReleasePickerInput { .. } => Trigger::Release,
        AppEvent::RetrySafetyBufferedTurn { .. } => Trigger::Retry,
        AppEvent::StartSide {
            user_message: Some(_),
            ..
        } => Trigger::SubmitSide,
        AppEvent::SwitchSideConversation { close: true, .. } => Trigger::CloseSide,
        AppEvent::AgentsOverviewWorktreeCreated(Ok(_)) => Trigger::DashboardCheckout,
        AppEvent::ForkCurrentSession { .. } => Trigger::ForkCurrent,
        AppEvent::ForkAgentsOverviewThread { .. } => Trigger::ForkOverview,
        AppEvent::ForkAgentsOverviewThreadReady { .. } => Trigger::ForkReady,
        AppEvent::SelectAgentsOverviewThread { .. } => Trigger::SelectOverview,
        AppEvent::NewAgentsOverviewSession { .. } => Trigger::NewOverview,
        AppEvent::NewAgentsOverviewWorktree { .. } => Trigger::NewOverviewWorktree,
        AppEvent::OpenResumePicker => Trigger::ResumePicker,
        AppEvent::ResumeSessionByIdOrName(_) => Trigger::ResumeNamed,
        AppEvent::NewSession { .. } => Trigger::New,
        AppEvent::ClearUi { .. } => Trigger::Clear,
        AppEvent::ChooseNewSessionCheckout { .. } => Trigger::ChooseCheckout,
        AppEvent::NewSessionInCurrentWorktree { .. } => Trigger::NewInWorktree,
        AppEvent::ChangeWorkingDirectory { .. } => Trigger::Directory,
        AppEvent::StartManagedWorktree { .. } => Trigger::StartWorktree,
        AppEvent::ManagedWorktreeCreated(_) => Trigger::Created,
        AppEvent::SelectAgentThread(_) => Trigger::Agent,
        AppEvent::SwitchSideConversation { close: false, .. } => Trigger::Toggle,
        AppEvent::StartSide {
            user_message: None, ..
        } => Trigger::StartSide,
        _ => Trigger::Other,
    };
    // SAFETY: only compares the tag and branches to Rust; fork tags are contiguous.
    unsafe {
        asm!(
            "cmp {tag}, {other}", "je {pass}",
            "test {offline}, {offline}", "jnz {pass}",
            "test {displayed}, {displayed}", "jz {pass}",
            "cmp {tag}, {release}", "je {picker}",
            "cmp {tag}, {retry}", "je {safety}",
            "cmp {tag}, {submit}", "je {inline}",
            "cmp {tag}, {close}", "je {dispose}",
            "cmp {tag}, {checkout}", "je {dashboard}",
            "cmp {tag}, {last_fork}", "jbe {fork}",
            "jmp {depart}",
            tag = in(reg_byte) trigger as u8,
            offline = in(reg_byte) offline as u8,
            displayed = in(reg_byte) displayed as u8,
            other = const Trigger::Other as u8,
            release = const Trigger::Release as u8,
            retry = const Trigger::Retry as u8,
            submit = const Trigger::SubmitSide as u8,
            close = const Trigger::CloseSide as u8,
            checkout = const Trigger::DashboardCheckout as u8,
            last_fork = const Trigger::ForkReady as u8,
            pass = label { return Action::None; },
            picker = label { return Action::Release; },
            safety = label { return Action::Retry; },
            inline = label { return Action::SubmitSide; },
            dispose = label { return Action::CloseSide; },
            dashboard = label { return Action::DashboardCheckout; },
            fork = label { return Action::Fork; },
            depart = label { return Action::Depart; },
            options(noreturn, nomem, nostack)
        )
    }
}

pub(super) enum Admission {
    Dispatch,
    DeferRelease,
    ParkCheckout,
    Park,
    Refuse,
    KeepInline,
    PreferInline,
}

impl App {
    fn active_buffered(&self) -> bool {
        self.active_thread_rx
            .as_ref()
            .is_some_and(|rx| !rx.is_empty())
    }

    pub(super) fn admission(
        &self,
        action: Action,
        event: &AppEvent,
        source: Destination,
        posted: bool,
    ) -> Admission {
        let pending = self.navigation.switch.as_ref();
        let (backend, thread, owner) = match event {
            AppEvent::ReleasePickerInput { origin, .. } => (
                origin.backend_id == source.backend,
                origin.thread_id == source.focused,
                self.chat_widget.picker_input_matches(origin),
            ),
            _ => (false, false, false),
        };
        // SAFETY: read-only register inputs. Close drains posted operations but
        // never renders another completion from the side being disposed of.
        unsafe {
            asm!(
                "cmp {new}, {release}", "jne 2f",
                "test {switching}, {switching}", "jz {dispatch}",
                "test {backend}, {backend}", "jz {dispatch}",
                "test {thread}, {thread}", "jz {dispatch}",
                "test {owner}, {owner}", "jnz {defer}", "jmp {dispatch}",
                "2:",
                "cmp {old}, {none}", "jne 3f",
                "test {posted}, {posted}", "jnz 4f",
                "cmp {new}, {close}", "je {dispatch}",
                "cmp {new}, {retry}", "je {dispatch}",
                "test {active}, {active}", "jz {dispatch}",
                "4:",
                "cmp {new}, {dashboard}", "je {checkout}",
                "jmp {park}",
                "3:",
                "cmp {new}, {dashboard}", "je {checkout}",
                "cmp {old}, {inline}", "je {keep}",
                "cmp {new}, {inline}", "jne {refuse}",
                "test {same}, {same}", "jnz {prefer}", "jmp {refuse}",
                new = in(reg_byte) action as u8,
                old = in(reg_byte) pending.map_or(Action::None, |p| p.action) as u8,
                same = in(reg_byte) pending.is_some_and(|p| p.source == source) as u8,
                posted = in(reg_byte) posted as u8,
                active = in(reg_byte) self.active_buffered() as u8,
                switching = in(reg_byte) self.navigation.switch_pending() as u8,
                backend = in(reg_byte) backend as u8,
                thread = in(reg_byte) thread as u8,
                owner = in(reg_byte) owner as u8,
                none = const Action::None as u8,
                release = const Action::Release as u8,
                inline = const Action::SubmitSide as u8,
                close = const Action::CloseSide as u8,
                retry = const Action::Retry as u8,
                dashboard = const Action::DashboardCheckout as u8,
                dispatch = label { return Admission::Dispatch; },
                defer = label { return Admission::DeferRelease; },
                checkout = label { return Admission::ParkCheckout; },
                park = label { return Admission::Park; },
                refuse = label { return Admission::Refuse; },
                keep = label { return Admission::KeepInline; },
                prefer = label { return Admission::PreferInline; },
                options(noreturn, nomem, nostack)
            )
        }
    }

    pub(super) fn ready(&self, backend: BackendId, posted: bool) -> Ready {
        let nav = &self.navigation;
        let pending = nav.switch.as_ref();
        let source = self.displayed_conversation(backend);
        // SAFETY: no memory or stack access. A stale source is canceled even
        // when it has buffered traffic. Dashboard cleanup precedes picker release.
        unsafe {
            asm!(
                "cmp {action}, {none}", "je 2f",
                "test {same}, {same}", "jz {cancel}",
                "test {offline}, {offline}", "jnz {cancel}",
                "test {posted}, {posted}", "jnz {wait}",
                "cmp {action}, {close}", "je {run}",
                "cmp {action}, {retry}", "je {run}",
                "test {active}, {active}", "jnz {wait}", "jmp {run}",
                "2:",
                "test {offline}, {offline}", "jnz 3f",
                "test {posted}, {posted}", "jnz {wait}",
                "test {active}, {active}", "jnz {wait}",
                "3:",
                "test {checkout}, {checkout}", "jnz {dashboard}",
                "jmp {reissue}",
                action = in(reg_byte) pending.map_or(Action::None, |p| p.action) as u8,
                same = in(reg_byte) pending.is_some_and(|p| Some(p.source) == source) as u8,
                offline = in(reg_byte) self.reconnect.offline as u8,
                posted = in(reg_byte) posted as u8,
                active = in(reg_byte) self.active_buffered() as u8,
                checkout = in(reg_byte) nav.checkout.is_some() as u8,
                none = const Action::None as u8,
                close = const Action::CloseSide as u8,
                retry = const Action::Retry as u8,
                wait = label { return Ready::Wait; },
                cancel = label { return Ready::Cancel; },
                run = label { return Ready::Switch; },
                dashboard = label { return Ready::Checkout; },
                reissue = label { return Ready::Reissue; },
                options(noreturn, nomem, nostack)
            )
        }
    }

    pub(super) fn next_release(&self) -> Option<PickerInputKind> {
        // SAFETY: test the original triggers without taking their drafts or reading memory.
        unsafe {
            asm!(
                "test {pending}, {pending}", "jnz {wait}",
                "test {initial}, {initial}", "jnz {first}",
                "test {queued}, {queued}", "jnz {next}", "jmp {wait}",
                pending = in(reg_byte) self.navigation.switch_pending() as u8,
                initial = in(reg_byte) self.navigation.initial_release.is_some() as u8,
                queued = in(reg_byte) self.navigation.queued_release.is_some() as u8,
                wait = label { return None; },
                first = label { return Some(PickerInputKind::Initial); },
                next = label { return Some(PickerInputKind::Queued); },
                options(noreturn, nomem, nostack)
            )
        }
    }

    pub(super) fn visit_step(&self, posted: bool, waiting: bool) -> VisitStep {
        // SAFETY: read-only observations. Reject a blocked key even during a busy turn.
        unsafe {
            asm!(
                "test {waiting}, {waiting}", "jnz {cancel}",
                "test {startup}, {startup}", "jnz {cancel}",
                "test {allowed}, {allowed}", "jz {cancel}",
                "test {posted}, {posted}", "jnz {wait}",
                "test {active}, {active}", "jnz {wait}", "jmp {visit}",
                waiting = in(reg_byte) waiting as u8,
                startup = in(reg_byte) self.pending_startup_thread_start as u8,
                allowed = in(reg_byte) self.active_keymap_contexts().allows_view_navigation() as u8,
                posted = in(reg_byte) posted as u8,
                active = in(reg_byte) self.active_buffered() as u8,
                wait = label { return VisitStep::Wait; },
                cancel = label { return VisitStep::Cancel; },
                visit = label { return VisitStep::Visit; },
                options(noreturn, nomem, nostack)
            )
        }
    }

    pub(in crate::app) fn foreground_step(&self, posted: bool) -> Step {
        // SAFETY: tests only register inputs. Finish each asynchronous checkout
        // phase before another action can change the owner of its working directory.
        unsafe {
            asm!(
                "test {resume}, {resume}", "jnz {picker}",
                "test {directory}, {directory}", "jnz {change}",
                "test {start}, {start}", "jnz {create}",
                "test {attach}, {attach}", "jnz {open}",
                "test {transition}, {transition}", "jnz {commit}",
                "test {created}, {created}", "jnz {finish}",
                "test {switching}, {switching}", "jnz {arbitrate}",
                "test {checkout}, {checkout}", "jnz {arbitrate}",
                "test {visit}, {visit}", "jnz {navigate}",
                "test {notice}, {notice}", "jz {arbitrate}",
                "test {resets}, {resets}", "jnz {present}",
                "test {posted}, {posted}", "jnz {arbitrate}", "jmp {present}",
                resume = in(reg_byte) self.pending_open_resume_picker as u8,
                directory = in(reg_byte) self.pending_working_directory_change.is_some() as u8,
                start = in(reg_byte) self.pending_start_managed_worktree.is_some() as u8,
                attach = in(reg_byte) self.pending_managed_worktree_attach.is_some() as u8,
                transition = in(reg_byte) self.pending_managed_worktree_transition.is_some() as u8,
                created = in(reg_byte) self.pending_managed_worktree_created.is_some() as u8,
                notice = in(reg_byte) self.navigation.notice.is_some() as u8,
                switching = in(reg_byte) self.navigation.switch.is_some() as u8,
                checkout = in(reg_byte) self.navigation.checkout.is_some() as u8,
                visit = in(reg_byte) self.navigation.pending.is_some() as u8,
                resets = in(reg_byte) (self.pending_thread_switch_resets != 0) as u8,
                posted = in(reg_byte) posted as u8,
                picker = label { return Step::Resume; },
                change = label { return Step::Directory; },
                create = label { return Step::Start; },
                open = label { return Step::Attach; },
                commit = label { return Step::Transition; },
                finish = label { return Step::Created; },
                present = label { return Step::Present; },
                navigate = label { return Step::Visit; },
                arbitrate = label { return Step::Arbitrate; },
                options(noreturn, nomem, nostack)
            )
        }
    }
}

pub(super) enum Ready {
    Wait,
    Switch,
    Cancel,
    Checkout,
    Reissue,
}

pub(super) enum VisitStep {
    Wait,
    Cancel,
    Visit,
}

pub(in crate::app) enum Step {
    Resume,
    Directory,
    Start,
    Attach,
    Transition,
    Created,
    Present,
    Visit,
    Arbitrate,
}
