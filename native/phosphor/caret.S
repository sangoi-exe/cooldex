#include "lines.h"

.intel_syntax noprefix
.text

.globl phosphor_hit
.type phosphor_hit, @function
phosphor_hit:
    .cfi_startproc
    movsxd rdx, edx
    add rdx, rdx
.Lhit:
    dec esi
    jz .Lfound
    mov eax, [rdi + STOP_X]
    mov ecx, [rdi + STOP_SIZE + STOP_X]
    add rax, rcx
    cmp rdx, rax
    jl .Lfound
    add rdi, STOP_SIZE
    jmp .Lhit
.Lfound:
    mov eax, [rdi + STOP_BYTE]
    ret
    .cfi_endproc
.size phosphor_hit, .-phosphor_hit

// First stop at or after edx, or count. Only eax, r10 and r11 are clobbered.
.type .Llower, @function
.Llower:
    .cfi_startproc
    xor eax, eax
    mov r10d, esi
.Lsearch:
    cmp eax, r10d
    jge .Llocated
    lea r11d, [rax + r10]
    shr r11d, 1
    cmp [rdi + r11*STOP_SIZE + STOP_BYTE], edx
    jge .Lleft
    lea eax, [r11 + 1]
    jmp .Lsearch
.Lleft:
    mov r10d, r11d
    jmp .Lsearch
.Llocated:
    ret
    .cfi_endproc
.size .Llower, .-.Llower

.globl phosphor_x
.type phosphor_x, @function
phosphor_x:
.Lx:
    .cfi_startproc
    sub rsp, 8
    .cfi_adjust_cfa_offset 8
    call .Llower
    add rsp, 8
    .cfi_adjust_cfa_offset -8
    cmp eax, esi
    jne .Lpixel
    dec eax
.Lpixel:
    mov eax, [rdi + rax*STOP_SIZE + STOP_X]
    ret
    .cfi_endproc
.size phosphor_x, .-phosphor_x

.globl phosphor_adjacent
.type phosphor_adjacent, @function
phosphor_adjacent:
    .cfi_startproc
    sub rsp, 8
    .cfi_adjust_cfa_offset 8
    call .Llower
    add rsp, 8
    .cfi_adjust_cfa_offset -8
    test ecx, ecx
    js .Lback
    cmp eax, esi
    je .Lnext
    cmp [rdi + rax*STOP_SIZE + STOP_BYTE], edx
    jne .Lbyte
    inc eax
    cmp eax, esi
    jne .Lbyte
.Lnext:
    mov eax, r9d
    ret
.Lback:
    test eax, eax
    jz .Lprior
    dec eax
.Lbyte:
    mov eax, [rdi + rax*STOP_SIZE + STOP_BYTE]
    ret
.Lprior:
    test r8, r8
    jz .Ledge
    mov eax, [r8 + STOP_BYTE]
    // Only a soft wrap shares a byte, and it always follows a nonempty row.
    cmp eax, edx
    jne .Ledge
    mov eax, [r8 - STOP_SIZE + STOP_BYTE]
.Ledge:
    ret
    .cfi_endproc
.size phosphor_adjacent, .-phosphor_adjacent

// The next row owns a shared soft-wrap caret. Use the same lower bound
// as Line::xAt for both selection edges and the visible caret.
.globl phosphor_marks
.type phosphor_marks, @function
phosphor_marks:
    .cfi_startproc
    sub rsp, 8
    .cfi_adjust_cfa_offset 8
    mov qword ptr [rsp], -1
    mov r9, rdx
    shr r9, 32
    cmp edx, r9d
    je .Lcaret
    jl .Lordered
    xchg edx, r9d
.Lordered:
    mov eax, esi
    cmp edx, [rdi + rax*STOP_SIZE - STOP_SIZE + STOP_BYTE]
    jge .Lcaret
    cmp r9d, [rdi + STOP_BYTE]
    jle .Lcaret
    call .Lx
    mov [rsp], eax
    mov edx, r9d
    call .Lx
    mov [rsp + 4], eax
.Lcaret:
    mov edx, -1
    cmp ecx, r8d
    je .Lmarks
    cmp ecx, [rdi + STOP_BYTE]
    jl .Lmarks
    mov eax, esi
    cmp ecx, [rdi + rax*STOP_SIZE - STOP_SIZE + STOP_BYTE]
    jg .Lmarks
    mov edx, ecx
    call .Lx
    mov edx, eax
.Lmarks:
    mov rax, [rsp]
    add rsp, 8
    .cfi_adjust_cfa_offset -8
    ret
    .cfi_endproc
.size phosphor_marks, .-phosphor_marks

.globl phosphor_move
.type phosphor_move, @function
phosphor_move:
    .cfi_startproc
    mov [rdi + 4], esi
    test edx, edx
    jnz .Lextend
    mov [rdi], esi
.Lextend:
    ret
    .cfi_endproc
.size phosphor_move, .-phosphor_move

.globl phosphor_splice
.type phosphor_splice, @function
phosphor_splice:
    .cfi_startproc
    mov eax, edi
    shr rdi, 32
    cmp eax, edi
    jl .Lrange
    jg .Lreverse
    test esi, esi
    jne .Lrange
    mov eax, -1
    ret
.Lreverse:
    xchg eax, edi
.Lrange:
    sub edi, eax
    shl rdi, 32
    or rax, rdi
    ret
    .cfi_endproc
.size phosphor_splice, .-phosphor_splice

.globl phosphor_history
.type phosphor_history, @function
phosphor_history:
    .cfi_startproc
    lea eax, [rdi - 1]
    test edx, edx
    jz .Lhistory
    mov eax, -1
    cmp edi, esi
    cmovl eax, edi
.Lhistory:
    ret
    .cfi_endproc
.size phosphor_history, .-phosphor_history

.section .note.GNU-stack,"",@progbits
