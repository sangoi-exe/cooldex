proc thread {{slot 0}} {
    if {!$slot} {set slot $::current}
    return [dict get $::threads $slot]
}
proc prop {name {slot 0}} {dict get [thread $slot] $name}
proc editor {} {return .body.main.write.area.e$::current}
proc transcript {} {return .body.main.feed.t$::current}
proc busy {} {expr {[prop starting] || [prop running]}}
proc online {} {expr {$::auth eq "ready" && ![prop offline]}}
proc phase {slot} {
    if {$::auth eq "offline"} {return OFFLINE}
    foreach {key label} {offline OFFLINE hold {ENVIO BLOQUEADO} stopping PARANDO starting INICIANDO running RESPONDENDO} {
        if {[prop $key $slot]} {return $label}
    }
    return PRONTA
}
proc enable {w enabled} {
    $w configure -state [expr {$enabled ? "normal" : "disabled"}] -takefocus $enabled
}

proc buildWindow {} {
    global ink
    grid columnconfigure . 0 -weight 1
    grid rowconfigure . 2 -weight 1
    box .top rail
    grid .top -row 0 -column 0 -sticky ew
    signature .top.brand
    pack .top.brand -side left -padx {21 26} -pady 15
    caption .top.local "" Label mint
    pack .top.local -side right -padx 16
    rule .topline
    grid .topline -row 1 -column 0 -sticky ew
    box .welcome
    grid columnconfigure .welcome 0 -weight 1
    grid rowconfigure .welcome {0 5} -weight 1
    caption .welcome.title "ChatGPT" Title white -anchor center
    caption .welcome.note "" Copy soft -justify center -anchor center
    action .welcome.login "Entrar com ChatGPT" {doAction login} bright -font Bold -padx 22 -pady 12
    action .welcome.copy "Copiar link" {doAction copyLink} bright -font Bold -padx 22 -pady 12
    action .welcome.cancel "Cancelar login" {doAction cancel} border -font Bold
    grid .welcome.title -row 1 -column 0 -pady 6
    grid .welcome.note -row 2 -column 0 -pady {6 18}
    box .body
    grid .body -row 2 -column 0 -sticky nsew
    grid rowconfigure .body 0 -weight 1
    grid columnconfigure .body 2 -weight 1
    box .body.rail rail
    rule .body.split
    set r .body.rail
    grid propagate $r 0
    grid columnconfigure $r 0 -weight 1
    grid rowconfigure $r 3 -weight 1
    action $r.new "+  Nova conversa" {createThread} border -anchor w -font RailBold -padx 13 -pady 10
    grid $r.new -sticky ew -padx 16 -pady {20 18} -row 0 -column 0
    box $r.head rail
    grid $r.head -sticky ew -padx 20 -pady {0 8} -row 1 -column 0
    caption $r.head.label "CONVERSAS" Label faint
    pack $r.head.label -side left
    action $r.head.pick "F2  Abrir" {picker} quiet -padx 2 -pady 3 -font Small
    pack $r.head.pick -side right
    canvas $r.list -width 1 -height 1 -bg $ink(rail) -bd 0 -highlightthickness 0
    grid $r.list -row 3 -column 0 -sticky nsew -padx 10
    box $r.list.rows rail
    $r.list create window 0 0 -window $r.list.rows -anchor nw -tags rows
    bind $r.list <Configure> {%W itemconfigure rows -width %w}
    bind $r.list.rows <Configure> {set c [winfo parent %W]; $c configure -scrollregion [$c bbox all]}
    bind $r.list <Button-4> {%W yview scroll -1 units}
    bind $r.list <Button-5> {%W yview scroll 1 units}
    rule $r.bottomLine
    grid $r.bottomLine -sticky ew -padx 17 -row 4 -column 0
    action $r.help "F1   Atalhos" {help} quiet -anchor w -font Rail
    grid $r.help -sticky ew -row 6 -column 0 -padx 10 -pady {0 12}

    set m .body.main
    box $m
    grid $m -row 0 -column 2 -sticky nsew
    grid columnconfigure $m 0 -weight 1
    grid rowconfigure $m 3 -weight 1
    box $m.head
    grid $m.head -row 0 -column 0 -sticky ew
    caption $m.head.title "" Title white -width 1
    caption $m.head.id "" Label faint
    caption $m.head.status "" Label glow
    action $m.head.find "Buscar" {findOpen} quiet -pady 5
    grid columnconfigure $m.head 1 -weight 1
    grid $m.head.id -column 0 -row 0 -padx {0 14}
    grid $m.head.title -column 1 -row 0 -sticky ew
    grid $m.head.status -column 2 -row 0 -padx {6 4}
    rule $m.line
    grid $m.line -row 1 -column 0 -sticky ew
    box $m.find panel
    caption $m.find.title "Localizar" Label soft
    inputLine $m.find.text ::searchText
    action $m.find.next "Próxima" {findMatch 1}
    action $m.find.close "Esc" {findClose}
    pack $m.find.title -side left -padx 8
    pack $m.find.close $m.find.next -side right -padx 4
    pack $m.find.text -side left -fill x -expand 1 -ipady 4 -pady 6
    bind $m.find.text <KeyRelease> {if {[list %K] ni {Return Escape}} {findMatch 0}}
    bind $m.find.text <Return> {findMatch 1; break}
    bind $m.find.text <Escape> {findClose; break}
    box $m.feed
    grid $m.feed -row 3 -column 0 -sticky nsew
    grid columnconfigure $m.feed 0 -weight 1
    grid rowconfigure $m.feed 0 -weight 1
    ttk::scrollbar $m.feed.scroll -orient vertical
    action $m.feed.latest "↓  Mais recentes" {latest} inset
    caption .notice "" Label amber -justify left -anchor center -bg $ink(raised) -pady 5
    set w $m.write
    box $w panel -highlightbackground $ink(edge) -highlightthickness 1
    grid $w -row 5 -column 0 -sticky ew
    grid columnconfigure $w 1 -weight 1
    caption $w.prompt "❯" Big glow
    grid $w.prompt -row 0 -column 0 -sticky n -padx {13 3} -pady 10
    box $w.area panel
    grid $w.area -row 0 -column 1 -sticky nsew -padx {0 12} -pady {7 0}
    grid columnconfigure $w.area 0 -weight 1
    caption $w.area.placeholder "Escreva uma mensagem…" Copy faint -cursor xterm
    bind $w.area.placeholder <Button-1> {focus [editor]}
    box $w.buttons panel
    grid $w.buttons -row 1 -column 0 -columnspan 2 -sticky ew -padx 10 -pady {2 10}
    action $w.buttons.send "Enviar  ↵" submit bright -padx 14 -pady 6
    action $w.buttons.stop "Esc  Parar" stopTurn border -pady 6
    action $w.buttons.release "Liberar envio" {} inset -pady 6
    action $w.buttons.saved "F7  Rascunhos" savedPanel text -pady 6
    caption $w.buttons.hint "Shift+Enter  Nova linha" Small faint
    rule .footline
    grid .footline -row 4 -column 0 -sticky ew
    box .foot rail
    grid .foot -row 5 -column 0 -sticky ew
    action .foot.chats "F2  Conversas" {picker} quiet -pady 5 -padx 5
    action .foot.new "+ Nova" createThread inset -pady 5 -padx 5
    action .foot.help "F1  Ajuda" {help} quiet -pady 5 -padx 5
    action .foot.zoom "$::scale%" {zoom 0} quiet -padx 4 -pady 4
    action .foot.minus "−" {zoom -1} quiet -font Bold -pady 2 -padx 5
    action .foot.plus "+" {zoom 1} quiet -font Bold -pady 2 -padx 5
    caption .foot.info "Conversas temporárias    ·    Ctrl+N  Nova    Ctrl+F  Buscar    F1  Ajuda" Small soft -width 1
    box .flash raised -highlightbackground $ink(edge) -highlightthickness 1
    caption .flash.text "" Rail body -justify left
    pack .flash.text -padx 15 -pady 9
    bind .flash.text <Button-1> {place forget .flash}
    bind . <Configure> {if {[string equal %W .]} {scheduleLayout}}
}

proc scheduleLayout {} {
    after cancel layout
    after idle layout
}

proc layout {} {
    global short compact current overlay ink
    set width [winfo width .]
    set height [winfo height .]
    if {$width < 50} return
    set ch [font measure Copy "M"]
    set compact [expr {$width < 98 * $ch}]
    set short [expr {$height < 33 * [font metrics Copy -linespace]}]
    set r .body.rail
    set m .body.main
    set w $m.write
    set h $m.head
    set small [expr {$width < 56*$ch}]
    set pad [expr {$compact ? 14 : 26}]
    set vpad [expr {$short ? 6 : 16}]
    .welcome.note configure -wraplength [expr {min($width-56,[px 600])}]
    .notice configure -wraplength [expr {$width-40}]
    if {$::chat && !$compact} {
        $r configure -width [px 258]
        grid $r -row 0 -column 0 -sticky nsew
        grid .body.split -row 0 -column 1 -sticky ns
        redrawRail
    } else {
        grid remove $r .body.split
    }
    pack .top.brand -pady [expr {$short ? 6 : 15}] -padx [list $pad 12]
    grid $h -padx $pad -pady $vpad
    $h.title configure -font [expr {$short ? "Bold" : "Title"}]
    if {$small} {grid remove $h.find} else {grid $h.find -column 3 -row 0 -padx {14 0}}
    grid $m.feed -padx [list $pad 5] -pady [expr {$short ? 3 : 10}]
    grid $w -padx $pad -pady [list 0 [expr {$short ? 6 : 16}]]
    pack forget .foot.help .foot.new .foot.chats .foot.info
    if {$::chat && $compact} {
        .foot.chats configure -text [expr {$small ? "F2" : "F2  Conversas"}]
        pack .foot.chats .foot.new -side left -padx 3
    }
    if {!$::chat || $compact} {
        .foot.help configure -text [expr {$small ? "F1" : "F1  Ajuda"}]
        pack .foot.help -side left -padx 6
    } else {
        pack .foot.info -side left -expand 1 -fill x -padx 20 -pady 8
    }
    pack .foot.plus .foot.zoom .foot.minus -side right -padx 2
    if {$current} {
        adjustComposer
        if {$overlay ne ""} {positionPanel}
    }
}

proc redrawRail {} {
    global ink threads current compact
    if {$compact || !$::chat} return
    set parent .body.rail.list.rows
    dict for {s data} $threads {
        set w $parent.s$s
        set active [expr {$s == $current}]
        set base [expr {$active ? $ink(active) : $ink(rail)}]
        if {![winfo exists $w]} {
            box $w rail
            box $w.tick rail -width 3
            caption $w.name "" RailBold white
            caption $w.state "" Small soft
            grid columnconfigure $w 1 -weight 1
            grid $w.tick -row 0 -column 0 -sticky ns -rowspan 2
            grid $w.name -row 0 -column 1 -sticky ew -padx {12 4} -pady {11 2}
            grid $w.state -row 1 -column 1 -sticky ew -padx {12 4} -pady {1 11}
            pack $w -fill x -pady 2
            foreach child [list $w $w.name $w.state $w.tick] {
                bind $child <Button-1> [list choose $s]
                bind $child <Button-4> {.body.rail.list yview scroll -1 units}
                bind $child <Button-5> {.body.rail.list yview scroll 1 units}
            }
            bind $w <Enter> [list railHot $s 1]
            bind $w <Leave> [list railHot $s 0]
        }
        set title [clipped [dict get $data title] RailBold [px 203]]
        set state [string tolower [phase $s]]
        $w.name configure -text $title -bg $base -fg [expr {$active ? $ink(glow) : $ink(body)}]
        $w.state configure -text "[dict get $data id]  ·  $state" -bg $base
        $w configure -bg $base -cursor [expr {[busy] ? "arrow" : "hand2"}]
        $w.tick configure -bg [expr {$active ? $ink(glow) : $base}]
    }
}
proc railHot {s hover} {
    if {$s == $::current || [busy]} return
    set bg [expr {$hover ? $::ink(raised) : $::ink(rail)}]
    set w .body.rail.list.rows.s$s
    foreach c [list $w $w.name $w.state $w.tick] {$c configure -bg $bg}
}
