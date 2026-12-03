# LR2021 Real-Time 720p30 H.264 Video

## Baseline configuration

Video mode sends Annex-B H.264 over the tested LR2021 Burst link. The receiver
launches mpv to display the stream on a DSI screen.

- 1280×720 at 30 fps, H.264 Baseline profile, and 1 Mb/s.
- An IDR frame every 10 frames to limit I-frame size. `--inline` repeats
  SPS/PPS before each IDR.
- 10 ms shutter, automatic white balance and noise reduction, and slightly
  increased sharpness and contrast.
- Three camera requests in flight and low-latency encoding.
- 16 MHz SPI, 2.6 Mb/s FLRC, no coding, and BT=0.5.
- RX display `/dev/dri/card1`, connector `DSI-1`, 720×1280 mode, and
  90-degree rotation.
- Target latency of 150–300 ms, without FEC, acknowledgments, or retransmission.

The current video protocol is version 3. Use the same version of
`lr2021-tool` on both nodes. Version 3 retains CRC16 over the entire packet and
adds an end-of-NAL flag. The transmitter can send as soon as the encoder
produces one radio payload's worth of bytes, without waiting for the next NAL
start code. The receiver drops packets with a different protocol version.

The Burst radio baseline provides about 2.07 Mb/s of goodput. With a 32-byte
video protocol header, a 511-byte FLRC packet can carry up to 479 bytes of
video, for a maximum sustained video rate of about 2.00 Mb/s. The default
1 Mb/s leaves headroom for I-frame bursts, Linux scheduling, and future error
correction.

## First run

Build the same binary version on both nodes using the [README](../README.md).
Set `FREQUENCY_HZ` to the same integer frequency in hertz in both terminals.
Make sure `rpicam-vid` is available on TX. Install mpv on RX and check that
the desktop does not hold exclusive access to the DSI device.

```bash
sudo apt install -y mpv
sudo systemctl stop display-manager  # Only if the desktop holds DRM master
```

Run this on the display node.

```bash
sudo FREQUENCY_HZ="${FREQUENCY_HZ:?Set the operating frequency first}" ./scripts/video-rx.sh
```

Wait for this message before starting the camera node.

```text
video-rx armed; waiting for stream-id 3001
```

```bash
sudo FREQUENCY_HZ="${FREQUENCY_HZ:?Set the operating frequency first}" ./scripts/video-tx.sh
```

Both scripts run until stopped. Press Ctrl+C to stop them and write
`video-tx.json` and `video-rx.json`. If real-time scheduling is unavailable,
the program prints a warning and uses normal scheduling.

The scripts default to a fixed 30 fps on both nodes. Backpressure from the
transmit queue neither changes the frame rate nor restarts the camera encoder.
The scripts use BCM GPIO5 for NSS by default. Override it with `NSS_GPIO`
or `--nss`. Set the frequency with `FREQUENCY_HZ` or `--frequency-hz`.
Command-line options take precedence over the environment variables.

## Other input sources

With the default `--input camera`, the tool starts the camera with these
settings.

```bash
rpicam-vid -n -t 0 \
  --width 1280 --height 720 --framerate 30 \
  --shutter 10000 --buffer-count 3 --low-latency \
  --sharpness 1.1 --contrast 1.05 --saturation 1.0 \
  --exposure normal --metering centre --awb auto --denoise auto \
  --codec h264 --profile baseline \
  --bitrate 1000000 --intra 10 --inline --flush -o -
```

Adjust camera parameters with environment variables. Try a 15 ms shutter for
low light or 5 ms for faster movement. Set the shutter to 0 to omit the fixed
shutter argument and restore automatic exposure.

```bash
sudo FREQUENCY_HZ="$FREQUENCY_HZ" VIDEO_SHUTTER_US=15000 VIDEO_SHARPNESS=1.15 ./scripts/video-tx.sh
sudo FREQUENCY_HZ="$FREQUENCY_HZ" VIDEO_SHUTTER_US=0 ./scripts/video-tx.sh
```

Other variables include `VIDEO_CONTRAST`, `VIDEO_SATURATION`,
`VIDEO_EXPOSURE`, `VIDEO_METERING`, `VIDEO_AWB`, and `VIDEO_DENOISE`.
These adjust the camera image signal processor and leave the encoder at
30 fps and 1 Mb/s. The shutter time must be shorter than one frame period,
about 33 ms at 30 fps.

Pipe H.264 into the transmitter with `--input -`.

```bash
rpicam-vid -n -t 0 \
  --width 1280 --height 720 --framerate 30 \
  --codec h264 --bitrate 1000000 --intra 15 --inline --flush -o - | \
sudo target/release/lr2021-tool video tx \
  --input - --spi-hz 16000000 \
  --frequency-hz "$FREQUENCY_HZ" --coding-rate none --stream-id 3001
```

Play back a prerecorded raw H.264 file by passing its path.

```bash
sudo target/release/lr2021-tool video tx \
  --input video.h264 --spi-hz 16000000 \
  --frequency-hz "$FREQUENCY_HZ" --coding-rate none --stream-id 3001
```

At EOF in file mode, the transmitter drains the queue, sends eight EOS packets,
and exits.

## Protocol and loss recovery

The program recognizes three- and four-byte Annex-B start codes and fragments
the stream along NAL boundaries. Intermediate fragments can be sent before the
full NAL length is known. The final fragment carries an end flag and the total
fragment count. Each packet contains a protocol version, stream ID, radio
packet sequence number, NAL sequence number, fragment index and count, NAL
type, valid data length, and a CRC16 covering the entire 511-byte packet. The
LR2021 hardware CRC protects the radio link. The application CRC16 also detects
header or payload corruption during SPI/FIFO reads so that bad packets do not
affect sequence tracking or NAL reassembly. When the camera has no data ready,
the transmitter sends IDLE packets to maintain the tested Burst pipeline and
IRQ order.

RX verifies fragment order and forwards contiguous fragments to mpv while
checking the NAL and updating statistics. A CRC error or missing intermediate
fragment interrupts the current stream until the next IDR. Lost reference
frames can still cause brief skips without FEC. The default stream sends
an IDR every 10 frames and repeats SPS/PPS. The RX output queue holds eight
fragments by default. On congestion or a sequence gap, it drops stale data,
caches the latest SPS/PPS, and waits for the next IDR to resume playback
without accumulating stale frames.

The receiver uses three threads. The dedicated radio thread handles DIO7 and
IRQ events and reads 511-byte SPI frames. The parser checks CRC16 and sequence
numbers and validates NALs as they arrive. The writer sends contiguous NAL
fragments to a separate mpv process. Both queues are bounded and the radio
thread never waits on downstream processing, so display initialization cannot
block the RX FIFO. The radio thread only checks the fixed five-byte magic and
version header before passing the packet downstream. CRC16 checks, NAL
processing, and mpv polling occur outside the radio thread.

If the header is misaligned or the LR2021 reports a hardware CRC or length
error, the radio thread performs a full recovery. It enters standby, clears
system and FIFO IRQs, empties the RX FIFO, and restarts continuous RX. Bad
packets stay out of the software queue, so a single misalignment triggers
one recovery rather than repeated resets from queued bad packets.

Add `--no-display` to `video rx` to test reception without DRM or mpv. This
mode still receives packets, checks the application CRC, and reassembles NALs.

```bash
sudo FREQUENCY_HZ="${FREQUENCY_HZ:?Set the operating frequency first}" ./scripts/video-rx.sh --no-display
```

mpv runs with caching disabled, `correct-pts=no`, and a 30 fps container
override. The default `realtime` mode does not wait for synthetic timestamps,
allowing playback to catch up after a burst from an IDR frame without building
up display latency. Set `VIDEO_TIMING=smooth` for more even playback with
higher latency. The radio thread uses CPU 3 by default, and mpv runs on the
other cores. If real-time scheduling is unavailable, the radio thread still
uses nice -20 and retains CPU 3 affinity. This gives DRM and DSI initialization
less chance of exceeding the roughly one-packet scheduling margin of the RX
FIFO.

During playback, the overlay updates once per second and shows a value such as
`720P 29.8 FPS H.264`. The FPS value counts H.264 VCL frames successfully
reassembled by the receiver in the most recent second. It drops during packet
loss or resynchronization. A separate status thread updates a text file.
mpv/FFmpeg draws the text into the camera's 1280×720 landscape frame, then
rotates the video and text together into the native 720×1280 DSI mode. Text
orientation and corner placement are relative to the final landscape image.
Overlay rendering stays outside DIO7/SPI handling and video reassembly.
Use `--no-overlay` to turn it off. The overlay is also disabled when using
`--no-display`.

The current landscape-mounted DSI screen needs the overlay text rotated an
additional 180 degrees. The default `--overlay-rotate 180` rotates only the
text. Use `--overlay-rotate 0` for a panel that does not need this correction.

If TX is already transmitting when RX starts, front-end SRC calibration can
report `0x2000`, `0x4000`, or `0x8000`. The current half-duplex FLRC mode
does not use SRC, so the program clears these warnings, records them in
`initialization_warnings`, and continues. Other device errors are fatal.

With a landscape-mounted DSI panel in native 720×1280 mode and `--rotate 90`,
`--overlay-position auto` places the overlay in the top-right corner of the
final image. Set `top-right`, `top-left`, `bottom-right`, or `bottom-left`
to choose a different corner. These positions refer to the final landscape
image. [Start the video services at boot](systemd.md)

## Reading reports

The program prints bitrate, CRC metrics, sequence gaps, and NAL counts to
stderr every five seconds. The main report fields are listed below.

- `video_mbps` is the actual H.264 bitrate and should be close to 1.0 Mb/s.
- `packet_sequence_gaps` includes radio sequence gaps caused by CRC losses.
- `checksum_errors` counts packets that passed the hardware CRC but failed
  the application CRC16, usually indicating an SPI/FIFO read issue.
- `magic_errors/version_errors` counts FIFO packets with a missing video
  magic value or a mismatched protocol version.
- `rx_queue_drops` counts drops when the bounded queue from the radio thread
  to the parser is full. It should normally be zero.
- `fifo_resyncs` counts full RX restarts after hardware CRC or length errors
  or a misaligned fixed header.
- `irq_events/rx_done_events/fifo_reads` counts DIO7 events, RX_DONE events,
  and FIFO reads. The three counts should be roughly equal during continuous
  reception.
- `completed_nals/dropped_nals` counts successfully reassembled NALs and NALs
  dropped because fragments were missing.
- `dropped_output_nals` counts drops when the mpv input queue is full. It
  should normally be zero.
- `latest_queue_resets/awaited_idr_count` counts queue resets and waits for an
  IDR while catching up to the latest frame.
- `max_output_queue_depth` is the peak player NAL queue depth. The default
  limit is eight.
- `source_queue_peak` is the peak TX input queue depth. A queue that stays
  full indicates that the encoded bitrate exceeds what the link can carry.
- `fifo_*_flags & 0x30` is the mask for overflow and underflow errors and
  should evaluate to zero.
- `radio_errors/device_errors` should normally be zero.

If the display stays blank, verify DRM independently with
`mpv --vo=drm --drm-device=/dev/dri/card1 --drm-connector=DSI-1`. If the picture
is rotated the wrong way, change `--rotate 90` to `--rotate 270`.

The next stage adds 7+1 XOR FEC to this packet format to recover one lost
packet per group and reduce visible corruption.
