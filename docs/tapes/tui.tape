# TUI demo for the README. Record with: vhs docs/tapes/tui.tape
# Uses simulated hardware, so it looks the same on every machine and
# never puts real load on the PC.
Output docs/media/tui.gif

Set Shell "bash"
Set FontSize 16
Set Width 1280
Set Height 760
Set Padding 16
Set Theme { "name": "HashHeater", "background": "#120d0b", "foreground": "#f4e9e1", "cursor": "#ff7a2f", "selection": "#3a2a22", "black": "#120d0b", "red": "#ff5a5a", "green": "#7bd389", "yellow": "#ffcc4d", "blue": "#6cb4ff", "magenta": "#ff7a2f", "cyan": "#ffb347", "white": "#f4e9e1", "brightBlack": "#6b5a50", "brightRed": "#ff7a7a", "brightGreen": "#9be3a7", "brightYellow": "#ffdd7a", "brightBlue": "#8cc6ff", "brightMagenta": "#ff9a5f", "brightCyan": "#ffc96b", "brightWhite": "#ffffff" }
Set TypingSpeed 60ms

Hide
Type "export HOME=$(mktemp -d /tmp/hashheater-demo.XXXX) && clear"
Enter
Show

Type "hashheater --sim"
Sleep 400ms
Enter
# Let the fire grow and the chart fill a bit.
Sleep 7s

# Target temperature up
Up
Sleep 500ms
Up
Sleep 1.5s

# "It's actually 21.5 °C"
Type "t"
Sleep 500ms
Type "21.5"
Sleep 600ms
Enter
Sleep 2.5s

# Devices, Sensors
Right
Sleep 2s
Right
Sleep 2s

# Settings: tab bar first, then into the list
Right
Sleep 1.5s
Down
Sleep 700ms
Right
Sleep 500ms
Right
Sleep 900ms
Down
Down
Down
Sleep 700ms
Right
Sleep 1.2s
Escape
Sleep 600ms

# Back to the fire
Type "1"
Sleep 3s
Type "q"
Sleep 500ms
