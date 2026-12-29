# Carbon, etched rails and a short phosphor ramp. Geometry follows text size.
array set ink {
    black #050d09   bg #07110d     rail #0a1711    panel #0e2018
    raised #142e21  active #173c29 line #234533   edge #36674a
    faint #72a389   soft #8ec9a4   body #b0e9c2   white #d5ffdc
    glow #80fb9f    mint #64dc89   amber #edcf8e
}
set scale 100
set compact 0
set short 0
set overlay ""
set previousFocus ""
set current 0
set threads {}
set toastTimer ""
set auth ""
set chat 0
set searchText ""
set pickerFilter ""
set pickerIds {}

proc px {n} { return [expr {max(1,round($n * $::scale / 100.0))}] }
proc fonts {} {
    foreach {name height weight} {
        Copy 16 normal  Bold 16 bold  Small 13 normal  Label 13 bold
        Rail 14 normal  RailBold 14 bold  Title 21 bold  PanelTitle 19 bold
        Big 18 bold
    } {
        if {$name ni [font names]} {font create $name}
        font configure $name -family "DejaVu Sans Mono" -size -[px $height] -weight $weight
    }
}
fonts
tk appname Cooldex
wm title . "Cooldex  ·  ChatGPT"
wm minsize . 535 388
set startupWidth [expr {min(1192, [winfo screenwidth .] - 40)}]
set startupHeight [expr {min(814, [winfo screenheight .] - 84)}]
wm geometry . [format "%dx%d+%d+%d" $startupWidth $startupHeight \
    [expr {([winfo screenwidth .]-$startupWidth)/2}] \
    [expr {max(6,([winfo screenheight .]-$startupHeight)/2-16)}]]
. configure -bg $ink(bg)
option add *Font Copy
option add *highlightThickness 0
option add *borderWidth 0
option add *selectBackground $ink(glow)
option add *selectForeground $ink(black)
option add *insertBackground $ink(glow)
option add *insertBorderWidth 0
option add *insertOffTime 0
option add *insertWidth 2
option add *exportSelection 0
option add *tearOff 0
ttk::style theme use clam
ttk::style configure Vertical.TScrollbar -background $ink(edge) -troughcolor $ink(bg) -bordercolor $ink(bg) -arrowcolor $ink(faint) -darkcolor $ink(edge) -lightcolor $ink(edge) -gripcount 0 -arrowsize 11
ttk::style map Vertical.TScrollbar -background [list active $ink(mint)]

proc box {w {bg bg} args} {
    frame $w -bg $::ink($bg) -bd 0 -highlightthickness 0 {*}$args
}
proc caption {w text {font Small} {color soft} args} {
    label $w -text $text -font $font -fg $::ink($color) -padx 0 -pady 0 -bd 0 -anchor w
    $w configure -bg [[winfo parent $w] cget -bg] {*}$args
    return $w
}
proc buttonInk {w look} {
    global ink
    set base [[winfo parent $w] cget -bg]
    switch -- $look {
        bright { set bg $ink(glow); set fg $ink(black); set hover $ink(white); set hf $ink(black); set edge $ink(glow) }
        inset { set bg $ink(raised); set fg $ink(glow); set hover $ink(active); set hf $ink(white); set edge $ink(edge) }
        border { set bg $base; set fg $ink(body); set hover $ink(raised); set hf $ink(white); set edge $ink(line) }
        quiet { set bg $base; set fg $ink(soft); set hover $ink(raised); set hf $ink(glow); set edge $base }
        text { set bg $base; set fg $ink(glow); set hover $ink(raised); set hf $ink(white); set edge $base }
    }
    $w configure -bg $bg -fg $fg -activebackground $hover -activeforeground $hf \
        -highlightbackground $edge -highlightcolor $ink(white) -disabledforeground $ink(faint)
}
proc action {w text cmd {look quiet} args} {
    button $w -text $text -command $cmd -relief flat -overrelief flat -padx 10 -pady 7 \
        -bd 0 -highlightthickness 1 -cursor hand2 -font Label -takefocus 1 {*}$args
    buttonInk $w $look
    bind $w <Return> {%W invoke; break}
    bind $w <KP_Enter> {%W invoke; break}
    return $w
}
proc inputLine {w var} {
    entry $w -textvariable $var -font Copy -fg $::ink(white) -bg $::ink(bg) -bd 0 \
        -relief flat -highlightthickness 1 -highlightbackground $::ink(line) \
        -highlightcolor $::ink(mint) -insertwidth 3 -width 12
}
proc pasteDraft {w} {
    if {[catch {tk::GetSelection $w CLIPBOARD} text]} return
    # Tk's X11 paste keeps selected text. Use the same replacement as typing.
    $w edit separator
    tk::TextInsert $w $text
    $w edit separator
}
proc field {w {height 3}} {
    text $w -height $height -width 1 -wrap word -undo 1 -maxundo 80 -blockcursor 1 \
        -bg $::ink(panel) -fg $::ink(white) -font Copy -relief flat -takefocus 1 \
        -insertunfocussed none -padx 4 -pady 4 -spacing2 2 -spacing3 2 -bd 0
    bind $w <Control-a> {%W tag add sel 1.0 end-1c; break}
    bind $w <<Paste>> {pasteDraft %W; break}
    bind $w <Control-Shift-Z> {catch {%W edit redo}; break}
    bind $w <Shift-Return> {tk::TextInsert %W "\n"; break}
    bind $w <Shift-KP_Enter> {tk::TextInsert %W "\n"; break}
}
proc reader {w} {
    text $w -height 1 -width 1 -state disabled -wrap word -bg $::ink(bg) -fg $::ink(body) \
        -font Copy -cursor xterm -relief flat -takefocus 1 -padx 2 -pady 4 \
        -spacing1 1 -spacing2 3 -spacing3 1 -highlightthickness 1 \
        -highlightbackground $::ink(bg) -highlightcolor $::ink(edge)
    bind $w <Control-a> {%W tag add sel 1.0 end-1c; break}
    bind $w <Up> {%W yview scroll -1 units; break}
    bind $w <Down> {%W yview scroll 1 units; break}
    bind $w <Home> {%W yview moveto 0; break}
    bind $w <End> {%W yview moveto 1; break}
    $w tag configure found -background $::ink(amber) -foreground $::ink(black)
    $w tag raise sel
}
proc rule {w} {box $w line -height 1 -width 1}
proc clipped {value font width} {
    set value [string map [list "\n" " " "\r" " " "\t" " "] $value]
    if {[font measure $font $value] <= $width} {return $value}
    set end [expr {max(1, $width / [font measure $font "M"] - 1)}]
    return "[string range $value 0 $end]…"
}

# Original seven-row mark. Pixel alignment keeps it crisp without a bitmap asset.
proc signature {w} {
    global ink
    set bits {
        {01110 01110 01110 10000 11110 11111 10001}
        {11001 11011 11011 11000 11011 11000 11011}
        {11000 11011 11011 11000 11011 11000 01110}
        {11000 11011 11011 11000 11011 11110 00100}
        {11000 11011 11011 11000 11011 11000 01110}
        {11001 11011 11011 11000 11011 11000 11011}
        {01110 01110 01110 11111 11110 11111 10001}
    }
    set unit 3
    canvas $w -width 166 -height 30 -bg $ink(rail) -highlightthickness 0
    $w create rectangle 0 0 29 29 -outline {} -fill $ink(glow)
    $w create line 6 7 13 14 6 21 -fill $ink(black) -width 3
    $w create line 14 21 23 21 -fill $ink(black) -width 3
    set y 4
    foreach row $bits {
        set x 41
        foreach char [split [join $row 0] ""] {
            if {$char} {$w create rectangle $x $y [expr {$x+$unit}] [expr {$y+$unit}] -outline {} -fill $ink(white)}
            incr x $unit
        }
        incr y $unit
    }
    image create photo mark -width 32 -height 32
    mark put $ink(glow) -to 0 0 32 32
    for {set i 0} {$i < 9} {incr i} {
        set x [expr {6 + min($i,8-$i)*2}]
        mark put $ink(black) -to $x [expr {6+$i*2}] [expr {$x+4}] [expr {9+$i*2}]
    }
    mark put $ink(black) -to 16 21 25 24
    wm iconphoto . mark
}
