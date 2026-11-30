# KIOSK_CTL batches for the click test on file:///root/kiosk.html, one batch per
# debug minute (the session script hands batch N over at minute N+1). Batches
# are separated by lines of `---`.
# minute 2: three left clicks on the button (it changes colour and counts)
move 400 375
click
click
click
---
# minute 3: a right click: Chromium's context menu, an xdg_popup
move 900 650
click right
---
# minute 4: dismiss the menu, follow the link, scroll
move 1500 900
click
move 260 515
click
wheel 2
