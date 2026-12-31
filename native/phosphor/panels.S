#include "controls.h"

.intel_syntax noprefix
.text

.macro start name
    .globl \name
    .type \name,@function
\name:
    .cfi_startproc
.endm
.macro finish name
    .cfi_endproc
    .size \name, .-\name
.endm

// Return Rect in rax:rdx, two signed coordinates per register.
start phosphor_panel_box
    lea eax, [rdi - 40]
    lea ecx, [rsi - 40]
    test edx, edx
    jnz .Lcenter
    sub eax, 8
    sub ecx, 8
    mov edx, 760
    cmp eax, edx
    cmovg eax, edx
    mov edx, 570
    cmp ecx, edx
    cmovg ecx, edx
.Lcenter:
    sub edi, eax
    sub esi, ecx
    sar edi, 1
    sar esi, 1
    mov edx, eax
    shl rcx, 32
    or rdx, rcx
    mov eax, edi
    shl rsi, 32
    or rax, rsi
    ret
finish phosphor_panel_box

// Wrapped line count is available only after the outer box sets the width.
// r10d holds measured text height, edx the reserved editor height.
start phosphor_menu_layout
    imul ecx, esi
    mov r10d, ecx
    test edx, edx
    jz .Lroom
    lea edx, [rsi + 24]
.Lroom:
    mov eax, [rdi + MENU_BOX + 12]
    sub eax, edx
    mov ecx, [rdi + MENU_BOX + 4]
    cmp DWORD PTR [rdi + MENU_LIBRARY], 0
    jne .Llibrary
    add ecx, 62
    lea r11d, [rax - 118]
    sub eax, 136
    sar eax, 6
    jmp .Lrows
.Llibrary:
    add ecx, 52
    sub eax, 92
    lea r11d, [rax - 160]
    cmp r11d, esi
    cmovl r11d, esi
    cmp r11d, r10d
    cmovg r11d, r10d
    test r9d, r9d
    jz .Lpadding
    xor r11d, r11d
.Lpadding:
    add r11d, 8
    sub eax, r11d
    sar eax, 5
.Lrows:
    mov edx, 1
    cmp eax, edx
    cmovl eax, edx
    cmp eax, r8d
    cmovg eax, r8d
    mov [rdi + MENU_ROWS], eax
    cmp DWORD PTR [rdi + MENU_LIBRARY], 0
    jne .Lcontent
    imul eax, eax, 38
    sub r11d, eax
.Lcontent:
    mov eax, [rdi + MENU_BOX]
    add eax, 24
    mov edx, [rdi + MENU_BOX + 8]
    sub edx, 48
    mov [rdi + MENU_CONTENT], eax
    mov [rdi + MENU_CONTENT + 4], ecx
    mov [rdi + MENU_CONTENT + 8], edx
    mov [rdi + MENU_CONTENT + 12], r11d
    add eax, 10
    lea ecx, [rcx + r11 + 12]
    sub edx, 20
    mov [rdi + MENU_INPUT], eax
    mov [rdi + MENU_INPUT + 4], ecx
    mov [rdi + MENU_INPUT + 8], edx
    mov [rdi + MENU_INPUT + 12], esi
    sub r10d, r11d
    cmp r10d, [rdi + MENU_SCROLL]
    cmovg r10d, [rdi + MENU_SCROLL]
    xor eax, eax
    test r10d, r10d
    cmovl r10d, eax
    mov [rdi + MENU_SCROLL], r10d
    ret
finish phosphor_menu_layout

start phosphor_reveal
    mov eax, edi
    test ecx, ecx
    js .Llast
    test esi, esi
    jle .Llast
    cmp eax, ecx
    cmovg eax, ecx
    sub ecx, esi
    inc ecx
    cmp eax, ecx
    cmovl eax, ecx
.Llast:
    sub edx, esi
    xor edi, edi
    test edx, edx
    cmovl edx, edi
    cmp eax, edx
    cmovg eax, edx
    ret
finish phosphor_reveal

// Compute option y and height in r9d and r10d for row r8d.
.macro option_row
    mov r9d, r8d
    sub r9d, [rdi + MENU_FIRST]
    cmp DWORD PTR [rdi + MENU_LIBRARY], 0
    je .Lordinary\@
    shl r9d, 5
    mov r10d, 30
    cmp DWORD PTR [rdi + MENU_SETTINGS], 0
    jne .Lsettings\@
    add r9d, [rdi + MENU_INPUT + 4]
    add r9d, [rdi + MENU_INPUT + 12]
    add r9d, 12
    jmp .Lpositioned\@
.Lsettings\@:
    add r9d, [rdi + MENU_CONTENT + 4]
    add r9d, [rdi + MENU_CONTENT + 12]
    jmp .Lpositioned\@
.Lordinary\@:
    sub r9d, [rdi + MENU_ROWS]
    imul r9d, r9d, 38
    add r9d, [rdi + MENU_BOX + 4]
    add r9d, [rdi + MENU_BOX + 12]
    sub r9d, 42
    mov r10d, 34
.Lpositioned\@:
.endm

start phosphor_menu_buttons
    xor eax, eax
    cmp DWORD PTR [rdi + MENU_LIBRARY], 0
    je .Lback
    test r8d, r8d
    jnz .Ldone
.Lback:
    mov r11d, [rdi + MENU_ROWS]
    test r11d, r11d
    js .Loverflow
    add r11d, 2
    jo .Loverflow
    cmp r11d, edx
    jg .Loverflow
    mov r9d, [rdi + MENU_BOX]
    add r9d, [rdi + MENU_BOX + 8]
    sub r9d, 114
    mov r10d, [rdi + MENU_BOX + 4]
    add r10d, 12
    mov DWORD PTR [rsi + CONTROL_ACTION], ACT_BACK
    mov DWORD PTR [rsi + CONTROL_INDEX], 0
    mov [rsi + CONTROL_KEY], rcx
    mov [rsi + BUTTON_X], r9d
    mov [rsi + BUTTON_Y], r10d
    mov DWORD PTR [rsi + BUTTON_W], 94
    mov DWORD PTR [rsi + BUTTON_H], 32
    add rsi, BUTTON_SIZE
    inc eax
    cmp DWORD PTR [rdi + MENU_LIBRARY], 0
    je .Loptions
    cmp DWORD PTR [rdi + MENU_SETTINGS], 0
    jne .Loptions
    sub r9d, 132
    mov DWORD PTR [rsi + CONTROL_ACTION], ACT_SETTINGS
    mov DWORD PTR [rsi + CONTROL_INDEX], 0
    mov [rsi + CONTROL_KEY], rcx
    mov [rsi + BUTTON_X], r9d
    mov [rsi + BUTTON_Y], r10d
    mov DWORD PTR [rsi + BUTTON_W], 124
    mov DWORD PTR [rsi + BUTTON_H], 32
    add rsi, BUTTON_SIZE
    inc eax
.Loptions:
    mov r8d, [rdi + MENU_FIRST]
    mov r11d, [rdi + MENU_ROWS]
    test r11d, r11d
    jle .Ldone
.Lrow:
    option_row
    mov DWORD PTR [rsi + CONTROL_ACTION], ACT_OPTION
    mov [rsi + CONTROL_INDEX], r8d
    mov [rsi + CONTROL_KEY], rcx
    mov edx, [rdi + MENU_CONTENT]
    mov [rsi + BUTTON_X], edx
    mov [rsi + BUTTON_Y], r9d
    mov edx, [rdi + MENU_CONTENT + 8]
    mov [rsi + BUTTON_W], edx
    mov [rsi + BUTTON_H], r10d
    add rsi, BUTTON_SIZE
    inc r8d
    inc eax
    dec r11d
    jnz .Lrow
.Ldone:
    ret
.Loverflow:
    mov eax, -1
    ret
finish phosphor_menu_buttons

// A slot switch retires its panes. Loss can deliver new drafts to the
// current list even as it invalidates the server-owned choices.
start phosphor_panel_change
    mov eax, CHOICE_IGNORE
    cmp edi, PANE_NONE
    je .Lsync_done
    cmp edi, PANE_EXIT
    je .Lsync_exit
    test sil, sil
    jnz .Lsync_close
    cmp edi, PANE_DRAFTS
    jne .Lsync_service
    test r9d, r9d
    js .Lsync_service
    mov eax, CHOICE_DRAFTS
    ret
.Lsync_service:
    test dl, dl
    jnz .Lsync_close
    cmp edi, PANE_REPLY
    jne .Lsync_requests
    test r8b, r8b
    jnz .Lsync_done
.Lsync_close:
    mov eax, CHOICE_DISMISS
    ret
.Lsync_requests:
    cmp edi, PANE_INBOX
    jne .Lsync_done
    test r9d, r9d
    js .Lsync_done
    jz .Lsync_close
    mov eax, CHOICE_INBOX
    ret
.Lsync_exit:
    test cl, cl
    jz .Lsync_done
    mov eax, CHOICE_EXIT
.Lsync_done:
    ret
finish phosphor_panel_change

start phosphor_panel_back
    mov eax, CHOICE_SETTINGS
    test esi, esi
    jnz .Lreturn_back
    mov eax, CHOICE_DISMISS
    cmp edi, PANE_EXIT
    jne .Lreturn_back
    test edx, edx
    jz .Lreturn_back
    mov eax, CHOICE_PICKER
.Lreturn_back:
    ret
finish phosphor_panel_back

start phosphor_panel_choice
    mov eax, CHOICE_LIBRARY
    cmp edi, PANE_PICKER
    je .Lchosen
    cmp edi, PANE_PROJECT
    je .Lchosen
    mov eax, CHOICE_IGNORE
    cmp esi, edx
    jae .Lchosen
    cmp edi, PANE_EXIT
    je .Lexit
    cmp edi, PANE_FIND
    je .Lfind
    cmp edi, PANE_INBOX
    je .Linbox
    cmp edi, PANE_REPLY
    je .Lreply
    cmp edi, PANE_DRAFTS
    je .Ldrafts
    cmp edi, PANE_DRAFT
    jne .Lchosen
    mov eax, CHOICE_COPY
    cmp esi, 1
    je .Lchosen
    mov eax, CHOICE_EDIT
    ret
.Ldrafts:
    mov eax, CHOICE_DRAFT
    ret
.Lexit:
    mov eax, CHOICE_BACK
    test esi, esi
    jz .Lchosen
    mov eax, CHOICE_CLOSE
    ret
.Lfind:
    mov eax, CHOICE_FIND
    ret
.Linbox:
    mov eax, CHOICE_REPLY
    ret
.Lreply:
    mov eax, CHOICE_DISMISS
    test r9d, r9d
    jz .Lchosen
    mov eax, CHOICE_VALUE
    test r8d, r8d
    jz .Lchosen
    mov eax, CHOICE_SKIP
    test ecx, ecx
    jz .Lchosen
    test esi, esi
    jnz .Lchosen
    mov eax, CHOICE_TYPED
.Lchosen:
    ret
finish phosphor_panel_choice

start phosphor_settings
    mov eax, -1
    test edi, edi
    jnz .Lsettings_end
    mov eax, esi
    xor eax, 1
.Lsettings_end:
    ret
finish phosphor_settings

// Settings rows are toggles, never implicit search matches.
start phosphor_match
    mov eax, -1
    test r8d, r8d
    jnz .Lmatch_end
    test edi, edi
    jns .Lexplicit
    or edx, ecx
    jnz .Lmatch_end
    test esi, esi
    jz .Lmatch_end
    mov eax, MATCH_AMBIGUOUS
    cmp esi, 1
    jne .Lmatch_end
    xor eax, eax
    ret
.Lexplicit:
    cmp edi, esi
    jge .Lmatch_end
    mov eax, edi
    test r9d, r9d
    js .Lmatch_end
    xor r9d, 1
    shl r9, 32
    or rax, r9
.Lmatch_end:
    ret
finish phosphor_match

.section .note.GNU-stack,"",@progbits
