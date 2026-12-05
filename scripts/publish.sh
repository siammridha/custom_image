#!/bin/sh
# Send built images to the update server (raptor, hawkBit Management API).
# The devices install them by themselves (wyse-init/src/update.rs).
#
#   scripts/publish.sh <host name> [host name ...]
#
# The first host is always the test device (wyse-3040, with a prod image
# of the same build). It goes alone. Only when it reports success do the
# other hosts get their images, all at the same time. If it fails, the
# others get nothing.
#
# For each host:
#   - the device is created in raptor with its update_token (device file)
#     as its TargetToken, if it is not there yet
#   - rootfs.squashfs is uploaded as a software module: name = host,
#     version = the image's version (images/<host>/version)
#   - a distribution set with that module is made and assigned to the device
#   - then it waits (up to 40 min) until the device reports success
#
# Settings: update_admin_url in config/network (the local-network address of
# raptor's web page and API) and config/raptor (username, password). Old
# releases are deleted by raptor itself (keep_releases in its config).
set -eu
cd "$(dirname "$0")/.."
CFG=config
. scripts/config.sh
[ $# -gt 0 ] || { echo "usage: $0 <host name> [host name ...]" >&2; exit 1; }
URL=$(get "$CFG/network" update_admin_url); URL=${URL%/}
[ -n "$URL" ] || { echo "no update_admin_url in $CFG/network" >&2; exit 1; }
[ -f "$CFG/raptor" ] || { echo "no $CFG/raptor (username, password)" >&2; exit 1; }
RU=$(get "$CFG/raptor" username); RP=$(get "$CFG/raptor" password)
[ -n "$RU" ] && [ -n "$RP" ] || { echo "$CFG/raptor: username and password are needed" >&2; exit 1; }

TMP=$(mktemp -d); trap 'rm -rf "$TMP"' EXIT
# The login goes to curl in a file, not on its command line.
printf 'user = "%s:%s"\n' "$RU" "$RP" > "$TMP/auth"; chmod 600 "$TMP/auth"
OUT=$TMP/out
# The web page's certificate is signed by the private root CA.
[ -f "$CFG/private-ca-certificates.crt" ] && printf 'cacert = "%s"\n' "$PWD/$CFG/private-ca-certificates.crt" >> "$TMP/auth"

# api <method> <path> [curl args...]: the reply body on stdout; fails
# (with the reply) on HTTP errors.
api() {
	m=$1 p=$2; shift 2
	code=$(curl -sS -K "$TMP/auth" -X "$m" -o "$OUT" -w '%{http_code}' "$@" "$URL$p") || return 1
	case $code in
		2??) cat "$OUT" ;;
		*) echo "$m $p: HTTP $code $(head -c 300 "$OUT")" >&2; return 1 ;;
	esac
}
json() { api "$1" "$2" -H 'Content-Type: application/json' --data-binary "$3"; }

# Check every host before sending anything.
for H in "$@"; do
	DF=$(device_file "$H")
	I=/home/vscode/wyse-build/images/$H
	[ -f "$I/rootfs.squashfs" ] && [ -f "$I/version" ] ||
		{ echo "no image in $I: build it first (./build.sh $H)" >&2; exit 1; }
	T=$(get "$DF" update_token)
	echo "$T" | grep -qE '^[0-9a-f]{64}$' ||
		{ echo "$DF: no update_token: build the image first (it adds one)" >&2; exit 1; }
done
api GET /rest/v1/targets?limit=1 > /dev/null || { echo "can't log in to $URL" >&2; exit 1; }

# publish <host>: send its image and wait for its result. Every line starts
# with the host name, since the hosts after the first run at the same time.
publish() {
	H=$1 OUT=$TMP/out.$1
	DF=$(device_file "$H")
	I=/home/vscode/wyse-build/images/$H
	V=$(cat "$I/version")
	T=$(get "$DF" update_token)
	echo "$H: version $V"

	# The device, with its token (the token is also set if it changed).
	if curl -sS -K "$TMP/auth" -o /dev/null -w '%{http_code}' "$URL/rest/v1/targets/$H" | grep -q '^200$'; then
		json PUT "/rest/v1/targets/$H" "$(jq -nc --arg t "$T" '{securityToken: $t}')" > /dev/null
	else
		json POST /rest/v1/targets "$(jq -nc --arg h "$H" --arg t "$T" \
			'[{controllerId: $h, name: $h, securityToken: $t}]')" > /dev/null
		echo "$H: device added"
	fi

	# The image as a software module (type os) with one file.
	SM=$(json POST /rest/v1/softwaremodules "$(jq -nc --arg h "$H" --arg v "$V" \
		'[{name: $h, version: $v, type: "os"}]')" | jq -r '.[0].id')
	echo "$H: uploading rootfs.squashfs ($(wc -c < "$I/rootfs.squashfs" | tr -d ' ') bytes)..."
	SHA=$(sha256sum < "$I/rootfs.squashfs" | cut -d' ' -f1)
	GOT=$(api POST "/rest/v1/softwaremodules/$SM/artifacts" -F "file=@$I/rootfs.squashfs;filename=rootfs.squashfs" |
		jq -r '.hashes.sha256')
	[ "$GOT" = "$SHA" ] || { echo "$H: upload: server has sha256 $GOT, expected $SHA" >&2; return 1; }

	# A distribution set with the module, assigned to the device.
	DS=$(json POST /rest/v1/distributionsets "$(jq -nc --arg h "$H" --arg v "$V" --argjson sm "$SM" \
		'[{name: $h, version: $v, type: "os", modules: [{id: $sm}]}]')" | jq -r '.[0].id')
	json POST "/rest/v1/targets/$H/assignedDS" "$(jq -nc --argjson ds "$DS" '[{id: $ds, type: "forced"}]')" > /dev/null
	echo "$H: assigned; waiting for $H to install it (up to 40 min)..."

	end=$(( $(date +%s) + 2400 )); last=
	while :; do
		A=$(api GET "/rest/v1/targets/$H/actions?limit=1&sort=id:DESC" 2>/dev/null | jq -c '.content[0] // {}') || A='{}'
		st=$(echo "$A" | jq -r '.status // ""'); det=$(echo "$A" | jq -r '.detailStatus // ""')
		[ "$st $det" = "$last" ] || { echo "$H: $(date +%I:%M%p) $st $det"; last="$st $det"; }
		# status: pending or finished (the action ended); detailStatus:
		# finished (success), error, canceled, or a step on the way.
		case "$st/$det" in
			finished/finished) break ;;
			finished/*) echo "$H: update failed ($det)." >&2; return 1 ;;
		esac
		[ "$(date +%s)" -lt "$end" ] || { echo "$H: no result in 40 min." >&2; return 1; }
		sleep 20
	done
	echo "$H: running $V"
}

# The first host alone (set -e stops the script if it fails), then the
# others at the same time.
publish "$1"
shift
PIDS=
for H in "$@"; do
	publish "$H" &
	PIDS="$PIDS $!"
done
FAIL=0
for P in $PIDS; do wait "$P" || FAIL=1; done
[ "$FAIL" = 0 ] || { echo "some hosts failed: see above" >&2; exit 1; }
