#include "raster.h"

.intel_syntax noprefix
.text
.globl phosphor_fill
.type phosphor_fill, @function
phosphor_fill:
    .cfi_startproc
    test ecx, ecx
    jle .Ldone
    test r8d, r8d
    jle .Ldone

    // Intersect endpoints before deriving a destination address.
    add ecx, esi
    add r8d, edx
    cmp esi, [rdi + CANVAS_LEFT]
    cmovl esi, [rdi + CANVAS_LEFT]
    cmp edx, [rdi + CANVAS_TOP]
    cmovl edx, [rdi + CANVAS_TOP]
    cmp ecx, [rdi + CANVAS_RIGHT]
    cmovg ecx, [rdi + CANVAS_RIGHT]
    cmp r8d, [rdi + CANVAS_BOTTOM]
    cmovg r8d, [rdi + CANVAS_BOTTOM]
    sub ecx, esi
    jle .Ldone
    sub r8d, edx
    jle .Ldone

    movsxd r10, dword ptr [rdi + CANVAS_PITCH]
    movsxd rdx, edx
    imul rdx, r10
    add rdx, [rdi + CANVAS_PIXELS]
    movsxd rsi, esi
    lea rdx, [rdx + rsi*4]
    mov r11d, ecx
    mov eax, r9d
.Lscanline:
    mov rdi, rdx
    mov ecx, r11d
    rep stosd
    add rdx, r10
    dec r8d
    jnz .Lscanline
.Ldone:
    ret
    .cfi_endproc
.size phosphor_fill, .-phosphor_fill

// Reload the original rectangle so each edge clips independently.
.macro panel_rect tone
    mov rdi, [rsp]
    mov esi, [rsp + 8]
    mov edx, [rsp + 12]
    mov ecx, [rsp + 16]
    mov r8d, [rsp + 20]
    mov r9, [rsp + 24]
    mov r9d, [r9 + \tone]
.endm

.globl phosphor_panel
.type phosphor_panel, @function
phosphor_panel:
    .cfi_startproc
    test ecx, ecx
    jle .Lpanel_done
    test r8d, r8d
    jle .Lpanel_done
    sub rsp, 40
    .cfi_adjust_cfa_offset 40
    mov [rsp], rdi
    mov [rsp + 8], esi
    mov [rsp + 12], edx
    mov [rsp + 16], ecx
    mov [rsp + 20], r8d
    mov [rsp + 24], r9

    mov r9d, [r9 + BEVEL_FACE]
    call phosphor_fill
    panel_rect BEVEL_LIGHT
    mov r8d, 1
    call phosphor_fill
    panel_rect BEVEL_LIGHT
    mov ecx, 1
    call phosphor_fill

    // Shadow wins both shared corners, including on one-pixel controls.
    panel_rect BEVEL_SHADOW
    lea edx, [rdx + r8 - 1]
    mov r8d, 1
    call phosphor_fill
    panel_rect BEVEL_SHADOW
    lea esi, [rsi + rcx - 1]
    mov ecx, 1
    call phosphor_fill
    add rsp, 40
    .cfi_adjust_cfa_offset -40
.Lpanel_done:
    ret
    .cfi_endproc
.size phosphor_panel, .-phosphor_panel

.globl phosphor_glyph
.type phosphor_glyph, @function
phosphor_glyph:
    .cfi_startproc
    sub rsp, 40
    .cfi_adjust_cfa_offset 40
    mov [rsp], rdi
    mov [rsp + 8], esi
    mov [rsp + 12], edx
    mov [rsp + 16], ecx
    mov [rsp + 20], r9d
    mov [rsp + 24], r8
    mov byte ptr [rsp + 32], 8
.Lrow:
    mov rax, [rsp + 24]
    mov al, [rax]
    mov [rsp + 33], al
    mov esi, [rsp + 8]
.Lbit:
    shl byte ptr [rsp + 33], 1
    jnc .Lnext_bit
    mov rdi, [rsp]
    mov edx, [rsp + 12]
    mov ecx, [rsp + 16]
    mov r8d, ecx
    mov r9d, [rsp + 20]
    mov [rsp + 36], esi
    call phosphor_fill
    mov esi, [rsp + 36]
.Lnext_bit:
    add esi, [rsp + 16]
    cmp byte ptr [rsp + 33], 0
    jne .Lbit
    inc qword ptr [rsp + 24]
    mov eax, [rsp + 16]
    add [rsp + 12], eax
    dec byte ptr [rsp + 32]
    jne .Lrow
    add rsp, 40
    .cfi_adjust_cfa_offset -40
    ret
    .cfi_endproc
.size phosphor_glyph, .-phosphor_glyph

.section .note.GNU-stack,"",@progbits
