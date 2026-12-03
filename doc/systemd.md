# Run LR2021 Video at Boot with systemd

The project provides separate systemd services for the camera transmitter and
the DSI receiver. Both services run as root to access SPI, GPIO, DRM, and
real-time scheduling. If a program exits, a device is unavailable, or the
other node has not started, systemd restarts the service after two seconds.

## Build and install

Build the release binaries from the project directory on each Raspberry Pi.

```bash
cargo build --release --locked
```

Set `FREQUENCY_HZ` to the same integer frequency in hertz on both nodes. The
installer validates and saves that frequency on first install, then starts the
service immediately. Initial TX power is 0 dBm.

Install the TX service on the camera node.

```bash
sudo FREQUENCY_HZ="${FREQUENCY_HZ:?Set the operating frequency first}" ./scripts/install-systemd.sh tx
```

Install the RX service on the DSI display node.

```bash
sudo FREQUENCY_HZ="${FREQUENCY_HZ:?Set the operating frequency first}" ./scripts/install-systemd.sh rx
```

The installer copies the binary to `/usr/local/bin/`, the launch script to
`/usr/local/libexec/lr2021/`, and the unit to `/etc/systemd/system/`. On first
install it also creates the corresponding configuration under `/etc/default`.
Reinstalling preserves your existing configuration. Set `LR2021_BINARY` if the
binary is in a different location.

```bash
sudo LR2021_BINARY=/path/to/lr2021-tool \
  FREQUENCY_HZ="${FREQUENCY_HZ:?Set the operating frequency first}" ./scripts/install-systemd.sh rx
```

## Configure the services

```bash
sudo nano /etc/default/lr2021-video-tx
sudo nano /etc/default/lr2021-video-rx
```

Use the same `FREQUENCY_HZ`, `CODING_RATE`, `PULSE_SHAPE`, and `STREAM_ID` on
both nodes. TX and RX default to a fixed 30 fps, with no automatic fallback to
12 fps on TX.

The default RX settings are `VIDEO_HWDEC=no`, `VIDEO_ROTATE=90`, and
`OUTPUT_QUEUE_NALS=8`. These settings gave smoother playback in testing.
`OVERLAY_POSITION=auto` places the overlay at the upper-right of the final
landscape image. You can also set `top-right`, `top-left`, `bottom-right`, or
`bottom-left`. These positions use the final landscape image coordinates.
`OVERLAY_ROTATE=180` rotates only the text by 180 degrees. Set it to `0` for a
display that does not need this correction. Restart the relevant service after
editing its configuration.

```bash
sudo systemctl restart lr2021-video-tx
sudo systemctl restart lr2021-video-rx
```

## Manage services and read logs

```bash
sudo systemctl status lr2021-video-tx
sudo systemctl status lr2021-video-rx

sudo journalctl -u lr2021-video-tx -f
sudo journalctl -u lr2021-video-rx -f

sudo systemctl stop lr2021-video-rx
sudo systemctl disable lr2021-video-rx
```

RX exits if it waits 60 seconds without receiving a matching stream. systemd
then restarts it, so either node can boot first. If TX is already transmitting
when RX starts, initialization may log the following warning.

```text
warning: LR2021 initialization warnings: 0x2000; in-band signal affected unused SRC calibration, continuing
```

`0x2000`, `0x4000`, and `0x8000` are SRC calibration warnings. The current
half-duplex FLRC link does not use SRC, so the program clears these warnings
and continues. Crystal oscillator, PLL, and other calibration errors interrupt
startup and systemd retries later.

For a phone-accessible hotspot and a web interface for both nodes, install the
separate [configuration portal](config-portal.md) after setting up these video
services. The portal runs independently of the video services and the
real-time radio thread.
