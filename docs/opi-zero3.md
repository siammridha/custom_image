# Orange Pi Zero 3 print server: lights, problems, notes

How to print and everything about the L130 itself: `epson-l130/README.md`.
How the image is built: "Orange Pi Zero 3" in `CLAUDE.md`.

## Lights on the Pi

| Light | Meaning |
|---|---|
| Red, on | The Pi has power and Linux is running |
| Green, blinking | Wi-Fi is not connected |
| Green, on | Wi-Fi is connected |

## When it does not print

Open `http://<address of the Pi>`: it shows the printer's state and the
number of jobs. "The printer is off or not connected": check that the L130 is
on, and push the USB cable in at both ends. The job starts by itself after
that. The print program's messages are in `/data/log/messages` (`l130-app`).

## Getting the Pi running

| Problem | Cause | Fix |
|---|---|---|
| Wi-Fi driver crashed at the start | The kernel has no sleep support, and the driver stopped its setup because of that | `external/package/uwe5622/0001-*.patch` |
| NetBird did not connect | The setup key was not valid | New key in `config/network` (`netbird_key`) |
| NetBird had 0 peers, updates timed out | The Pi had no access in NetBird | Changed its access in the NetBird dashboard |
| Router did not show the Pi's name | The Pi did not send it | wyse-init sends the host name with DHCP (Pi only) |
| Install over the network broke off | No VPN for 30 min, so the Pi restarted during the install (vpn-guard) | Wrote the SD card instead |
| The lights did nothing | The kernel had no support for them | `linux-opi-zero3.fragment`, `external/patches-opi-zero3/linux/0004-*.patch`, `wyse-init run light` |
| SSH hung during the first start | Not found | Did not come back so far |

Changes made by hand on the running Pi are lost at a restart: only `/data` is
kept. To keep a change, build a new image and send it with
`scripts/publish.sh EPSON-L130-Series`.

## Still to do

- Print from an iPhone.
- Print with Wi-Fi only (LAN cable out). Then take LAN support out.
