#!/bin/sh
# Add the Epson L130 to this Mac, with its settings file (L130.ppd).
# Run it again to update the settings file or the address.
#
#   epson-l130/add-to-mac.sh <address of the Pi>
set -eu
PI=${1:?usage: $0 <address of the Pi>}
[ "$(uname)" = Darwin ] || { echo "Run this on the Mac." >&2; exit 1; }
cd "$(dirname "$0")"
# lpadmin warns that printer drivers are deprecated: that is normal.
lpadmin -p Epson_L130 -E -v "ipp://$PI/printers/EPSON_L130_Series" -P "$PWD/L130.ppd"
echo "Added Epson_L130. Quit the app you print from (Cmd+Q) and open it again."
