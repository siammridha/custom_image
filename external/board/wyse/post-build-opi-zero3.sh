# The Orange Pi's own part of post-build.sh, which runs it (not a program):
# Wi-Fi, the printer, and only the files these use. $T, $B, $NET, $H and get
# come from post-build.sh.

# Startup: no Alpine apps; Wi-Fi, its address, the print server and Avahi instead.
sed -i -e '/^# The Alpine subsystem/,/run apps$/d' -e '/stop-apps$/d' "$T/etc/inittab"
cat >> "$T/etc/inittab" <<'INITTAB'

# Wi-Fi and printing.
::respawn:/sbin/wyse-init run wifi
::respawn:/sbin/wyse-init run dhcp
::respawn:/sbin/wyse-init run light
::respawn:/sbin/wyse-init run printer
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

# The printer. Its UUID is made from the host name, so it is the same in every
# image, and Macs and phones keep knowing it. The print server
# (epson-l130/printer-app) is started by wyse-init, Avahi announces it.
U=$(printf 'wyse-printer-%s' "$H" | sha256sum | sed 's/^\(.\{8\}\)\(.\{4\}\).\(.\{3\}\).\(.\{3\}\)\(.\{12\}\).*/\1-\2-5\3-8\4-\5/')
echo "$U" > "$T/etc/wyse/printer.uuid"
rm -rf "$T/etc/avahi"
mkdir -p "$T/etc/avahi/services"
cp "$B/printer/avahi-daemon.conf" "$T/etc/avahi/"
sed -e "s/@UUID@/$U/" -e "s/@HOST@/$H/" "$B/printer/printer.service" > "$T/etc/avahi/services/printer.service"
# Linked to the image's libgutenprint and musl (Rust's default is one static
# file; Gutenprint loads its driver files, which a static program can't).
PA=$B/../../../epson-l130/printer-app
CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=$HOST_DIR/bin/aarch64-buildroot-linux-musl-gcc \
RUSTFLAGS="-L $STAGING_DIR/usr/lib -C target-feature=-crt-static" \
	cargo build -q --release --target $ARCH-unknown-linux-musl \
	--manifest-path "$PA/Cargo.toml" --target-dir "$BUILD_DIR/l130-app"
install -m 0755 "$BUILD_DIR/l130-app/$ARCH-unknown-linux-musl/release/l130-app" "$T/usr/sbin/l130-app"

# keep <folder> <file> ...: delete everything else in the folder.
keep() {
	d=$T/$1; shift
	for f in "$d"/*; do
		[ -e "$f" ] || [ -L "$f" ] || continue
		case " $* " in *" ${f##*/} "*) ;; *) rm -rf "$f" ;; esac
	done
	for f; do [ -e "$d/$f" ] || { echo "missing: $d/$f"; exit 1; }; done
}

# Only the programs the device uses. BusyBox's links stay (post-build.sh).
for f in "$T"/usr/bin/* "$T"/usr/sbin/*; do
	case $(readlink "$f") in */busybox) continue ;; esac
	case ${f##*/} in
		netbird|tailscale|tailscaled) ;;
		l130-app|avahi-daemon) ;;
		wpa_supplicant|dropbear|wyse-wipe-data) ;;
		*) rm -f "$f" ;;
	esac
done

# Data and folders nothing here reads.
keep usr/share gutenprint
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
