# Editors and transcripts are parked, not copied into the next conversation.
proc attachViews {} {
    global current ink unread
    set m .body.main
    set e [editor]
    set t [transcript]
    if {![winfo exists $e]} {
        field $e
        bind $e <Return> {submit; break}
        bind $e <KP_Enter> {submit; break}
        bind $e <Control-End> {latest; break}
        bind $e <Control-f> {findOpen; break}
        bind $e <FocusIn> {.body.main.write configure -highlightcolor $::ink(glow)}
        bind $e <FocusOut> {.body.main.write configure -highlightcolor $::ink(edge)}
        bind $e <<Modified>> {
            if {[%W edit modified]} {
                %W edit modified 0
                if {[string equal %W [editor]]} {adjustComposer}
            }
        }
        reader $t
        bind $t <Control-f> {findOpen; break}
        bind $t <Control-End> {latest; break}
        set ::follow($current) 1
        bind $t <Configure> [list after idle [list pinTail $current]]
        foreach event {Button-4 Button-5 MouseWheel B1-Motion ButtonRelease-1 Prior Next} {
            bind $t <$event> [list after idle [list noteReading $current]]
        }
        foreach {key movement} {Home {moveto 0} End {moveto 1} Up {scroll -1 units} Down {scroll 1 units}} {
            bind $t <$key> "[list manualScroll $current {*}$movement]; break"
        }
        $t tag configure human -font Label -foreground $ink(soft)
        $t tag configure agent -font Label -foreground $ink(glow)
        $t tag configure head -spacing1 11 -spacing3 7
        $t tag configure line -lmargin1 22 -lmargin2 22 -spacing3 9
        $t tag configure aside -font Small -foreground $ink(faint)
        $t tag configure important -font Label -foreground $ink(amber)
        $t tag configure empty -font Copy -foreground $ink(soft) -spacing1 16 -spacing2 5
        $t tag raise sel
        set unread($current) 0
    }

    foreach old [grid slaves $m.write.area] {grid remove $old}
    foreach old [grid slaves $m.feed -column 0] {grid remove $old}
    grid $e -row 0 -column 0 -sticky ew
    grid $t -row 0 -column 0 -sticky nsew
    $t configure -yscrollcommand [list scrollState $current]
    $m.feed.scroll configure -command [list manualScroll $current]
    adjustComposer
}
proc adjustComposer {} {
    if {!$::current || ![winfo exists [editor]]} return
    set e [editor]
    set b .body.main.write.buttons
    if {!$::compact && ![busy] && ![prop hold] && [winfo manager $b.saved] eq ""} {
        pack $b.hint -side left -padx 6
    } else {pack forget $b.hint}
    set p .body.main.write.area.placeholder
    set empty [$e compare end-1c == 1.0]
    if {$empty} {
        set text "Escreva uma mensagem…"
        if {![online]} {set text "Rascunho local"}
        if {[busy]} {set text "Próximo rascunho…"}
        $p configure -text $text
        place $p -x [expr {[font measure Copy M]+7}] -y 4
        raise $p
    } else {
        place forget $p
    }
    set lines [lindex [split [$e index end-1c] .] 0]
    set min [expr {$::short ? 1 : 2}]
    set max [expr {$::short ? 2 : 5}]
    $e configure -height [expr {min($max,max($min,$lines))}]
}
# A status strip or a taller editor can shorten the viewport without the reader scrolling.
proc pinTail {slot} {
    if {$slot == $::current && $::follow($slot) && ![llength [[transcript] tag ranges sel]]} {[transcript] yview moveto 1}
}
proc noteReading {slot} {
    if {$slot == $::current} {
        set ::follow($slot) [expr {[lindex [[transcript] yview] 1] >= 0.999}]
    }
}
proc manualScroll {slot args} {
    if {$slot != $::current} return
    [transcript] yview {*}$args
    noteReading $slot
}
proc scrollState {slot first last} {
    if {$slot != $::current} return
    set f .body.main.feed
    if {$first <= 0 && $last >= 1} {
        grid remove $f.scroll
    } else {
        grid $f.scroll -row 0 -column 1 -sticky ns -padx {4 0}
        $f.scroll set $first $last
    }
    if {$last >= 0.999} {
        set ::unread($slot) 0
        place forget $f.latest
    } elseif {!$::follow($slot) && $::unread($slot) > 0} {
        place $f.latest -relx 0.5 -rely 1 -anchor s -y -7
        raise $f.latest
    }
}
proc latest {} {
    set ::follow($::current) 1
    [transcript] yview moveto 1
    set ::unread($::current) 0
    place forget .body.main.feed.latest
}

# Each header occupies one logical line. The trailing newline keeps the right-gravity
# end mark of a streaming message separate from the next header.
proc renderEntry {t i entry previous} {
    lassign $entry role text status
    lassign $previous oldRole oldText oldStatus
    if {$previous eq ""} {
        $t mark set head$i end-1c
        $t mark gravity head$i left
        $t insert end "\n" head "\n" line
        $t mark set body$i end-2c
        $t mark gravity body$i left
        $t mark set tail$i end-2c
    }
    if {$oldStatus ne $status || $oldRole ne $role} {
        switch -- $role {
            user {set name "❯  VOCÊ"; set tag human}
            agent {set name "✳  CHATGPT"; set tag agent}
            system {set name "•  SISTEMA"; set tag important}
        }
        $t delete head$i "head$i lineend"
        $t insert head$i $name [list head $tag] "   $status" {head aside}
    }
    if {$text eq $oldText} return
    if {$oldText eq "" || [string first $oldText $text] == 0} {
        $t insert tail$i [string range $text [string length $oldText] end] line
    } else {
        $t replace body$i tail$i $text line
    }
}

proc redrawFeed {} {
    global current shown unread follow
    set t [transcript]
    set entries [prop entries]
    set initial [expr {![info exists shown($current)]}]
    if {$initial} {set shown($current) {}} elseif {$shown($current) eq $entries} return
    if {!$follow($current)} {set unread($current) 1}
    $t configure -state normal
    if {![llength $entries]} {
        $t insert end "❯  NOVA CONVERSA\n" {head agent} "O que você quer perguntar ao ChatGPT?" empty
    } else {
        if {![llength $shown($current)]} {$t delete 1.0 end}
        set i 0
        foreach entry $entries {
            set previous [lindex $shown($current) $i]
            if {$entry ne $previous} {renderEntry $t $i $entry $previous}
            incr i
        }
    }
    set shown($current) $entries
    $t configure -state disabled
    if {$follow($current)} {after idle [list pinTail $current]}
}

proc indicators {} {
    global current threads ink compact saved auth
    set h .body.main.head
    set b .body.main.write.buttons
    $h.title configure -text [string map [list "\n" " " "\r" " "] [prop title]]
    $h.id configure -text [prop id]
    set state [phase $current]
    $h.status configure -text "● $state" -fg [expr {$state in {PRONTA RESPONDENDO} ? $ink(glow) : $ink(amber)}]
    foreach w {.body.rail.new .foot.new} {
        enable $w [expr {$auth eq "ready" && ![busy] && [dict size $threads] < 8}]
    }
    foreach w {.body.rail.head.pick .foot.chats} {enable $w [expr {![busy]}]}
    set drafts [expr {[info exists saved($current)] ? [llength $saved($current)] : 0}]
    if {$drafts} {
        $b.saved configure -text "F7  ($drafts)"
        pack $b.saved -side left
    } else {pack forget $b.saved}
    set ready [expr {[online] && ![busy] && ![prop hold]}]
    enable $b.send $ready
    buttonInk $b.send [expr {$ready ? "bright" : "border"}]
    pack $b.send -side right
    if {[online] && [prop hold]} {
        $b.release configure -command [list release $current [prop hold]]
        pack $b.release -side left
    } else {pack forget $b.release}
    if {[online] && [busy]} {
        enable $b.stop [expr {[prop running] && ![prop stopping]}]
        pack $b.stop -side left
    } else {pack forget $b.stop}
    adjustComposer
}
