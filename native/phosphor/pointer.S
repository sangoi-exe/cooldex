#include "gestures.h"

.intel_syntax noprefix
.text

.macro function name
.globl \name
.type \name, @function
\name:
.cfi_startproc
.endm
.macro finish name
.cfi_endproc
.size \name, .-\name
.endm

// Half-open boxes. Callers enumerate controls in paint order; last hit wins.
function ph_hit
    xor eax, eax
    test r8d, r8d
    jle .Lmiss
    test r9d, r9d
    jle .Lmiss
    sub edi, edx
    cmp edi, r8d
    jae .Lmiss
    sub esi, ecx
    cmp esi, r9d
    setb al
.Lmiss:
    ret
finish ph_hit

function ph_draft_row
    mov eax, edi
    sub eax, esi
    mov edi, edx
    cdq
    idiv edi
    add eax, ecx
    xor ecx, ecx
    dec r8d
    cmp eax, r8d
    cmovg eax, r8d
    test eax, eax
    cmovs eax, ecx
    ret
finish ph_draft_row

// -1 anchors before this post, -2 continues to the next post.
function ph_history_row
    mov eax, edi
    sub eax, esi
    js .Lbefore
    mov edi, edx
    xor edx, edx
    div edi
    mov edx, -2
    cmp eax, ecx
    cmovae eax, edx
    ret
.Lbefore:
    mov eax, -1
    ret
finish ph_history_row

function ph_wheel
    xor eax, eax
    test edi, G_LOCKED_BROWSER
    jnz .LwheelDone
    xorps xmm2, xmm2
    ucomiss xmm1, xmm2
    je .LwheelDone
    test edi, G_MODAL
    jz .Lwindow
    mov eax, WHEEL_PANEL
    test edi, G_LIBRARY
    jz .LwheelDone
    test edi, G_SETTINGS
    jnz .LwheelDone
    test esi, esi
    jz .LwheelDone
    cvtsi2ss xmm2, edx
    ucomiss xmm0, xmm2
    jb .LwheelDone
    mov eax, WHEEL_LIST
.LwheelDone:
    ret
.Lwindow:
    test edi, G_CTRL
    jnz .Lzoom
    xor eax, eax
    test edi, G_WORKSPACE
    jz .LwheelDone
    mov eax, WHEEL_FEED
    ret
.Lzoom:
    mov eax, ACT_MINUS
    mov edx, ACT_PLUS
    xorps xmm0, xmm0
    ucomiss xmm1, xmm0
    cmova eax, edx
    ret
finish ph_wheel

function ph_first_row
    mov eax, edi
    sub eax, esi
    sub edx, ecx
    cmp eax, edx
    cmovg eax, edx
    xor edx, edx
    test eax, eax
    cmovs eax, edx
    mov edx, -1
    cmp eax, edi
    cmove eax, edx
    ret
finish ph_first_row

// Both halves of Control matter: action/index and the full target key.
// The origin survives release so a double click cannot confirm a new panel.
.macro different other, label
    mov rax, [rdi+PT_HOT+CONTROL_ACTION]
    cmp rax, [rdi+\other+CONTROL_ACTION]
    jne \label
    mov rax, [rdi+PT_HOT+CONTROL_KEY]
    cmp rax, [rdi+\other+CONTROL_KEY]
    jne \label
.endm
.macro result effect
    mov eax, \effect
    ret
.endm
function ph_pointer
    test r9d, G_LOCKED_BROWSER
    jnz .Lidle
    cmp esi, POINT_RELEASE
    je .Lrelease
    cmp esi, POINT_PRESS
    jne .Ldrag
    movdqu xmm0, [rdi+PT_HOT]
    cmp edx, 1
    jg .LcheckOrigin
    movdqu [rdi+PT_ORIGIN], xmm0
.LcheckOrigin:
    pxor xmm1, xmm1
    movdqu [rdi+PT_PRESSED], xmm1
    different PT_ORIGIN, .Ltarget
    movdqu [rdi+PT_PRESSED], xmm0
.Ltarget:
    cmp dword ptr [rdi+PT_HOT+CONTROL_ACTION], ACT_NONE
    jne .Lrefresh
    test r9d, G_MODAL
    jz .Lcanvas
    test r9d, G_FIELD
    jz .Lidle
    cmp byte ptr [rdi+PT_FIELD], 0
    je .Lidle
    result POINT_FIELD

.Lcanvas:
    test r9d, G_WORKSPACE
    jz .Lidle
    cmp byte ptr [rdi+PT_FEED], 0
    je .Lcomposer
    mov edx, [rdi+PT_BAR_H]
    test edx, edx
    jz .Lcomposer
    add ecx, 6
    cmp ecx, [rdi+PT_BAR_X]
    jl .Lcomposer
    mov dword ptr [rdi+PT_DRAG], DRAG_BAR
    mov eax, r8d
    sub eax, [rdi+PT_BAR_Y]
    cmp eax, edx
    jb .Lgrab
    mov eax, edx
    shr eax, 1
.Lgrab:
    mov [rdi+PT_GRAB], eax
    jmp .Lbar
.Lcomposer:
    cmp byte ptr [rdi+PT_COMPOSER], 0
    je .Lfeed
    mov dword ptr [rdi+PT_DRAG], DRAG_DRAFT
    result POINT_DRAFT
.Lfeed:
    cmp byte ptr [rdi+PT_FEED], 0
    je .Ldrag
    mov dword ptr [rdi+PT_DRAG], DRAG_HISTORY
    cmp byte ptr [rdi+PT_EXTEND], 0
    jne .Lcontinue
    result POINT_HISTORY
.Lcontinue:
    result POINT_CONTINUE

.Ldrag:
    mov eax, [rdi+PT_DRAG]
    cmp eax, DRAG_BAR
    je .Lbar
    cmp eax, DRAG_DRAFT
    je .Lextend
    cmp eax, DRAG_HISTORY
    jne .Lidle
    sub r8d, [rdi+PT_FEED_Y]
    mov eax, -1
    js .Lauto
    xor eax, eax
    cmp r8d, [rdi+PT_FEED_H]
    setge al
.Lauto:
    mov [rdi+PT_SCROLL], eax
    result POINT_SELECT
.Lextend:
    result POINT_EXTEND

.Lbar:
    mov ecx, [rdi+PT_FEED_H]
    sub ecx, [rdi+PT_BAR_H]
    jle .Lidle
    mov eax, r8d
    sub eax, [rdi+PT_GRAB]
    sub eax, [rdi+PT_FEED_Y]
    mov edx, 0
    cmovs eax, edx
    cmp eax, ecx
    cmovg eax, ecx
    mov edx, [rdi+PT_LIMIT]
    imul rax, rdx
    xor edx, edx
    div rcx
    mov [rdi+PT_SCROLL], eax
    result POINT_SCROLL

.Lrelease:
    mov dword ptr [rdi+PT_DRAG], DRAG_NONE
    cmp dword ptr [rdi+PT_PRESSED+CONTROL_ACTION], ACT_NONE
    je .Lidle
    different PT_PRESSED, .Lcancel
    mov eax, POINT_ACTIVATE
    jmp .Lclear
.Lcancel:
    mov eax, POINT_REFRESH
.Lclear:
    pxor xmm0, xmm0
    movdqu [rdi+PT_PRESSED], xmm0
    ret
.Lrefresh:
    result POINT_REFRESH
.Lidle:
    result POINT_IDLE
finish ph_pointer

.section .note.GNU-stack,"",@progbits
