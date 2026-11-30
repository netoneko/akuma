# The kiosk's pointer: full screen and in a herdr pane (2026-11-30)

The kiosk compositor (`userspace/graphics/kiosk-rs`, Chromium as its Wayland client) on the yoga7, first full screen
(GRUB entry 8) and then inside one of herdr's panes (entry 9, `overlays/yoga7/rootfs/usr/local/bin/herdr-kiosk`).
Five pointer bugs, found on metal, each fixed and checked there.

## 1. The pointer was dragged back to where the finger landed

**Symptom.** Full screen, the first run on the yoga: the cursor jumped back to an earlier position when a new
stroke started.

**Cause.** `/dev/input/mouse0`'s `MOVE` record is the finger's *absolute* position on the pad. The kiosk applied it
as an absolute pointer position, so every new touch teleported the pointer.

**Fix.** `akuma_touchpad::stroke::Stroke` (anchor on the first `MOVE` after a `LIFT`, then relative deltas, gain
3/2), shared by the console bridge's `MouseEncoder` and the kiosk (`de979ed5`).

## 2. In a herdr pane the kiosk got no pointer at all ("cursor is missing")

**Cause.** herdr turns on mouse reporting, and the console bridge (`akuma-drivers-amd64::touchpad::console_bridge`)
then drains the pad's event queue into herdr's tty. Nothing reached `mouse0`.

**Fix.** `akuma_touchpad::route::Router`: per event, over the `/dev/fb0` owner's region (or with a press that began
there held) motion goes to `mouse0` as a new `ABS` record relative to the region, buttons and wheel as they are;
elsewhere, herdr's report. fbcon publishes the region as two atomics (`fb_region`) so the bridge, which holds the
pad lock, never takes the console lock.

## 3. The kiosk claimed a pane in a tab that was not on screen

**Cause.** herdr restores its last session; the launcher split the first pane listed, which was in a hidden tab, so
the kiosk drew over the visible tab's panes. A tab switch also left the kiosk drawing.

**Fix.** `akuma_fbdev::region::Region::Hidden` (`x == HIDDEN`): the owner keeps the device, the console draws
everywhere. The kiosk asks `tab.get` on its pane's tab every 500 ms and hides or reclaims; the launcher fills the
rightmost pane of the tab on screen.

## 4. The kiosk raced the console bridge for every touchpad event

**Symptom.** With routing in place, clicks meant for herdr still reached Chromium, and the page logged clicks at
`919,510` and `319,510` — the kiosk's *own* relative pointer, clamped at its pane's edge — instead of the routed
position.

**Cause.** A `mouse0` read drained the routed records and then **also popped the pad's queue**, which the bridge
pops too. The kiosk polls eagerly and won nearly every race, so it saw raw finger motion.

**Fix.** While the bridge is on, `mouse0` (read and `poll` readiness) returns only what the bridge routed to it.

## 5. Two cursors when the pointer left the pane

**Cause.** The kiosk kept drawing its cursor at the last position it was given while the console drew its marker.

**Fix.** The router owes the region a `LEAVE` record (`Router::take_leave`) on the first event back on the console's
side; the kiosk hides its cursor until the next `ABS` or relative move.

## Verification

`mouse0` gained `inject move|lift|button|wheel` control lines that push synthetic events into the pad's own queue,
so a test takes the path a finger does. `overlays/kiosk/rootfs/etc/kiosk.inject` (run by `herdr-kiosk`, screenshot
and herdr focus after each batch) throws the pointer into the grid's corner, then moves over the kiosk, clicks,
moves into herdr, clicks, and moves back. Boot 18 on the yoga: cursor at the predicted `(240, 470)`, the page logged
`down 0 240,470`, the cursor vanished over herdr, the click there reached herdr (focus moved back to herdr's pane),
and the cursor came back at `(90, 470)`. Clicking in the kiosk pane focuses it in herdr (`pane.focus`), so keys
follow.

## Still open

- Chromium crashed once (boot 14, ~4 s in, exit 191) and not in the next four runs; no kernel log was kept.
- A real finger and the Super+q / Alt+F4 quit keys need someone at the laptop.

## Background

- `proposals/KIOSK_RS_FRAMEBUFFER.md` (the plan), `docs/archive/AKUMA_YOGA7_TOUCHPAD.md` (the pad)
