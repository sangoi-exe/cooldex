proc flash {message} {
    global toastTimer
    if {$message eq ""} return
    after cancel $toastTimer
    .flash.text configure -text $message -wraplength [expr {max(250,[winfo width .]-92)}]
    place .flash -relx 0.5 -rely 0.08 -anchor n
    raise .flash
    set toastTimer [after 3800 {place forget .flash}]
}
proc bgerror {message} {
    puts stderr "Erro da interface: $::errorCode"
    if {[winfo exists .flash.text]} {flash "Erro na interface. Confira o estado da conversa antes de continuar."}
}
proc writeClipboard {text} {
    clipboard clear -displayof .
    clipboard append -displayof . -- $text
}
proc copyText {text} {
    writeClipboard $text
    flash "Copiado."
}

proc copyLoginLink {url} {
    if {[catch {writeClipboard $url}]} {
        .welcome.note configure -text "Não foi possível copiar o link. Tente novamente em “Copiar link”." -fg $::ink(amber)
        return
    }
    .welcome.note configure -text "Link copiado. Cole na barra de endereços do navegador de sua escolha. Depois de entrar, volte aqui." -fg $::ink(soft)
}

proc focusPrimary {} {
    if {$::overlay ne ""} return
    if {$::chat} {
        focus [editor]
    } elseif {$::auth eq "signedOut"} {
        focus .welcome.login
    } elseif {$::auth eq "waiting"} {
        if {[winfo manager .welcome.copy] ne ""} {focus .welcome.copy} else {focus .welcome.cancel}
    } else {
        focus .foot.help
    }
}

proc restoreInput {slot source text} {
    set e .body.main.write.area.e$slot
    if {!$source && [winfo exists $e] && [$e compare end-1c == 1.0]} {
        $e insert 1.0 $text
        $e edit separator
    } else {
        lappend ::saved($slot) $text
    }
}
proc savedPanel {} {
    global saved current
    if {!$::chat} return
    panel saved "Rascunhos" "Mensagens recuperadas nesta conversa."
    if {![info exists saved($current)] || ![llength $saved($current)]} {
        panelText "Nenhum rascunho extra nesta conversa."
        return
    }
    set rows {}
    set i 0
    foreach text $saved($current) {
        lappend rows [list [clipped $text Rail [px 390]] [list showSaved $i]]
        incr i
    }
    pickList $rows
    optionButton inspect "Abrir  ↵" activateRow bright
}
proc showSaved {index} {
    set text [lindex $::saved($::current) $index]
    panel saved "Mensagem" "Editar preserva o rascunho atual em F7." savedPanel
    panelText $text
    optionButton edit "Editar" [list takeSaved $index]
    optionButton copy "Copiar" [list copyText $text]
}
proc takeSaved {index} {
    global saved current
    set e [editor]
    set text [lindex $saved($current) $index]
    set saved($current) [lreplace $saved($current) $index $index]
    if {[$e compare end-1c != 1.0]} {lappend saved($current) [$e get 1.0 end-1c]}
    $e delete 1.0 end
    $e insert 1.0 $text
    $e edit reset
    dismiss
    indicators
    focusPrimary
}

proc showAccount {canCopyLogin} {
    global auth chat ink
    lassign [dict get {
        connecting    {CONECTANDO {Iniciando o serviço de conversa…}}
        signedOut     {{SEM SESSÃO} {O Cooldex vai copiar o link de login de auth.openai.com. Use o navegador em que você já entrou no ChatGPT.}}
        loginStarting {{PREPARANDO LINK} {Gerando o link de login…}}
        waiting       {AGUARDANDO {Copie o link e cole na barra de endereços do navegador de sua escolha.}}
        cancelling    {CANCELANDO {Cancelando o login…}}
        checking      {VERIFICANDO {Verificando a conta do ChatGPT…}}
        ready         {CHATGPT {}}
        offline       {OFFLINE {Sem conexão. Feche e abra o Cooldex para tentar novamente.}}
    } $auth] label note
    .top.local configure -text "●  $label" -fg [expr {$auth eq "offline" ? $ink(amber) : $ink(mint)}]
    set chat [expr {$auth eq "ready" || ($chat && $auth eq "offline")}]
    if {$chat} {
        grid remove .welcome
        grid .body -row 2 -column 0 -sticky nsew
    } else {
        grid remove .body
        grid .welcome -row 2 -column 0 -sticky nsew
        .welcome.note configure -text $note -fg $ink(soft)
        grid remove .welcome.login .welcome.copy .welcome.cancel
        if {$auth eq "signedOut"} {grid .welcome.login -row 3 -column 0 -pady 6}
        if {$auth eq "waiting"} {
            if {$canCopyLogin} {
                grid .welcome.copy -row 3 -column 0 -pady 6
            } else {
                .welcome.note configure -text "Link indisponível. Cancele esta tentativa de login."
            }
            grid .welcome.cancel -row 4 -column 0 -pady 6
        }
    }
    scheduleLayout
    if {$auth ne "offline" || !$chat} {focusPrimary}
}

proc refresh {} {
    global threads current auth chat
    set data [desk state]
    set next [dict get $data current]
    set threads [dict get $data threads]
    if {$next != $current} {
        if {$current} {[transcript] tag remove found 1.0 end}
        set current $next
        grid remove .body.main.find
        place forget .body.main.feed.latest
        attachViews
    }
    if {$auth ne [dict get $data auth]} {
        set auth [dict get $data auth]
        showAccount [dict get $data canCopyLogin]
    }
    if {[dict exists $data loginCopy]} {
        copyLoginLink [dict get $data loginCopy]
    }
    set message [dict get $data message]
    if {$message eq ""} {
        grid remove .notice
    } else {
        .notice configure -text $message
        grid .notice -row 3 -column 0 -sticky ew
    }
    foreach edit [dict get $data restored] {restoreInput {*}$edit}
    if {$chat} {
        redrawRail
        redrawFeed
        indicators
    }
}

proc doAction {action {value ""} {token 0} {slot 0}} {
    if {!$slot} {set slot $::current}
    lassign [desk act $action $slot $value $token] ok note
    if {$ok && $action eq "send"} {
        [editor] delete 1.0 end
        [editor] edit reset
    }
    refresh
    if {$note ne ""} {flash $note}
    return $ok
}
proc choose {slot} {
    if {[busy]} return
    if {[doAction focus "" 0 $slot]} {
        dismiss
        focusPrimary
    }
}
proc createThread {} {
    if {$::auth ne "ready" || [busy] || [dict size $::threads] >= 8} return
    if {[doAction new]} {
        dismiss
        focusPrimary
    }
}
proc submit {} {
    if {$::overlay ne "" || ![online] || [busy] || [prop hold]} return
    set text [[editor] get 1.0 end-1c]
    if {[string trim $text] ne "" && [doAction send $text]} {focusPrimary}
}
proc stopTurn {} {
    if {[online] && [prop running] && ![prop stopping]} {
        doAction stop
        focusPrimary
    }
}
proc release {slot token} {
    if {[online] && [doAction release "" $token $slot]} {
        focusPrimary
        flash "Envio liberado. Nada foi reenviado."
    }
}

proc findOpen {} {
    if {!$::chat || $::overlay ne ""} return
    grid .body.main.find -row 2 -column 0 -sticky ew -padx 15 -pady 3
    focus .body.main.find.text
    .body.main.find.text selection range 0 end
    findMatch 0
}
proc findClose {} {
    grid remove .body.main.find
    [transcript] tag remove found 1.0 end
    focusPrimary
}
proc findMatch {next} {
    global searchText
    set t [transcript]
    set from 1.0
    if {$next && [llength [$t tag ranges found]]} {set from [$t index found.last]}
    $t tag remove found 1.0 end
    .body.main.find.title configure -text "Localizar"
    if {$searchText eq ""} return
    set pos [$t search -nocase -count count -- $searchText $from]
    if {$pos eq ""} {.body.main.find.title configure -text "Sem resultado"; return}
    $t tag add found $pos "$pos +$count chars"
    $t see $pos
    noteReading $::current
}
proc zoom {delta} {
    global scale
    if {$delta == 0} {set scale 100} else {set scale [expr {min(200,max(80,$scale+$delta*10))}]}
    fonts
    .foot.zoom configure -text "$scale%"
    layout
    wm minsize . [expr {min([px 465], [winfo screenwidth .]-40)}] [expr {min([px 350],[winfo screenheight .]-84)}]
    if {$::chat} {indicators}
}

proc exitPrompt {} {
    if {$::overlay eq "exit"} return
    panel exit "Sair do Cooldex?" "As conversas temporárias e os rascunhos serão descartados."
    set detail "O login é separado do terminal. Fechar a janela não desconecta sua conta."
    if {[busy]} {set detail "Há uma resposta em andamento. Sair não garante que o processamento será interrompido."}
    panelText $detail
    optionButton end "Sair e descartar" {destroy .}
    focus [optionButton stay "Ficar" dismiss inset]
}

proc escape {} {
    if {$::overlay ne ""} {
        {*}$::backAction
    } elseif {[winfo manager .body.main.find] ne ""} {
        findClose
    } elseif {$::auth eq "waiting"} {
        doAction cancel
    } elseif {[busy]} {
        stopTurn
    } else {
        focusPrimary
    }
}
proc shortcut {command} {
    if {$::overlay eq ""} {{*}$command}
}
# Key repeats cannot confirm a second action after a focus or view change.
proc guardedKey {key} {
    if {[info exists ::down($key)]} {after cancel $::down($key); return -code break}
    set ::down($key) ""
}
proc keyUp {key} {
    if {[info exists ::down($key)]} {
        after cancel $::down($key)
        set ::down($key) [after 35 [list unset -nocomplain ::down($key)]]
    }
}
proc registerKeys {w} {
    if {"DeskKeys" ni [bindtags $w]} {bindtags $w [linsert [bindtags $w] 0 DeskKeys]}
}
bind all <Map> {registerKeys %W}
foreach key {Return KP_Enter Escape} {
    bind DeskKeys <KeyPress-$key> [list guardedKey $key]
    bind DeskKeys <KeyRelease-$key> [list keyUp $key]
}
bind DeskKeys <Escape> {guardedKey Escape; escape; break}
foreach {key cmd} {
    F1 help F2 picker F7 savedPanel Control-f findOpen
} {bind DeskKeys <$key> "shortcut [list $cmd]; break"}
bind DeskKeys <Control-n> {guardedKey n; shortcut createThread; break}
bind DeskKeys <KeyRelease-n> {keyUp n}
bind DeskKeys <Control-q> {exitPrompt; break}
foreach {key change} {plus 1 equal 1 minus -1 0 0} {
    bind DeskKeys <Control-$key> "zoom $change; break"
}
bind DeskKeys <Tab> {traverse %W 1; break}
bind DeskKeys <Shift-Tab> {traverse %W -1; break}
bind DeskKeys <ISO_Left_Tab> {traverse %W -1; break}
proc traverse {w direction} {
    set next $w
    set command [expr {$direction == 1 ? "tk_focusNext" : "tk_focusPrev"}]
    while 1 {
        set next [$command $next]
        if {$::overlay eq "" || [string match ".sheet.*" $next]} {focus $next; return}
        if {$next eq $w} return
    }
}
buildWindow
refresh
wm protocol . WM_DELETE_WINDOW exitPrompt
after idle layout
after idle focusPrimary
