# KIOSK_CTL batches for the click test on file:///root/kiosk.html, one batch per
# debug minute (the session script hands batch N over at minute N+1). Batches
# are separated by lines of `---`. The page's targets are at fixed positions
# (overlays/kiosk/rootfs/root/kiosk.html).
# minute 2: three left clicks on the button (it changes colour and counts)
move 400 375
click
click
click
---
# minute 3: the link, on its own (the page logs "navigated #linked")
move 260 515
click
---
# minute 4: open the <select>: Chromium's dropdown is an xdg_popup
move 300 625
click
---
# minute 5: pick the third option in the dropdown (below the select), then scroll
move 300 745
click
wheel 2
---
# minute 6: a right click (a context menu, if --kiosk allows one)
move 900 650
click right
