# LR2021 Two-Pi Configuration Portal

## Architecture

The RX display node uses `wlan0` to create an offline WPA2 access point at
`192.168.4.1`. The TX camera node joins that network with the static address
`192.168.4.2`. Connect your phone to the RX access point. The RX portal displays
the status of both nodes and configures TX through an agent authenticated with a
random token.

dnsmasq assigns phones addresses from `192.168.4.20` to `192.168.4.200` and
directs DNS queries to the portal. The portal redirects common HTTP connectivity
checks from Android, iOS, and Windows to the configuration page. The phone's
operating system determines whether the page opens automatically. You can
always open `http://192.168.4.1` or `http://lr2021.setup` manually. The access
point operates offline without forwarding traffic to the internet.

## Installation

Both nodes require Raspberry Pi OS Bookworm and NetworkManager. Install the
corresponding [systemd video service](systemd.md) on each node first. Then
install dnsmasq and run the network installer on RX.

```bash
sudo apt install -y dnsmasq
sudo ./scripts/install-config-network.sh rx
```

On its first run, the RX installer generates and displays the Wi-Fi password,
the portal administrator password, and a pairing command for TX. Save the
credentials and run the printed command as given on the TX node, where the
video service is already installed.

```bash
sudo LR2021_AP_SSID=... LR2021_AP_PASSWORD=... \
  LR2021_AGENT_TOKEN=... ./scripts/install-config-network.sh tx
```

Set `WIFI_IFACE` to use an interface other than the default `wlan0`. The
network and video installers are separate, so updating the video binary
does not recreate the access point.

## Configuration and recovery

Sign in as `admin` with the password generated during installation. The portal
displays service status, measured frame rate, bitrate, and CRC metrics for both
nodes. It can update shared RF parameters, TX encoder settings, and RX display
settings.

When you save, RX validates all fields, then stages and atomically commits the
updates to `/etc/default/lr2021-video-*` on both nodes. It restarts RX first,
waits for the `armed` state, then restarts TX. If validation, a write, or the
10-second readiness check fails on either node, both nodes restore their
original files and restart. RX applies configuration changes only when TX is
online.

The services write their status once per second to these files.

```text
/run/lr2021/video-rx.status.json
/run/lr2021/video-tx.status.json
```

Follow the service logs with these commands.

```bash
sudo journalctl -u lr2021-config-portal -f
sudo journalctl -u lr2021-config-agent -f
```

If TX cannot connect, run `nmcli connection up lr2021-control` on TX. If the
phone cannot obtain an address, check the `lr2021-ap` connection and dnsmasq on
RX. To change the access point password, rerun the network installer on both
nodes. Changing this password disconnects both the phone and TX.
