#include "viewport.h"

.intel_syntax noprefix
.text

// Horizontal metrics are also used by paint and input before a full arrangement.
function track_scale
    xor eax, eax
    cmp DWORD PTR [rdi + VP_WIDTH], 960
    setge al
    inc eax
    ret
finish track_scale

function history_width
    mov eax, [rdi + VP_WIDTH]
    sub eax, [rdi + VP_INSET]
    sub eax, [rdi + VP_INSET]
    ret
finish history_width

function text_width
    mov eax, [rdi + VP_WIDTH]
    sub eax, [rdi + VP_INSET]
    sub eax, [rdi + VP_INSET]
    sub eax, 64
    ret
finish text_width

function message_x
    mov eax, [rdi + VP_INSET]
    add eax, 28
    ret
finish message_x

function tool_edge
    mov eax, [rdi + VP_WIDTH]
    sub eax, [rdi + VP_INSET]
    ret
finish tool_edge

function activity_edge
    mov eax, [rdi + VP_WIDTH]
    sub eax, [rdi + VP_INSET]
    test sil, sil
    jz 1f
    sub eax, 94
1:  test dl, dl
    jz 2f
    sub eax, 120
2:  test cl, cl
    jz 3f
    sub eax, 100
3:  ret
finish activity_edge

function resize
    mov [rdi + VP_WIDTH], esi
    mov [rdi + VP_HEIGHT], edx
    mov eax, 12
    mov r8d, 20
    cmp esi, 900
    cmovge eax, r8d
    mov [rdi + VP_INSET], eax
    mov edx, COASTER_WIDTH
    mov r8d, 2 * COASTER_WIDTH
    cmp esi, 960
    cmovge edx, r8d
    lea edx, [rdx + rax*2]
    mov [rdi + VP_COMPOSER], edx
    sub esi, eax
    sub esi, edx
    mov [rdi + VP_COMPOSER + 8], esi
    add edx, 30
    mov [rdi + VP_INPUT], edx
    lea eax, [rsi - 218]
    mov [rdi + VP_INPUT + 8], eax
    sub eax, ecx
    ret
finish resize

// Draft height moves the viewport but never changes transcript line breaks.
// r9d: measured rows, r10d: visible rows, r11d: visible pixels.
function arrange
    mov r9d, edx
    mov eax, [rdi + VP_HEIGHT]
    sub eax, 300
    cdq
    idiv esi
    mov r10d, 6
    cmp eax, r10d
    cmovl r10d, eax
    cmp r9d, r10d
    cmovl r10d, r9d
    mov eax, 1
    cmp r10d, eax
    cmovl r10d, eax
    mov r11d, r10d
    imul r11d, esi
    mov [rdi + VP_INPUT + 12], r11d
    lea esi, [r11 + 18]
    mov eax, 46
    cmp esi, eax
    cmovl esi, eax
    mov [rdi + VP_COMPOSER + 12], esi

    lea edx, [rsi + 70]
    mov eax, COASTER_HEIGHT + 4
    cmp DWORD PTR [rdi + VP_WIDTH], 960
    jl 1f
    mov eax, 2 * COASTER_HEIGHT + 4
1:  cmp eax, edx
    cmovl eax, edx
    mov [rdi + VP_DOCK + 12], eax
    neg eax
    add eax, [rdi + VP_HEIGHT]
    mov [rdi + VP_DOCK + 4], eax
    sub eax, 62
    mov [rdi + VP_FEED + 12], eax
    mov DWORD PTR [rdi + VP_FEED + 4], 62
    mov DWORD PTR [rdi + VP_FEED], 0
    mov DWORD PTR [rdi + VP_DOCK], 0
    mov eax, [rdi + VP_WIDTH]
    mov [rdi + VP_FEED + 8], eax
    mov [rdi + VP_DOCK + 8], eax

    mov eax, [rdi + VP_DOCK + 12]
    sub eax, edx
    shr eax, 1
    add eax, [rdi + VP_DOCK + 4]
    add eax, 39
    mov [rdi + VP_COMPOSER + 4], eax
    sub esi, r11d
    shr esi, 1
    add eax, esi
    mov [rdi + VP_INPUT + 4], eax

    // Keep the caret in view without scrolling beyond the last draft row.
    lea eax, [rcx + 1]
    sub eax, r10d
    cmp r8d, eax
    cmovg eax, r8d
    cmp eax, ecx
    cmovg eax, ecx
    xor edx, edx
    sub r9d, r10d
    cmovl r9d, edx
    cmp eax, r9d
    cmovg eax, r9d
    ret
finish arrange

// Rect values return in rax (x,y), rdx (w,h).
function ride_box
    mov edx, COASTER_WIDTH
    mov ecx, COASTER_HEIGHT
    cmp DWORD PTR [rdi + VP_WIDTH], 960
    jl 1f
    add edx, edx
    add ecx, ecx
1:  mov eax, [rdi + VP_DOCK + 12]
    sub eax, ecx
    mov esi, eax
    shr esi, 31
    add eax, esi
    sar eax, 1
    add eax, [rdi + VP_DOCK + 4]
    shl rax, 32
    mov esi, [rdi + VP_INSET]
    or rax, rsi
    shl rcx, 32
    or rdx, rcx
    ret
finish ride_box

function thumb
    test esi, esi
    jz .Lno_thumb
    movsxd r8, edx
    movsxd r9, esi
    movsxd rcx, DWORD PTR [rdi + VP_FEED + 12]
    lea r10, [rcx + r9]
    mov rax, rcx
    imul rax, rcx
    cqo
    idiv r10
    mov edx, 28
    cmp eax, edx
    cmovl eax, edx
    mov r10d, eax
    sub rcx, rax
    mov rax, r8
    imul rax, rcx
    cqo
    idiv r9
    add eax, [rdi + VP_FEED + 4]
    shl rax, 32
    mov edx, [rdi + VP_WIDTH]
    sub edx, 13
    or rax, rdx
    shl r10, 32
    lea rdx, [r10 + 6]
    ret
.Lno_thumb:
    xor eax, eax
    xor edx, edx
    ret
finish thumb

function window
    xor eax, eax
    mov rdx, [rdi + VP_WIDTH]
    ret
finish window

function invalidate
    mov eax, [rsi + 8]
    mov edx, [rsi + 12]
    test eax, eax
    jle .Lclean
    test edx, edx
    jle .Lclean
    cmp DWORD PTR [rdi + 8], 0
    je .Lfirst_damage
    // Union each axis independently in half-open screen coordinates.
    .irp axis, 0, 4
        mov eax, [rsi + \axis]
        mov ecx, [rdi + \axis]
        mov edx, eax
        add edx, [rsi + \axis + 8]
        mov r8d, ecx
        add r8d, [rdi + \axis + 8]
        cmp eax, ecx
        cmovg eax, ecx
        cmp edx, r8d
        cmovl edx, r8d
        sub edx, eax
        mov [rdi + \axis], eax
        mov [rdi + \axis + 8], edx
    .endr
    ret
.Lfirst_damage:
    movdqu xmm0, [rsi]
    movdqu [rdi], xmm0
.Lclean:
    ret
finish invalidate

// Clip accumulated damage to the window. A full repaint subsumes the ride.
function damage
    xor r8d, r8d
    .irp axis, 0, 4
        mov eax, [rsi + \axis]
        mov r9d, [rsi + \axis + 8]
        add r9d, eax
        cmp r9d, [rdi + \axis]
        cmovg r9d, [rdi + \axis]
        test eax, eax
        cmovl eax, r8d
        sub r9d, eax
        jle .Ltrain
        mov [rcx + \axis], eax
        mov [rcx + \axis + 8], r9d
    .endr
    inc r8d
    mov rax, [rcx + 8]
    cmp rax, [rdi + VP_WIDTH]
    je .Lcount
    add rcx, 16
.Ltrain:
    test dl, dl
    jz .Lcount
    sub rsp, 24
    .cfi_adjust_cfa_offset 24
    mov [rsp], rcx
    mov [rsp + 8], r8d
    call phosphor_ride_box
    mov rcx, [rsp]
    mov r8d, [rsp + 8]
    add rsp, 24
    .cfi_adjust_cfa_offset -24
    mov [rcx], rax
    mov [rcx + 8], rdx
    inc r8d
.Lcount:
    mov eax, r8d
    ret
finish damage

.section .note.GNU-stack,"",@progbits
