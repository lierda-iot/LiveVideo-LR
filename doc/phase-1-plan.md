# Phase 1 Plan for the Raspberry Pi 4B and WP35/LR2021 Driver

## Goals and acceptance criteria

Use two Raspberry Pi 4B boards running 64-bit Raspberry Pi OS to control two
Lierda WP35 modules through the Rust application and Semtech's LR20xx C driver.
Verify chip probing, initialization, and FLRC packet transmission first, then
test 511-byte packets in both directions.

Each of the four throughput tests runs for ten minutes.

| Direction | Coding rate | Minimum application goodput | PER |
|---|---:|---:|---:|
| A to B | None | ≥ 1.8 Mb/s | < 1% |
| B to A | None | ≥ 1.8 Mb/s | < 1% |
| A to B | 3/4 | ≥ 1.4 Mb/s | < 1% |
| B to A | 3/4 | ≥ 1.4 Mb/s | < 1% |

All tests also require zero payload errors, FIFO errors, BUSY timeouts, and
device errors.

## Hardware wiring

| WP35 | Raspberry Pi 4B BCM | Physical pin |
|---|---:|---:|
| SCK | GPIO11 | 23 |
| MOSI | GPIO10 | 19 |
| MISO | GPIO9 | 21 |
| NSS | GPIO5 | 29 |
| DIO7 | GPIO22 | 15 |
| BUSY | GPIO27 | 13 |
| NRST | GPIO17 | 11 |
| GND | GND | Any ground pin |

Power the WP35 EVK according to its board documentation and share ground with
the Pi. The module requires 3.3 V logic levels. Connect an antenna for the
operating band before transmitting and use `0 dBm` for short-range tests.
SPI0 uses mode 0, 8-bit transfers, 16 MHz, and `SPI_NO_CS`. GPIO5 controls NSS
manually.

## Software and driver implementation

- `lr2021-sys` compiles the bundled Semtech LR20xx C driver v2.0.2. A small C
  adapter hides upstream data structures, and Rust exports `lr20xx_hal_*`.
  Raw pointers, `unsafe` code, and panic handling are confined to this crate.
  [Driver provenance](../THIRD_PARTY_NOTICES.md)
- After every hardware reset, call `lr20xx_pram_load_pram_lr2021()` before
  configuring the regulator, TCXO, or DIO. Read back the PRAM magic value, type,
  and version. If the patch is inactive, initialization stops before
  configuration or transmission. The v2.0.2 PRAM patch replaces the SIMO
  register workaround from v1.3.4 initialization.
- `lr2021-linux` uses Linux spidev and the GPIO character device for BUSY
  handshaking, manual NSS, NRST, and DIO7 rising-edge events. It provides a safe,
  single-owner `Radio` API. SPI buffers are allocated once when the device is
  opened, so the packet processing path does not allocate memory.
- `lr2021-tool` provides `probe`, `bench tx`, `bench rx`, and `analyze` for
  generating and combining JSON reports. Use `bench burst tx/rx` to verify
  pipelined long packets.
- A FIFO write puts the two-byte command and all 511 bytes in a single SPI
  frame. A FIFO read puts the command, dummy byte, and data in one frame. Both
  operations support packets beyond 256 bytes.
- Initialization explicitly enables the v2.0.2 1,024-byte TX/RX FIFOs and
  registers six retention slots. The default 256-byte FIFOs overflow or
  underflow with 511-byte transmissions. The raw EMPTY, FULL, and threshold
  flags are diagnostic. The acceptance error mask is `0x30` for overflow and
  underflow.
- Burst TX preloads two 511-byte packets. When the last bit of a packet is sent,
  `TX_TIMESTAMP` wakes the thread via DIO7. The thread must use
  `GetAndClearIrqStatus` to read and acknowledge the completed transmission.
  It then starts the queued packet and writes a new packet into the space
  just released. Hardware tests showed that calling `set_tx` after clearing
  the IRQ without reading it triggers `CMD_ERROR` even with a 220 µs delay.
  On shutdown, acknowledge the current timestamp, enter XOSC standby, and
  discard any preloaded packets that have not been transmitted.
- Burst RX runs in continuous receive mode. If a packet has a CRC or length
  error, clear the RX FIFO immediately to prevent corrupt data from affecting
  subsequent packets. CRC and payload errors are counted separately.
- WP35 BSP 0.0.7 uses DIO7 for IRQ, DIO8–11 for the internal RF switch, LF PA/RX,
  a DC-DC converter, an RC low-frequency clock, and a chip-controlled 3.0 V
  TCXO. The 800/900 MHz prototype is limited to the BSP's calibrated
  850–940 MHz range.
- For acceptance tests, pin the test thread to a specified CPU and request
  `SCHED_FIFO`. The JSON report records whether this succeeded. `analyze`
  requires real-time scheduling to pass.

The WP35 configuration comes from `lierda-iot/esp_lora_driver` 0.0.7, commit
`285d12d6644a1bc197fc6f0308af4e9c13d526d5`. The component archive SHA-256 is
`dbed8bdf7f3f0bebd0a09e4d5e5a04a2d4457d31cd1210467f3439241802dae8`.

## Radio and test protocol

- FLRC uses 2.6 Mb/s, 2.666 MHz bandwidth, BT=0.5 pulse shaping, a 32-bit
  preamble, a four-byte sync word, variable-length packets, and a two-byte CRC.
- Each test packet is exactly 511 bytes. It contains a four-byte magic value, a
  four-byte test ID, an eight-byte sequence number, and 495 bytes of
  deterministic PRBS data generated from the test ID and sequence number.
- The report shows throughput for the full 511-byte radio payload and
  application goodput after subtracting the 16-byte test header. Acceptance
  uses application goodput.
- RX records unique packets, duplicates, internal sequence gaps, unexpected
  test IDs, CRC and length IRQs, payload errors, RSSI, and device errors.
  `analyze` uses total transmitted packets and unique received packets to
  calculate PER, including packets lost at the end of the run.
- The operator must supply `--frequency-hz` with a test frequency permitted
  at the test location.

## Test sequence

1. Run `probe` on both nodes. Confirm driver version `v2.0.2`,
   `pram_loaded=true`, chip version `0x01.0x18`, and zero device errors.
   Record the PRAM type and version.
2. Run the Rust unit tests. Confirm that lengths 6, 255, 256, and 511 are
   accepted, that lengths 0 and 512 are rejected, and that a 511-byte packet
   fits in one HAL FIFO write.
3. Run 60-second smoke tests for each coding rate and direction.
4. Start RX before TX for each run. RX starts timing when it receives the
   first matching packet with a valid payload.
5. Run each direction and coding rate for 600 seconds, save `tx.json` and
   `rx.json`, and run `analyze`.
6. Swap the hardware roles and repeat. Save all four report pairs as the
   Phase 1 acceptance record.
7. After standard mode passes, run `bench burst tx/rx` for 30 seconds using
   16 MHz SPI and no coding. Confirm zero `TX_TIMESTAMP` timeouts and a zero
   FIFO error mask (`0x30`) before starting a longer test.

Example commands are in the [README](../README.md).
