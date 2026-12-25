# Epson L130 on the Orange Pi Zero 3

How to use the printer from a Mac, how the color problem was fixed, and what
was done to get the Pi running.

Run the commands in Terminal on the Mac, one line at a time. Set the Pi's address
first (`address` in `config/devices/printer`), in the same window:

```
PI=<address of the Pi>
```

## Add the printer to the Mac

From the project folder:

```
P=external/board/wyse/printer/l130-mac.ppd
U=ipp://$PI:631/printers/EPSON_L130_Series
lpadmin -p Epson_L130_Pi -D "Epson L130 (Pi)" -E -v $U -P $P
```

If the printer was added before, the same command changes it. To remove it:
`lpadmin -x Epson_L130_Pi`.

On a Mac without the project folder: copy `l130-mac.ppd` to it, and set `P` to
where the file is.

Quit the app you print from (Cmd+Q) and open it again. In the print window,
choose Epson L130 (Pi) and open **Printer Options**. The settings are there:
color, media type, print quality, resolution, borderless, image type.

The warning "Printer drivers are deprecated" is normal.

Check that the Mac has the color setting:

```
lpoptions -p Epson_L130_Pi -l | grep color-mode
```

It prints `print-color-mode/Color or Black and White: monochrome *color`.

`l130-mac.ppd` is `l130.ppd` with these changes: no driver programs (the Mac
sends the PDF, the Pi has the driver), and `ColorModel` is named
`print-color-mode`. After changing `l130.ppd`, change it too.

## Color: what was wrong and the fix

There were two problems.

1. **Pictures came out black and white.** The default on the Pi was black and
   white in two files in `external/board/wyse/printer/`:

   | File | Before | Now |
   |---|---|---|
   | `l130.ppd` | `*DefaultColorModel: Gray` | `*DefaultColorModel: RGB` |
   | `printers.conf` | `Option print-color-mode monochrome` | `Option print-color-mode color` |

   The running Pi was changed too, but it forgets that at a restart. The fix
   stays only with an image built after this change.
2. **The Mac's print window had no color setting.** The Mac's file now calls
   it `print-color-mode` (choices `color` and `monochrome`), a name the Pi's
   CUPS also understands. Tested with the Pi's `pdftoraster`: `color` gives
   RGB, `monochrome` gives gray.

To print a photo: Color, your paper type, Print Quality Photo, Image Type
Photograph, and the right Paper Size. Save them under Presets.

## Nozzle check

Make the file (once):

```
A='\000\000\000\033\001@EJL 1284.4\n@EJL     \n\033@'
B='\033@\033(R\010\000\000REMOTE1'
C='VI\002\000\000\000NC\002\000\000\020NC\002\000\000\000'
D='\033\000\000\000\033\000\f\033\000\033\000'
printf "$A$B$C$D" > ~/nozzle
```

Print it:

```
lp -h $PI:631 -d EPSON_L130_Series -o raw ~/nozzle
```

Without the Mac (not tried): turn the printer off, hold the paper button,
press the power button, let go when it starts printing.

## Head cleaning

Uses ink: only when the nozzle check has gaps. Use `A`, `B` and `D` from
above:

```
C='CH\002\000\000\000'
printf "$A$B$C$D" > ~/clean
lp -h $PI:631 -d EPSON_L130_Series -o raw ~/clean
```

Don't turn the printer off while the power light blinks. Then print the
nozzle check again.

## Ink

The L130 has no ink sensor. Look at the tanks; refill at the lower line.

## What worked and what did not

| Tried | Result |
|---|---|
| Nozzle check file above, sent with `-o raw` | Worked |
| `#CUPS-COMMAND` file with `PrintSelfTestPage` | Did not work: two blank sheets. The Pi's `commandtoepson` sends only `NC 0 0`, without `NC 0 10` (hex) and the start bytes (`A`) |
| `#CUPS-COMMAND` file with `Clean` | Not tried. Same program, so it may not work |
| Head cleaning file above | Result not known yet. Same bytes as Gutenprint's `escputil` |
| Color setting named `ColorModel` in the Mac's file | Not seen in the print window (Printer Options may not have been open) |
| Color setting named `print-color-mode` | Worked: shown under Printer Options |
| `lpadmin -P` with a relative path, run from the home folder | Did not work: "Unable to open PPD". Run it from the project folder |
| Long one-line commands pasted into Terminal | Did not work: line breaks got into them. Keep commands short |
| `http://<Pi>:631` in a browser | "Not Found". Normal: the image has no CUPS web pages |

## Getting the Pi running

| Problem | Cause | Fix |
|---|---|---|
| Wi-Fi driver crashed at the start | The kernel has no sleep support, and the driver stopped its setup because of that | `external/package/uwe5622/0001-wifi-without-kernel-sleep-support.patch` |
| NetBird did not connect | The setup key was not valid | New key in `config/network` (`netbird_key`) |
| Router did not show the Pi's name | The Pi did not send it | wyse-init sends the host name with DHCP (Pi only) |
| Install over the network broke off | No VPN for 30 min, so the Pi restarted during the install (vpn-guard) | Wrote the SD card instead |
| SSH hung during the first start | Not found | Did not come back so far |

Working on the Pi: LAN, Wi-Fi connects, host name, NetBird connects, SSH,
CUPS, printing over USB.

Still to do:
- Build a new image with the color fix and install it.
- Test with Wi-Fi only (LAN cable out). The Pi's address is then a different
  one: run the `lpadmin` command again with the new `PI`.
- Tailscale: log in once and save its state (`CLAUDE.md`).
- NetBird shows 0 peers: check the groups of `printer` in the dashboard.
- Confirm that a color picture and the head cleaning come out right.
