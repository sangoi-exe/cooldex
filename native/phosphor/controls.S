#include "controls.h"

.intel_syntax noprefix
.text

// rdi points to immutable facts. rsi advances within the caller's span;
// eax counts records. All groups are emitted in keyboard traversal order.
.macro emit action, index, key, x, y, w, h
    cmp eax, edx
    jge .Lfull
    mov DWORD PTR [rsi + CONTROL_ACTION], \action
    mov DWORD PTR [rsi + CONTROL_INDEX], \index
    mov QWORD PTR [rsi + CONTROL_KEY], \key
    mov DWORD PTR [rsi + BUTTON_X], \x
    mov DWORD PTR [rsi + BUTTON_Y], \y
    mov DWORD PTR [rsi + BUTTON_W], \w
    mov DWORD PTR [rsi + BUTTON_H], \h
    add rsi, BUTTON_SIZE
    inc eax
.endm

.macro tool action, width
    sub r8d, \width
    emit \action, 0, 0, r8d, 7, (\width - 4), 30
.endm

.globl phosphor_window_buttons
.type phosphor_window_buttons,@function
phosphor_window_buttons:
    .cfi_startproc
    xor eax, eax
    cmp DWORD PTR [rdi + WIN_OPEN], 0
    jne .Lworkspace
    mov r8d, [rdi + WIN_WIDTH]
    mov r9d, [rdi + WIN_HEIGHT]
    sar r8d, 1
    sar r9d, 1
    add r9d, 19
    cmp DWORD PTR [rdi + WIN_SIGNED_OUT], 0
    je .Lwaiting
    sub r8d, 124
    emit ACT_LOGIN, 0, 0, r8d, r9d, 248, 46
    ret
.Lwaiting:
    cmp DWORD PTR [rdi + WIN_WAITING], 0
    je .Lwindow_done
    sub r8d, 103
    cmp DWORD PTR [rdi + WIN_LINK], 0
    je .Lcancel
    emit ACT_LINK, 0, 0, r8d, r9d, 206, 42
.Lcancel:
    add r9d, 52
    emit ACT_CANCEL, 0, 0, r8d, r9d, 206, 38
    ret

.Lworkspace:
    mov r10d, [rdi + WIN_RIGHT]
    mov r9d, [rdi + WIN_TALL]
    sub r9d, 32
    mov r8d, r9d
    shr r8d, 31
    add r9d, r8d
    sar r9d, 1
    add r9d, [rdi + WIN_TOP]
    mov rcx, [rdi + WIN_SEND]
    test rcx, rcx
    jz .Lrelease
    lea r8d, [r10 - 98]
    emit ACT_SUBMIT, 0, rcx, r8d, r9d, 90, 32
    jmp .Lsteer
.Lrelease:
    mov rcx, [rdi + WIN_RELEASE]
    test rcx, rcx
    jz .Lsteer
    lea r8d, [r10 - 108]
    emit ACT_RELEASE, 0, rcx, r8d, r9d, 100, 32
.Lsteer:
    mov rcx, [rdi + WIN_STEER]
    test rcx, rcx
    jz .Lqueue
    lea r8d, [r10 - 176]
    emit ACT_STEER, 0, rcx, r8d, r9d, 80, 32
.Lqueue:
    mov rcx, [rdi + WIN_QUEUE]
    test rcx, rcx
    jz .Lbar
    lea r8d, [r10 - 88]
    emit ACT_QUEUE, 0, rcx, r8d, r9d, 80, 32
.Lbar:
    mov r9d, [rdi + WIN_TOP]
    sub r9d, 35
    mov rcx, [rdi + WIN_STOP]
    test rcx, rcx
    jz .Lpending
    sub r10d, 94
    emit ACT_STOP, 0, rcx, r10d, r9d, 94, 30
.Lpending:
    cmp DWORD PTR [rdi + WIN_HAS_PENDING], 0
    je .Llatest
    mov rcx, [rdi + WIN_PENDING]
    sub r10d, 120
    emit ACT_PENDING, 0, rcx, r10d, r9d, 116, 30
.Llatest:
    cmp DWORD PTR [rdi + WIN_BOOKMARK], 0
    je .Lsaved
    sub r10d, 100
    emit ACT_LATEST, 0, 0, r10d, r9d, 96, 30
.Lsaved:
    cmp DWORD PTR [rdi + WIN_SAVED], 0
    je .Ltoolbar
    mov r8d, [rdi + WIN_RIGHT]
    sub r8d, 120
    add r9d, [rdi + WIN_TALL]
    add r9d, 37
    emit ACT_SAVED, 0, 0, r8d, r9d, 120, 26
.Ltoolbar:
    mov r8d, [rdi + WIN_EDGE]
    tool ACT_HELP, 44
    tool ACT_PROJECT, 102
    tool ACT_SESSIONS, 116
    cmp DWORD PTR [rdi + WIN_WIDTH], 860
    jl .Lwindow_done
    tool ACT_FIND, 36
    tool ACT_PLUS, 32
    tool ACT_SCALE, 60
    tool ACT_MINUS, 32
    cmp DWORD PTR [rdi + WIN_WIDTH], 1040
    jl .Lwindow_done
    tool ACT_NEW, 90
.Lwindow_done:
    ret
.Lfull:
    mov eax, -1
    ret
    .cfi_endproc
.size phosphor_window_buttons, .-phosphor_window_buttons

.globl phosphor_post_buttons
.type phosphor_post_buttons,@function
phosphor_post_buttons:
    .cfi_startproc
    xor eax, eax
    mov rcx, [rdi + ITEM_SLOT]
    mov r11d, [rdi + ITEM_INDEX]
    cmp DWORD PTR [rdi + ITEM_COPY + 8], 0
    je .Lfold
    cmp eax, edx
    jge .Lfull
    mov DWORD PTR [rsi + CONTROL_ACTION], ACT_COPY
    mov [rsi + CONTROL_INDEX], r11d
    mov [rsi + CONTROL_KEY], rcx
    movdqu xmm0, [rdi + ITEM_COPY]
    movdqu [rsi + BUTTON_X], xmm0
    add rsi, BUTTON_SIZE
    inc eax
.Lfold:
    cmp DWORD PTR [rdi + ITEM_FOLD_ROWS], 0
    je .Lpost_done
    mov r9d, [rdi + ITEM_TOP]
    cmp r9d, [rdi + ITEM_FEED_TOP]
    cmovl r9d, [rdi + ITEM_FEED_TOP]
    lea r10d, [r9 + 20]
    cmp r10d, [rdi + ITEM_BOTTOM]
    jg .Lmore
    cmp r10d, [rdi + ITEM_FEED_END]
    jg .Lmore
    mov r8d, [rdi + ITEM_INSET]
    emit ACT_FOLD, r11d, rcx, r8d, r9d, 24, 20
.Lmore:
    cmp DWORD PTR [rdi + ITEM_HIDDEN], 0
    je .Lpost_done
    // The text column is inside the full-width feed. Clip its row vertically.
    mov r9d, [rdi + ITEM_FOLD_AT]
    imul r9d, [rdi + ITEM_STEP]
    add r9d, [rdi + ITEM_TOP]
    add r9d, [rdi + ITEM_TEXT_TOP]
    mov r10d, r9d
    add r10d, [rdi + ITEM_STEP]
    cmp r9d, [rdi + ITEM_FEED_TOP]
    cmovl r9d, [rdi + ITEM_FEED_TOP]
    cmp r10d, [rdi + ITEM_FEED_END]
    cmovg r10d, [rdi + ITEM_FEED_END]
    sub r10d, r9d
    jle .Lpost_done
    mov r8d, [rdi + ITEM_TEXT_X]
    cmp eax, edx
    jge .Lfull
    mov edx, [rdi + ITEM_TEXT_WIDTH]
    mov DWORD PTR [rsi + CONTROL_ACTION], ACT_MORE
    mov [rsi + CONTROL_INDEX], r11d
    mov [rsi + CONTROL_KEY], rcx
    mov [rsi + BUTTON_X], r8d
    mov [rsi + BUTTON_Y], r9d
    mov [rsi + BUTTON_W], edx
    mov [rsi + BUTTON_H], r10d
    inc eax
.Lpost_done:
    ret
    .cfi_endproc
.size phosphor_post_buttons, .-phosphor_post_buttons

.section .note.GNU-stack,"",@progbits
