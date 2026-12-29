# One overlay at a time. Opening a decision never focuses its positive action.
proc positionPanel {} {
    if {![winfo exists .sheet.card]} return
    set wide [expr {$::overlay eq "help"}]
    set width [expr {min([px [expr {$wide ? 930 : 740}]], [winfo width .]-32)}]
    set height [expr {min([px [expr {$wide ? 670 : 495}]], [winfo height .]-32)}]
    place .sheet.card -relx 0.5 -rely 0.5 -anchor center -width $width -height $height
    .sheet.card.note configure -wraplength [expr {max(120,$width-58)}]
}

proc dismiss {} {
    global previousFocus overlay
    if {$overlay eq ""} return
    set overlay ""
    destroy .sheet
    if {[winfo exists $previousFocus] && [winfo viewable $previousFocus]} {
        focus $previousFocus
    } else {focusPrimary}
}

proc panel {name title note {back dismiss}} {
    global overlay previousFocus ink backAction
    if {$overlay eq ""} {set previousFocus [focus]} else {destroy .sheet}
    set overlay $name
    set backAction $back
    box .sheet black
    place .sheet -relwidth 1 -relheight 1 -x 0 -y 0
    raise .sheet
    set p .sheet.card
    box $p rail -highlightthickness 1 -highlightcolor $ink(edge) -highlightbackground $ink(edge)
    grid columnconfigure $p 0 -weight 1
    grid rowconfigure $p 2 -weight 1
    box $p.head rail
    grid $p.head -row 0 -column 0 -sticky ew -padx 18 -pady {13 3}
    caption $p.head.title $title PanelTitle white -width 1
    action $p.head.back "Esc  Voltar" $back quiet -pady 5
    pack $p.head.back -side right
    pack $p.head.title -side left -fill x -expand 1
    caption $p.note $note Small soft -justify left
    grid $p.note -row 1 -column 0 -sticky ew -padx 18 -pady {0 12}
    box $p.body rail
    grid $p.body -row 2 -column 0 -sticky nsew -padx 18
    grid columnconfigure $p.body 0 -weight 1
    grid rowconfigure $p.body 2 -weight 1
    box $p.opts rail
    grid $p.opts -row 3 -column 0 -sticky ew -padx 18 -pady 13
    positionPanel
    focus $p.head.back
    return $p.body
}

proc pickList {rows} {
    global ink
    set w .sheet.card.body
    set lb $w.list
    listbox $lb -font Copy -bg $ink(bg) -fg $ink(body) -selectmode browse \
        -width 1 -height 1 -relief flat -selectborderwidth 0 -highlightthickness 1 \
        -selectbackground $ink(active) -selectforeground $ink(glow) -activestyle none \
        -highlightbackground $ink(line) -highlightcolor $ink(mint) -yscrollcommand [list $w.bar set]
    ttk::scrollbar $w.bar -command [list $lb yview]
    grid $lb -row 2 -column 0 -sticky nsew
    grid $w.bar -row 2 -column 1 -sticky ns
    setRows $rows
    bind $lb <Return> {activateRow; break}
    bind $lb <KP_Enter> {activateRow; break}
    bind $lb <Double-1> {activateRow; break}
    focus $lb
}

proc setRows {rows} {
    set lb .sheet.card.body.list
    set ::choices {}
    $lb delete 0 end
    foreach row $rows {
        lassign $row title action
        $lb insert end " $title"
        lappend ::choices $action
    }
    $lb selection set 0
    $lb activate 0
}
proc activateRow {} {
    set lb .sheet.card.body.list
    if {![winfo exists $lb] || [$lb curselection] eq ""} return
    set command [lindex $::choices [$lb curselection]]
    if {[llength $command]} {{*}$command}
}
proc optionButton {name title command {look border}} {
    set w .sheet.card.opts.$name
    action $w $title $command $look -pady 7
    pack $w -side right -padx {7 0}
    return $w
}
proc panelText {text} {
    set body .sheet.card.body
    set t $body.view
    reader $t
    $t configure -state normal -padx 12 -pady 10 \
        -yscrollcommand [list $body.sb set]
    ttk::scrollbar $body.sb -command [list $t yview]
    grid $t -row 2 -column 0 -sticky nsew
    grid $body.sb -row 2 -column 1 -sticky ns
    $t insert 1.0 $text
    $t configure -state disabled
    focus $t
    return $t
}

proc picker {} {
    if {!$::chat || [busy]} return
    set w [panel picker "Conversas" "Filtre por título ou ID.  ↑↓ Escolher   Enter Abrir"]
    set ::pickerFilter ""
    inputLine $w.filter ::pickerFilter
    grid $w.filter -row 0 -column 0 -sticky ew -columnspan 2 -ipady 7 -pady {0 10}
    pickList {}
    filterThreads $::current
    foreach key {Up Down} change {-1 1} {
        bind $w.filter <$key> [list pickerMove $change]
    }
    bind $w.filter <Return> {activateRow; break}
    optionButton open "Abrir  ↵" activateRow bright
    if {$::auth eq "ready" && [dict size $::threads] < 8} {optionButton new "+ Nova" createThread}
    focus $w.filter
    $w.filter icursor end
}

trace add variable ::pickerFilter write {apply {{args} {filterThreads}}}
proc filterThreads {{target 0}} {
    if {$::overlay ne "picker" || ![winfo exists .sheet.card.body.list]} return
    set rows {}
    set ::pickerIds {}
    set query [string tolower [string trim $::pickerFilter]]
    dict for {slot data} $::threads {
        set id [dict get $data id]
        set title [dict get $data title]
        if {$query ne "" && [string first $query [string tolower "$id $title"]] < 0} continue
        lappend rows [list "$id   [clipped $title Copy [px 300]]   /   [string tolower [phase $slot]]" [list choose $slot]]
        lappend ::pickerIds $slot
    }
    if {![llength $rows]} {lappend rows [list "Sem resultados" {}]}
    setRows $rows
    set index [lsearch -exact $::pickerIds $target]
    if {$index > 0} {pickerMove $index}
}
proc pickerMove {change} {
    set lb .sheet.card.body.list
    set target [expr {min([$lb size]-1,max(0,[$lb index active]+$change))}]
    $lb selection clear 0 end
    $lb selection set $target
    $lb activate $target
    $lb see $target
}

proc help {} {
    panel help "Atalhos" "Conversas e rascunhos duram só até fechar a janela."
    panelText {Enter         Enviar quando a conversa estiver pronta
Shift+Enter   Nova linha
Esc           Fechar painel ou parar a resposta
Tab           Próximo controle
Shift+Tab     Controle anterior

Ctrl+N        Nova conversa (até oito)
F2            Escolher conversa
Ctrl+F        Buscar na conversa
Ctrl+C        Copiar seleção
F7            Rascunhos recuperados
Ctrl+End      Última mensagem

Ctrl++ / −    Ajustar tamanho do texto
Ctrl+0        Voltar a 100%
Ctrl+Q        Sair

Durante a resposta, você pode editar a próxima mensagem. Para enviá-la, aguarde o fim da resposta e pressione Enter.

Se o início for recusado, confira o texto recuperado. Liberar envio não envia a mensagem.}
}
