/*
 * Linux/Rust adapter for Semtech's LR20xx driver.
 *
 * WP35 board values are derived from lierda-iot/esp_lora_driver 0.0.7,
 * commit 285d12d6644a1bc197fc6f0308af4e9c13d526d5.
 * SPDX-License-Identifier: BSD-3-Clause-Clear
 */
#ifndef WP35_ADAPTER_H
#define WP35_ADAPTER_H

#include <stdint.h>

typedef struct wp35_probe_result_s
{
    uint8_t major;
    uint8_t minor;
    uint16_t errors;
    uint16_t initialization_warnings;
    uint8_t pram_loaded;
    uint8_t pram_type;
    uint8_t pram_version;
} wp35_probe_result_t;

typedef struct wp35_rx_result_s
{
    uint16_t length;
    int16_t rssi_x2;
} wp35_rx_result_t;

typedef struct wp35_flrc_rx_stats_s
{
    uint16_t received_packets;
    uint16_t crc_errors;
    uint16_t length_errors;
    uint16_t crc_ok;
} wp35_flrc_rx_stats_t;

enum wp35_coding_rate_e
{
    WP35_CR_NONE = 0,
    WP35_CR_3_4 = 1,
};

enum wp35_pulse_shape_e
{
    WP35_PULSE_SHAPE_OFF = 0,
    WP35_PULSE_SHAPE_BT_05 = 1,
    WP35_PULSE_SHAPE_BT_1 = 2,
};

int32_t wp35_reset_and_init( const void* context, wp35_probe_result_t* result );
int32_t wp35_probe( const void* context, wp35_probe_result_t* result );
int32_t wp35_configure_flrc( const void* context, uint32_t frequency_hz, int8_t power_dbm, uint8_t coding_rate,
                            uint8_t pulse_shape );
int32_t wp35_set_payload_length( const void* context, uint16_t length );
int32_t wp35_start_tx( const void* context, const uint8_t* data, uint16_t length );
int32_t wp35_start_burst_tx( const void* context, const uint8_t* first, const uint8_t* second, uint16_t length );
int32_t wp35_continue_burst_tx( const void* context, const uint8_t* next, uint16_t length );
int32_t wp35_stop_burst_tx( const void* context );
int32_t wp35_start_continuous_rx( const void* context );
int32_t wp35_recover_rx_after_error( const void* context );
int32_t wp35_reset_rx_stats( const void* context );
int32_t wp35_get_rx_stats( const void* context, wp35_flrc_rx_stats_t* stats );
int32_t wp35_read_packet( const void* context, uint8_t* data, uint16_t capacity, wp35_rx_result_t* result );
int32_t wp35_get_and_clear_irq( const void* context, uint32_t* irq );
int32_t wp35_get_and_clear_fifo_flags( const void* context, uint8_t* rx_flags, uint8_t* tx_flags );
int32_t wp35_get_errors( const void* context, uint16_t* errors );
const char* wp35_driver_version( void );

#endif
