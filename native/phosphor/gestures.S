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

function ph_repeat
    sub edi, KEY_BACK
    xor eax, eax
    cmp edi, KEY_DOWN - KEY_BACK
    setbe al
    ret
finish ph_repeat

// Missing focus is -1 for a panel and count for the window.
function ph_cycle
    mov eax, -1
    test esi, esi
    jz .LcycleDone
    test edx, edx
    jnz .Lreverse
    lea eax, [rdi+1]
    xor edx, edx
    cmp eax, esi
    cmovae eax, edx
    ret
.Lreverse:
    lea eax, [rsi-1]
    test edi, edi
    jle .LcycleDone
    lea eax, [rdi-1]
.LcycleDone:
    ret
finish ph_cycle

function ph_text_target
    mov ecx, G_WORKSPACE
    mov edx, G_FIELD
    test edi, G_MODAL
    cmovnz ecx, edx
    and edi, ecx
    mov eax, edi
    ret
finish ph_text_target

function ph_panel_caret
    xor eax, eax
    and edi, G_MODAL | G_FIELD
    cmp edi, G_MODAL | G_FIELD
    sete al
    ret
finish ph_panel_caret

// SysV returns the two signed coordinates in the low/high halves of rax.
function ph_caret
    lea eax, [rdi+rdx]
    sub ecx, r8d
    imul ecx, r9d
    add ecx, esi
    shl rcx, 32
    or rax, rcx
    ret
finish ph_caret

function ph_vertical
    lea eax, [rdi-1]
    cmp edx, KEY_UP
    je .LclampRow
    lea eax, [rdi+1]
.LclampRow:
    dec esi
    cmp eax, esi
    cmovg eax, esi
    xor edx, edx
    test eax, eax
    cmovs eax, edx
    ret
finish ph_vertical

.macro effect command
    mov eax, \command
    ret
.endm
.macro on key, command
    cmp edi, \key
    jne 1f
    effect \command
1:
.endm
.macro when flags, command
    test esi, \flags
    jz 1f
    effect \command
1:
.endm

// edi = logical key, esi = facts, edx = conversation count.
// Quit precedes both IME ownership and the locked browser.
function ph_key
    test esi, G_CTRL
    jz .Lheld
    on 'q', KEY_QUIT
.Lheld:
    test esi, G_COMPOSING
    jnz .Lignore
    test esi, G_RESUMING
    jz .Lglobal
    test esi, G_LIBRARY
    jnz .Lignore
.Lglobal:
    cmp edi, KEY_TAB
    jne .Lescape
    when G_SHIFT, KEY_PREVIOUS
    when G_MODAL | G_CTRL | G_FOCUS, KEY_NEXT
    mov eax, esi
    and eax, G_WRITING | G_QUEUE | G_DRAFT
    cmp eax, G_WRITING | G_QUEUE | G_DRAFT
    jne .Lnext
    effect ACT_QUEUE
.Lnext:
    effect KEY_NEXT
.Lescape:
    cmp edi, KEY_ESCAPE
    jne .Lcontext
    when G_MODAL, ACT_BACK
    when G_WAITING, ACT_CANCEL
    when G_TURN, ACT_STOP
    effect KEY_UNFOCUS

.Lcontext:
    test esi, G_MODAL
    jz .Lwindow
    test esi, G_LIBRARY
    jz .Lpanel
    on KEY_F2, ACT_SESSIONS
    test esi, G_CTRL
    jz .Lpanel
    on 44, ACT_SETTINGS // comma
    on 'o', KEY_NEW_PROJECT
    on 'n', KEY_DISMISS_NEW
.Lpanel:
    test esi, G_OPTION
    jz .LpanelEnter
    on 32, KEY_CHOOSE // space
.LpanelEnter:
    cmp edi, KEY_ENTER
    jne .LpanelMove
    when G_CHOSEN, KEY_CHOOSE
    when G_LIBRARY, KEY_LIBRARY_DEFAULT
    when G_FIELD, KEY_FIELD_DEFAULT
    jmp .Lignore
.LpanelMove:
    test esi, G_ACTIONS
    jz .LpanelPage
    on KEY_UP, KEY_PREVIOUS
    on KEY_DOWN, KEY_NEXT
.LpanelPage:
    on KEY_UP, KEY_PANEL_UP
    on KEY_PAGE_UP, KEY_PANEL_UP
    on KEY_DOWN, KEY_PANEL_DOWN
    on KEY_PAGE_DOWN, KEY_PANEL_DOWN
    test esi, G_FIELD
    jnz .Ledit
    test esi, G_CTRL
    jz .Lignore
    on 'c', KEY_COPY_INFO
    jmp .Lignore

.Lwindow:
    on KEY_F1, ACT_HELP
    cmp edi, KEY_ENTER
    jne .Lworkspace
    test esi, G_CTRL
    jnz .Lignore
    when G_FOCUS, KEY_ACTIVATE
    test esi, G_WORKSPACE
    jnz .Lsend
    when G_SIGNED_OUT, ACT_LOGIN
    when G_LINK, ACT_LINK
    jmp .Lignore
.Lsend:
    when G_SHIFT, KEY_NEWLINE
    when G_STEER, ACT_STEER
    when G_SEND, ACT_SUBMIT
    effect KEY_KEPT
.Lworkspace:
    test esi, G_WORKSPACE
    jz .Lignore
    test esi, G_CTRL
    jz .Lnavigation
    mov eax, edi
    sub eax, '1'
    cmp eax, 8
    jae .Lshortcuts
    cmp eax, edx
    jb .Lslot
.Lshortcuts:
    on 'n', ACT_NEW
    on 'o', ACT_PROJECT
    on 'f', ACT_FIND
    on '0', ACT_SCALE
    on '+', ACT_PLUS
    on '-', ACT_MINUS
    on KEY_HOME, KEY_TOP
    on KEY_END, KEY_BOTTOM
.Lnavigation:
    on KEY_F2, ACT_SESSIONS
    on KEY_F3, KEY_FIND_NEXT
    on KEY_F7, ACT_SAVED
    on KEY_F8, ACT_PENDING
    on KEY_PAGE_UP, KEY_FEED_UP
    on KEY_PAGE_DOWN, KEY_FEED_DOWN
    test esi, G_WRITING
    jnz .Ledit
    on KEY_UP, KEY_LINE_UP
    on KEY_DOWN, KEY_LINE_DOWN
    test esi, G_CTRL
    jz .Lignore
    on 'a', KEY_ALL_HISTORY
    on 'c', KEY_COPY_HISTORY
    on 'v', KEY_PASTE
    jmp .Lignore
.Lslot:
    effect KEY_SLOT

.Ledit:
    test esi, G_CTRL
    jz .Lmovement
    on 'a', KEY_ALL_TEXT
    on 'v', KEY_PASTE
    on 'z', KEY_UNDO
    test esi, G_SELECTION
    jz .Lignore
    on 'c', KEY_COPY_TEXT
    on 'x', KEY_CUT
    jmp .Lignore
.Lmovement:
    // An unshifted arrow first collapses an existing selection.
    test esi, G_SELECTION
    jz .Lmotion
    on KEY_BACK, KEY_ERASE
    on KEY_DELETE, KEY_ERASE
    test esi, G_SHIFT
    jnz .Lmotion
    on KEY_LEFT, KEY_COLLAPSE_LEFT
    on KEY_RIGHT, KEY_COLLAPSE_RIGHT
.Lmotion:
    cmp edi, KEY_BACK
    jb .Lignore
    cmp edi, KEY_END
    ja .Lignore
    mov eax, edi
    ret
.Lignore:
    xor eax, eax
    ret
finish ph_key

.section .note.GNU-stack,"",@progbits
