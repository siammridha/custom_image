# Epson L130 on the Orange Pi Zero 3

How to use the printer from a Mac, how the color problem was fixed, and what
was done to get the Pi running.

Run the commands in Terminal on the Mac, one line at a time. Set the Pi's address
first (`address` in `config/devices/printer`), in the same window:

```
PI=<address of the Pi>
```

## Add the printer to the Mac (System Settings)

Works from another network too, where the printer does not show up by itself.

1. Open System Settings > Printers & Scanners > Add Printer, Scanner, or Fax…
2. Click the IP tab (the globe) and fill in:

   | Field | Value |
   |---|---|
   | Address | the Pi's address |
   | Protocol | Internet Printing Protocol – IPP |
   | Queue | `printers/EPSON_L130_Series` (no `/` at the start) |
   | Name | `Epson L130` |
   | Use | AirPrint |

3. Click Add.

With the protocol AirPrint it did not work: "Unable to communicate with the
printer at this time". The Mac then asked for `/`, and the Pi only answers on
`/printers/EPSON_L130_Series`.

## Add the settings file (Utility and photo presets)

Needed once per Mac. The Mac keeps its own copy, also after a restart. Do it
again only if the printer was removed and added again, or the file changed.
The Mac can't get this file from the Pi by itself.

| | Without the file | With the file |
|---|---|---|
| Color, quality, paper type | Yes | Yes |
| Photo presets | Only Matte | Plain, Photo, Glossy, Matte |
| Utility (test page, head cleaning) | No | Yes |

1. Copy `external/board/wyse/printer/l130-mac.ppd` to the Mac (AirDrop, USB
   stick or shared folder).
2. In Terminal, go to the folder with the file.
3. If the printer was added in System Settings with the name `Epson L130`:

   ```
   lpadmin -p Epson_L130 -P l130-mac.ppd
   ```

   If it was not added yet, this adds it with the file:

   ```
   U=ipp://$PI/printers/EPSON_L130_Series
   lpadmin -p Epson_L130 -E -v $U -P l130-mac.ppd
   ```

4. Quit the app you print from (Cmd+Q) and open it again.

The warning "Printer drivers are deprecated" is normal. The Mac shows driver
version 1.0. To remove the printer: `lpadmin -x Epson_L130`.

Utility is in System Settings > Printers & Scanners > Epson L130 > Options &
Supplies.

The presets set color, quality and paper type, not paper size or scale. The
Mac may start with US Letter: set "Default paper size" to A4 in Printers &
Scanners.

## Size: Scale to Fit or 100%

The L130 can't print without margins (borderless). It leaves 3.2 mm (0.12
inch) white on every side. Choose the scale in the Mac's print window:

| Scale | Result | Use for |
|---|---|---|
| Scale to Fit | The page is made a little smaller (about 97%), so nothing should be cut | Documents, photos |
| 100% | Real size; the outer 3.2 mm of the page is cut | Passport photos (3.5 x 4.5 cm) |

Tested: at 100%, a 3.5 x 4.5 cm box came out about that size.

If only part of a photo shows at 100%, its pixels per inch are wrong. In
Preview: Tools > Adjust Size, turn off "Resample image", set 300
pixels/inch. A photo of 2481 x 3507 pixels is then exactly A4.

## Color: what was wrong and the fix

There were two problems.

1. **Pictures came out black and white.** The default on the Pi was black and
   white in two files in `external/board/wyse/printer/`:

   | File | Before | Now |
   |---|---|---|
   | `l130.ppd` | `*DefaultColorModel: Gray` | `*DefaultColorModel: RGB` |
   | `printers.conf` | `Option print-color-mode monochrome` | `Option print-color-mode color` |

2. **The Mac's print window had no color setting.** The first Mac file called
   it `print-color-mode` (choices `color` and `monochrome`), a name the Pi's
   CUPS also understands. Tested with the Pi's `pdftoraster`: `color` gives
   RGB, `monochrome` gives gray. The file used now has Apple's own form, with
   `ColorModel` (Color, Grayscale).

To print a photo: choose the "Photo on ..." preset for your paper, the right
paper size, and the scale (above).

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
| "gziptoany" error when printing | The program was not in the image | Added to the list in `post-build-opi-zero3.sh` |
| Color photos stopped with an error | `rastertopdf` used memory it had already freed | `external/patches-opi-zero3/cups-filters/0001-*.patch` |
| The green light did nothing | The kernel had no support for the lights | Turned on in `linux-opi-zero3.fragment`; `wyse-init run light` |

The green light blinks until Wi-Fi is connected, then stays on. The red light
is on when the Pi has power.

Working on the Pi: LAN, Wi-Fi connects, host name, NetBird connects, SSH,
CUPS, printing over USB, updates through raptor.

Still to do:
- Test with Wi-Fi only (LAN cable out). The Pi's address is then a different
  one: run the `lpadmin` command again with the new `PI`.
- Tailscale: log in once and save its state (`CLAUDE.md`).
- Print from an iPhone.
- Confirm Scale to Fit with a test page, and the head cleaning.
