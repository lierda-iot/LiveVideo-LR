# LR2021 FLRC Burst Implementation and Test Plan

## Goal

Burst mode sends a continuous stream of 511-byte FLRC packets using the
LR2021 v2.0.2 extended 1,024-byte FIFO and the `TX_TIMESTAMP` interrupt.
This reduces the gap between packets that occurs when Linux userspace waits for
each `TX_DONE` in standard mode. The first version validates a continuous
one-way stream without handshaking, retransmission, video encoding, or
application-layer FEC.

The default FLRC pulse shape is `BT=0.5`, matching the USP Burst and FLRC
packet error rate (PER) examples. Use `--pulse-shape off|bt-05|bt-1` to compare
settings.

## TX pipeline

1. Generate two 511-byte test packets with sequence numbers 0 and 1. Write
   them to the TX FIFO in order.
2. Start transmitting packet 0.
3. On the DIO7 edge for packet 0, call `GetAndClearIrqStatus` to read and
   acknowledge `TX_TIMESTAMP`, start the queued packet 1, and write packet 2
   over 16 MHz SPI.
4. Repeat this sequence for each timestamp. One packet is transmitted while
   another is queued.
5. When the run reaches its configured duration, leave the next packet
   untransmitted, enter XOSC standby, and clear the TX FIFO.

Each `set_tx` call disables the radio timer, matching Semtech's Burst
implementation. The process aborts if no DIO7 edge arrives within
100 milliseconds. Linux SPI transfers reuse buffers allocated at startup, so
per-packet transmission and reception do not allocate memory.

The official LR2021 example gives a minimum inter-packet gap of approximately
220 µs. A 513-byte SPI frame takes roughly 257 µs at 16 MHz. This remains well
below the airtime of a 511-byte FLRC packet at 2.6 Mb/s, so the Pi can refill
the FIFO before the next packet finishes.

At the final DIO7 edge, read and acknowledge `TX_TIMESTAMP` and enter standby
without starting the preloaded packet. This ensures that the report counts only
complete transmissions and that stopping does not create a trailing CRC error.

On Raspberry Pi hardware, calling `set_tx` before clearing the previous IRQ
set `CMD_ERROR (0x00020000)`. The USP RAC example relies on the radio planner
to handle IRQs before its callback, so direct-drive mode needs its own IRQ
handling.

Hardware tests also produced `TX_TIMESTAMP | CMD_ERROR (0x00020008)` after
issuing the shorter `ClearIrqStatus` write and waiting 220 µs from the GPIO
kernel timestamp. Direct-drive mode needs the `GetAndClearIrqStatus` readback
to complete the previous TX transaction. Combining IRQ readback, `set_tx`,
and FIFO refill into one C FFI call also returned a zero IRQ mask after DIO7
had already triggered. Keep the two separate Rust calls in their tested order.
First, `wait_irq()` reads the IRQ status. Then, `continue_burst_tx()`
continues transmission. This sequence was restored after the faster IRQ
approach and was verified with zero packet loss in both directions.

## RX and error recovery

RX runs in continuous receive mode and reads a complete packet after each
`RX_DONE`. If the same IRQ includes a CRC or length error, clear the RX FIFO
immediately and resume listening without reading the damaged payload.
`crc_errors` counts radio errors detected by the LR2021. `pattern_errors`
counts only application payload mismatches in packets that passed the hardware
CRC check, so the counters do not double-count the same error.

## First test

Set `FREQUENCY_HZ` to the same integer frequency in hertz in both terminals.
Choose a frequency permitted at the test location. Use the same binary version,
antenna type, frequency, coding rate, and test ID on both Raspberry Pis. Start
RX first.

```bash
sudo target/release/lr2021-tool bench burst rx \
  --spi-hz 16000000 \
  --frequency-hz "$FREQUENCY_HZ" \
  --coding-rate none \
  --tx-power-dbm 0 \
  --test-id 2001 \
  --duration 30 \
  --start-timeout 60 \
  --no-realtime \
  --output burst-rx.json
```

Then start TX.

```bash
sudo target/release/lr2021-tool bench burst tx \
  --spi-hz 16000000 \
  --frequency-hz "$FREQUENCY_HZ" \
  --coding-rate none \
  --tx-power-dbm 0 \
  --test-id 2001 \
  --duration 30 \
  --no-realtime \
  --output burst-tx.json
```

Once the functional test passes, remove `--no-realtime`, run as root, and
compare throughput. Keep the SPI clock at 16 MHz on both nodes.

## Acceptance checks

- TX continues to print `burst tx packets=...` without timestamp timeouts.
- `device_errors`, `radio_errors`, and `length_errors` are zero.
- `fifo_rx_flags & 0x30 == 0` and `fifo_tx_flags & 0x30 == 0`.
- RX `unique_packets` continues to increase and `pattern_errors` remains zero.
- Run `analyze --tx burst-tx.json --rx burst-rx.json` to calculate the final
  packet error rate and application goodput.

Burst mode reduces the software gap between packets. FLRC keeps its 2.6 Mb/s
physical-layer rate, and radio CRC errors are handled separately. CRC tuning,
frequency offset compensation, and video-layer FEC follow Burst baseline
verification.

## SPI clock limits

The current WP35 wiring was verified at 16 MHz with zero packet loss.
Testing at 20 MHz produced `fifo_rx_flags=0x1b` (including RX overflow
`0x10`) and many application payload errors after the hardware CRC passed,
with no gain in TX throughput. This indicates unreliable SPI/FIFO reads even
when the radio packets arrive intact. The stable Burst baseline remains
16 MHz.
