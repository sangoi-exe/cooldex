#include "actions.h"
#include "chrome.h"

.intel_syntax noprefix
.equ black,     0xff07110e
.equ rail,      0xff0b1914
.equ top,       0xff0d1e17
.equ highlight, 0xff173526
.equ edge,      0xff244335
.equ bright,    0xff91ffb0

.section .rodata
.p2align 2
.Lraised:    .long 0xff153524, 0xff3e7152, 0xff244832
.Lglow:      .long 0xff88fca9, 0xffc6ffd5, 0xff41b977
.Lwarning:   .long 0xff2d2819, 0xff77653d, 0xff514127
.Lflat:      .long black, edge, edge
.Linput:     .long black, INK_SOFT, edge
.Llibrary:   .long black, 0xff52966a, edge
.Loverlay:   .long rail, 0xff52966a, edge

.Lterminal:  .byte 0, 0x40, 0x20, 0x10, 0x20, 0x4e, 0, 0
.Lstar:      .byte 0x18, 0x5a, 0x3c, 0xff, 0xff, 0x3c, 0x5a, 0x18
.Lchevron:   .byte 0, 0x40, 0x20, 0x10, 0x08, 0x10, 0x20, 0x40
.Lcopy:      .byte 0xfc, 0x84, 0xbf, 0xa1, 0xa1, 0xe1, 0x21, 0x3f
.Lplus:      .byte 0, 0x18, 0x18, 0x7e, 0x7e, 0x18, 0x18, 0
.Lminus:     .byte 0, 0, 0, 0x7e, 0x7e, 0, 0, 0
.Lstop:      .byte 0, 0x7e, 0x7e, 0x7e, 0x7e, 0x7e, 0x7e, 0
.Lfolder:    .byte 0, 0x70, 0x5e, 0x7f, 0x41, 0x41, 0x7f, 0
.Lsearch:    .byte 0x38, 0x44, 0x44, 0x44, 0x38, 0x0c, 0x06, 0x03
.Lsend:      .byte 0x18, 0x3c, 0x7e, 0xdb, 0x18, 0x18, 0x18, 0x18
.Ldown:      .byte 0x18, 0x18, 0x18, 0x18, 0xdb, 0x7e, 0x3c, 0x18

// Half-width of the centered fold mark at each of its twenty scanlines.
.Lclosed:    .byte 8,8,0,1,2,3,4,1,1,1, 0,1,1,1,4,3,2,1,8,8
.Lexpanded:  .byte 0,1,1,4,3,2,1,8,8,0, 0,8,8,0,1,2,3,4,1,1
.Lword:
    .byte 0x78, 0xc0, 0xc0, 0xc0, 0xc0, 0xc0, 0x78, 0
    .rept 2
    .byte 0x70, 0xd8, 0xd8, 0xd8, 0xd8, 0xd8, 0x70, 0
    .endr
    .byte 0xc0, 0xc0, 0xc0, 0xc0, 0xc0, 0xc0, 0xf8, 0
    .byte 0xf0, 0xd8, 0xd8, 0xd8, 0xd8, 0xd8, 0xf0, 0
    .byte 0xf8, 0xc0, 0xc0, 0xf0, 0xc0, 0xc0, 0xf8, 0
    .byte 0xd8, 0xd8, 0x70, 0x20, 0x70, 0xd8, 0xd8, 0

.text
.macro begin name
    .globl phosphor_paint_\name
    .type phosphor_paint_\name, @function
phosphor_paint_\name:
    .cfi_startproc
.endm
.macro finish name
    .cfi_endproc
    .size phosphor_paint_\name, .-phosphor_paint_\name
.endm

// Keep the canvas and the uncut region in rbx and rbp across raster calls.
.macro save reg
    push \reg
    .cfi_adjust_cfa_offset 8
    .cfi_rel_offset \reg, 0
.endm
.macro restore reg
    pop \reg
    .cfi_adjust_cfa_offset -8
    .cfi_restore \reg
.endm
.macro region
    save rbx
    save rbp
    save r12
    mov rbx, rdi
    mov rbp, rsi
.endm
.macro done
    restore r12
    restore rbp
    restore rbx
    ret
.endm
.macro bounds
    mov rdi, rbx
    mov esi, [rbp + BOX_X]
    mov edx, [rbp + BOX_Y]
    mov ecx, [rbp + BOX_W]
    mov r8d, [rbp + BOX_H]
.endm
.macro icon glyph, ink
    mov rdi, rbx
    mov ecx, 2
    lea r8, [rip + \glyph]
    mov r9d, \ink
    call phosphor_glyph
.endm

begin clear
    mov esi, [rdi + CANVAS_LEFT]
    mov edx, [rdi + CANVAS_TOP]
    mov ecx, [rdi + CANVAS_RIGHT]
    mov r8d, [rdi + CANVAS_BOTTOM]
    sub ecx, esi
    sub r8d, edx
    mov r9d, black
    jmp phosphor_fill
finish clear

begin header
    region
    mov r12d, edx
    bounds
    mov r9d, top
    call phosphor_fill
    bounds
    lea edx, [rdx + r8 - 1]
    mov r8d, 1
    mov r9d, edge
    call phosphor_fill

    mov rdi, rbx
    mov esi, r12d
    mov edx, 10
    mov ecx, 24
    mov r8d, 24
    lea r9, [rip + .Lglow]
    call phosphor_panel
    mov rdi, rbx
    lea esi, [r12 + 1]
    mov edx, 10
    mov ecx, 3
    lea r8, [rip + .Lterminal]
    mov r9d, black
    call phosphor_glyph

    add r12d, 34
    xor ebp, ebp
.Lletter:
    mov rdi, rbx
    mov esi, r12d
    mov edx, 15
    mov ecx, 2
    lea r8, [rip + .Lword]
    lea r8, [r8 + rbp*8]
    mov r9d, bright
    call phosphor_glyph
    add r12d, 12
    inc ebp
    cmp ebp, 7
    jb .Lletter
    done
finish header

begin empty
    add esi, 2
    sub edx, 8
    mov ecx, 2
    lea r8, [rip + .Lstar]
    mov r9d, bright
    jmp phosphor_glyph
finish empty

begin thumb
    mov r9d, 0xff43785a
    mov edx, [rsi + BOX_Y]
    mov ecx, [rsi + BOX_W]
    mov r8d, [rsi + BOX_H]
    mov esi, [rsi + BOX_X]
    jmp phosphor_fill
finish thumb

begin post
    mov dword ptr [r9], bright
    cmp edx, POST_USER
    je .Luser
    test r8d, r8d
    jnz .Lno_dot
    mov eax, INK_SOFT
    mov r9d, bright
    cmp edx, POST_AGENT
    cmovne r9d, eax
    mov esi, [rsi + BOX_X]
    add esi, 8
    lea edx, [rcx - 3]
    mov ecx, 6
    mov r8d, 6
    jmp phosphor_fill
.Lno_dot:
    ret
.Luser:
    mov dword ptr [r9], INK_SOFT
    region
    mov r12d, ecx
    bounds
    mov r9d, 0xff12251e
    call phosphor_fill
    mov esi, [rbp + BOX_X]
    add esi, 4
    lea edx, [r12 - 8]
    icon .Lchevron, bright
    done
finish post

// For commands ecx marks the output range. File prefixes are the first
// four bytes of the logical line, zero padded, even on continuation rows.
begin row
    mov eax, INK_WHITE
    cmp edx, POST_USER
    je .Link
    cmp edx, POST_COMMAND
    jne .Lnot_command
    test ecx, ecx
    je .Link
.Lsoft:
    mov eax, INK_SOFT
    ret
.Lnot_command:
    mov eax, INK_BODY
    cmp edx, POST_FILE
    jne .Link
    cmp ecx, FILE_ADD
    je .Ladded
    cmp ecx, FILE_DELETE
    je .Lremoved
    cmp ecx, FILE_HEADING
    je .Lheading
    cmp ecx, FILE_UPDATE
    jne .Link
    cmp r8w, 0x4040             // @@
    je .Lheading
    cmp r8d, 0x202b2b2b         // +++ path
    je .Lsoft
    cmp r8d, 0x202d2d2d         // --- path
    je .Lsoft
    xor r9d, r9d               // Signed updates already contain their mark.
    cmp r8b, '+'
    je .Ladded
    cmp r8b, '-'
    je .Lremoved
.Link:
    ret
.Lheading:
    mov eax, 0xff8bd8e7
    ret
.Ladded:
    mov eax, 0xffafffbe
    mov edx, 0xff0d3f24
    jmp .Ldiff
.Lremoved:
    mov eax, 0xffffbaad
    mov edx, 0xff462323
.Ldiff:
    region
    save r13
    save r14
    mov r12d, eax
    mov r13d, r9d
    mov r14d, ecx
    mov r9d, edx
    bounds
    call phosphor_fill
    test r13d, r13d
    jz .Lrow_done
    bounds
    add esi, 4
    shr r8d, 1
    lea edx, [rdx + r8 - 8]
    mov ecx, 2
    lea r8, [rip + .Lplus]
    lea rax, [rip + .Lminus]
    cmp r14d, FILE_DELETE
    cmove r8, rax
    mov r9d, r12d
    call phosphor_glyph
.Lrow_done:
    mov eax, r12d
    restore r14
    restore r13
    done
finish row

begin activity
    save r12
    mov r12d, INK_SOFT
    mov r9d, bright
    test edx, edx
    jz .Ldot
    mov r12d, INK_AMBER
    mov r9d, INK_AMBER
.Ldot:
    mov edx, [rsi + BOX_Y]
    sub edx, 23
    mov esi, [rsi + BOX_X]
    add esi, 3
    mov ecx, 7
    mov r8d, 7
    call phosphor_fill
    mov eax, r12d
    restore r12
    ret
finish activity

begin composer
    region
    mov r12d, ecx
    mov eax, 0xff183127
    mov r9d, rail
    test edx, edx
    cmovne r9d, eax
    bounds
    call phosphor_fill
    mov esi, [rbp + BOX_X]
    add esi, 9
    lea edx, [r12 - 8]
    icon .Lchevron, bright
    done
finish composer

begin modal
    region
    mov r12d, edx
    bounds
    lea r9, [rip + .Loverlay]
    lea rax, [rip + .Llibrary]
    test r12d, r12d
    cmovne r9, rax
    call phosphor_panel
    bounds
    inc esi
    inc edx
    sub ecx, 2
    mov r8d, 51
    mov r9d, top
    call phosphor_fill
    test r12d, r12d
    jz .Lmodal_done
    mov esi, [rbp + BOX_X]
    mov edx, [rbp + BOX_Y]
    add esi, 24
    add edx, 19
    icon .Lterminal, bright
.Lmodal_done:
    done
finish modal

begin scroll
    mov r8d, [rsi + BOX_H]
    cmp edx, r8d
    jle .Lno_scroll
    mov r9d, edx
    mov eax, r8d
    imul eax, eax
    cdq
    idiv r9d
    mov edx, 8
    cmp eax, edx
    cmovl eax, edx
    sub r9d, r8d
    sub r8d, eax
    imul ecx, r8d
    mov r8d, eax
    mov eax, ecx
    cdq
    idiv r9d
    add eax, [rsi + BOX_Y]
    mov edx, eax
    mov ecx, 3
    mov r9d, INK_SOFT
    mov eax, [rsi + BOX_W]
    add eax, [rsi + BOX_X]
    lea esi, [rax - 3]
    jmp phosphor_fill
.Lno_scroll:
    ret
finish scroll

begin field
    mov edx, [rsi + BOX_Y]
    mov ecx, [rsi + BOX_W]
    mov r8d, [rsi + BOX_H]
    mov esi, [rsi + BOX_X]
    lea r9, [rip + .Linput]
    jmp phosphor_panel
finish field

// Only the current library option participates in keyboard highlighting.
// Settings and Back both use pointer state alone.
begin choice
    mov eax, [rsp + 8]
    cmp edx, ACT_OPTION
    jne .Lpointer
    or eax, [rsp + 16]
.Lpointer:
    region
    mov r12, r9
    mov r10d, [rbp + BOX_X]
    mov r11d, [rbp + BOX_Y]
    cmp edx, ACT_SETTINGS
    je .Lsettings
    cmp edx, ACT_BACK
    je .Lback
    test ecx, ecx
    jz .Lregular
    add r10d, 28
    add r11d, 15
    mov [r12 + CAP_X], r10d
    mov [r12 + CAP_Y], r11d
    test eax, eax
    jz .Lchoice_ink
    mov dword ptr [r12 + CAP_INK], INK_WHITE
    bounds
    mov r9d, highlight
    call phosphor_fill
    mov esi, [rbp + BOX_X]
    mov edx, [rbp + BOX_Y]
    add esi, 4
    add edx, 7
    icon .Lchevron, bright
    jmp .Lchoice_done
.Lchoice_ink:
    mov eax, INK_BODY
    mov edx, INK_AMBER
    cmp r8d, OPTION_CHECKED
    cmove eax, edx
    mov edx, INK_SOFT
    cmp r8d, OPTION_UNCHECKED
    cmove eax, edx
    mov edx, bright
    cmp r8d, OPTION_OPEN
    cmove eax, edx
    mov [r12 + CAP_INK], eax
    jmp .Lchoice_done
.Lsettings:
    mov ecx, [rbp + BOX_W]
    shr ecx, 1
    add r10d, ecx
    add r11d, 16
    mov [r12 + CAP_X], r10d
    mov [r12 + CAP_Y], r11d
    mov ecx, INK_SOFT
    mov edx, bright
    test eax, eax
    cmovne ecx, edx
    mov [r12 + CAP_INK], ecx
    jmp .Lchoice_done
.Lback:
    add r10d, 3
    jmp .Lchoice_panel
.Lregular:
    add r10d, 12
.Lchoice_panel:
    mov ecx, [rbp + BOX_H]
    shr ecx, 1
    add r11d, ecx
    mov [r12 + CAP_X], r10d
    mov [r12 + CAP_Y], r11d
    lea r9, [rip + .Lflat]
    lea rdx, [rip + .Lraised]
    mov ecx, INK_BODY
    mov esi, bright
    test eax, eax
    cmovne r9, rdx
    cmovne ecx, esi
    mov [r12 + CAP_INK], ecx
    bounds
    call phosphor_panel
.Lchoice_done:
    done
finish choice

// Button frame: r12 = interaction facts, r13 = caption, r14d = action.
// Stack space holds the depressed bevel, then the optional icon pointer.
.macro active
    mov al, [r12 + BTN_HOT]
    or al, [r12 + BTN_FOCUS]
.endm
.macro tone idle, lit
    active
    mov eax, \idle
    mov ecx, \lit
    cmove ecx, eax
    mov [r13 + CAP_INK], ecx
.endm

begin button
    region
    save r13
    save r14
    sub rsp, 32
    .cfi_adjust_cfa_offset 32
    mov r12, rcx
    mov r13, r8
    mov r14d, edx
    bounds
    shr ecx, 1
    shr r8d, 1
    add esi, ecx
    add edx, r8d
    mov [r13 + CAP_X], esi
    movzx eax, byte ptr [r12 + BTN_HOT]
    and al, [r12 + BTN_PRESSED]
    add edx, eax
    mov [r13 + CAP_Y], edx

    cmp r14d, ACT_SCALE
    je .Lscale
    cmp r14d, ACT_COPY
    jne .Ldispatch
    mov al, [r12 + BTN_LAST]
    or al, [r12 + BTN_OVER]
    or al, [r12 + BTN_FOCUS]
    jz .Lbutton_done
    jmp .Ltool
.Ldispatch:
    cmp r14d, ACT_NEW
    je .Ltool
    cmp r14d, ACT_PROJECT
    je .Ltool
    cmp r14d, ACT_SESSIONS
    je .Ltool
    cmp r14d, ACT_HELP
    je .Ltool
    cmp r14d, ACT_MINUS
    je .Ltool
    cmp r14d, ACT_PLUS
    je .Ltool
    cmp r14d, ACT_FIND
    je .Ltool
    cmp r14d, ACT_FOLD
    je .Ltool
    cmp r14d, ACT_MORE
    je .Ltool

    xor r10d, r10d
    lea r9, [rip + .Lglow]
    mov ecx, black
    cmp r14d, ACT_SUBMIT
    je .Lsend_key
    cmp r14d, ACT_STEER
    je .Lbevel
    cmp r14d, ACT_LOGIN
    je .Lbevel
    cmp r14d, ACT_LINK
    je .Lbevel
    lea r9, [rip + .Lwarning]
    mov ecx, INK_AMBER
    cmp r14d, ACT_PENDING
    je .Lbevel
    cmp r14d, ACT_STOP
    je .Lstop_key
    lea r9, [rip + .Lraised]
    cmp r14d, ACT_RELEASE
    je .Lbevel
    mov ecx, INK_WHITE
    cmp r14d, ACT_CANCEL
    je .Lbevel
    mov ecx, bright
    cmp r14d, ACT_SAVED
    je .Lbevel
    cmp r14d, ACT_QUEUE
    je .Lbevel
    cmp r14d, ACT_LATEST
    jne .Lbutton_done
    lea r10, [rip + .Ldown]
    jmp .Lbevel
.Lsend_key:
    lea r10, [rip + .Lsend]
    jmp .Lbevel
.Lstop_key:
    cmp byte ptr [r12 + BTN_SUBAGENTS], 0
    jne .Lbevel
    lea r10, [rip + .Lstop]
.Lbevel:
    mov [r13 + CAP_INK], ecx
    mov [rsp + 16], r10
    active
    jz .Lpanel
    mov eax, 0xff214632
    mov edx, 0xffb3ffc5
    cmp ecx, black
    cmove eax, edx
    mov [rsp + BEVEL_FACE], eax
    mov rax, [r9 + BEVEL_LIGHT]
    mov dl, [r12 + BTN_HOT]
    and dl, [r12 + BTN_PRESSED]
    jz .Lraised_key
    rol rax, 32
    inc dword ptr [r13 + CAP_X]
.Lraised_key:
    mov [rsp + BEVEL_LIGHT], rax
    mov r9, rsp
.Lpanel:
    bounds
    call phosphor_panel
    mov r8, [rsp + 16]
    test r8, r8
    jz .Lbutton_done
    mov esi, [r13 + CAP_X]
    mov eax, [r12 + BTN_LENGTH]
    shl eax, 2
    sub esi, eax
    sub esi, 15
    add dword ptr [r13 + CAP_X], 11
    jmp .Lsymbol

.Lscale:
    tone INK_WHITE, bright
    jmp .Lbutton_done
.Ltool:
    active
    jz .Ltool_mark
    bounds
    mov r9d, highlight
    call phosphor_fill
.Ltool_mark:
    cmp r14d, ACT_FOLD
    je .Lfold
    cmp r14d, ACT_MORE
    je .Lmore
    cmp r14d, ACT_MINUS
    je .Lzoom
    cmp r14d, ACT_PLUS
    je .Lzoom
    tone INK_SOFT, bright
    cmp r14d, ACT_PROJECT
    je .Lproject
    cmp r14d, ACT_COPY
    je .Lcopy_key
    cmp r14d, ACT_FIND
    jne .Lbutton_done
    lea r8, [rip + .Lsearch]
    jmp .Lcenter_icon
.Lcopy_key:
    lea r8, [rip + .Lcopy]
.Lcenter_icon:
    mov esi, [r13 + CAP_X]
    sub esi, 8
    jmp .Lsymbol
.Lproject:
    mov esi, [rbp + BOX_X]
    add esi, 7
    add dword ptr [r13 + CAP_X], 11
    lea r8, [rip + .Lfolder]
    jmp .Lsymbol
.Lzoom:
    tone INK_BODY, bright
    mov esi, [rbp + BOX_X]
    add esi, 8
    lea r8, [rip + .Lplus]
    lea rax, [rip + .Lminus]
    cmp r14d, ACT_MINUS
    cmove r8, rax
.Lsymbol:
    mov rdi, rbx
    mov edx, [r13 + CAP_Y]
    sub edx, 8
    mov ecx, 2
    mov r9d, [r13 + CAP_INK]
    call phosphor_glyph
    jmp .Lbutton_done
.Lmore:
    tone INK_MUTED, bright
    mov eax, [rbp + BOX_X]
    mov [r13 + CAP_X], eax
    mov eax, [r12 + BTN_MORE_Y]
    mov [r13 + CAP_Y], eax
    jmp .Lbutton_done
.Lfold:
    tone bright, INK_WHITE
    lea rax, [rip + .Lexpanded]
    lea rcx, [rip + .Lclosed]
    cmp byte ptr [r12 + BTN_EXPANDED], 0
    cmovne rcx, rax
    mov r12, rcx
    xor r14d, r14d
.Lfold_line:
    movzx ecx, byte ptr [r12 + r14]
    test ecx, ecx
    jz .Lnext_line
    mov rdi, rbx
    mov esi, [rbp + BOX_X]
    add esi, 12
    sub esi, ecx
    mov edx, [rbp + BOX_Y]
    add edx, r14d
    add ecx, ecx
    mov r8d, 1
    mov r9d, [r13 + CAP_INK]
    call phosphor_fill
.Lnext_line:
    inc r14d
    cmp r14d, 20
    jb .Lfold_line
.Lbutton_done:
    add rsp, 32
    .cfi_adjust_cfa_offset -32
    restore r14
    restore r13
    done
finish button

// Focus rails are the final layer, above both artwork and type.
begin focus
    cmp byte ptr [rdx + BTN_FOCUS], 0
    jne .Lrails
    ret
.Lrails:
    region
    bounds
    mov r8d, 2
    mov r9d, INK_WHITE
    call phosphor_fill
    bounds
    lea edx, [rdx + r8 - 2]
    mov r8d, 2
    mov r9d, INK_WHITE
    call phosphor_fill
    done
finish focus

.section .note.GNU-stack,"",@progbits
