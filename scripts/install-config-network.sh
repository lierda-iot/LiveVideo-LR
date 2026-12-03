#!/bin/sh

set -eu

usage() {
    echo "usage: sudo $0 rx|tx" >&2
    exit 2
}

[ "$#" -eq 1 ] || usage
ROLE=$1
case "$ROLE" in rx|tx) ;; *) usage ;; esac
[ "$(id -u)" -eq 0 ] || { echo "error: run this installer with sudo" >&2; exit 1; }

SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
PROJECT_DIR=$(CDPATH= cd -- "$SCRIPT_DIR/.." && pwd)
CONFIG_BINARY=${LR2021_CONFIG_BINARY:-"$PROJECT_DIR/target/release/lr2021-config"}
WIFI_IFACE=${WIFI_IFACE:-wlan0}

[ -x "$CONFIG_BINARY" ] || {
    echo "error: release config binary not found: $CONFIG_BINARY" >&2
    echo "build it with: cargo build --release -p lr2021-config" >&2
    exit 1
}
command -v nmcli >/dev/null || { echo "error: NetworkManager/nmcli is required" >&2; exit 1; }
command -v openssl >/dev/null || { echo "error: openssl is required for credential generation" >&2; exit 1; }

random_secret() {
    openssl rand -hex 16
}

validate_secret() {
    case "$2" in *[!A-Za-z0-9_-]*|'') echo "error: $1 must contain only A-Z, a-z, 0-9, _ or -" >&2; exit 1 ;; esac
}

install -D -m 0755 "$CONFIG_BINARY" /usr/local/bin/lr2021-config
install -d -m 0700 /etc/lr2021 /var/lib/lr2021

if [ "$ROLE" = rx ]; then
    if [ -e /etc/lr2021/config-portal.json ] && [ "${LR2021_FORCE:-0}" != "1" ]; then
        echo "error: portal is already paired; set LR2021_FORCE=1 with explicit credentials to replace it" >&2
        exit 1
    fi
    command -v dnsmasq >/dev/null || {
        echo "error: dnsmasq is required; install it with: sudo apt install dnsmasq" >&2
        exit 1
    }
    HOST_SUFFIX=$(hostname | tr -cd 'A-Za-z0-9' | tail -c 7)
    AP_SSID=${LR2021_AP_SSID:-"LR2021-${HOST_SUFFIX:-RX}"}
    AP_PASSWORD=${LR2021_AP_PASSWORD:-$(random_secret)}
    ADMIN_PASSWORD=${LR2021_ADMIN_PASSWORD:-$(random_secret)}
    AGENT_TOKEN=${LR2021_AGENT_TOKEN:-$(random_secret)$(random_secret)}
    validate_secret "AP SSID" "$AP_SSID"
    validate_secret "AP password" "$AP_PASSWORD"
    validate_secret "admin password" "$ADMIN_PASSWORD"
    validate_secret "agent token" "$AGENT_TOKEN"
    [ "${#AP_SSID}" -le 32 ] || { echo "error: AP SSID must be at most 32 characters" >&2; exit 1; }
    [ "${#AP_PASSWORD}" -ge 8 ] && [ "${#AP_PASSWORD}" -le 63 ] || { echo "error: AP password must contain 8-63 characters" >&2; exit 1; }
    [ "${#ADMIN_PASSWORD}" -ge 10 ] || { echo "error: admin password must contain at least 10 characters" >&2; exit 1; }
    ADMIN_HASH=$(printf '%s' "$ADMIN_PASSWORD" | /usr/local/bin/lr2021-config hash-password)

    SETTINGS_TMP=$(mktemp)
    trap 'rm -f "$SETTINGS_TMP"' EXIT HUP INT TERM
    {
        echo '{'
        echo "  \"admin_hash\": \"$ADMIN_HASH\","
        echo '  "agent_address": "192.168.4.2:8081",'
        echo "  \"agent_token\": \"$AGENT_TOKEN\""
        echo '}'
    } >"$SETTINGS_TMP"
    install -m 0600 "$SETTINGS_TMP" /etc/lr2021/config-portal.json
    install -m 0644 "$SCRIPT_DIR/systemd/lr2021-config-portal.service" /etc/systemd/system/lr2021-config-portal.service
    sed "s/^interface=.*/interface=$WIFI_IFACE/" "$SCRIPT_DIR/systemd/lr2021-dnsmasq.conf" >/etc/dnsmasq.d/lr2021.conf

    nmcli connection delete lr2021-ap >/dev/null 2>&1 || true
    nmcli connection add type wifi ifname "$WIFI_IFACE" con-name lr2021-ap ssid "$AP_SSID"
    nmcli connection modify lr2021-ap 802-11-wireless.mode ap 802-11-wireless.band bg \
        wifi-sec.key-mgmt wpa-psk wifi-sec.psk "$AP_PASSWORD" \
        ipv4.method manual ipv4.addresses 192.168.4.1/24 ipv4.never-default yes ipv6.method disabled
    nmcli connection up lr2021-ap
    systemctl daemon-reload
    systemctl enable --now dnsmasq.service lr2021-config-portal.service

    echo "LR2021 configuration AP installed"
    echo "SSID: $AP_SSID"
    echo "Wi-Fi password: $AP_PASSWORD"
    echo "Web user: admin"
    echo "Web password: $ADMIN_PASSWORD"
    echo "TX pairing command:"
    echo "sudo LR2021_AP_SSID=$AP_SSID LR2021_AP_PASSWORD=$AP_PASSWORD LR2021_AGENT_TOKEN=$AGENT_TOKEN ./scripts/install-config-network.sh tx"
else
    : "${LR2021_AP_SSID:?set LR2021_AP_SSID from the RX installer output}"
    : "${LR2021_AP_PASSWORD:?set LR2021_AP_PASSWORD from the RX installer output}"
    : "${LR2021_AGENT_TOKEN:?set LR2021_AGENT_TOKEN from the RX installer output}"
    validate_secret "AP SSID" "$LR2021_AP_SSID"
    validate_secret "AP password" "$LR2021_AP_PASSWORD"
    validate_secret "agent token" "$LR2021_AGENT_TOKEN"
    [ "${#LR2021_AP_SSID}" -le 32 ] || { echo "error: AP SSID must be at most 32 characters" >&2; exit 1; }
    [ "${#LR2021_AP_PASSWORD}" -ge 8 ] && [ "${#LR2021_AP_PASSWORD}" -le 63 ] || { echo "error: AP password must contain 8-63 characters" >&2; exit 1; }

    SETTINGS_TMP=$(mktemp)
    trap 'rm -f "$SETTINGS_TMP"' EXIT HUP INT TERM
    {
        echo '{'
        echo "  \"token\": \"$LR2021_AGENT_TOKEN\""
        echo '}'
    } >"$SETTINGS_TMP"
    install -m 0600 "$SETTINGS_TMP" /etc/lr2021/config-agent.json
    install -m 0644 "$SCRIPT_DIR/systemd/lr2021-config-agent.service" /etc/systemd/system/lr2021-config-agent.service

    nmcli connection delete lr2021-control >/dev/null 2>&1 || true
    nmcli connection add type wifi ifname "$WIFI_IFACE" con-name lr2021-control ssid "$LR2021_AP_SSID"
    nmcli connection modify lr2021-control wifi-sec.key-mgmt wpa-psk wifi-sec.psk "$LR2021_AP_PASSWORD" \
        ipv4.method manual ipv4.addresses 192.168.4.2/24 ipv4.gateway 192.168.4.1 \
        ipv4.dns 192.168.4.1 ipv4.never-default yes ipv6.method disabled
    nmcli connection up lr2021-control
    systemctl daemon-reload
    systemctl enable --now lr2021-config-agent.service
    echo "LR2021 TX configuration agent installed at 192.168.4.2:8081"
fi
