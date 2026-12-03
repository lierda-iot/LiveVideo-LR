//! Narrow Rust FFI around Semtech's LR20xx C driver.
//!
//! The C driver calls the `lr20xx_hal_*` symbols exported below. All raw
//! pointers and unwind protection are kept in this crate.

use std::ffi::{c_char, c_void, CStr};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::slice;
use std::sync::Mutex;
use std::time::Duration;

use thiserror::Error;

pub const MIN_PAYLOAD: usize = 6;
pub const MAX_PAYLOAD: usize = 511;
pub const INIT_WARNING_SRC_MASK: u16 = 0xE000;

pub const IRQ_TX_TIMESTAMP: u32 = 1 << 3;
pub const IRQ_ERROR: u32 = 1 << 16;
pub const IRQ_CMD_ERROR: u32 = 1 << 17;
pub const IRQ_RX_DONE: u32 = 1 << 18;
pub const IRQ_TX_DONE: u32 = 1 << 19;
pub const IRQ_TIMEOUT: u32 = 1 << 21;
pub const IRQ_CRC_ERROR: u32 = 1 << 22;
pub const IRQ_LEN_ERROR: u32 = 1 << 23;

const HAL_OK: i32 = 0;
const HAL_ERROR: i32 = 3;

/// Platform operations needed by the Semtech C driver.
pub trait Hal: Send {
    fn reset(&mut self) -> Result<(), String>;
    fn wakeup(&mut self) -> Result<(), String>;
    fn write(&mut self, command: &[u8], data: &[u8]) -> Result<(), String>;
    fn read(&mut self, command: &[u8], data: &mut [u8]) -> Result<(), String>;
    fn direct_read(&mut self, data: &mut [u8]) -> Result<(), String>;
    fn direct_read_fifo(&mut self, command: &[u8], data: &mut [u8]) -> Result<(), String>;
    fn wait_irq(&mut self, timeout: Duration) -> Result<bool, String>;
}

struct HalContext {
    hal: Mutex<Box<dyn Hal>>,
    last_error: Mutex<Option<String>>,
}

impl HalContext {
    fn record_error(&self, message: String) {
        if let Ok(mut last) = self.last_error.lock() {
            *last = Some(message);
        }
    }

    fn error(&self) -> Option<String> {
        self.last_error.lock().ok().and_then(|v| v.clone())
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct ProbeResultRaw {
    major: u8,
    minor: u8,
    errors: u16,
    initialization_warnings: u16,
    pram_loaded: u8,
    pram_type: u8,
    pram_version: u8,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct RxResultRaw {
    length: u16,
    rssi_x2: i16,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct FlrcRxStatsRaw {
    received_packets: u16,
    crc_errors: u16,
    length_errors: u16,
    crc_ok: u16,
}

extern "C" {
    fn wp35_reset_and_init(context: *const c_void, result: *mut ProbeResultRaw) -> i32;
    fn wp35_probe(context: *const c_void, result: *mut ProbeResultRaw) -> i32;
    fn wp35_configure_flrc(
        context: *const c_void,
        frequency_hz: u32,
        power_dbm: i8,
        coding_rate: u8,
        pulse_shape: u8,
    ) -> i32;
    fn wp35_set_payload_length(context: *const c_void, length: u16) -> i32;
    fn wp35_start_tx(context: *const c_void, data: *const u8, length: u16) -> i32;
    fn wp35_start_burst_tx(
        context: *const c_void,
        first: *const u8,
        second: *const u8,
        length: u16,
    ) -> i32;
    fn wp35_continue_burst_tx(context: *const c_void, next: *const u8, length: u16) -> i32;
    fn wp35_stop_burst_tx(context: *const c_void) -> i32;
    fn wp35_start_continuous_rx(context: *const c_void) -> i32;
    fn wp35_recover_rx_after_error(context: *const c_void) -> i32;
    fn wp35_reset_rx_stats(context: *const c_void) -> i32;
    fn wp35_get_rx_stats(context: *const c_void, stats: *mut FlrcRxStatsRaw) -> i32;
    fn wp35_read_packet(
        context: *const c_void,
        data: *mut u8,
        capacity: u16,
        result: *mut RxResultRaw,
    ) -> i32;
    fn wp35_get_and_clear_irq(context: *const c_void, irq: *mut u32) -> i32;
    fn wp35_get_and_clear_fifo_flags(
        context: *const c_void,
        rx_flags: *mut u8,
        tx_flags: *mut u8,
    ) -> i32;
    fn wp35_get_errors(context: *const c_void, errors: *mut u16) -> i32;
    fn wp35_driver_version() -> *const c_char;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodingRate {
    None,
    Cr3_4,
}

impl CodingRate {
    fn raw(self) -> u8 {
        match self {
            Self::None => 0,
            Self::Cr3_4 => 1,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PulseShape {
    Off,
    Bt05,
    Bt1,
}

impl PulseShape {
    fn raw(self) -> u8 {
        match self {
            Self::Off => 0,
            Self::Bt05 => 1,
            Self::Bt1 => 2,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ProbeResult {
    pub major: u8,
    pub minor: u8,
    pub errors: u16,
    /// Recoverable error flags observed and cleared during initialization.
    pub initialization_warnings: u16,
    pub driver_version: &'static str,
    pub pram_loaded: bool,
    pub pram_type: u8,
    pub pram_version: u8,
}

#[derive(Debug, Clone, Copy)]
pub struct RxResult {
    pub length: usize,
    /// RSSI in half-dBm units. Divide by two for dBm.
    pub rssi_x2: i16,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FlrcRxStats {
    pub received_packets: u16,
    pub crc_errors: u16,
    pub length_errors: u16,
    pub crc_ok: u16,
}

#[derive(Debug, Error)]
pub enum Error {
    #[error("payload length {0} is outside {MIN_PAYLOAD}..={MAX_PAYLOAD}")]
    PayloadLength(usize),
    #[error("invalid FLRC frequency {0} Hz; WP35 profile supports 850000000..=940000000 Hz")]
    Frequency(u32),
    #[error("invalid LF output power {0} dBm; expected -9..=22")]
    Power(i8),
    #[error("{operation} failed (C status {status}){detail}")]
    Driver {
        operation: &'static str,
        status: i32,
        detail: String,
    },
    #[error("HAL failed: {0}")]
    Hal(String),
}

/// Owns the opaque context passed to the Semtech C driver.
pub struct RawRadio {
    context: Box<HalContext>,
    tx_payload_length: usize,
}

impl RawRadio {
    pub fn new(hal: impl Hal + 'static) -> Self {
        Self {
            context: Box::new(HalContext {
                hal: Mutex::new(Box::new(hal)),
                last_error: Mutex::new(None),
            }),
            tx_payload_length: MAX_PAYLOAD,
        }
    }

    fn context_ptr(&self) -> *const c_void {
        (&*self.context as *const HalContext).cast()
    }

    fn check(&self, operation: &'static str, status: i32) -> Result<(), Error> {
        if status == 0 {
            Ok(())
        } else {
            let detail = self
                .context
                .error()
                .map(|v| format!(": {v}"))
                .unwrap_or_default();
            Err(Error::Driver {
                operation,
                status,
                detail,
            })
        }
    }

    pub fn reset_and_init(&mut self) -> Result<ProbeResult, Error> {
        let mut raw = ProbeResultRaw::default();
        let status = unsafe { wp35_reset_and_init(self.context_ptr(), &mut raw) };
        self.check("reset/init", status)?;
        Ok(self.probe_from(raw))
    }

    pub fn probe(&mut self) -> Result<ProbeResult, Error> {
        let mut raw = ProbeResultRaw::default();
        let status = unsafe { wp35_probe(self.context_ptr(), &mut raw) };
        self.check("probe", status)?;
        Ok(self.probe_from(raw))
    }

    fn probe_from(&self, raw: ProbeResultRaw) -> ProbeResult {
        let version = unsafe { wp35_driver_version() };
        let driver_version = if version.is_null() {
            "unknown"
        } else {
            unsafe { CStr::from_ptr(version) }
                .to_str()
                .unwrap_or("invalid")
        };
        ProbeResult {
            major: raw.major,
            minor: raw.minor,
            errors: raw.errors,
            initialization_warnings: raw.initialization_warnings,
            driver_version,
            pram_loaded: raw.pram_loaded != 0,
            pram_type: raw.pram_type,
            pram_version: raw.pram_version,
        }
    }

    pub fn configure_flrc(
        &mut self,
        frequency_hz: u32,
        power_dbm: i8,
        coding_rate: CodingRate,
        pulse_shape: PulseShape,
    ) -> Result<(), Error> {
        if !(850_000_000..=940_000_000).contains(&frequency_hz) {
            return Err(Error::Frequency(frequency_hz));
        }
        if !(-9..=22).contains(&power_dbm) {
            return Err(Error::Power(power_dbm));
        }
        let status = unsafe {
            wp35_configure_flrc(
                self.context_ptr(),
                frequency_hz,
                power_dbm,
                coding_rate.raw(),
                pulse_shape.raw(),
            )
        };
        self.check("configure FLRC", status)?;
        self.tx_payload_length = MAX_PAYLOAD;
        Ok(())
    }

    pub fn start_tx(&mut self, payload: &[u8]) -> Result<(), Error> {
        validate_payload_length(payload.len())?;
        if payload.len() != self.tx_payload_length {
            let status =
                unsafe { wp35_set_payload_length(self.context_ptr(), payload.len() as u16) };
            self.check("set TX payload length", status)?;
            self.tx_payload_length = payload.len();
        }
        let status =
            unsafe { wp35_start_tx(self.context_ptr(), payload.as_ptr(), payload.len() as u16) };
        self.check("start TX", status)
    }

    pub fn start_burst_tx(&mut self, first: &[u8], second: &[u8]) -> Result<(), Error> {
        validate_burst_payload(first)?;
        validate_burst_payload(second)?;
        let status = unsafe {
            wp35_start_burst_tx(
                self.context_ptr(),
                first.as_ptr(),
                second.as_ptr(),
                MAX_PAYLOAD as u16,
            )
        };
        self.check("start burst TX", status)
    }

    pub fn continue_burst_tx(&mut self, next: &[u8]) -> Result<(), Error> {
        validate_burst_payload(next)?;
        let status = unsafe {
            wp35_continue_burst_tx(self.context_ptr(), next.as_ptr(), MAX_PAYLOAD as u16)
        };
        self.check("continue burst TX", status)
    }

    pub fn stop_burst_tx(&mut self) -> Result<(), Error> {
        let status = unsafe { wp35_stop_burst_tx(self.context_ptr()) };
        self.check("stop burst TX", status)
    }

    pub fn start_continuous_rx(&mut self) -> Result<(), Error> {
        if self.tx_payload_length != MAX_PAYLOAD {
            let status = unsafe { wp35_set_payload_length(self.context_ptr(), MAX_PAYLOAD as u16) };
            self.check("restore RX maximum payload length", status)?;
            self.tx_payload_length = MAX_PAYLOAD;
        }
        let status = unsafe { wp35_start_continuous_rx(self.context_ptr()) };
        self.check("start continuous RX", status)
    }

    pub fn recover_rx_after_error(&mut self) -> Result<(), Error> {
        let status = unsafe { wp35_recover_rx_after_error(self.context_ptr()) };
        self.check("clear RX FIFO after packet error", status)
    }

    pub fn reset_rx_stats(&mut self) -> Result<(), Error> {
        let status = unsafe { wp35_reset_rx_stats(self.context_ptr()) };
        self.check("reset FLRC RX statistics", status)
    }

    pub fn get_rx_stats(&mut self) -> Result<FlrcRxStats, Error> {
        let mut raw = FlrcRxStatsRaw::default();
        let status = unsafe { wp35_get_rx_stats(self.context_ptr(), &mut raw) };
        self.check("get FLRC RX statistics", status)?;
        Ok(FlrcRxStats {
            received_packets: raw.received_packets,
            crc_errors: raw.crc_errors,
            length_errors: raw.length_errors,
            crc_ok: raw.crc_ok,
        })
    }

    pub fn read_packet(&mut self, buffer: &mut [u8]) -> Result<RxResult, Error> {
        if buffer.len() < MIN_PAYLOAD || buffer.len() > MAX_PAYLOAD {
            return Err(Error::PayloadLength(buffer.len()));
        }
        let mut raw = RxResultRaw::default();
        let status = unsafe {
            wp35_read_packet(
                self.context_ptr(),
                buffer.as_mut_ptr(),
                buffer.len() as u16,
                &mut raw,
            )
        };
        self.check("read RX FIFO", status)?;
        Ok(RxResult {
            length: raw.length as usize,
            rssi_x2: raw.rssi_x2,
        })
    }

    pub fn get_and_clear_irq(&mut self) -> Result<u32, Error> {
        let mut irq = 0;
        let status = unsafe { wp35_get_and_clear_irq(self.context_ptr(), &mut irq) };
        self.check("get/clear IRQ", status)?;
        Ok(irq)
    }

    pub fn get_errors(&mut self) -> Result<u16, Error> {
        let mut errors = 0;
        let status = unsafe { wp35_get_errors(self.context_ptr(), &mut errors) };
        self.check("get device errors", status)?;
        Ok(errors)
    }

    pub fn get_and_clear_fifo_flags(&mut self) -> Result<(u8, u8), Error> {
        let mut rx_flags = 0;
        let mut tx_flags = 0;
        let status = unsafe {
            wp35_get_and_clear_fifo_flags(self.context_ptr(), &mut rx_flags, &mut tx_flags)
        };
        self.check("get/clear FIFO flags", status)?;
        Ok((rx_flags, tx_flags))
    }

    pub fn wait_irq(&mut self, timeout: Duration) -> Result<bool, Error> {
        let mut hal = self
            .context
            .hal
            .lock()
            .map_err(|_| Error::Hal("HAL mutex poisoned".into()))?;
        hal.wait_irq(timeout).map_err(Error::Hal)
    }
}

pub fn validate_payload_length(length: usize) -> Result<(), Error> {
    if (MIN_PAYLOAD..=MAX_PAYLOAD).contains(&length) {
        Ok(())
    } else {
        Err(Error::PayloadLength(length))
    }
}

fn validate_burst_payload(payload: &[u8]) -> Result<(), Error> {
    if payload.len() == MAX_PAYLOAD {
        Ok(())
    } else {
        Err(Error::PayloadLength(payload.len()))
    }
}

fn context<'a>(raw: *const c_void) -> Result<&'a HalContext, ()> {
    if raw.is_null() {
        Err(())
    } else {
        Ok(unsafe { &*raw.cast::<HalContext>() })
    }
}

fn input_slice<'a>(ptr: *const u8, length: u16) -> Result<&'a [u8], ()> {
    if length == 0 {
        Ok(&[])
    } else if ptr.is_null() {
        Err(())
    } else {
        Ok(unsafe { slice::from_raw_parts(ptr, length as usize) })
    }
}

fn output_slice<'a>(ptr: *mut u8, length: u16) -> Result<&'a mut [u8], ()> {
    if length == 0 {
        Ok(&mut [])
    } else if ptr.is_null() {
        Err(())
    } else {
        Ok(unsafe { slice::from_raw_parts_mut(ptr, length as usize) })
    }
}

fn invoke(raw: *const c_void, f: impl FnOnce(&mut dyn Hal) -> Result<(), String>) -> i32 {
    let result = catch_unwind(AssertUnwindSafe(|| {
        let ctx = context(raw).map_err(|_| "null HAL context".to_owned())?;
        let mut hal = ctx
            .hal
            .lock()
            .map_err(|_| "HAL mutex poisoned".to_owned())?;
        match f(hal.as_mut()) {
            Ok(()) => Ok(()),
            Err(error) => {
                ctx.record_error(error.clone());
                Err(error)
            }
        }
    }));
    match result {
        Ok(Ok(())) => HAL_OK,
        Ok(Err(error)) => {
            if let Ok(ctx) = context(raw) {
                ctx.record_error(error);
            }
            HAL_ERROR
        }
        Err(_) => {
            if let Ok(ctx) = context(raw) {
                ctx.record_error("panic caught at FFI boundary".into());
            }
            HAL_ERROR
        }
    }
}

#[no_mangle]
pub extern "C" fn lr20xx_hal_reset(raw: *const c_void) -> i32 {
    invoke(raw, |hal| hal.reset())
}

#[no_mangle]
pub extern "C" fn lr20xx_hal_wakeup(raw: *const c_void) -> i32 {
    invoke(raw, |hal| hal.wakeup())
}

#[no_mangle]
pub extern "C" fn lr20xx_hal_write(
    raw: *const c_void,
    command: *const u8,
    command_length: u16,
    data: *const u8,
    data_length: u16,
) -> i32 {
    let Ok(command) = input_slice(command, command_length) else {
        return HAL_ERROR;
    };
    let Ok(data) = input_slice(data, data_length) else {
        return HAL_ERROR;
    };
    invoke(raw, |hal| hal.write(command, data))
}

#[no_mangle]
pub extern "C" fn lr20xx_hal_read(
    raw: *const c_void,
    command: *const u8,
    command_length: u16,
    data: *mut u8,
    data_length: u16,
) -> i32 {
    let Ok(command) = input_slice(command, command_length) else {
        return HAL_ERROR;
    };
    let Ok(data) = output_slice(data, data_length) else {
        return HAL_ERROR;
    };
    invoke(raw, |hal| hal.read(command, data))
}

#[no_mangle]
pub extern "C" fn lr20xx_hal_direct_read(
    raw: *const c_void,
    data: *mut u8,
    data_length: u16,
) -> i32 {
    let Ok(data) = output_slice(data, data_length) else {
        return HAL_ERROR;
    };
    invoke(raw, |hal| hal.direct_read(data))
}

#[no_mangle]
pub extern "C" fn lr20xx_hal_direct_read_fifo(
    raw: *const c_void,
    command: *const u8,
    command_length: u16,
    data: *mut u8,
    data_length: u16,
) -> i32 {
    let Ok(command) = input_slice(command, command_length) else {
        return HAL_ERROR;
    };
    let Ok(data) = output_slice(data, data_length) else {
        return HAL_ERROR;
    };
    invoke(raw, |hal| hal.direct_read_fifo(command, data))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    struct MockHal {
        writes: Arc<Mutex<Vec<(usize, usize)>>>,
        system_errors: u16,
    }

    impl Hal for MockHal {
        fn reset(&mut self) -> Result<(), String> {
            Ok(())
        }
        fn wakeup(&mut self) -> Result<(), String> {
            Ok(())
        }
        fn write(&mut self, command: &[u8], data: &[u8]) -> Result<(), String> {
            self.writes
                .lock()
                .unwrap()
                .push((command.len(), data.len()));
            Ok(())
        }
        fn read(&mut self, command: &[u8], data: &mut [u8]) -> Result<(), String> {
            data.fill(0);
            if command == [0x01, 0x06, 0x80, 0x0F, 0xF8, 0x01] {
                data.copy_from_slice(&[0x60, 0x0D, 0xB0, 0x02]);
            } else if command == [0x01, 0x06, 0x80, 0x0F, 0xFC, 0x01] {
                data.copy_from_slice(&[0x00, 0x02, 0x01, 0x00]);
            } else if command == [0x01, 0x10] {
                data.copy_from_slice(&self.system_errors.to_be_bytes());
            }
            Ok(())
        }
        fn direct_read(&mut self, data: &mut [u8]) -> Result<(), String> {
            data.fill(0);
            Ok(())
        }
        fn direct_read_fifo(&mut self, _: &[u8], data: &mut [u8]) -> Result<(), String> {
            data.fill(0);
            Ok(())
        }
        fn wait_irq(&mut self, _: Duration) -> Result<bool, String> {
            Ok(true)
        }
    }

    #[test]
    fn payload_boundaries_are_checked_before_ffi() {
        assert!(validate_payload_length(0).is_err());
        assert!(validate_payload_length(5).is_err());
        assert!(validate_payload_length(6).is_ok());
        assert!(validate_payload_length(255).is_ok());
        assert!(validate_payload_length(256).is_ok());
        assert!(validate_payload_length(511).is_ok());
        assert!(validate_payload_length(512).is_err());
    }

    #[test]
    fn tx_fifo_receives_all_511_bytes_in_one_hal_write() {
        let writes = Arc::new(Mutex::new(Vec::new()));
        let mut radio = RawRadio::new(MockHal {
            writes: writes.clone(),
            system_errors: 0,
        });
        radio.start_tx(&[0xA5; 511]).unwrap();
        assert!(writes
            .lock()
            .unwrap()
            .iter()
            .any(|&(command, data)| command == 2 && data == 511));
    }

    #[test]
    fn c_adapter_transmits_every_supported_boundary_without_truncation() {
        let writes = Arc::new(Mutex::new(Vec::new()));
        let mut radio = RawRadio::new(MockHal {
            writes: writes.clone(),
            system_errors: 0,
        });
        for length in [6, 255, 256, 511] {
            radio.start_tx(&vec![0x5A; length]).unwrap();
        }
        let fifo_lengths: Vec<_> = writes
            .lock()
            .unwrap()
            .iter()
            .filter_map(|&(command, data)| (command == 2 && data > 0).then_some(data))
            .collect();
        assert_eq!(fifo_lengths, [6, 255, 256, 511]);
    }

    #[test]
    fn burst_primes_two_packets_then_refills_one_packet() {
        let writes = Arc::new(Mutex::new(Vec::new()));
        let mut radio = RawRadio::new(MockHal {
            writes: writes.clone(),
            system_errors: 0,
        });
        let packet = [0xA5; MAX_PAYLOAD];

        radio.start_burst_tx(&packet, &packet).unwrap();
        radio.continue_burst_tx(&packet).unwrap();

        let fifo_lengths: Vec<_> = writes
            .lock()
            .unwrap()
            .iter()
            .filter_map(|&(command, data)| (command == 2 && data > 0).then_some(data))
            .collect();
        assert_eq!(fifo_lengths, [MAX_PAYLOAD, MAX_PAYLOAD, MAX_PAYLOAD]);
    }

    #[test]
    fn linked_lr20xx_driver_is_v2_0_2() {
        let version = unsafe { wp35_driver_version() };
        assert!(!version.is_null());
        assert_eq!(
            unsafe { CStr::from_ptr(version) }.to_str().unwrap(),
            "v2.0.2"
        );
    }

    #[test]
    fn reset_and_init_loads_and_verifies_the_complete_lr2021_pram() {
        let writes = Arc::new(Mutex::new(Vec::new()));
        let mut radio = RawRadio::new(MockHal {
            writes: writes.clone(),
            system_errors: 0,
        });

        let probe = radio.reset_and_init().unwrap();
        assert!(probe.pram_loaded);
        assert_eq!(probe.pram_type, 2);
        assert_eq!(probe.pram_version, 1);

        let writes = writes.lock().unwrap();
        let pram_blocks: Vec<_> = writes
            .iter()
            .filter_map(|&(command, data)| {
                (command == 5 && (data == 128 || data == 64)).then_some(data)
            })
            .collect();
        assert_eq!(pram_blocks.len(), 18);
        assert_eq!(pram_blocks.iter().sum::<usize>(), 2_240);
    }

    #[test]
    fn src_calibration_family_is_reported_as_recoverable_initialization_warnings() {
        for src_errors in [0x2000, 0x4000, 0x8000, INIT_WARNING_SRC_MASK] {
            let writes = Arc::new(Mutex::new(Vec::new()));
            let mut radio = RawRadio::new(MockHal {
                writes,
                system_errors: src_errors,
            });

            let probe = radio.reset_and_init().unwrap();
            assert_eq!(probe.errors, 0);
            assert_eq!(probe.initialization_warnings, src_errors);
        }
    }

    #[test]
    fn non_src_initialization_errors_remain_fatal_flags() {
        let writes = Arc::new(Mutex::new(Vec::new()));
        let mut radio = RawRadio::new(MockHal {
            writes,
            system_errors: INIT_WARNING_SRC_MASK | 0x0004,
        });

        let probe = radio.reset_and_init().unwrap();
        assert_eq!(probe.errors, 0x0004);
        assert_eq!(probe.initialization_warnings, INIT_WARNING_SRC_MASK);
    }
}
