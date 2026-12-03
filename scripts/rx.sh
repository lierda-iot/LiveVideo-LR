#!/bin/sh

set -eu

: "${FREQUENCY_HZ:?set FREQUENCY_HZ to the operating frequency in Hz}"

if [ -z "${LR2021_TOOL:-}" ]; then
    if [ -x ./lr2021-tool ]; then
        LR2021_TOOL=./lr2021-tool
    else
        LR2021_TOOL=./target/release/lr2021-tool
    fi
fi
"$LR2021_TOOL" bench rx \
    --spi-hz 16000000 \
    --frequency-hz "$FREQUENCY_HZ" \
    --coding-rate none \
    --tx-power-dbm "${TX_POWER_DBM:-0}" \
    --test-id 1002 \
    --duration 30 \
    --start-timeout 60 \
    --no-realtime \
    --output rx-16m.json
