# The Orange Pi's own part of post-build.sh, which runs it (not a program):
# Wi-Fi, the printer, and only the files these use. $T, $B, $NET, $H and get
# come from post-build.sh.

# Startup: no Alpine apps; Wi-Fi, its address, cupsd and Avahi instead.
sed -i -e '/^# The Alpine subsystem/,/run apps$/d' -e '/stop-apps$/d' "$T/etc/inittab"
cat >> "$T/etc/inittab" <<'INITTAB'

# Wi-Fi and printing.
::respawn:/sbin/wyse-init run wifi
::respawn:/sbin/wyse-init run dhcp
::respawn:/sbin/wyse-init run light
::respawn:/sbin/wyse-init run cupsd
::respawn:/sbin/wyse-init run avahi
INITTAB

# Development builds: the whole boot is logged on the SD card. No reboot after
# a driver crash (oops), so that it gets into the log. printer-log writes once a
# minute if the printer is on USB.
rm -f "$T/sbin/bootlog" "$T/sbin/printer-log"
if [ -s "$BASE_DIR/busybox-build.fragment" ]; then
	install -m 755 "$B/bootlog-opi-zero3" "$T/sbin/bootlog"
	install -m 755 "$B/printer-log-opi-zero3" "$T/sbin/printer-log"
	echo '::respawn:/sbin/printer-log' >> "$T/etc/inittab"
	sed -i 's|^::sysinit:/sbin/wyse-init boot$|null::sysinit:/sbin/bootlog\n&|' "$T/etc/inittab"
	sed -i 's/ oops=panic softlockup_panic=1//' "$T/boot/grub.cfg"
fi

# Wi-Fi: name, password and country from config/network, readable only by
# root. The name is written in hex: it can have any character.
SSID=$(get "$NET" wifi_name); PSK=$(get "$NET" wifi_password); CC=$(get "$NET" wifi_country)
if [ -n "$SSID" ]; then
	[ ${#PSK} -ge 8 ] && [ ${#PSK} -le 63 ] || { echo "$NET: wifi_password must have 8 to 63 characters"; exit 1; }
	echo "$CC" | grep -qE '^[A-Z][A-Z]$' || { echo "$NET: wifi_country must be two capital letters, like US"; exit 1; }
else
	echo "Warning: no wifi_name in $NET: the device will not connect to anything"
fi
rm -f "$T/etc/wpa_supplicant.conf"
(umask 077; {
	[ -z "$SSID" ] || cat <<-WPA
	country=$CC
	network={
		ssid=$(printf %s "$SSID" | od -An -v -tx1 | tr -d ' \n')
		scan_ssid=1
		key_mgmt=WPA-PSK
		psk="$PSK"
	}
	WPA
} > "$T/etc/wpa_supplicant.conf")
# Driver option as in Armbian: with power saving on, the Wi-Fi drops out.
mkdir -p "$T/etc/modprobe.d"
echo 'options sprdwl_ng disable_powersave=1' > "$T/etc/modprobe.d/wifi.conf"

# The printer (printer/). Its UUID is made from the host name, so it is the
# same in every image and phones keep knowing it.
U=$(printf 'wyse-printer-%s' "$H" | sha256sum | sed 's/^\(.\{8\}\)\(.\{4\}\).\(.\{3\}\).\(.\{3\}\)\(.\{12\}\).*/\1-\2-5\3-8\4-\5/')
rm -rf "$T/etc/cups" "$T/etc/avahi"
mkdir -p "$T/etc/cups/ppd" "$T/etc/avahi/services"
cp "$B/printer/cupsd.conf" "$B/printer/cups-files.conf" "$T/etc/cups/"
cp "$B/printer/l130.ppd" "$T/etc/cups/ppd/EPSON_L130_Series.ppd"
sed "s/@UUID@/$U/" "$B/printer/printers.conf" > "$T/etc/cups/printers.conf"
cp "$B/printer/avahi-daemon.conf" "$T/etc/avahi/"
sed "s/@UUID@/$U/" "$B/printer/printer.service" > "$T/etc/avahi/services/printer.service"

# keep <folder> <file> ...: delete everything else in the folder.
keep() {
	d=$T/$1; shift
	for f in "$d"/*; do
		[ -e "$f" ] || [ -L "$f" ] || continue
		case " $* " in *" ${f##*/} "*) ;; *) rm -rf "$f" ;; esac
	done
	for f; do [ -e "$d/$f" ] || { echo "missing: $d/$f"; exit 1; }; done
}
keep usr/lib/cups filter backend daemon
keep usr/lib/cups/filter commandtoepson gziptoany imagetopdf pdftopdf pdftoraster \
	rastertogutenprint.5.3 rastertopdf texttopdf
keep usr/lib/cups/backend usb
keep usr/lib/cups/daemon cups-exec
keep usr/share/cups charsets mime usb
cp "$B/printer/printer.convs" "$T/usr/share/cups/mime/"
keep usr/share/cups/mime mime.types cupsfilters.types printer.convs
# cupsd runs a backend as root only if no one else may run it. The printer's
# USB device belongs to root.
chmod 0700 "$T/usr/lib/cups/backend/usb"

# Groups cupsd looks up (post-build.sh keeps only tty; Buildroot adds the
# packages' users lp and avahi after this script).
echo 'root:x:0:' >> "$T/etc/group"

# Only the programs the device uses. lpstat, lp and cancel: to look at the
# queue over SSH; cupsaccept is also cupsenable and cupsdisable (after a
# paper jam). BusyBox's links stay (post-build.sh).
for f in "$T"/usr/bin/* "$T"/usr/sbin/*; do
	case $(readlink "$f") in */busybox) continue ;; esac
	case ${f##*/} in
		netbird|tailscale|tailscaled|lpstat|lp|cancel) ;;
		cupsd|cupsaccept|cupsenable|cupsdisable|avahi-daemon) ;;
		wpa_supplicant|dropbear|wyse-wipe-data) ;;
		*) rm -f "$f" ;;
	esac
done

# Fonts: Fontconfig's rules that stand-in fonts need (Arial and Helvetica are
# drawn with Liberation Sans, "monospace" with Liberation Mono), as files in
# place of links.
FC=$T/etc/fonts/conf.d
for f in 30-metric-aliases.conf 45-latin.conf 60-latin.conf; do
	[ ! -L "$FC/$f" ] || { cp -L "$T/usr/share/fontconfig/conf.avail/$f" "$FC/$f.new"; mv "$FC/$f.new" "$FC/$f"; }
done
keep etc/fonts/conf.d 30-metric-aliases.conf 45-latin.conf 60-latin.conf

# Data and folders nothing here reads.
keep usr/share cups fonts gutenprint
keep usr/share/cups/usb org.cups.usb-quirks
keep usr/share/cups/charsets pdf.utf-8 pdf.utf-8.simple
keep etc/avahi avahi-daemon.conf services
rm -rf "$T/usr/lib/avahi" "$T/usr/lib/gio" "$T/usr/lib/cmake" "$T/etc/libnl" \
	"$T"/usr/lib/*.py "$T/usr/include"

# Libraries no program loads: look at what every program and library asks
# for (NEEDED), delete the libraries no one asks for, and repeat until
# nothing changes. libc.so is musl itself.
RE=$(ls "$HOST_DIR"/bin/aarch64-*-linux-musl-readelf | head -1)
while :; do
	NEED=$(find "$T/bin" "$T/sbin" "$T/usr/bin" "$T/usr/sbin" "$T/lib" "$T/usr/lib" \
		-type f ! -name '*.ko' -exec "$RE" -d {} + 2>/dev/null |
		sed -n 's/.*(NEEDED).*\[\(.*\)\]/\1/p' | sort -u)
	GONE=
	for f in "$T"/lib/*.so* "$T"/usr/lib/*.so*; do
		[ -f "$f" ] && [ ! -L "$f" ] && [ "${f##*/}" != libc.so ] || continue
		SO=$("$RE" -d "$f" | sed -n 's/.*(SONAME).*\[\(.*\)\]/\1/p')
		echo "$NEED" | grep -qxF "${SO:-${f##*/}}" || { rm -f "$f"; GONE=1; }
	done
	[ -n "$GONE" ] || break
done
for f in "$T"/lib/*.so* "$T"/usr/lib/*.so*; do
	[ ! -L "$f" ] || [ -e "$f" ] || rm -f "$f"
done
