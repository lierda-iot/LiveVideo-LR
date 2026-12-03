#!/bin/sh

set -eu

usage() {
    echo "usage: sudo $0 tx|rx" >&2
    exit 2
}

[ "$#" -eq 1 ] || usage
ROLE=$1
case "$ROLE" in
    tx|rx) ;;
    *) usage ;;
esac

[ "$(id -u)" -eq 0 ] || {
    echo "error: run this installer with sudo" >&2
    exit 1
}

SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
PROJECT_DIR=$(CDPATH= cd -- "$SCRIPT_DIR/.." && pwd)
BINARY=${LR2021_BINARY:-"$PROJECT_DIR/target/release/lr2021-tool"}
SERVICE="lr2021-video-$ROLE"
CONFIG="/etc/default/$SERVICE"

[ -x "$BINARY" ] || {
    echo "error: release binary not found: $BINARY" >&2
    echo "build it first with: cargo build --release --locked" >&2
    exit 1
}

if [ ! -e "$CONFIG" ]; then
    case "${FREQUENCY_HZ:-}" in
        [89][0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9])
            if [ "$FREQUENCY_HZ" -lt 850000000 ] || [ "$FREQUENCY_HZ" -gt 940000000 ]; then
                echo "error: FREQUENCY_HZ must be between 850000000 and 940000000" >&2
                exit 2
            fi
            ;;
        *)
            echo "error: set FREQUENCY_HZ to the operating frequency in Hz for first install" >&2
            exit 2
            ;;
    esac
    TEMP_CONFIG=$(mktemp "$CONFIG.XXXXXX")
    trap 'rm -f "$TEMP_CONFIG"' 0
    sed "s/^FREQUENCY_HZ=$/FREQUENCY_HZ=$FREQUENCY_HZ/" \
        "$SCRIPT_DIR/systemd/$SERVICE.default" > "$TEMP_CONFIG"
    chmod 0644 "$TEMP_CONFIG"
    if ! ln "$TEMP_CONFIG" "$CONFIG" && [ ! -e "$CONFIG" ]; then
        exit 1
    fi
fi

install -D -m 0755 "$BINARY" /usr/local/bin/lr2021-tool
install -D -m 0755 "$SCRIPT_DIR/video-$ROLE.sh" "/usr/local/libexec/lr2021/video-$ROLE.sh"
install -D -m 0644 "$SCRIPT_DIR/systemd/$SERVICE.service" "/etc/systemd/system/$SERVICE.service"

systemctl daemon-reload
systemctl enable --now "$SERVICE.service"
echo "installed and started $SERVICE.service"
echo "logs: journalctl -u $SERVICE.service -f"
