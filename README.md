# Lierda 4th-Generation LoRa Video Transmission Demo

[Chinese version](README.zh-CN.md)

This demo uses a Raspberry Pi 4B to control a Lierda WP35 (Semtech LR2021) over
SPI. It uses FLRC for point-to-point communication, throughput benchmarking, and
H.264 video transmission. FLRC runs at a physical-layer rate of 2.6 Mb/s. The
benchmark uses 511-byte packets and reports radio payload throughput, application
goodput, and packet loss separately.

The demo is designed for two Raspberry Pi 4B boards running 64-bit Raspberry Pi
OS. Video mode supports an IMX219 camera and a DSI display. The video transmitter
can also read H.264 from a file or standard input.

## Build and verify without hardware

Install Rust 1.85 or later and a C compiler. Use the `build-essential` package
on Raspberry Pi OS or the Xcode Command Line Tools on macOS. The repository
includes the Semtech C driver, and Cargo uses `Cargo.lock` to select dependency
versions. For help setting up Rust, see the [official Rust installation guide](https://rust-lang.org/tools/install/).

```sh
git clone https://github.com/lierda-iot/LiveVideo-LR.git
cd LiveVideo-LR
cargo build --release --locked
cargo test --workspace --locked
target/release/lr2021-tool analyze --tx examples/tx.json --rx examples/rx.json
```

The build produces `lr2021-tool` and `lr2021-config`. You can run the unit tests
and analyze the sample reports on Linux or macOS without a radio module. The
sample analysis should report `"passed": true`. SPI/GPIO access, video services,
and the configuration portal require the corresponding Linux or Raspberry Pi OS
environment.

## Wiring and hardware probe

Power the WP35 EVK according to its board documentation. Use 3.3 V logic levels
and share ground with the Raspberry Pi. Connect an antenna for the operating
band before transmitting.

| WP35 | Raspberry Pi 4B BCM | Physical pin |
| --- | --- | ---: |
| SCK | GPIO11 | 23 |
| MOSI | GPIO10 | 19 |
| MISO | GPIO9 | 21 |
| NSS | GPIO5 | 29 |
| DIO7 / IRQ | GPIO22 | 15 |
| BUSY | GPIO27 | 13 |
| NRST | GPIO17 | 11 |
| GND | GND | 6 |

Enable SPI with `sudo raspi-config` and reboot. Confirm that
`/dev/spidev0.0` and `/dev/gpiochip0` are present, then run the probe on each
board.

```sh
sudo target/release/lr2021-tool probe --spi-hz 2000000
```

Confirm that `driver_version` is `v2.0.2`, `pram_loaded` is `true`, the chip
version is `1.24`, and `device_errors` is `0`. After the probe succeeds, you
can use the default SPI clock of 16 MHz for throughput testing. To override the
device paths or GPIO pins, see `probe --help`.

## Throughput benchmark

Set `FREQUENCY_HZ` to the same integer frequency in hertz in both terminals.
Choose a frequency, bandwidth, transmit power, and duty cycle permitted at
your location. The current WP35 board configuration supports 850–940 MHz.

Start the receiver first.

```sh
sudo target/release/lr2021-tool bench rx \
  --frequency-hz "${FREQUENCY_HZ:?Set the operating frequency first}" --coding-rate none \
  --test-id 1001 --duration 60 --output rx.json
```

Then start the transmitter.

```sh
sudo target/release/lr2021-tool bench tx \
  --frequency-hz "${FREQUENCY_HZ:?Set the operating frequency first}" --coding-rate none \
  --tx-power-dbm 0 --test-id 1001 --duration 60 --output tx.json
```

Copy both reports to the same computer and run
`target/release/lr2021-tool analyze --tx tx.json --rx rx.json`.
Passing the benchmark requires real-time scheduling on both boards. For a
connectivity check, you can add `--no-realtime` to both commands. The analysis
still reports throughput and packet loss, with a failed real-time scheduling
check and a nonzero exit status.

Burst mode uses a 1,024-byte FIFO to queue two long packets and prepare the next
packet during transmission. See
[Burst testing and timing constraints](doc/flrc-burst.md)
and [RX error statistics and troubleshooting](doc/rx-reliability.md).

## Video and two-node configuration

The transmitter uses `rpicam-vid` to capture video. The receiver uses `mpv` to
play video on a DSI display. Use the same binary version, frequency, coding
rate, and stream ID on both boards. The default stream is 720p30 Annex-B H.264
at 1 Mb/s. Run the first command on the receiver, then run the second command
on the transmitter.

```sh
sudo FREQUENCY_HZ="${FREQUENCY_HZ:?Set the operating frequency first}" ./scripts/video-rx.sh
sudo FREQUENCY_HZ="${FREQUENCY_HZ:?Set the operating frequency first}" ./scripts/video-tx.sh
```

- [Video streaming](doc/video-streaming.md) covers display settings, file input, and reports.
- [systemd deployment](doc/systemd.md) covers startup at boot, configuration changes, and logs.
- [Configuration portal](doc/config-portal.md) covers setting up an offline WPA2 hotspot and configuring both boards from a phone.
- [Phase 1 test plan](doc/phase-1-plan.md) documents the driver and hardware acceptance tests.

## Repository layout and license

| Directory | Purpose |
| --- | --- |
| `crates/lr2021-sys` | Semtech C driver, WP35 adapter, and Rust FFI |
| `crates/lr2021-linux` | Linux SPI/GPIO HAL and radio interface |
| `crates/lr2021-tool` | Hardware probe, throughput benchmarks, report analysis, and video streaming |
| `crates/lr2021-config` | Configuration portal, transmitter agent, and service settings |

Project code is licensed under [BSD-3-Clause-Clear](LICENSE) and may be used
commercially. See [third-party notices](THIRD_PARTY_NOTICES.md) for upstream
sources and copyright notices, and the [contribution guide](CONTRIBUTING.md)
for submitting changes and reporting issues.
