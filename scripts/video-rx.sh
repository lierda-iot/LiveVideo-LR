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

if [ -n "${OUTPUT_QUEUE_NALS:-}" ]; then
    set -- "$@" --output-queue-nals "$OUTPUT_QUEUE_NALS"
fi
if [ -n "${OVERLAY_POSITION:-}" ]; then
    set -- "$@" --overlay-position "$OVERLAY_POSITION"
fi

"$LR2021_TOOL" video rx \
      --spi-hz "${SPI_HZ:-16000000}" \
      --coding-rate "${CODING_RATE:-none}" \
      --pulse-shape "${PULSE_SHAPE:-bt-05}" \
      --stream-id "${STREAM_ID:-3001}" \
      --hwdec "${VIDEO_HWDEC:-no}" \
      --drm-device "${DRM_DEVICE:-/dev/dri/card1}" \
      --drm-connector "${DRM_CONNECTOR:-DSI-1}" \
      --drm-mode "${DRM_MODE:-720x1280}" \
      --rotate "${VIDEO_ROTATE:-90}" \
      --overlay-rotate "${OVERLAY_ROTATE:-180}" \
      --framerate "${VIDEO_FRAMERATE:-30}" \
      --timing "${VIDEO_TIMING:-realtime}" \
      --start-timeout "${START_TIMEOUT:-60}" \
      --duration 0 \
      --status "${VIDEO_STATUS:-/run/lr2021/video-rx.status.json}" \
      --report "${VIDEO_REPORT:-video-rx.json}" \
      "$@"
