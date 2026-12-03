/*
 * WP35 board adapter for the Semtech LR20xx C driver.
 *
 * Board configuration and PA values are derived from
 * lierda-iot/esp_lora_driver 0.0.7, commit
 * 285d12d6644a1bc197fc6f0308af4e9c13d526d5.
 * Archive SHA-256: dbed8bdf7f3f0bebd0a09e4d5e5a04a2d4457d31cd1210467f3439241802dae8
 *
 * The Clear BSD License
 * Copyright Semtech Corporation 2025. All rights reserved.
 * SPDX-License-Identifier: BSD-3-Clause-Clear
 */
#include "wp35_adapter.h"

#include <stddef.h>

#include "lr20xx_driver_version.h"
#include "lr20xx_patch.h"
#include "lr20xx_pram_load.h"
#include "lr20xx_radio_common.h"
#include "lr20xx_radio_fifo.h"
#include "lr20xx_radio_flrc.h"
#include "lr20xx_regmem.h"
#include "lr20xx_system.h"
#include "lr20xx_workarounds.h"

#define WP35_OK 0
#define WP35_ERROR -1
#define WP35_INVALID -2
#define WP35_PRAM_ERROR -3
#define WP35_MIN_POWER_DBM -9
#define WP35_MAX_POWER_DBM 22
#define WP35_MAX_PAYLOAD 511
#define WP35_MIN_PAYLOAD 6

#define TRY( call )                 \
    do                              \
    {                               \
        if( ( call ) != 0 )         \
        {                           \
            return WP35_ERROR;      \
        }                           \
    } while( 0 )

typedef struct wp35_pa_value_s
{
    int8_t half_power;
    uint8_t duty_cycle;
    uint8_t slices;
} wp35_pa_value_t;

/* Index -9..22 dBm. Kept byte-for-byte equivalent to the WP35 0.0.7 BSP table. */
static const wp35_pa_value_t wp35_lf_pa_table[] = {
    { -13, 2, 5 }, { -13, 6, 1 }, { -6, 6, 0 }, { 4, 1, 0 },
    { 4, 2, 0 },   { 2, 1, 3 },   { 14, 0, 0 }, { 9, 0, 3 },
    { 11, 3, 0 },  { 16, 1, 0 },  { 11, 7, 0 }, { 18, 2, 0 },
    { 16, 5, 0 },  { 17, 7, 0 },  { 21, 1, 2 }, { 25, 3, 0 },
    { 32, 0, 1 },  { 32, 2, 0 },  { 27, 3, 1 }, { 32, 2, 1 },
    { 28, 5, 1 },  { 30, 5, 1 },  { 34, 4, 1 }, { 31, 5, 4 },
    { 34, 4, 4 },  { 34, 5, 6 },  { 39, 3, 5 }, { 37, 6, 6 },
    { 40, 5, 5 },  { 41, 7, 4 },  { 43, 7, 4 }, { 44, 7, 7 },
};

static int32_t wp35_configure_dios( const void* context )
{
    TRY( lr20xx_system_set_dio_function( context, LR20XX_SYSTEM_DIO_5, LR20XX_SYSTEM_DIO_FUNC_NONE,
                                         LR20XX_SYSTEM_DIO_DRIVE_NONE ) );
    TRY( lr20xx_system_set_dio_function( context, LR20XX_SYSTEM_DIO_6, LR20XX_SYSTEM_DIO_FUNC_NONE,
                                         LR20XX_SYSTEM_DIO_DRIVE_NONE ) );
    TRY( lr20xx_system_set_dio_function( context, LR20XX_SYSTEM_DIO_7, LR20XX_SYSTEM_DIO_FUNC_IRQ,
                                         LR20XX_SYSTEM_DIO_DRIVE_NONE ) );

    const lr20xx_system_dio_t rf_dios[] = {
        LR20XX_SYSTEM_DIO_8, LR20XX_SYSTEM_DIO_9, LR20XX_SYSTEM_DIO_10, LR20XX_SYSTEM_DIO_11,
    };
    const lr20xx_system_dio_rf_switch_cfg_t rf_cfg[] = {
        LR20XX_SYSTEM_DIO_RF_SWITCH_WHEN_TX_LF,
        LR20XX_SYSTEM_DIO_RF_SWITCH_WHEN_RX_LF,
        LR20XX_SYSTEM_DIO_RF_SWITCH_WHEN_RX_HF,
        LR20XX_SYSTEM_DIO_RF_SWITCH_WHEN_TX_HF,
    };

    for( unsigned int i = 0; i < 4; i++ )
    {
        TRY( lr20xx_system_set_dio_function( context, rf_dios[i], LR20XX_SYSTEM_DIO_FUNC_RF_SWITCH,
                                             LR20XX_SYSTEM_DIO_DRIVE_NONE ) );
        TRY( lr20xx_system_set_dio_rf_switch_cfg( context, rf_dios[i], rf_cfg[i] ) );
    }

    const uint32_t irq_mask = LR20XX_SYSTEM_IRQ_TX_TIMESTAMP | LR20XX_SYSTEM_IRQ_TX_DONE |
                              LR20XX_SYSTEM_IRQ_RX_DONE | LR20XX_SYSTEM_IRQ_TIMEOUT | LR20XX_SYSTEM_IRQ_CRC_ERROR |
                              LR20XX_SYSTEM_IRQ_LEN_ERROR | LR20XX_SYSTEM_IRQ_ERROR | LR20XX_SYSTEM_IRQ_CMD_ERROR;
    TRY( lr20xx_system_set_dio_irq_cfg( context, LR20XX_SYSTEM_DIO_7, irq_mask ) );
    return WP35_OK;
}

int32_t wp35_probe( const void* context, wp35_probe_result_t* result )
{
    if( context == NULL || result == NULL )
    {
        return WP35_INVALID;
    }
    lr20xx_system_version_t version = { 0 };
    lr20xx_system_errors_t errors = 0;
    lr20xx_patch_version_t patch = { 0 };
    TRY( lr20xx_system_get_version( context, &version ) );
    TRY( lr20xx_system_get_errors( context, &errors ) );
    TRY( lr20xx_patch_get_version( context, &patch ) );
    result->major = version.major;
    result->minor = version.minor;
    result->errors = errors;
    result->initialization_warnings = 0;
    result->pram_loaded = patch.is_pram_loaded ? 1 : 0;
    result->pram_type = patch.pram_type;
    result->pram_version = patch.pram_version;
    return WP35_OK;
}

int32_t wp35_reset_and_init( const void* context, wp35_probe_result_t* result )
{
    if( context == NULL || result == NULL )
    {
        return WP35_INVALID;
    }
    TRY( lr20xx_system_reset( context ) );
    TRY( lr20xx_pram_load_pram_lr2021( context ) );

    /* A successful SPI transfer alone does not prove that the patch was activated. */
    lr20xx_patch_version_t patch = { 0 };
    TRY( lr20xx_patch_get_version( context, &patch ) );
    if( !patch.is_pram_loaded )
    {
        return WP35_PRAM_ERROR;
    }

    TRY( lr20xx_system_set_reg_mode( context, LR20XX_SYSTEM_REG_MODE_DCDC ) );
    TRY( lr20xx_system_set_tcxo_mode( context, LR20XX_SYSTEM_TCXO_CTRL_3_0V, 96000 ) );
    TRY( lr20xx_system_cfg_lfclk( context, LR20XX_SYSTEM_LFCLK_RC ) );

    lr20xx_system_errors_t errors = 0;
    TRY( lr20xx_system_get_errors( context, &errors ) );
    if( errors != 0 )
    {
        TRY( lr20xx_system_clear_errors( context ) );
    }
    TRY( wp35_configure_dios( context ) );

    const lr20xx_radio_common_front_end_calibration_value_t calibration[] = {
        { LR20XX_RADIO_COMMON_RX_PATH_LF, 870000000 },
        { LR20XX_RADIO_COMMON_RX_PATH_LF, 920000000 },
        { LR20XX_RADIO_COMMON_RX_PATH_HF, 2441000000 },
    };
    TRY( lr20xx_radio_common_calibrate_front_end_helper( context, calibration, 3 ) );

    /* 511-byte frames do not fit in the LR2021's default 256-byte FIFOs. */
    TRY( lr20xx_radio_fifo_configure_1024_byte_tx_fifo( context ) );
    TRY( lr20xx_radio_fifo_configure_1024_byte_rx_fifo( context ) );
    TRY( lr20xx_radio_fifo_1024_byte_tx_fifo_store_retention_mem( context, 0, 1 ) );
    TRY( lr20xx_radio_fifo_1024_byte_rx_fifo_store_retention_mem( context, 2, 3 ) );
    TRY( lr20xx_workarounds_1024_byte_fifo_cfg_irq_store_retention_mem( context, 4, 5 ) );

    TRY( lr20xx_system_set_standby_mode( context, LR20XX_SYSTEM_STANDBY_MODE_XOSC ) );

    /* SRC calibration measures self-reception while the receiver front end is
     * being calibrated. If another node is already transmitting nearby, its
     * in-band signal can make SRC calibration fail, saturate, or exceed its
     * tolerance (bits 13..15). SRC is not used by this half-duplex FLRC
     * profile, so preserve those flags as startup warnings instead of making
     * startup order a hard requirement. All other error bits remain fatal. */
    const lr20xx_system_errors_t src_warning_mask = LR20XX_SYSTEM_ERRORS_SRC_CALIB_MASK |
                                                       LR20XX_SYSTEM_ERRORS_SRC_SATURATION_CALIB_MASK |
                                                       LR20XX_SYSTEM_ERRORS_SRC_TOLERANCE_CALIB_MASK;
    TRY( lr20xx_system_get_errors( context, &errors ) );
    lr20xx_system_errors_t initialization_warnings = errors & src_warning_mask;
    const lr20xx_system_errors_t fatal_errors = errors & ~src_warning_mask;
    if( errors != 0 )
    {
        TRY( lr20xx_system_clear_errors( context ) );
    }
    TRY( wp35_probe( context, result ) );
    initialization_warnings |= result->errors & src_warning_mask;
    result->errors = fatal_errors | ( result->errors & ~src_warning_mask );
    result->initialization_warnings = initialization_warnings;
    return WP35_OK;
}

int32_t wp35_configure_flrc( const void* context, uint32_t frequency_hz, int8_t power_dbm, uint8_t coding_rate,
                            uint8_t pulse_shape )
{
    if( context == NULL || frequency_hz < 850000000 || frequency_hz > 940000000 ||
        power_dbm < WP35_MIN_POWER_DBM || power_dbm > WP35_MAX_POWER_DBM || coding_rate > WP35_CR_3_4 ||
        pulse_shape > WP35_PULSE_SHAPE_BT_1 )
    {
        return WP35_INVALID;
    }

    const wp35_pa_value_t pa = wp35_lf_pa_table[power_dbm - WP35_MIN_POWER_DBM];
    const lr20xx_radio_common_pa_cfg_t pa_cfg = {
        .pa_sel = LR20XX_RADIO_COMMON_PA_SEL_LF,
        .pa_lf_mode = LR20XX_RADIO_COMMON_PA_LF_MODE_FSM,
        .pa_lf_duty_cycle = pa.duty_cycle,
        .pa_lf_slices = pa.slices,
        .pa_hf_duty_cycle = 16,
    };
    lr20xx_radio_flrc_pulse_shape_t shape = LR20XX_RADIO_FLRC_PULSE_SHAPE_OFF;
    if( pulse_shape == WP35_PULSE_SHAPE_BT_05 )
    {
        shape = LR20XX_RADIO_FLRC_PULSE_SHAPE_BT_05;
    }
    else if( pulse_shape == WP35_PULSE_SHAPE_BT_1 )
    {
        shape = LR20XX_RADIO_FLRC_PULSE_SHAPE_BT_1;
    }
    const lr20xx_radio_flrc_mod_params_t mod = {
        .br_bw = LR20XX_RADIO_FLRC_BR_2_600_BW_2_666,
        .cr = coding_rate == WP35_CR_NONE ? LR20XX_RADIO_FLRC_CR_NONE : LR20XX_RADIO_FLRC_CR_3_4,
        .shape = shape,
    };
    const lr20xx_radio_flrc_pkt_params_t pkt = {
        .preamble_len = LR20XX_RADIO_FLRC_PREAMBLE_LEN_32_BITS,
        .sync_word_len = LR20XX_RADIO_FLRC_SYNCWORD_LENGTH_4_BYTES,
        .tx_syncword = LR20XX_RADIO_FLRC_TX_SYNCWORD_1,
        .match_sync_word = LR20XX_RADIO_FLRC_RX_MATCH_SYNCWORD_1,
        .header_type = LR20XX_RADIO_FLRC_PKT_VAR_LEN,
        .pld_len_in_bytes = WP35_MAX_PAYLOAD,
        .crc_type = LR20XX_RADIO_FLRC_CRC_2_BYTES,
    };
    static const uint8_t syncword[4] = { 0x12, 0xAD, 0x10, 0x21 };

    TRY( lr20xx_system_set_standby_mode( context, LR20XX_SYSTEM_STANDBY_MODE_XOSC ) );
    TRY( lr20xx_radio_common_set_rf_freq( context, frequency_hz ) );
    TRY( lr20xx_radio_common_set_rx_path( context, LR20XX_RADIO_COMMON_RX_PATH_LF,
                                          LR20XX_RADIO_COMMON_RX_PATH_BOOST_MODE_NONE ) );
    TRY( lr20xx_radio_common_set_pa_cfg( context, &pa_cfg ) );
    TRY( lr20xx_radio_common_set_tx_params( context, pa.half_power, LR20XX_RADIO_COMMON_RAMP_48_US ) );
    TRY( lr20xx_radio_common_set_rx_tx_fallback_mode( context, LR20XX_RADIO_FALLBACK_FS ) );
    TRY( lr20xx_radio_common_set_pkt_type( context, LR20XX_RADIO_COMMON_PKT_TYPE_FLRC ) );
    TRY( lr20xx_radio_flrc_set_modulation_params( context, &mod ) );
    TRY( lr20xx_radio_flrc_set_pkt_params( context, &pkt ) );
    TRY( lr20xx_radio_flrc_set_syncword( context, 1, syncword ) );
    TRY( lr20xx_workarounds_1024_byte_fifo_cfg_irq(
        context, LR20XX_RADIO_FIFO_FLAG_OVERFLOW | LR20XX_RADIO_FIFO_FLAG_UNDERFLOW,
        LR20XX_RADIO_FIFO_FLAG_OVERFLOW | LR20XX_RADIO_FIFO_FLAG_UNDERFLOW, 0, 0, 0, 0 ) );
    TRY( lr20xx_radio_fifo_clear_irq_flags( context, 0x3F, 0x3F ) );
    TRY( lr20xx_system_clear_irq_status( context, LR20XX_SYSTEM_IRQ_ALL_MASK ) );
    TRY( lr20xx_radio_fifo_clear_rx( context ) );
    TRY( lr20xx_radio_fifo_clear_tx( context ) );
    return WP35_OK;
}

int32_t wp35_start_tx( const void* context, const uint8_t* data, uint16_t length )
{
    if( context == NULL || data == NULL || length < WP35_MIN_PAYLOAD || length > WP35_MAX_PAYLOAD )
    {
        return WP35_INVALID;
    }
    TRY( lr20xx_system_clear_irq_status( context, LR20XX_SYSTEM_IRQ_ALL_MASK ) );
    TRY( lr20xx_radio_fifo_clear_tx( context ) );
    TRY( lr20xx_radio_fifo_write_tx( context, data, length ) );
    TRY( lr20xx_radio_common_set_tx( context, 100 ) );
    return WP35_OK;
}

int32_t wp35_start_burst_tx( const void* context, const uint8_t* first, const uint8_t* second, uint16_t length )
{
    if( context == NULL || first == NULL || second == NULL || length != WP35_MAX_PAYLOAD )
    {
        return WP35_INVALID;
    }

    TRY( lr20xx_system_clear_irq_status( context, LR20XX_SYSTEM_IRQ_ALL_MASK ) );
    TRY( lr20xx_radio_fifo_clear_tx( context ) );
    TRY( lr20xx_radio_fifo_write_tx( context, first, length ) );
    TRY( lr20xx_radio_fifo_write_tx( context, second, length ) );
    /* Match Semtech's FLRC burst path: each packet is started without a radio
     * timeout; the host-side DIO7 deadline is responsible for aborting a
     * stalled burst. */
    TRY( lr20xx_radio_common_set_tx( context, 0 ) );
    return WP35_OK;
}

int32_t wp35_continue_burst_tx( const void* context, const uint8_t* next, uint16_t length )
{
    if( context == NULL || next == NULL || length != WP35_MAX_PAYLOAD )
    {
        return WP35_INVALID;
    }

    /* The next packet is already queued. Start it before refilling the freed half. */
    TRY( lr20xx_radio_common_set_tx( context, 0 ) );
    TRY( lr20xx_radio_fifo_write_tx( context, next, length ) );
    return WP35_OK;
}

int32_t wp35_stop_burst_tx( const void* context )
{
    if( context == NULL )
    {
        return WP35_INVALID;
    }
    TRY( lr20xx_system_set_standby_mode( context, LR20XX_SYSTEM_STANDBY_MODE_XOSC ) );
    TRY( lr20xx_radio_fifo_clear_tx( context ) );
    TRY( lr20xx_system_clear_irq_status( context, LR20XX_SYSTEM_IRQ_ALL_MASK ) );
    return WP35_OK;
}

int32_t wp35_set_payload_length( const void* context, uint16_t length )
{
    if( context == NULL || length < WP35_MIN_PAYLOAD || length > WP35_MAX_PAYLOAD )
    {
        return WP35_INVALID;
    }
    const lr20xx_radio_flrc_pkt_params_t pkt = {
        .preamble_len = LR20XX_RADIO_FLRC_PREAMBLE_LEN_32_BITS,
        .sync_word_len = LR20XX_RADIO_FLRC_SYNCWORD_LENGTH_4_BYTES,
        .tx_syncword = LR20XX_RADIO_FLRC_TX_SYNCWORD_1,
        .match_sync_word = LR20XX_RADIO_FLRC_RX_MATCH_SYNCWORD_1,
        .header_type = LR20XX_RADIO_FLRC_PKT_VAR_LEN,
        .pld_len_in_bytes = length,
        .crc_type = LR20XX_RADIO_FLRC_CRC_2_BYTES,
    };
    TRY( lr20xx_radio_flrc_set_pkt_params( context, &pkt ) );
    return WP35_OK;
}

int32_t wp35_start_continuous_rx( const void* context )
{
    if( context == NULL )
    {
        return WP35_INVALID;
    }
    TRY( lr20xx_system_clear_irq_status( context, LR20XX_SYSTEM_IRQ_ALL_MASK ) );
    TRY( lr20xx_radio_fifo_clear_rx( context ) );
    TRY( lr20xx_radio_common_set_rx_with_timeout_in_rtc_step( context, 0x00FFFFFF ) );
    return WP35_OK;
}

int32_t wp35_recover_rx_after_error( const void* context )
{
    if( context == NULL )
    {
        return WP35_INVALID;
    }

    /* Once the extended RX FIFO loses a packet boundary, clearing the FIFO
     * while continuous RX remains active is not sufficient: the packet engine
     * can immediately append the following packet using the stale state. Stop
     * the packet engine first, clear both IRQ domains and the FIFO, then enter
     * continuous RX again from a known boundary. */
    TRY( lr20xx_system_set_standby_mode( context, LR20XX_SYSTEM_STANDBY_MODE_XOSC ) );
    TRY( lr20xx_system_clear_irq_status( context, LR20XX_SYSTEM_IRQ_ALL_MASK ) );
    TRY( lr20xx_radio_fifo_clear_irq_flags( context, 0x3F, 0x3F ) );
    TRY( lr20xx_radio_fifo_clear_rx( context ) );
    TRY( lr20xx_radio_common_set_rx_with_timeout_in_rtc_step( context, 0x00FFFFFF ) );
    return WP35_OK;
}

int32_t wp35_reset_rx_stats( const void* context )
{
    if( context == NULL )
    {
        return WP35_INVALID;
    }
    return lr20xx_radio_common_reset_rx_stats( context ) == 0 ? WP35_OK : WP35_ERROR;
}

int32_t wp35_get_rx_stats( const void* context, wp35_flrc_rx_stats_t* stats )
{
    if( context == NULL || stats == NULL )
    {
        return WP35_INVALID;
    }
    lr20xx_radio_flrc_rx_stats_t radio_stats = { 0 };
    TRY( lr20xx_radio_flrc_get_rx_stats( context, &radio_stats ) );
    stats->received_packets = radio_stats.received_packets;
    stats->crc_errors       = radio_stats.crc_errors;
    stats->length_errors    = radio_stats.length_errors;
    stats->crc_ok           = radio_stats.crc_ok;
    return WP35_OK;
}

int32_t wp35_read_packet( const void* context, uint8_t* data, uint16_t capacity, wp35_rx_result_t* result )
{
    if( context == NULL || data == NULL || result == NULL )
    {
        return WP35_INVALID;
    }
    uint16_t length = 0;
    lr20xx_radio_flrc_pkt_status_t status = { 0 };
    TRY( lr20xx_radio_common_get_rx_packet_length( context, &length ) );
    if( length < WP35_MIN_PAYLOAD || length > capacity || length > WP35_MAX_PAYLOAD )
    {
        return WP35_INVALID;
    }
    TRY( lr20xx_radio_flrc_get_pkt_status( context, &status ) );
    TRY( lr20xx_radio_fifo_read_rx( context, data, length ) );
    result->length = length;
    result->rssi_x2 = ( int16_t ) ( status.rssi_avg_in_dbm * 2 - status.rssi_avg_half_dbm_count );
    return WP35_OK;
}

int32_t wp35_get_and_clear_irq( const void* context, uint32_t* irq )
{
    if( context == NULL || irq == NULL )
    {
        return WP35_INVALID;
    }
    TRY( lr20xx_system_get_and_clear_irq_status( context, irq ) );
    return WP35_OK;
}

int32_t wp35_get_errors( const void* context, uint16_t* errors )
{
    if( context == NULL || errors == NULL )
    {
        return WP35_INVALID;
    }
    TRY( lr20xx_system_get_errors( context, errors ) );
    return WP35_OK;
}

int32_t wp35_get_and_clear_fifo_flags( const void* context, uint8_t* rx_flags, uint8_t* tx_flags )
{
    if( context == NULL || rx_flags == NULL || tx_flags == NULL )
    {
        return WP35_INVALID;
    }
    TRY( lr20xx_radio_fifo_get_and_clear_irq_flags( context, rx_flags, tx_flags ) );
    return WP35_OK;
}

const char* wp35_driver_version( void )
{
    return lr20xx_driver_version_get_version_string( );
}
