#include "queue.h"

.intel_syntax noprefix

// The first four phases are poll priorities. Equal phases keep insertion order.
.equ RESTORE,  1
.equ RETRY,    2
.equ REJECTED, 3
.equ QUEUED,   4
.equ PENDING,  5
.equ ELECTED,  6
.equ UNCERTAIN,7
// These rows were waiting when Esc resolved. If all retries get receipts before
// the first release, restore these edits, not messages that arrived afterwards.
.equ GUARDED_REJECTION, 8
.equ GUARDED_QUEUE,     9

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
    cmp rax, Q_STARTED
    je .Lstarted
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
    cmp qword ptr [rdi + BOOK_WRITABLE], 0
    je .Lread_only
    cmp rax, Q_POLL
    je .Lpoll
    cmp rax, Q_ESC
    je .Lesc
    cmp rax, Q_ENTER
    je .Linput
    cmp rax, Q_TAB
    jne .Linvalid

.Linput:
    mov rcx, [rsi + EVENT_VALUE]
    test rcx, rcx
    jz .Linvalid
    cmp qword ptr [rsi + EVENT_DETAIL], Q_ANSWER
    ja .Linvalid
    cmp rax, Q_TAB
    je .Lenqueue
    cmp qword ptr [r8 + THREAD_START], 0
    jne .Lenqueue
    cmp qword ptr [r8 + THREAD_RUNNING], 0
    jne .Lsteer
    mov [rdx + EFFECT_ID], rcx
    mov rcx, [rsi + EVENT_DETAIL]
    mov [rdx + EFFECT_SOURCE], rcx
    jmp .Lstart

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
    mov rcx, [rsi + EVENT_DETAIL]
    mov [r10 + ROW_SOURCE], rcx
    cmp eax, QUEUED
    je .Lok
    mov [rdx + EFFECT_SOURCE], rcx
    mov rcx, [r10 + ROW_ID]
    mov [rdx + EFFECT_ID], rcx
    inc qword ptr [rdi + BOOK_SEQUENCE]
    mov rcx, [rdi + BOOK_SEQUENCE]
    mov [r10 + ROW_ATTEMPT], rcx
    mov [rdx + EFFECT_ATTEMPT], rcx
    mov eax, Q_STEER
    jmp .Ltarget_running

.Lfocus:
    cmp rcx, 1
    ja .Linvalid
    mov [rdi + BOOK_WRITABLE], rcx
    mov rcx, [rsi + EVENT_THREAD]
    mov [rdi + BOOK_SELECTED], rcx
    jmp .Lok

.Lstarted:
    test rcx, rcx
    jz .Linvalid
    mov rax, [rsi + EVENT_DETAIL]
    test rax, rax
    jz .Linvalid
    cmp [r8 + THREAD_START], rcx
    jne .Lok
    mov qword ptr [r8 + THREAD_START], 0
    mov [r8 + THREAD_RUNNING], rax
    jmp .Lok

.Lesc:
    cmp qword ptr [r8 + THREAD_RUNNING], 0
    je .Lok
.Lelect:
    cmp r11, r10
    je .Linterrupt
    cmp qword ptr [r11 + ROW_PHASE], PENDING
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
    cmp rax, Q_RECEIPT
    je .Lremove
    cmp qword ptr [r11 + ROW_PHASE], PENDING
    je .Ldecision
    cmp qword ptr [r11 + ROW_PHASE], ELECTED
    jne .Lok
.Ldecision:
    cmp rax, Q_REJECT
    je .Lrejected
    mov qword ptr [r11 + ROW_PHASE], UNCERTAIN
    jmp .Lok
.Lrejected:
    mov qword ptr [r11 + ROW_PHASE], REJECTED
    mov qword ptr [r11 + ROW_ATTEMPT], 0
    jmp .Lok

.Lterminal:
    test rcx, rcx
    jz .Linvalid
    cmp [r8 + THREAD_RUNNING], rcx
    jne .Lok
    mov qword ptr [r8 + THREAD_RUNNING], 0
    cmp rax, Q_COMPLETED
    je .Lnormal
.Linterrupted:
    cmp r11, r10
    je .Lcheck_retries
    mov rax, [r11 + ROW_PHASE]
    cmp rax, ELECTED
    je .Lretry
    cmp rax, PENDING
    je .Lmanual
    cmp rax, QUEUED
    je .Lguard_queue
    cmp rax, REJECTED
    jne .Linterrupted_next
    mov qword ptr [r11 + ROW_PHASE], GUARDED_REJECTION
    jmp .Linterrupted_next
.Lguard_queue:
    mov qword ptr [r11 + ROW_PHASE], GUARDED_QUEUE
    jmp .Linterrupted_next
.Lretry:
    mov qword ptr [r11 + ROW_PHASE], RETRY
    jmp .Linterrupted_next
.Lmanual:
    mov qword ptr [r11 + ROW_PHASE], RESTORE
.Linterrupted_next:
    add r11, ROW_SIZE
    jmp .Linterrupted

// Normal completion wins an interrupt race. It is not evidence that a steer
// was or wasn't delivered. An exact receipt can still settle it.
.Lnormal:
    cmp r11, r10
    je .Lok
    mov rax, [r11 + ROW_PHASE]
    cmp rax, PENDING
    je .Lwait_for_receipt
    cmp rax, ELECTED
    jne .Lnormal_next
.Lwait_for_receipt:
    mov qword ptr [r11 + ROW_PHASE], UNCERTAIN
.Lnormal_next:
    add r11, ROW_SIZE
    jmp .Lnormal

.Lpoll:
    cmp qword ptr [r8 + THREAD_RUNNING], 0
    jne .Lok
    cmp qword ptr [r8 + THREAD_START], 0
    jne .Lok
    xor ecx, ecx
    mov eax, QUEUED + 1
.Lchoose:
    cmp r11, r10
    je .Lchosen
    cmp qword ptr [r11 + ROW_PHASE], UNCERTAIN
    je .Lok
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
    mov rcx, [r11 + ROW_ID]
    mov [rdx + EFFECT_ID], rcx
    mov rcx, [r11 + ROW_SOURCE]
    mov [rdx + EFFECT_SOURCE], rcx

// Delete exactly one row. A receipt and a poll share the same stable removal;
// the phase and event, not message text, determine which effect follows.
.Lremove:
    mov rax, [r11 + ROW_PHASE]
    dec qword ptr [r8 + THREAD_COUNT]
    sub r10, ROW_SIZE
.Lshift:
    cmp r11, r10
    je .Lremoved
    movdqu xmm0, [r11 + ROW_SIZE]
    movdqu xmm1, [r11 + ROW_SIZE + 16]
    movdqu [r11], xmm0
    movdqu [r11 + 16], xmm1
    add r11, ROW_SIZE
    jmp .Lshift
.Lremoved:
    cmp qword ptr [rsi + EVENT_KIND], Q_RECEIPT
    jne .Lrelease
    cmp rax, RETRY
    jne .Lok
.Lcheck_retries:
    mov r11, r9
.Lcheck_next:
    cmp r11, r10
    je .Lrestore_waiters
    cmp qword ptr [r11 + ROW_PHASE], RETRY
    je .Lok
    add r11, ROW_SIZE
    jmp .Lcheck_next
.Lrestore_waiters:
    mov r11, r9
.Lrestore_next:
    cmp r11, r10
    je .Lok
    cmp qword ptr [r11 + ROW_PHASE], GUARDED_REJECTION
    jb .Lskip_restore
    mov qword ptr [r11 + ROW_PHASE], RESTORE
.Lskip_restore:
    add r11, ROW_SIZE
    jmp .Lrestore_next

.Lrelease:
    cmp rax, RESTORE
    je .Lrestore
    cmp rax, RETRY
    jne .Lstart
    // The first actual retry ends protection of its older follow-ups. A late
    // receipt for a different occurrence cannot retroactively cancel this start.
    mov r11, r9
.Lunprotect:
    cmp r11, r10
    je .Lstart
    cmp qword ptr [r11 + ROW_PHASE], GUARDED_REJECTION
    jb .Lunprotect_next
    sub qword ptr [r11 + ROW_PHASE], GUARDED_REJECTION - REJECTED
.Lunprotect_next:
    add r11, ROW_SIZE
    jmp .Lunprotect
.Lrestore:
    mov eax, Q_RESTORE
    jmp .Lemit
.Lstart:
    inc qword ptr [rdi + BOOK_SEQUENCE]
    mov rcx, [rdi + BOOK_SEQUENCE]
    mov [r8 + THREAD_START], rcx
    mov [rdx + EFFECT_ATTEMPT], rcx
    mov eax, Q_START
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

.section .note.GNU-stack,"",@progbits
