# Epson L130 print server

An Orange Pi Zero 3 with an Epson L130 on USB. Macs print to it over the
network. This file has how to use it, and everything we found out about it.

| File | What it is |
|---|---|
| `add-to-mac.sh` | Adds the printer and its settings file to a Mac |
| `L130.ppd` | The settings file for the Mac |
| `a4-test.pdf` | Test page: sizes and margins |

The files the Pi uses are in `external/board/wyse/printer/`. How the image is
built: "Orange Pi Zero 3" in `CLAUDE.md`.

# How to use it

`<address of the Pi>` is `address` in `config/devices/printer`. The Pi has
one address for the LAN cable and another for Wi-Fi.

## Add the printer to a Mac

Needed once per Mac. In Terminal, in this folder:

```
./add-to-mac.sh <address of the Pi>
```

Then quit the app you print from (Cmd+Q) and open it again. (The commands in
the script worked when typed by hand; the script itself has not run on a Mac
yet.)

- The warning "Printer drivers are deprecated" is normal.
- Run it again when `L130.ppd` or the Pi's address changes, or after the
  printer was removed.
- To remove the printer: `lpadmin -x Epson_L130`.

The Mac may start with US Letter. Set "Default paper size" to A4 in System
Settings > Printers & Scanners. This is for all printers on that Mac.

### Without the script (System Settings)

This also works from another network, where the printer does not show up by
itself.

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

The Mac then makes its own settings file. What is missing in it:

| | Mac's own file | `L130.ppd` |
|---|---|---|
| Color, quality, paper type, paper sizes | Yes | Yes |
| Photo presets | Only Matte | Plain, Photo, Glossy, Matte |
| Utility (test page, head cleaning) | No | Yes |

To add `L130.ppd` later, run the script. The Mac can't get this file from the
Pi by itself.

## Print: Scale to Fit or 100%

The L130 leaves 3.2 mm (0.12 inch) white on every side. It has no borderless
printing. Choose the scale in the Mac's print window:

| Scale | Result | Use for |
|---|---|---|
| Scale to Fit | The page is made a little smaller (about 97%), so nothing should be cut | Documents, photos |
| 100% | Real size; the outer 3.2 mm of the page is cut | Passport photos (3.5 x 4.5 cm) |

**Passport photos:** use an A4 page with the photos at 3.5 x 4.5 cm on it, at
least 5 mm from the paper edges. Choose the "Photo on ..." preset for your
paper, A4, and Scale 100%.

**Only part of the photo shows at 100%:** its pixels per inch are wrong. In
Preview: Tools > Adjust Size, turn off "Resample image", set 300
pixels/inch. A photo of 2481 x 3507 pixels is then exactly A4.

The presets set color, quality and paper type, not paper size or scale. The
Mac's preview does not draw the margins.

## Test page

Print `a4-test.pdf` on A4. Its blue border is 3.5 mm wide.

- **100%:** a very thin blue line (0.3 mm) on all four sides. The box is 3.5 x
  4.5 cm, both long lines are 100 mm.
- **Scale to Fit:** the whole blue border on all four sides, with a white edge
  around it.

The numbered lines show how many mm they are from the edge of the page.

## Nozzle check and head cleaning

System Settings > Printers & Scanners > Epson L130 > Options & Supplies >
Utility: "Print Test Page" prints the nozzle check. "Clean Print Heads" uses
ink: use it only when the nozzle check has gaps. Don't turn the printer off
while the power light blinks, then print the nozzle check again.

Without `L130.ppd`, from Terminal, one line at a time:

```
PI=<address of the Pi>
A='\000\000\000\033\001@EJL 1284.4\n@EJL     \n\033@'
B='\033@\033(R\010\000\000REMOTE1'
C='VI\002\000\000\000NC\002\000\000\020NC\002\000\000\000'
D='\033\000\000\000\033\000\f\033\000\033\000'
printf "$A$B$C$D" > ~/nozzle
lp -h $PI:631 -d EPSON_L130_Series -o raw ~/nozzle
```

Head cleaning: the same, with this `C`:

```
C='CH\002\000\000\000'
printf "$A$B$C$D" > ~/clean
lp -h $PI:631 -d EPSON_L130_Series -o raw ~/clean
```

Without the Mac (not tried): turn the printer off, hold the paper button,
press the power button, let go when it starts printing.

## Ink

The L130 has no ink sensor. Look at the tanks; refill at the lower line.

## Lights on the Pi

| Light | Meaning |
|---|---|
| Red, on | The Pi has power and Linux is running |
| Green, blinking | Wi-Fi is not connected |
| Green, on | Wi-Fi is connected |

## When it does not print

| What you see | What to do |
|---|---|
| "Waiting for printer to become available" | The Pi does not see the L130 on USB. Check that it is on, and push the USB cable in at both ends. The job starts by itself after that |
| "Unable to communicate with the printer at this time" when adding it | Protocol must be IPP, not AirPrint, and the Queue as above |
| "Stopped on server" | A program on the Pi failed. Look in `/data/log/messages` on the Pi |
| `http://<Pi>:631` says "Not Found" | Normal: the image has no CUPS web pages |
| "Unable to open PPD" | `lpadmin -P` was run from another folder. Use the script |
| `lpadmin` does nothing or gives errors after pasting | The long line was split when pasted. Use the script |

# How it works

The L130 can't read a PDF or a photo. It only understands Epson's commands
for where each ink dot goes. The Pi makes these:

1. The Mac sends the page as a picture (AirPrint's URF format).
2. CUPS on the Pi runs its filters: `rastertopdf`, `pdftopdf`, `pdftoraster`.
3. `rastertogutenprint` (Gutenprint 5.3.5) cuts off the margins and makes the
   printer's commands.
4. The commands go to the L130 over USB.

A printer with AirPrint, such as the ET-2750, does all this inside.

# Findings

## The L130 has no borderless printing

We tried it for a long time. The page was always about 2 to 4 mm too far
right, and cut off there. What we checked:

- **Epson's user guide** never mentions borderless for the L130. It gives a
  margin of 3 mm.
- **Epson's Windows driver** (`L130_STD_WW_212000_W64.exe`, unpacked and read)
  has no borderless setting for the L130. Its A4 margin value is 30, which we
  read as 3.0 mm. Its position offsets are 0.
- **The old print server** had a paper size called "A4 borderless", but the
  driver's borderless setting was off. It made the page 97% wide, so a
  passport photo came out about 34 x 44.5 mm.
- **The Pi's filters** put the page exactly at the edge. They do not shift it.

The start position sent to the printer (Gutenprint's own is -80), with
borderless on:

| Value | Result on paper |
|---|---|
| Gutenprint's own | About 4 mm too far right |
| -96 | Same shift, and also a shift at the bottom. The printer seems to ignore this value |
| -80, with the page start at 0 | Better, but still about 2 mm too far right |

With borderless off, the shift was gone or at most about 1 mm. The paper
also goes in a little crooked, so sheets can differ by about 1 mm. No position
correction is used now: borderless is off and the offset is 0.

On December 26, 2026 we tested the printer without the driver. We made our own
test pages of black lines and sent them straight to its USB port, without CUPS
and Gutenprint. Only the setup commands (borderless on) were copied from a
Gutenprint job:

| Test | Result on paper |
|---|---|
| Lines from the left edge, through CUPS (raw) | White space on the left. The line at the very top of the paper was missing |
| Same file, straight to USB | Exactly the same, so CUPS is not the cause |
| `FP` (start point past the paper's edge) 0 instead of -80 | Exactly the same: the printer ignores `FP` |
| Start positions 0, -30, -60 and -90 | All four lines start at the same place: the printer does not go left of 0 |

So the limit is in the printer, not in Gutenprint or CUPS, and our own driver
could not add borderless. Not tested: a wider paper size in the setup commands
(`ESC ( S`), and the right and bottom edges.

Paper goes against the right side of the feeder, with the left guide touching
it.

## Margins

| Side | Gutenprint (the Pi) | `L130.ppd` (the Mac) | Epson's guide |
|---|---|---|---|
| Left, right, bottom | 3.2 mm (9 points) | 3.2 mm | 3.0 mm |
| Top | 0 | 3.2 mm | 3.0 mm |

- Gutenprint only takes whole points (1/72 inch): 8 is 2.8 mm, past Epson's
  limit, so it uses 9.
- The Mac's file must have the real margins. With 0 there, "Scale to Fit" did
  not shrink the page, and the Pi cut the edges.
- A top margin set in Gutenprint moves the page down instead of cutting it (a
  bug in `rastertogutenprint`). We left it at 0; the Mac's file has the top
  margin.

## Size

The Pi made every page smaller to fit the margins, so photos had the wrong
size (a 35 x 45 mm photo on 4x6 paper came out 32.8 x 44.1 mm). Fix in
`l130.ppd`: `*DefaultStpiShrinkOutput: Crop` (was `Shrink`). This and the
colors are the only settings we changed from Gutenprint's defaults for
printing. Now only the Mac's scale changes the size.

## Color

1. **Pictures came out black and white.** The default on the Pi was gray:

   | File | Before | Now |
   |---|---|---|
   | `l130.ppd` | `*DefaultColorModel: Gray` | `*DefaultColorModel: RGB` |
   | `printers.conf` | `Option print-color-mode monochrome` | `Option print-color-mode color` |

2. **The Mac's print window had no color setting.** `L130.ppd` now has the
   same form as the file the Mac makes for an AirPrint printer (`ColorModel`:
   Color, Grayscale), plus the Utility commands. The window then looks like
   the ET-2750's.

## Photos did not print

| Problem | Cause | Fix |
|---|---|---|
| "gziptoany not available" | The Mac sends photos packed, and the program that unpacks them was not in the image | Added to the list in `post-build-opi-zero3.sh` |
| `rastertopdf` crashed on every color picture | A bug in cups-filters: it used memory it had already freed | `external/patches-opi-zero3/cups-filters/0001-*.patch` |

## Nozzle check printed two blank sheets

Gutenprint's `commandtoepson` left out the start bytes (`A` above) and
`NC 0 10`. Fix: `external/package/gutenprint-l130/0001-*.patch` sends the same
bytes as Gutenprint's `escputil`. After it, "Print Test Page" worked.

## Epson's own Linux driver

`epson-inkjet-printer-201401w` lists the L130, but it is only for Intel and
AMD computers. The Pi has an ARM chip, so it uses Gutenprint.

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

# Status

Works: LAN, Wi-Fi connects, host name, NetBird, SSH, printing over USB,
color photos, real size at 100%, "Print Test Page", updates through raptor.

Still to do:
- Test page with Scale to Fit.
- "Clean Print Heads".
- Look at the lights on the Pi.
- Print from an iPhone.
- Print with Wi-Fi only (LAN cable out). Then take LAN support out.
- Tailscale: log in once and save its state (`CLAUDE.md`).
