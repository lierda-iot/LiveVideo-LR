#!/bin/sh

set -eu

SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
if [ -z "${LR2021_TOOL:-}" ]; then
    if [ -x "$SCRIPT_DIR/lr2021-tool" ]; then
        LR2021_TOOL="$SCRIPT_DIR/lr2021-tool"
    else
        LR2021_TOOL="$SCRIPT_DIR/../target/release/lr2021-tool"
    fi
fi

HAS_NSS=false
HAS_FREQUENCY=false
for ARG in "$@"; do
    case "$ARG" in
        --nss|--nss=*) HAS_NSS=true ;;
        --frequency-hz|--frequency-hz=*) HAS_FREQUENCY=true ;;
    esac
done
if [ "$HAS_NSS" = false ]; then
    set -- --nss "${NSS_GPIO:-5}" "$@"
fi
if [ "$HAS_FREQUENCY" = false ] && [ -n "${FREQUENCY_HZ:-}" ]; then
    set -- --frequency-hz "$FREQUENCY_HZ" "$@"
fi

"$LR2021_TOOL" video tx \
    --spi-hz "${SPI_HZ:-16000000}" \
    --coding-rate "${CODING_RATE:-none}" \
    --pulse-shape "${PULSE_SHAPE:-bt-05}" \
    --tx-power-dbm "${TX_POWER_DBM:-0}" \
    --stream-id "${STREAM_ID:-3001}" \
    --width "${VIDEO_WIDTH:-1280}" \
    --height "${VIDEO_HEIGHT:-720}" \
    --framerate "${VIDEO_FRAMERATE:-30}" \
    --bitrate "${VIDEO_BITRATE:-1000000}" \
    --profile "${VIDEO_PROFILE:-baseline}" \
    --intra "${VIDEO_INTRA:-10}" \
    --buffer-count "${VIDEO_BUFFER_COUNT:-3}" \
    --shutter-us "${VIDEO_SHUTTER_US:-10000}" \
    --sharpness "${VIDEO_SHARPNESS:-1.1}" \
    --contrast "${VIDEO_CONTRAST:-1.05}" \
    --saturation "${VIDEO_SATURATION:-1.0}" \
    --exposure "${VIDEO_EXPOSURE:-normal}" \
    --metering "${VIDEO_METERING:-centre}" \
    --awb "${VIDEO_AWB:-auto}" \
    --denoise "${VIDEO_DENOISE:-auto}" \
    --status "${VIDEO_STATUS:-/run/lr2021/video-tx.status.json}" \
    --duration 0 \
    --report "${VIDEO_REPORT:-video-tx.json}" \
    "$@"
