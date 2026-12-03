# LR2021 FLRC RX Reliability

## Observed issues

In bidirectional Burst tests at 16 MHz SPI with 511-byte packets and no coding,
TX reached 2.03–2.07 Mb/s while RX reached 1.60–1.69 Mb/s. The packet error rate
(PER) was about 18.6%–21.2%. FIFO overflow and underflow, device errors, and
radio errors were all zero. Most losses appeared as hardware CRC errors.
Without real-time scheduling, multiple DIO7 events could also be coalesced when
the receive thread went unscheduled for more than about 2 ms.

## Changes

- The default pulse shape changed from off to BT=0.5 to match the Semtech USP
  Burst and PER examples. Use `--pulse-shape off|bt-05|bt-1` for comparison.
- RX uses the monotonically increasing sequence numbers of a single
  transmitter to count unique packets, duplicates, and gaps with fixed-size
  state. This replaces the `HashSet` and removes hashing and resizing from
  the hot path.
- Progress output now appears every five seconds instead of every second,
  reducing the chance that terminal output blocks the real-time thread.
- The poll loop no longer rounds a remaining wait of less than 1 ms down to
  zero and reports fewer false `irq_timeouts`.
- The program reads the LR2021's 16-bit FLRC counters every 20 seconds and
  accumulates wrapping deltas to support 600-second tests. The JSON report
  includes `hardware_received_packets`, `hardware_crc_errors`,
  `hardware_length_errors`, and `hardware_crc_ok`.

## Test matrix

Start RX before TX for each run. Use the same binary and parameters on both
nodes. For formal comparisons, remove `--no-realtime`, run with sudo, and
verify that both JSON reports show `realtime_active: true`.

1. Run `--coding-rate none --pulse-shape bt-05` for 30 seconds in each direction.
2. Run `--coding-rate none --pulse-shape off` for 30 seconds in each direction
   as a baseline for the earlier configuration.
3. Run `--coding-rate 3-4 --pulse-shape bt-05` for 30 seconds in each direction.
4. Select the combination with the lowest PER that meets the video's goodput
   requirements. Run it for 600 seconds in each direction.

Compare software `crc_errors` with `hardware_crc_errors`. High hardware CRC
counts point to the RF link, frequency offset, or modulation configuration.
If the chip's `crc_ok` count is substantially higher than `unique_packets`,
check Linux scheduling, DIO event coalescing, or FIFO reads. Apply the
`0x30` error mask to `fifo_*_flags`. A value of 3 has no overflow or
underflow bits set.

Use 16 MHz SPI. Testing at 20 MHz showed almost no hardware CRC errors but
produced RX FIFO overflow and many application payload errors. This indicates
that SPI reads between the WP35 and Raspberry Pi were unreliable at that
speed. TX throughput did not improve, so acceptance testing uses 16 MHz.

## Recommended commands

Set `FREQUENCY_HZ` to the same integer frequency in hertz in both terminals.
Use a frequency permitted at the test location. These commands run both nodes
with real-time scheduling enabled.

```bash
sudo target/release/lr2021-tool bench burst rx \
  --spi-hz 16000000 --frequency-hz "$FREQUENCY_HZ" \
  --coding-rate none --pulse-shape bt-05 \
  --tx-power-dbm 0 --test-id 3001 --duration 30 \
  --start-timeout 60 --output reliable-rx.json
```

```bash
sudo target/release/lr2021-tool bench burst tx \
  --spi-hz 16000000 --frequency-hz "$FREQUENCY_HZ" \
  --coding-rate none --pulse-shape bt-05 \
  --tx-power-dbm 0 --test-id 3001 --duration 30 \
  --output reliable-tx.json
```
