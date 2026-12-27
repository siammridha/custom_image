# Orange Pi Zero 3 print server: lights, problems, notes

How to print and everything about the L130 itself: `epson-l130/README.md`.
How the image is built: "Orange Pi Zero 3" in `CLAUDE.md`.

## Lights on the Pi

| Light | Meaning |
|---|---|
| Red, blinking | Wi-Fi is not connected |
| Red and green, blinking | The Wi-Fi setup network is on (below) |
| Green, on, flickers with data | Wi-Fi is connected |

## Wi-Fi setup

When the Pi has no Wi-Fi (none saved, not found, or lost), it makes its own
network `EPSON-L130-Setup`:

1. Join it with a phone. The password is `wifi_setup_password` in the Pi's
   device file (`config/devices/<name>`, made by the build).
2. The setup page opens by itself. If not, open `http://192.168.4.1`.
3. Choose the Wi-Fi and type its password. The page says when it is connected;
   the setup network then goes off.

- The chosen Wi-Fi is saved in `/data/wifi.conf`. The image has no Wi-Fi name or
  password, so a newly written SD card starts with the setup network.
- The Pi does not go back to the old Wi-Fi by itself while the setup network is
  on. Restart it to try again.
- The setup page is only on `192.168.4.1`. The printer's page stays on at the
  LAN and Wi-Fi addresses, also during setup.
- The printer's page has "Network": what the Pi is connected to, "Change
  Wi-Fi" (no setup network needed) and "Reset Wi-Fi" (forgets the Wi-Fi and
  starts the setup network).
- Only 2.4 GHz networks show in the list.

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
| A second Wi-Fi interface stopped the system | The driver took a lock twice | `external/package/uwe5622/0002-*.patch` |
| SSH hung during the first start | Not found | Did not come back so far |

Changes made by hand on the running Pi are lost at a restart: only `/data` is
kept. To keep a change, build a new image and send it with
`scripts/publish.sh EPSON-L130-Series`.

## Still to do

- Print from an iPhone.
- 5 GHz Wi-Fi: the driver finds no 5 GHz networks.
- Print with Wi-Fi only (LAN cable out). Then take LAN support out.
