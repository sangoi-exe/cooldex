#include "coaster.h"

.intel_syntax noprefix
.equ Summit, 36
.equ Tunnel, 70
.equ Bright, 0xff91ffb0
.equ Amber, 0xffffd386
.equ Red, 0xffff715f
.equ Rail, 0xff79c995
.equ Steel, 0xff458560
.equ Post, 0xff326447
.equ Brace, 0xff214933

.text
// Remaining travel from ecx for ride esi. A full lap denotes continuous motion.
.type .Ldistance, @function
.Ldistance:
    .cfi_startproc
    mov eax, COASTER_WIDTH
    cmp esi, PHASE_STREAMING
    je .Ldistance_done
    cmp esi, PHASE_TOOL
    je .Ldistance_done
    mov eax, Summit
    cmp esi, PHASE_WAITING
    je .Lto_stop
    mov eax, COASTER_STATION
    cmp esi, PHASE_COMPLETE
    je .Lto_stop
    xor eax, eax
    cmp esi, PHASE_COMPACT
    jne .Ldistance_done
    cmp ecx, Tunnel
    jge .Ldistance_done
    mov eax, Tunnel
.Lto_stop:
    sub eax, ecx
    jns .Ldistance_done
    add eax, COASTER_WIDTH
.Ldistance_done:
    ret
    .cfi_endproc
.size .Ldistance, .-.Ldistance

.globl phosphor_coaster_moving
.type phosphor_coaster_moving, @function
phosphor_coaster_moving:
    .cfi_startproc
    mov esi, [rdi + COASTER_RIDE]
    mov ecx, [rdi + COASTER_NOSE]
    sub rsp, 8
    .cfi_adjust_cfa_offset 8
    call .Ldistance
    add rsp, 8
    .cfi_adjust_cfa_offset -8
    test eax, eax
    setne al
    ret
    .cfi_endproc
.size phosphor_coaster_moving, .-phosphor_coaster_moving

.globl phosphor_coaster_update
.type phosphor_coaster_update, @function
phosphor_coaster_update:
    .cfi_startproc
    mov r8d, [rdi + COASTER_RIDE]
    mov r9d, [rdi + COASTER_NOSE]
    mov ecx, r9d
    cmp esi, r8d
    je .Lelapsed
    mov [rdi + COASTER_RIDE], esi
    mov [rdi + COASTER_TICK], rdx
    cmp esi, PHASE_IDLE
    je .Ldepart
    cmp esi, PHASE_WAITING
    jne .Lenter_stream
    cmp r8d, PHASE_IDLE
    je .Ldepart
    cmp r8d, PHASE_COMPLETE
    je .Ldepart
    cmp r8d, PHASE_STOPPED
    jne .Ldamage
.Ldepart:
    mov ecx, COASTER_STATION
    jmp .Ldamage
.Lenter_stream:
    cmp esi, PHASE_STREAMING
    jne .Lenter_decision
    cmp ecx, Summit
    jge .Ldamage
    mov ecx, Summit
    jmp .Ldamage
.Lenter_decision:
    cmp esi, PHASE_DECISION
    jne .Lenter_compact
    mov ecx, Summit
    jmp .Ldamage
.Lenter_compact:
    cmp esi, PHASE_COMPACT
    jne .Ldamage
    mov ecx, 51
    jmp .Ldamage

.Lelapsed:
    cmp rdx, [rdi + COASTER_TICK]
    jbe .Lunchanged
    sub rsp, 8
    .cfi_adjust_cfa_offset 8
    call .Ldistance
    add rsp, 8
    .cfi_adjust_cfa_offset -8
    test eax, eax
    jz .Lunchanged
    mov r10d, eax
    mov r11d, 40
    cmp esi, PHASE_WAITING
    jne .Ladvance
    cmp ecx, Summit
    jge .Ladvance
    mov r11d, 110
.Ladvance:
    // Keep the partial frame on the clock, even after a long pause.
    mov rax, rdx
    sub rax, [rdi + COASTER_TICK]
    mov [rdi + COASTER_TICK], rdx
    xor edx, edx
    div r11
    sub [rdi + COASTER_TICK], rdx
    cmp r10d, COASTER_WIDTH
    je .Lwrap
    cmp rax, r10
    cmova rax, r10
.Lwrap:
    add rax, rcx
    xor edx, edx
    mov ecx, COASTER_WIDTH
    div rcx
    mov ecx, edx
.Ldamage:
    mov [rdi + COASTER_NOSE], ecx
    // Decision, compaction and braking each have distinct signal or car art.
    cmp esi, r8d
    je .Lposition
    mov eax, (1 << PHASE_DECISION) | (1 << PHASE_COMPACT) | (1 << PHASE_STOPPED)
    bt eax, esi
    jc .Lchanged
    bt eax, r8d
    jc .Lchanged
.Lposition:
    cmp ecx, r9d
    je .Lunchanged
    // At 70..74 the entire train is behind the foreground cut.
    sub ecx, Tunnel
    sub r9d, Tunnel
    cmp ecx, 74 - Tunnel
    ja .Lchanged
    cmp r9d, 74 - Tunnel
    jbe .Lunchanged
.Lchanged:
    mov eax, 1
    ret
.Lunchanged:
    xor eax, eax
    ret
    .cfi_endproc
.size phosphor_coaster_update, .-phosphor_coaster_update

.section .rodata
// Heights of the original twin hills, in scene pixels above the floor.
.Ltrack:
    .byte 17,17,17,17,17,17,17,17,17,17,17,17,17,17
    .byte 20,22,23,25,26,28,29,31,32,34,35,36,38,39
    .byte 40,40,41,42,42,42,43,42,42,42,41,40,40,39
    .byte 38,36,35,34,32,31,29,28,26,25,23,22,21,19
    .byte 18,17,16,15,14,13,13,12,11,11,11,11,10,10
    .byte 11,11,11,11,12,12,13,13,14,15,16,16,17,18
    .byte 19,20,21,22,22,23,24,24,25,25,25,25,26,25
    .byte 25,25,25,24,24,23,22,21,21,20,19,18,17,16
    .byte 15,14,14,13,12,11,10,11,12,13,14,15,16,17
.Lsun:
    .byte 0,5,7,0,9,10,0,11,11,0,12,12,12,12,12,11,11,11,10,10,9,8,7,5,2
.Lattention:
    .byte 24,24,24,24,24,0,24,0

.text
// Scene origin (ebx, ebp) moves with the current sprite. Rectangles extend
// downward; only the final raster call uses screen coordinates.
.macro box dx, dy, width, height, color
    lea esi, [rbx + \dx]
    lea edx, [rbp + \dy]
    mov ecx, \width
    mov r8d, \height
    mov r9d, \color
    call .Lfill
.endm

.type .Lfill, @function
.Lfill:
    .cfi_startproc
    mov rdi, r12
    imul esi, r15d
    add esi, r13d
    imul edx, r15d
    neg edx
    add edx, r14d
    imul ecx, r15d
    imul r8d, r15d
    jmp phosphor_fill
    .cfi_endproc
.size .Lfill, .-.Lfill

.equ Mode, 0
.equ Nose, 4
.equ Index, 8
.equ Height, 12
.equ Previous, 16

.macro diagonal
    cmp ebp, 2
    jge .Lbrace\@
.Lrise\@:
    add ebp, 14
.Lbrace\@:
    lea eax, [rbp + 1]
    cmp eax, [rsp + Height]
    jge .Ldiagonal_done\@
    box 0, 0, 1, 1, Brace
    jmp .Lrise\@
.Ldiagonal_done\@:
.endm

.globl phosphor_coaster_draw
.type phosphor_coaster_draw, @function
phosphor_coaster_draw:
    .cfi_startproc
    push rbx
    .cfi_adjust_cfa_offset 8
    .cfi_offset rbx, -16
    push rbp
    .cfi_adjust_cfa_offset 8
    .cfi_offset rbp, -24
    push r12
    .cfi_adjust_cfa_offset 8
    .cfi_offset r12, -32
    push r13
    .cfi_adjust_cfa_offset 8
    .cfi_offset r13, -40
    push r14
    .cfi_adjust_cfa_offset 8
    .cfi_offset r14, -48
    push r15
    .cfi_adjust_cfa_offset 8
    .cfi_offset r15, -56
    sub rsp, 24
    .cfi_adjust_cfa_offset 24
    mov r12, rsi
    mov r13d, edx
    mov r15d, r8d
    imul r14d, r8d, COASTER_HEIGHT - 1
    add r14d, ecx
    mov eax, [rdi + COASTER_RIDE]
    mov [rsp + Mode], eax
    mov eax, [rdi + COASTER_NOSE]
    mov [rsp + Nose], eax

    mov ebp, 31
.Lsun_row:
    lea rax, [rip + .Lsun]
    movzx eax, byte ptr [rax + rbp - 31]
    test eax, eax
    jz .Lsun_next
    mov ebx, 86
    sub ebx, eax
    lea eax, [rax*2 + 1]
    mov r10d, 0xff264e39
    mov r11d, 0xff346648
    cmp ebp, 43
    cmovg r10d, r11d
    box 0, 0, eax, 1, r10d
.Lsun_next:
    inc ebp
    cmp ebp, 55
    jle .Lsun_row

    mov dword ptr [rsp + Index], 1
.Lstar:
    mov ecx, [rsp + Index]
    imul eax, ecx, 53
    xor edx, edx
    mov esi, 123
    div esi
    mov ebx, edx
    imul eax, ecx, 37
    xor edx, edx
    mov esi, 44
    div esi
    lea ebp, [rdx + 18]
    mov eax, ecx
    xor edx, edx
    mov esi, 6
    div esi
    test edx, edx
    jnz .Lstar_center
    box -1, 0, 3, 1, 0xff719780
    box 0, 1, 1, 3, 0xff719780
.Lstar_center:
    box 0, 0, 1, 1, 0xff346349
    inc dword ptr [rsp + Index]
    cmp dword ptr [rsp + Index], 23
    jle .Lstar

    xor ebx, ebx
    mov ebp, 8
.Lbuilding:
    box 0, 0, 5, ebp, 0xff143124
    box 2, -3, 1, 1, 0xff346447
    inc ebp
    cmp ebp, 19
    jne .Lnext_building
    mov ebp, 8
.Lnext_building:
    add ebx, 5
    cmp ebx, COASTER_WIDTH - 1
    jl .Lbuilding
    box 0, 0, 1, ebp, 0xff143124

    xor ebx, ebx
    lea rax, [rip + .Ltrack]
    movzx eax, byte ptr [rax]
    mov [rsp + Previous], eax
.Lcolumn:
    lea rax, [rip + .Ltrack]
    movzx ebp, byte ptr [rax + rbx]
    mov [rsp + Height], ebp
    mov eax, ebx
    xor edx, edx
    mov ecx, 14
    div ecx
    mov [rsp + Index], edx
    test edx, edx
    jz .Lpost
    cmp edx, 7
    jne .Lbraces
.Lpost:
    lea eax, [rbp - 2]
    box 0, -2, 1, eax, Post
.Lbraces:
    // Crossing diagonals repeat at h = ±x (mod 14), below the rails.
    mov ebp, [rsp + Index]
    diagonal
    mov ebp, 14
    sub ebp, [rsp + Index]
    diagonal

    mov ebp, [rsp + Height]
    mov eax, [rsp + Previous]
    mov [rsp + Previous], ebp
    cmp ebp, eax
    jge .Lrail
    xchg ebp, eax
.Lrail:
    mov r10d, ebp
    sub r10d, eax
    inc r10d
    mov [rsp + Index], r10d
    box 0, 0, 1, r10d, Rail
    mov eax, [rsp + Index]
    box 0, -3, 1, eax, Steel
    mov eax, ebx
    xor edx, edx
    mov ecx, 3
    div ecx
    test edx, edx
    jnz .Lnext_column
    mov ebp, [rsp + Height]
    box 0, 0, 1, 3, 0xff589d73
.Lnext_column:
    inc ebx
    cmp ebx, COASTER_WIDTH
    jl .Lcolumn

    xor ebx, ebx
    xor ebp, ebp
    box 0, 15, 15, 3, Post
    box 0, 15, 15, 1, Rail
    mov ebx, 1
.Lplatform:
    box 0, 12, 2, 12, Steel
    box 0, 14, 1, 1, Amber
    add ebx, 6
    cmp ebx, 13
    jle .Lplatform
    mov ebx, 38
    box 2, 54, 1, 13, 0xff589d73
    box 0, 56, 5, 6, 0xff143124
    mov eax, [rsp + Mode]
    cmp eax, PHASE_DECISION
    je .Lwarning
    cmp eax, PHASE_STOPPED
    je .Lwarning
    cmp eax, PHASE_COMPACT
    mov eax, Bright
    mov edx, 0xff38644d
    cmove eax, edx
    box 1, 55, 3, 3, eax
    jmp .Ltrain
.Lwarning:
    box 1, 55, 3, 3, Red
    mov rdi, r12
    imul esi, r15d, 38
    add esi, r13d
    imul edx, r15d, -65
    add edx, r14d
    mov ecx, r15d
    lea r8, [rip + .Lattention]
    mov r9d, Amber
    mov eax, Red
    cmp dword ptr [rsp + Mode], PHASE_STOPPED
    cmove r9d, eax
    call phosphor_glyph

.Ltrain:
    mov ebx, [rsp + Nose]
    mov dword ptr [rsp + Index], 0
.Lcar:
    lea rax, [rip + .Ltrack]
    movzx ebp, byte ptr [rax + rbx]
    mov eax, Bright
    mov edx, Red
    cmp dword ptr [rsp + Mode], PHASE_STOPPED
    cmove eax, edx
    box 0, 4, 1, 3, eax
    mov eax, [rsp + Index]
    xor edx, edx
    mov ecx, 5
    div ecx
    cmp edx, 2
    je .Lpassenger
    cmp edx, 1
    je .Lnext_car_pixel
    box 0, 1, 1, 1, Steel
    jmp .Lnext_car_pixel
.Lpassenger:
    box 0, 5, 1, 1, Bright
    mov eax, 2
    cmp ebx, COASTER_WIDTH - 1
    jne .Lhead
    dec eax
.Lhead:
    box 0, 7, eax, 2, Amber
.Lnext_car_pixel:
    inc dword ptr [rsp + Index]
    mov eax, [rsp + Index]
    cmp eax, 14
    je .Ltunnel
    dec ebx
    cmp eax, 4
    je .Lcoupling
    cmp eax, 9
    jne .Lcar_wrap
.Lcoupling:
    inc dword ptr [rsp + Index]
    dec ebx
.Lcar_wrap:
    test ebx, ebx
    jns .Lcar
    add ebx, COASTER_WIDTH
    jmp .Lcar

    // The tunnel covers the train on every lap, not just during compaction.
.Ltunnel:
    mov ebx, 57
.Lroof:
    lea ebp, [rbx - 33]
    mov eax, 28
    cmp ebp, eax
    cmovg ebp, eax
    mov eax, 97
    sub eax, ebx
    cmp ebp, eax
    cmovg ebp, eax
    box 0, 0, 1, ebp, 0xff10291f
    box 0, 0, 1, 1, Steel
    mov eax, ebx
    xor edx, edx
    mov ecx, 3
    div ecx
    test edx, edx
    jnz .Lnext_roof
    box 0, -2, 1, 2, Brace
.Lnext_roof:
    inc ebx
    cmp ebx, 74
    jle .Lroof
    mov ebx, 57
    xor ebp, ebp
.Lportal:
    box 0, 19, 1, 19, Post
    mov eax, Rail
    mov edx, Amber
    cmp dword ptr [rsp + Mode], PHASE_COMPACT
    cmove eax, edx
    box 0, 20, 1, 1, eax
    add ebx, 17
    cmp ebx, 74
    jle .Lportal

    add rsp, 24
    .cfi_adjust_cfa_offset -24
    pop r15
    .cfi_restore r15
    .cfi_adjust_cfa_offset -8
    pop r14
    .cfi_restore r14
    .cfi_adjust_cfa_offset -8
    pop r13
    .cfi_restore r13
    .cfi_adjust_cfa_offset -8
    pop r12
    .cfi_restore r12
    .cfi_adjust_cfa_offset -8
    pop rbp
    .cfi_restore rbp
    .cfi_adjust_cfa_offset -8
    pop rbx
    .cfi_restore rbx
    .cfi_adjust_cfa_offset -8
    ret
    .cfi_endproc
.size phosphor_coaster_draw, .-phosphor_coaster_draw

.section .note.GNU-stack,"",@progbits
