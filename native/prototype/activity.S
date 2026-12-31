#include "activity.h"

.intel_syntax noprefix
.text
.globl cooldex_child_step
.type cooldex_child_step, @function
// rdi points to the proposed phase, esi is the notification, dl prior runs at launch.
cooldex_child_step:
    .cfi_startproc
    xor eax, eax
    cmp esi, CHILD_LAUNCH
    je .Llaunch
    mov ecx, [rdi]
    cmp ecx, CHILD_CLOSED
    je .Lchild_return
    cmp esi, CHILD_PARENT_COMPLETE
    je .Lreported
    cmp esi, CHILD_START
    je .Lstart
    mov DWORD PTR [rdi], CHILD_CLOSED
    mov eax, CHILD_COMPLETED
    cmp esi, CHILD_SUCCESS
    je .Lchild_return
    mov eax, CHILD_FAILED
    cmp esi, CHILD_FAILURE
    je .Lchild_return
    mov eax, CHILD_INTERRUPTED
    cmp esi, CHILD_INTERRUPT
    je .Lchild_return
    mov eax, CHILD_UNCONFIRMED
    cmp esi, CHILD_UNKNOWN
    je .Lchild_return
    // Loss cannot contradict the parent's success. An exact terminal above can.
    mov eax, CHILD_KEEP_RESULT
    cmp ecx, CHILD_REPORTED
    je .Lchild_return
    mov eax, CHILD_UNCONFIRMED
.Lchild_return:
    ret
.Lreported:
    mov DWORD PTR [rdi], CHILD_REPORTED
    mov eax, CHILD_COMPLETED
    ret
.Lstart:
    cmp ecx, CHILD_REPORTED
    je .Lchild_return
    mov eax, CHILD_STARTED
    ret
.Llaunch:
    test dl, dl
    jnz .Lchild_return
    mov DWORD PTR [rdi], CHILD_RUNNING
    mov eax, CHILD_STARTING
    ret
    .cfi_endproc
.size cooldex_child_step, .-cooldex_child_step

.globl cooldex_stream_step
.type cooldex_stream_step, @function
// A terminal can introduce a row. Only a live row accepts more output or a final result.
cooldex_stream_step:
    .cfi_startproc
    xor eax, eax
    test dil, dil
    jz .Lnew
    test sil, sil
    jz .Lstream_return
    cmp edx, STREAM_START
    je .Lstream_return
    mov eax, STREAM_UPDATE
.Lstream_return:
    ret
.Lnew:
    cmp edx, STREAM_DELTA
    je .Lstream_return
    mov eax, STREAM_CREATE
    ret
    .cfi_endproc
.size cooldex_stream_step, .-cooldex_stream_step

.section .note.GNU-stack,"",@progbits
