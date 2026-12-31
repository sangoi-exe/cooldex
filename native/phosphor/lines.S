#include "lines.h"

.intel_syntax noprefix
.text

// rdi advances one measured grapheme at a time. eax counts written stops,
// r8d remembers the last word boundary; any later stops are speculative.
.globl phosphor_line
.type phosphor_line, @function
phosphor_line:
    .cfi_startproc
    xor eax, eax
    xor r8d, r8d
    xor r9d, r9d
.Lmeasure:
    cmp eax, esi
    je .Lwrap
    mov r10d, [rdi + MEASURE_FIRST]
    cmp r10d, 10
    je .Lhard
    mov r11d, [rdi + MEASURE_ADVANCE]
    cmp r10d, 9
    jne .Lfit
    imul r11d, TAB_CELLS
.Lfit:
    add r9d, r11d
    cmp r9d, edx
    jle .Laccept
    test eax, eax
    jz .Laccept
    test r8d, r8d
    cmovnz eax, r8d
.Lwrap:
    mov edx, eax
    jmp .Lbreak
.Lhard:
    lea edx, [rax + 1]
.Lbreak:
    shl rdx, 32
    or rax, rdx
    ret

.Laccept:
    mov r11d, [rdi + MEASURE_END]
    mov [rcx + rax*STOP_SIZE + STOP_BYTE], r11d
    mov [rcx + rax*STOP_SIZE + STOP_X], r9d
    inc eax
    cmp r10d, ' '
    cmove r8d, eax
    cmp r10d, 9
    cmove r8d, eax
    add rdi, MEASURE_SIZE
    jmp .Lmeasure
    .cfi_endproc
.size phosphor_line, .-phosphor_line

.globl phosphor_reflow
.type phosphor_reflow, @function
phosphor_reflow:
    .cfi_startproc
    xor eax, eax
    test edi, edi
    jz .Ldone
    mov eax, 1
    cmp esi, 10
    jne .Ldone
    cmp edx, 13
    jne .Lskip
    // A lone CR may have pushed a word onto a soft continuation.
    cmp edi, 2
    jl .Ldone
    cmp ecx, r8d
    jne .Ldone
    inc eax
    ret
.Lskip:
    mov eax, -1
.Ldone:
    ret
    .cfi_endproc
.size phosphor_reflow, .-phosphor_reflow

.section .note.GNU-stack,"",@progbits
