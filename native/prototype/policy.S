#include "policy.h"

.intel_syntax noprefix
.text

// RDI: reducer projection, RSI: slot, DL: authenticated, CL: attaching,
// R8B: unsent queue, R9: all visible targets. Admission reuses the same keys.
.globl cooldex_targets
.type cooldex_targets, @function
cooldex_targets:
    .cfi_startproc
    pxor xmm0, xmm0
    movdqu [r9], xmm0
    movdqu [r9 + 16], xmm0
    mov qword ptr [r9 + TARGET_RELEASE], 0
    mov word ptr [r9 + TARGET_POLL], 0
    test cl, cl
    jnz .Ldone
    mov rax, [rdi + VIEW_STARTING]
    or rax, [rdi + VIEW_RUNNING]
    setz [r9 + TARGET_NAVIGATE]
    test dl, dl
    jz .Ldone

    // Quarantine prevents a submission, not Stop on an observed wake.
    cmp qword ptr [rdi + VIEW_STOPPING], 0
    jne .Ldone
    mov rax, [rdi + VIEW_TARGET]
    mov [r9 + TARGET_STOP], rax
    cmp byte ptr [rdi + VIEW_OFFLINE], 0
    jne .Ldone
    test rax, rax
    jnz .Lactive
    mov rax, [rdi + VIEW_STARTING]
    test rax, rax
    jnz .Lactive
    mov rax, [rdi + VIEW_HOLD]
    mov [r9 + TARGET_RELEASE], rax
    // Poll can restore unsent edits even while Release blocks dispatch.
    test r8b, r8b
    jnz .Lpoll
    test rax, rax
    jnz .Ldone
    mov [r9 + TARGET_SEND], rsi
    ret
.Lpoll:
    mov byte ptr [r9 + TARGET_POLL], 1
    ret
.Lactive:
    mov [r9 + TARGET_QUEUE], rax
    mov rax, [rdi + VIEW_RUNNING]
    mov [r9 + TARGET_STEER], rax
.Ldone:
    ret
    .cfi_endproc
.size cooldex_targets, .-cooldex_targets

// A blocking decision stops the ride. A non-blocking question is visible
// as a decision only when it would otherwise conceal no ongoing work.
.globl cooldex_activity
.type cooldex_activity, @function
cooldex_activity:
    .cfi_startproc
    mov eax, PHASE_WAITING
    cmp qword ptr [rdi + VIEW_STARTING], 0
    jne .Lphase
    cmp qword ptr [rdi + VIEW_TARGET], 0
    je .Lterminal
    mov eax, PHASE_DECISION
    cmp byte ptr [rdx + SIGNAL_BLOCKING], 0
    jne .Lphase
    mov eax, PHASE_COMPACT
    cmp byte ptr [rdx + SIGNAL_COMPACT], 0
    jne .Lphase
    mov eax, PHASE_TOOL
    cmp word ptr [rdx + SIGNAL_COMMAND], 0
    jne .Lphase
    mov eax, PHASE_STREAMING
    cmp byte ptr [rdx + SIGNAL_STREAM], 0
    jne .Lphase
    mov eax, PHASE_WAITING
    cmp byte ptr [rdx + SIGNAL_QUESTION], 0
    je .Lphase
    mov eax, PHASE_DECISION
    ret
.Lterminal:
    mov eax, PHASE_STOPPED
    cmp byte ptr [rdi + VIEW_OFFLINE], 0
    cmove eax, esi
.Lphase:
    ret
    .cfi_endproc
.size cooldex_activity, .-cooldex_activity

.globl cooldex_use_composer
.type cooldex_use_composer, @function
cooldex_use_composer:
    .cfi_startproc
    xor eax, eax
    cmp rdi, Q_PROMPT
    jne .Lsaved
    cmp rsi, rdx
    jne .Lsaved
    mov al, cl
.Lsaved:
    ret
    .cfi_endproc
.size cooldex_use_composer, .-cooldex_use_composer

// A login completion and its cancellation reply can arrive in either order.
// Only the winner requests a read-back. No notification alone enables input.
.globl cooldex_login
.type cooldex_login, @function
cooldex_login:
    .cfi_startproc
    xor eax, eax
    mov ecx, [rdi]
    cmp esi, LOGIN_INITIALIZED
    je .Lcheck
    cmp esi, LOGIN_NO_ACCOUNT
    je .Lsigned_out
    cmp esi, LOGIN_VERIFIED
    je .Lverified
    cmp esi, LOGIN_BEGIN
    je .Lbegin
    cmp esi, LOGIN_LINK
    je .Llink
    cmp esi, LOGIN_CANCEL
    je .Lcancel
    cmp esi, LOGIN_COMPLETED
    je .Lcheck
    cmp esi, LOGIN_UPDATED
    je .Lupdated
    cmp esi, LOGIN_LOST
    je .Llost
    cmp ecx, AUTH_CANCELLING
    jne .Llogin_done
    cmp esi, LOGIN_CANCEL_DONE
    je .Lcheck
    cmp esi, LOGIN_CANCEL_FAILED
    jne .Llogin_done
    mov eax, LOGIN_RETRY_CANCEL
    jmp .Lwaiting
.Lupdated:
    cmp ecx, AUTH_SIGNED_OUT
    je .Lcheck
    ret
.Lbegin:
    mov dword ptr [rdi], AUTH_STARTING
    mov eax, LOGIN_REQUEST
    ret
.Llink:
    mov eax, LOGIN_COPY
.Lwaiting:
    mov dword ptr [rdi], AUTH_WAITING
    ret
.Lcancel:
    mov dword ptr [rdi], AUTH_CANCELLING
    mov eax, LOGIN_WITHDRAW
    ret
.Lcheck:
    mov dword ptr [rdi], AUTH_CHECKING
    mov eax, LOGIN_READ
    ret
.Lsigned_out:
    mov dword ptr [rdi], AUTH_SIGNED_OUT
    ret
.Lverified:
    mov dword ptr [rdi], AUTH_READY
    mov eax, LOGIN_ENABLE
    ret
.Llost:
    mov dword ptr [rdi], AUTH_OFFLINE
.Llogin_done:
    ret
    .cfi_endproc
.size cooldex_login, .-cooldex_login

// A representable refusal is mandatory. An unsupported request can only
// be refused; a supported one can offer Allow once, never a session grant.
.globl cooldex_offer
.type cooldex_offer, @function
cooldex_offer:
    .cfi_startproc
    movzx eax, sil
    movzx edx, dl
    lea eax, [rax + 2*rdx]
    test eax, eax
    jz .Loffer_done
    test dil, dil
    jz .Loffer_done
    or eax, OFFER_SHOW
    test cl, cl
    jz .Loffer_done
    or eax, OFFER_ONCE
.Loffer_done:
    ret
    .cfi_endproc
.size cooldex_offer, .-cooldex_offer

// An asynchronous answer is new input. A grouped answer or permission
// decision belongs to the exact live project callback, not the next turn.
.globl cooldex_answer
.type cooldex_answer, @function
cooldex_answer:
    .cfi_startproc
    cmp edi, PROMPT_ASYNC
    jne .Lcallback
    mov eax, ANSWER_SKIP
    test dl, dl
    jnz .Lanswer_done
    mov eax, ANSWER_STEER
    cmp qword ptr [rsi + TARGET_STEER], 0
    jne .Lanswer_done
    xor eax, eax
    cmp qword ptr [rsi + TARGET_SEND], 0
    setne al
    ret
.Lcallback:
    mov eax, ANSWER_EXPIRED
    test cl, cl
    jz .Lanswer_done
    cmp qword ptr [rsi + TARGET_STEER], 0
    je .Lanswer_done
    mov eax, ANSWER_DECISION
    cmp edi, PROMPT_APPROVAL
    je .Lanswer_done
    mov eax, ANSWER_GROUP
    test r8b, r8b
    jz .Lanswer_done
    mov eax, ANSWER_MORE
.Lanswer_done:
    ret
    .cfi_endproc
.size cooldex_answer, .-cooldex_answer

.section .note.GNU-stack,"",@progbits
