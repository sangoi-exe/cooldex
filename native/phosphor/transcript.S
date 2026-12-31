#include "viewport.h"

.intel_syntax noprefix
.text

// The output row comes from the wrapped Flow, not the number of command lines.
// A terminal newline contributes a blank row, not another row of output.
function measure
    mov eax, 20
    test sil, sil
    jz 1f
    test dl, dl
    jnz 1f
    xor eax, eax
1:  mov [rdi], eax
    mov DWORD PTR [rdi + 8], 0
    test ecx, ecx
    js 2f
    movzx r9d, r9b
    sub r8d, r9d
    sub r8d, ecx
    cmp r8d, 6
    jle 2f
    add ecx, 2
    sub r8d, 4
    mov [rdi + 4], ecx
    mov [rdi + 8], r8d
2:  ret
finish measure

function display_row
    mov eax, edi
    test edx, edx
    jz 1f
    cmp eax, esi
    jl 1f
    sub eax, edx
    inc eax
    cmp eax, esi
    cmovl eax, esi
1:  ret
finish display_row

function source_row
    mov eax, edi
    test edx, edx
    jz 1f
    cmp eax, esi
    jle 1f
    lea eax, [rdi + rdx - 1]
1:  ret
finish source_row

// Order the two points lexicographically. Equal points have no affected posts.
function reading_range
    xor eax, eax
    mov rcx, [rsi]
    cmp rcx, [rdx]
    jb .Lordered
    ja .Lreverse
    mov ecx, [rsi + 8]
    cmp ecx, [rdx + 8]
    je .Lempty
    jl .Lordered
.Lreverse:
    xchg rsi, rdx
.Lordered:
    movdqu xmm0, [rsi]
    movdqu xmm1, [rdx]
    movdqu [rdi], xmm0
    movdqu [rdi + 16], xmm1
    inc eax
.Lempty:
    ret
finish reading_range

// Freeze both ends now, including an empty interval on a trailing blank row.
// Later output may change the byte count without extending this selection.
function freeze
    xor eax, eax
    cmp rdx, [rsi]
    jne 1f
    mov eax, [rsi + 8]
    cmp eax, ecx
    cmovg eax, ecx
1:  cmp rdx, [rsi + 16]
    jne 2f
    cmp ecx, [rsi + 24]
    cmovg ecx, [rsi + 24]
2:  mov [rdi], eax
    mov [rdi + 4], ecx
    ret
finish freeze

function post_top
    mov eax, [rdi + VP_FEED + 4]
    add eax, esi
    sub eax, edx
    ret
finish post_top

function post_bottom
    imul edx, ecx
    lea eax, [rdi + rsi]
    add eax, edx
    ret
finish post_bottom

function next_post
    imul edx, ecx
    lea eax, [rdi + rsi + VP_GAP]
    add eax, edx
    ret
finish next_post

.macro clip_post
    cmp esi, [rdi + VP_FEED + 4]
    cmovl esi, [rdi + VP_FEED + 4]
    cmp edx, [rdi + VP_DOCK + 4]
    cmovg edx, [rdi + VP_DOCK + 4]
.endm

function over_message
    clip_post
    cmp ecx, esi
    setge al
    cmp ecx, edx
    setl dl
    and al, dl
    ret
finish over_message

function copy_box
    test ecx, ecx
    jz .Lno_copy
    clip_post
    lea eax, [rsi + 21]
    cmp eax, edx
    jg .Lno_copy
    mov eax, [rdi + VP_WIDTH]
    sub eax, [rdi + VP_INSET]
    sub eax, 29
    shl rsi, 32
    or rax, rsi
    mov rdx, (21 << 32) + 27
    ret
.Lno_copy:
    xor eax, eax
    xor edx, edx
    ret
finish copy_box

function toggle
    xor BYTE PTR [rdi], 1
    imul ecx, r8d
    lea eax, [rsi + rdx]
    add eax, ecx
    cmp eax, r9d
    cmovg eax, r9d
    ret
finish toggle

function scroll_range
    xor eax, eax
    sub esi, [rdi + VP_FEED + 12]
    cmovg eax, esi
    ret
finish scroll_range

function scroll
    xor eax, eax
    test esi, esi
    cmovg eax, esi
    cmp eax, edx
    cmovg eax, edx
    mov [rdi], eax
    setl al
    movzx eax, al
    mov [rdi + 4], eax
    xor al, cl
    mov [rdi + 8], eax
    ret
finish scroll

// Offset is relative to the selected display row and may be negative above
// the first text line, or larger than one line when parked in the post gap.
function anchor
    sub esi, edx
    sub esi, ecx
    mov eax, esi
    cdq
    idiv r9d
    xor edx, edx
    test eax, eax
    cmovl eax, edx
    dec r8d
    cmp eax, r8d
    cmovg eax, r8d
    mov [rdi], eax
    imul eax, r9d
    sub esi, eax
    mov [rdi + 4], esi
    ret
finish anchor

function restore
    imul edx, ecx
    lea eax, [rdi + rsi]
    add eax, edx
    add eax, r8d
    xor edx, edx
    test eax, eax
    cmovl eax, edx
    cmp eax, r9d
    cmovg eax, r9d
    ret
finish restore

.section .note.GNU-stack,"",@progbits
