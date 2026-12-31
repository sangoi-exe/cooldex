#include "queue.h"

.intel_syntax noprefix

// The first four phases are poll priorities. Equal phases keep insertion order.
.equ UNSENT,   0 // Same priority as RESTORE, but no transmission ever occurred.
.equ RESTORE,  1
.equ RETRY,    2
.equ REJECTED, 3
.equ QUEUED,   4
.equ PENDING,  5
.equ ELECTED,  6
.equ ENDED,    7
.equ STARTING, 8
.equ RECORDED, 9  // Receipt arrived before the turn binding.
.equ ADMITTED, 10 // Turn bound, still waiting for the recording receipt.
.equ REFUSED,  11 // Return this failed start before accepting its release.
.equ ONE_SHOT, 12 // Only an exact receipt or rejection can retire this steer.

.text
.globl cooldex_queue_step
.type cooldex_queue_step, @function
// SysV: rdi = book, rsi = event, rdx = effect. This leaf owns no global state.
// r8 is the selected event's thread, [r9, r10) its rows, r11 the scan cursor.
cooldex_queue_step:
    .cfi_startproc
    pxor xmm0, xmm0
    movdqu [rdx], xmm0
    movdqu [rdx + 16], xmm0
    movdqu [rdx + 32], xmm0

    mov r8, [rsi + EVENT_THREAD]
    dec r8
    cmp r8, QUEUE_THREADS
    jae .Linvalid
    imul r8, r8, THREAD_SIZE
    lea r8, [rdi + r8 + BOOK_THREADS]
    lea r9, [r8 + THREAD_ROWS]
    imul r10, [r8 + THREAD_COUNT], ROW_SIZE
    add r10, r9
    mov r11, r9

    mov rax, [rsi + EVENT_KIND]
    mov rcx, [rsi + EVENT_VALUE]
    cmp rax, Q_FOCUS
    je .Lfocus
    cmp rax, Q_DISCONNECT
    je .Ldisconnect
    cmp rax, Q_RETIRE
    je .Lretire
    cmp rax, Q_RECONNECT
    je .Lreconnect
    cmp rax, Q_INTERRUPT_REFUSED
    je .Linterrupt_refused
    cmp rax, Q_OBSERVED
    je .Lobserved
    cmp rax, Q_STARTED
    je .Lstarted
    cmp rax, Q_JOINED
    je .Lstarted
    cmp rax, Q_UNWRITTEN
    je .Lsettle
    cmp rax, Q_RECEIPT
    je .Lsettle
    cmp rax, Q_REJECT
    je .Lsettle
    cmp rax, Q_UNCERTAIN
    je .Lsettle
    cmp rax, Q_INTERRUPTED
    je .Lterminal
    cmp rax, Q_COMPLETED
    je .Lterminal

    // Only explicit input and polling depend on the current view. A parked
    // conversation continues to receive its own receipts and terminal events.
    mov rcx, [rsi + EVENT_THREAD]
    cmp [rdi + BOOK_SELECTED], rcx
    jne .Lread_only
    // A retired sender can still observe and stop an automatic turn.
    cmp rax, Q_ESC
    jne .Lcheck_writable
    cmp qword ptr [r8 + THREAD_OFFLINE], 2
    je .Lesc
.Lcheck_writable:
    cmp qword ptr [rdi + BOOK_WRITABLE], 0
    je .Lread_only
    cmp qword ptr [r8 + THREAD_OFFLINE], 0
    jne .Lread_only
    cmp rax, Q_POLL
    je .Lpoll
    cmp rax, Q_RELEASE
    je .Lrelease
    cmp rax, Q_ESC
    je .Lesc
    cmp rax, Q_ENTER
    je .Linput
    cmp rax, Q_INTERVENE
    je .Linput
    cmp rax, Q_TAB
    jne .Linvalid

.Linput:
    mov rcx, [rsi + EVENT_VALUE]
    test rcx, rcx
    jz .Linvalid
    cmp qword ptr [rsi + EVENT_DETAIL], Q_ANSWER
    ja .Linvalid
    cmp rax, Q_INTERVENE
    je .Lintervene
    cmp rax, Q_TAB
    je .Lenqueue
    cmp qword ptr [r8 + THREAD_START], 0
    jne .Lenqueue
    cmp qword ptr [r8 + THREAD_HOLD], 0
    jne .Lenqueue
    cmp qword ptr [r8 + THREAD_RUNNING], 0
    jne .Lsteer
    mov eax, STARTING
    jmp .Lappend

.Lintervene:
    cmp qword ptr [r8 + THREAD_AUTOMATIC], 0
    jne .Lread_only
    cmp qword ptr [r8 + THREAD_RUNNING], 0
    je .Lread_only
    cmp qword ptr [r8 + THREAD_INTERRUPT], 0
    jne .Lread_only
    cmp qword ptr [r8 + THREAD_START], 0
    jne .Lread_only
    cmp qword ptr [r8 + THREAD_HOLD], 0
    jne .Lread_only
    mov eax, ONE_SHOT
    jmp .Lappend
.Lenqueue:
    mov eax, QUEUED
    jmp .Lappend
.Lsteer:
    mov eax, PENDING
.Lappend:
    cmp qword ptr [r8 + THREAD_COUNT], QUEUE_ROWS
    jae .Lfull
    inc qword ptr [r8 + THREAD_COUNT]
    mov [r10 + ROW_PHASE], rax
    mov [r10 + ROW_ID], rcx
    mov qword ptr [r10 + ROW_ATTEMPT], 0
    movdqu [r10 + ROW_COHORT], xmm0
    mov rcx, [rsi + EVENT_DETAIL]
    mov [r10 + ROW_SOURCE], rcx
    cmp eax, QUEUED
    je .Lok
    mov r11, r10
.Ldispatch:
    inc qword ptr [rdi + BOOK_SEQUENCE]
    mov rcx, [rdi + BOOK_SEQUENCE]
    mov [r11 + ROW_ATTEMPT], rcx
    mov [rdx + EFFECT_ATTEMPT], rcx
    mov rcx, [r11 + ROW_SOURCE]
    mov [rdx + EFFECT_SOURCE], rcx
    mov rcx, [r11 + ROW_ID]
    mov [rdx + EFFECT_ID], rcx
    cmp qword ptr [r11 + ROW_PHASE], ONE_SHOT
    je .Lemit_steer
    cmp qword ptr [r11 + ROW_PHASE], PENDING
    jne .Lstart
.Lemit_steer:
    mov eax, Q_STEER
    jmp .Ltarget_running
.Lstart:
    mov qword ptr [r11 + ROW_PHASE], STARTING
    mov rcx, [r11 + ROW_ATTEMPT]
    mov [r8 + THREAD_START], rcx
    mov eax, Q_START
    jmp .Lemit

.Lfocus:
    cmp rcx, 1
    ja .Linvalid
    mov [rdi + BOOK_WRITABLE], rcx
    mov rcx, [rsi + EVENT_THREAD]
    mov [rdi + BOOK_SELECTED], rcx
    jmp .Lok

// Permanent retirement is not a reconnectable outage. Return one never-sent
// occurrence per call, even on a parked thread with unsettled transmissions.
.Lretire:
    cmp rcx, 1
    ja .Linvalid
    mov qword ptr [r8 + THREAD_START], 0
    mov qword ptr [r8 + THREAD_OFFLINE], 2
    test rcx, rcx
    jz .Ldrain
    mov qword ptr [r8 + THREAD_RUNNING], 0
    mov qword ptr [r8 + THREAD_AUTOMATIC], 0
    mov qword ptr [r8 + THREAD_INTERRUPT], 0
.Ldrain:
    cmp r11, r10
    je .Lok
    cmp qword ptr [r11 + ROW_PHASE], QUEUED
    je .Lreturn_edit
    cmp qword ptr [r11 + ROW_PHASE], UNSENT
    je .Lreturn_edit
    add r11, ROW_SIZE
    jmp .Ldrain
.Ldisconnect:
    cmp qword ptr [r8 + THREAD_OFFLINE], 2
    je .Linvalid
    mov qword ptr [r8 + THREAD_OFFLINE], 1
.Lmark_lost:
    cmp r11, r10
    je .Lok
    cmp qword ptr [r11 + ROW_ATTEMPT], 0
    je .Lmark_next
    cmp qword ptr [r11 + ROW_PHASE], RECORDED
    je .Lmark_next
    mov qword ptr [r11 + ROW_UNCERTAIN], 1
.Lmark_next:
    add r11, ROW_SIZE
    jmp .Lmark_lost
.Lreconnect:
    // Replay the missing turn events first. A new socket cannot replace a turn.
    cmp qword ptr [r8 + THREAD_OFFLINE], 2
    je .Linvalid
    cmp [r8 + THREAD_RUNNING], rcx
    jne .Linvalid
    mov qword ptr [r8 + THREAD_OFFLINE], 0
    jmp .Lok
.Lrelease:
    mov rcx, [rsi + EVENT_VALUE]
    test rcx, rcx
    jz .Linvalid
    cmp [r8 + THREAD_HOLD], rcx
    jne .Lok
    mov qword ptr [r8 + THREAD_HOLD], 0
    jmp .Lok

.Lobserved:
    test rcx, rcx
    jz .Linvalid
    cmp qword ptr [r8 + THREAD_START], 0
    jne .Lok
    cmp qword ptr [r8 + THREAD_RUNNING], 0
    jne .Lok
    mov [r8 + THREAD_RUNNING], rcx
    mov [r8 + THREAD_AUTOMATIC], rcx
    jmp .Lok

.Lstarted:
    test rcx, rcx
    jz .Linvalid
    cmp qword ptr [rsi + EVENT_DETAIL], 0
    jz .Linvalid
    cmp [r8 + THREAD_START], rcx
    jne .Lok
    jmp .Lseek_attempt
.Ladmit:
    mov qword ptr [r8 + THREAD_START], 0
    cmp rax, Q_JOINED
    mov rax, [rsi + EVENT_DETAIL]
    mov [r8 + THREAD_RUNNING], rax
    jne .Ladmitted_target
    mov [r8 + THREAD_AUTOMATIC], rax
.Ladmitted_target:
    // Only admission of the first retry ends protection. While it was in
    // flight, peer receipts could still compact the rows or cancel siblings.
    mov rcx, [r11 + ROW_COHORT]
    test rcx, rcx
    jz .Lbound
    mov rax, r9
.Lunprotect:
    cmp rax, r10
    je .Lbound
    cmp [rax + ROW_COHORT], rcx
    jne .Lunprotect_next
    mov qword ptr [rax + ROW_COHORT], 0
.Lunprotect_next:
    add rax, ROW_SIZE
    jmp .Lunprotect
.Lbound:
    cmp qword ptr [r11 + ROW_PHASE], RECORDED
    je .Lremove
    mov qword ptr [r11 + ROW_PHASE], ADMITTED
    jmp .Lok

.Linterrupt_refused:
    test rcx, rcx
    jz .Linvalid
    cmp [r8 + THREAD_INTERRUPT], rcx
    jne .Lok
    mov qword ptr [r8 + THREAD_INTERRUPT], 0
.Lwithdraw:
    cmp r11, r10
    je .Lok
    cmp qword ptr [r11 + ROW_PHASE], ELECTED
    jne .Lwithdraw_next
    mov qword ptr [r11 + ROW_PHASE], PENDING
.Lwithdraw_next:
    add r11, ROW_SIZE
    jmp .Lwithdraw

.Lesc:
    cmp qword ptr [r8 + THREAD_RUNNING], 0
    je .Lok
    cmp qword ptr [r8 + THREAD_INTERRUPT], 0
    jne .Lok
    inc qword ptr [rdi + BOOK_INTERRUPT_SEQUENCE]
    mov rcx, [rdi + BOOK_INTERRUPT_SEQUENCE]
    mov [r8 + THREAD_INTERRUPT], rcx
    mov [rdx + EFFECT_ATTEMPT], rcx
.Lelect:
    cmp r11, r10
    je .Linterrupt
    cmp qword ptr [r11 + ROW_PHASE], PENDING
    jne .Lelect_next
    cmp qword ptr [r11 + ROW_UNCERTAIN], 0
    jne .Lelect_next
    mov qword ptr [r11 + ROW_PHASE], ELECTED
.Lelect_next:
    add r11, ROW_SIZE
    jmp .Lelect
.Linterrupt:
    mov eax, Q_INTERRUPT
.Ltarget_running:
    mov rcx, [r8 + THREAD_RUNNING]
    mov [rdx + EFFECT_TURN], rcx
    jmp .Lemit

.Lsettle:
    test rcx, rcx
    jz .Linvalid
.Lseek_attempt:
    cmp r11, r10
    je .Lok
    cmp [r11 + ROW_ATTEMPT], rcx
    je .Lfound
    add r11, ROW_SIZE
    jmp .Lseek_attempt
.Lfound:
    cmp rax, Q_STARTED
    je .Ladmit
    cmp rax, Q_JOINED
    je .Ladmit
    cmp qword ptr [r11 + ROW_PHASE], RECORDED
    je .Lok
    cmp rax, Q_RECEIPT
    jne .Lnot_recorded
    cmp qword ptr [r11 + ROW_PHASE], STARTING
    jne .Lremove
    // Keep the binding barrier even when recording is observed first.
    mov qword ptr [r11 + ROW_PHASE], RECORDED
    mov qword ptr [r11 + ROW_UNCERTAIN], 0
    jmp .Lok
.Lnot_recorded:
    cmp rax, Q_UNWRITTEN
    je .Lunwritten
    cmp rax, Q_REJECT
    je .Lrejected
    // Uncertainty blocks delivery without deciding which interruption owns the edit.
    mov qword ptr [r11 + ROW_UNCERTAIN], 1
    jmp .Lok
.Lunwritten:
    // Before byte one, a lost attempt is a draft, not a server rejection:
    // no hold, retry or change to the target of an intervention.
    cmp qword ptr [r11 + ROW_PHASE], ONE_SHOT
    je .Lreturn_intervention
    cmp qword ptr [r11 + ROW_PHASE], STARTING
    jne .Lok
    mov qword ptr [r8 + THREAD_START], 0
    jmp .Lreturn_intervention
.Lrejected:
    cmp qword ptr [r11 + ROW_PHASE], ONE_SHOT
    je .Lreturn_intervention
    cmp qword ptr [r11 + ROW_PHASE], ADMITTED
    je .Lok
    mov qword ptr [r11 + ROW_ATTEMPT], 0
    mov qword ptr [r11 + ROW_UNCERTAIN], 0
    cmp qword ptr [r11 + ROW_PHASE], STARTING
    je .Lrefused_start
    cmp qword ptr [r11 + ROW_PHASE], RESTORE
    je .Lok
    mov qword ptr [r11 + ROW_PHASE], REJECTED
    mov rcx, [r11 + ROW_COHORT]
    jmp .Lcheck_retries
.Lrefused_start:
    mov qword ptr [r11 + ROW_PHASE], REFUSED
    mov rcx, [r11 + ROW_COHORT]
    mov qword ptr [r11 + ROW_COHORT], 0
    jmp .Lcheck_retries

.Lterminal:
    test rcx, rcx
    jz .Linvalid
    cmp [r8 + THREAD_RUNNING], rcx
    jne .Lok
    mov qword ptr [r8 + THREAD_RUNNING], 0
    mov qword ptr [r8 + THREAD_AUTOMATIC], 0
    mov qword ptr [r8 + THREAD_INTERRUPT], 0
    cmp rax, Q_COMPLETED
    je .Lnormal
.Linterrupted:
    cmp r11, r10
    je .Lcheck_retries
    mov rax, [r11 + ROW_PHASE]
    cmp rax, ONE_SHOT
    je .Lunresolved
    cmp rax, ELECTED
    je .Lretry
    cmp rax, PENDING
    je .Lmanual
    cmp rax, QUEUED
    je .Lguard
    cmp rax, REJECTED
    jne .Linterrupted_next
.Lguard:
    // A deliberate start can leave more than one interrupted turn waiting.
    cmp qword ptr [r11 + ROW_COHORT], 0
    jne .Linterrupted_next
    jmp .Lbind
.Lretry:
    mov qword ptr [r11 + ROW_PHASE], RETRY
.Lbind:
    mov [r11 + ROW_COHORT], rcx
    jmp .Linterrupted_next
.Lunresolved:
    mov qword ptr [r11 + ROW_UNCERTAIN], 1
    jmp .Linterrupted_next
.Lmanual:
    mov qword ptr [r11 + ROW_PHASE], RESTORE
.Linterrupted_next:
    add r11, ROW_SIZE
    jmp .Linterrupted

// Normal completion wins an interrupt race. It is not evidence that a steer
// was or wasn't delivered. A later receipt or refusal can still settle it.
.Lnormal:
    cmp r11, r10
    je .Lok
    mov rax, [r11 + ROW_PHASE]
    cmp rax, ONE_SHOT
    je .Luncertain
    cmp rax, PENDING
    je .Lwait_for_receipt
    cmp rax, ELECTED
    jne .Lnormal_next
.Lwait_for_receipt:
    mov qword ptr [r11 + ROW_PHASE], ENDED
.Luncertain:
    mov qword ptr [r11 + ROW_UNCERTAIN], 1
.Lnormal_next:
    add r11, ROW_SIZE
    jmp .Lnormal

.Lpoll:
    cmp qword ptr [r8 + THREAD_RUNNING], 0
    jne .Lok
    cmp qword ptr [r8 + THREAD_START], 0
    je .Lselect
    // Until the rejected input reaches the editor, its release token isn't live.
.Lfind_refusal:
    cmp r11, r10
    je .Lok
    cmp qword ptr [r11 + ROW_PHASE], REFUSED
    je .Lreturn_start
    add r11, ROW_SIZE
    jmp .Lfind_refusal
.Lreturn_start:
    mov rcx, [r8 + THREAD_START]
    mov [r8 + THREAD_HOLD], rcx
    mov [rdx + EFFECT_ATTEMPT], rcx
    mov qword ptr [r8 + THREAD_START], 0
    jmp .Lreturn_edit
.Lselect:
    xor ecx, ecx
    mov eax, QUEUED + 1
.Lchoose:
    cmp r11, r10
    je .Lchosen
    cmp qword ptr [r11 + ROW_UNCERTAIN], 0
    jne .Lblocked
    cmp qword ptr [r11 + ROW_PHASE], ADMITTED
    je .Lblocked
    cmp rax, RESTORE
    jbe .Lchoose_next
    cmp [r11 + ROW_PHASE], rax
    jae .Lchoose_next
    mov rcx, r11
    mov rax, [r11 + ROW_PHASE]
.Lchoose_next:
    add r11, ROW_SIZE
    jmp .Lchoose
.Lchosen:
    test rcx, rcx
    jz .Lok
    mov r11, rcx
    cmp rax, RESTORE
    jbe .Lreturn_edit
    cmp qword ptr [r8 + THREAD_HOLD], 0
    jne .Lok
    jmp .Ldispatch
// An outstanding receipt blocks dispatch, not recovery of never-sent edits.
.Lblocked:
    mov r11, r9
.Lfind_unsent:
    cmp r11, r10
    je .Lok
    cmp qword ptr [r11 + ROW_PHASE], UNSENT
    je .Lreturn_edit
    add r11, ROW_SIZE
    jmp .Lfind_unsent
.Lreturn_intervention:
    mov [rdx + EFFECT_ATTEMPT], rcx
.Lreturn_edit:
    mov rcx, [r11 + ROW_ID]
    mov [rdx + EFFECT_ID], rcx
    mov rcx, [r11 + ROW_SOURCE]
    mov [rdx + EFFECT_SOURCE], rcx

// Compact only after recording plus admission, a steer receipt or restoration.
.Lremove:
    mov rax, [r11 + ROW_PHASE]
    mov rcx, [r11 + ROW_COHORT]
    dec qword ptr [r8 + THREAD_COUNT]
    sub r10, ROW_SIZE
.Lshift:
    cmp r11, r10
    je .Lremoved
    movdqu xmm0, [r11 + ROW_SIZE]
    movdqu xmm1, [r11 + ROW_SIZE + 16]
    movdqu xmm2, [r11 + ROW_SIZE + 32]
    movdqu [r11], xmm0
    movdqu [r11 + 16], xmm1
    movdqu [r11 + 32], xmm2
    add r11, ROW_SIZE
    jmp .Lshift
.Lremoved:
    cmp qword ptr [rsi + EVENT_KIND], Q_UNWRITTEN
    jne .Lremoved_other
    // Return the lost edit now; its cohort may need restoration on later polls.
    mov qword ptr [rdx + EFFECT_KIND], Q_RESTORE
    mov rax, [rsi + EVENT_THREAD]
    mov [rdx + EFFECT_THREAD], rax
    jmp .Lcheck_retries
.Lremoved_other:
    cmp qword ptr [rsi + EVENT_KIND], Q_RETIRE
    je .Lrestore
    cmp qword ptr [rsi + EVENT_KIND], Q_REJECT
    je .Lrestore
    cmp qword ptr [rsi + EVENT_KIND], Q_POLL
    je .Lrestore
    cmp rax, RETRY
    jne .Lok
.Lcheck_retries:
    // RCX is the interrupted turn. Zero means its first retry already started,
    // or this occurrence never belonged to an interruption.
    test rcx, rcx
    jz .Lok
    mov r11, r9
.Lcheck_next:
    cmp r11, r10
    je .Lrestore_waiters
    cmp [r11 + ROW_COHORT], rcx
    jne .Lcheck_skip
    cmp qword ptr [r11 + ROW_PHASE], RETRY
    je .Lok
    cmp qword ptr [r11 + ROW_PHASE], STARTING
    je .Lok
    cmp qword ptr [r11 + ROW_PHASE], RECORDED
    je .Lok
.Lcheck_skip:
    add r11, ROW_SIZE
    jmp .Lcheck_next
.Lrestore_waiters:
    mov r11, r9
.Lrestore_next:
    cmp r11, r10
    je .Lok
    cmp [r11 + ROW_COHORT], rcx
    jne .Lskip_restore
    xor eax, eax
    cmp qword ptr [r11 + ROW_PHASE], QUEUED
    setne al // QUEUED becomes UNSENT; a rejected steer becomes RESTORE.
    mov [r11 + ROW_PHASE], rax
    mov qword ptr [r11 + ROW_COHORT], 0
.Lskip_restore:
    add r11, ROW_SIZE
    jmp .Lrestore_next

.Lrestore:
    mov eax, Q_RESTORE
.Lemit:
    mov [rdx + EFFECT_KIND], rax
    mov rcx, [rsi + EVENT_THREAD]
    mov [rdx + EFFECT_THREAD], rcx
.Lok:
    xor eax, eax
    ret
.Lread_only:
    cmp rax, Q_POLL
    je .Lok
    mov eax, Q_NOT_WRITABLE
    ret
.Lfull:
    mov eax, Q_FULL
    ret
.Linvalid:
    mov eax, Q_INVALID
    ret
    .cfi_endproc
.size cooldex_queue_step, .-cooldex_queue_step

.globl cooldex_queue_view
.type cooldex_queue_view, @function
// Called with the same validated slot as the preceding event.
cooldex_queue_view:
    .cfi_startproc
    dec rsi
    imul rsi, rsi, THREAD_SIZE
    lea rdi, [rdi + rsi + BOOK_THREADS]
    mov rax, [rdi + THREAD_RUNNING]
    mov [rdx + VIEW_TARGET], rax
    xor ecx, ecx
    cmp qword ptr [rdi + THREAD_AUTOMATIC], 0
    cmovne rax, rcx
    mov [rdx + VIEW_RUNNING], rax
    mov rax, [rdi + THREAD_START]
    mov [rdx + VIEW_STARTING], rax
    mov rax, [rdi + THREAD_INTERRUPT]
    mov [rdx + VIEW_STOPPING], rax
    mov rax, [rdi + THREAD_HOLD]
    mov [rdx + VIEW_HOLD], rax
    cmp qword ptr [rdi + THREAD_OFFLINE], 0
    setne [rdx + VIEW_OFFLINE]
    ret
    .cfi_endproc
.size cooldex_queue_view, .-cooldex_queue_view

.section .note.GNU-stack,"",@progbits
