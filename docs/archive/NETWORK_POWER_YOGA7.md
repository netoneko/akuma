# What network traffic costs on battery (yoga7)

2026-12-28, kernel of e90d0723, charger out, 96 % charge, keyboard untouched, MT7925 on HT20, `fclk_max=1000 dcfclk_min=960`. Phases of 40 s in the order of the table, twice, run on the machine itself with no ssh session open. Read from
`/proc/power` every 2 s; the first 16 s of each phase are left out because the battery's own figure lags. `tcpbench` to a workstation on the same access point.

| | battery, W (first, second pass) | package, W | rate |
|---|---|---|---|
| idle | 5.21, 5.25, 5.58; after local traffic 8.6 falling to 5.65 | 2.85; 4.1 after local traffic | |
| download | 5.50; second pass not comparable | 2.86 | 10.8 MB/s |
| upload | 6.61, 7.40 (falling) | 2.86 | 9.5-9.7 MB/s |
| local, over 127.0.0.1 | 10.41, 8.84 | 7.67, 5.69 | 715, 544 MB/s |

- **Wifi traffic costs the radio, not the processor**: about 0.3 W to receive and 1.2 W to send, 0.03 and 0.13 J a megabyte. The package figure does not move, and the share of time with all cores idle stays at 77-80 %.
- The download's figure is low by up to a half: the sender stopped after 30 of the 40 s. The panel went from 30 % to 10 % during the first upload, which lowers everything after it by an amount not measured.
- **After the first local run the package stayed at 4.1 W for about 100 s** with the cores as idle as before, then fell back to 2.86 W. After the second run it did not. Cause not looked for; a fabric or memory clock is the first suspect.
- All cores idle for only 77 % of an idle second: the wifi driver's 2 ms poll and the 10 ms timers. A network interrupt (`FUTURE_WORK.md` NT4) would remove both.
