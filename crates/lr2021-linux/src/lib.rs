//! Safe, single-owner Linux interface for a WP35/LR2021 attached to a Pi.

use std::time::Duration;

use lr2021_sys::{CodingRate, FlrcRxStats, ProbeResult, PulseShape, RxResult};
use thiserror::Error;

#[derive(Debug, Clone)]
pub struct BoardConfig {
    pub spi_device: String,
    pub gpio_chip: String,
    pub spi_hz: u32,
    pub nss: u32,
    pub dio7: u32,
    pub busy: u32,
    pub reset: u32,
    pub busy_timeout: Duration,
}

impl Default for BoardConfig {
    fn default() -> Self {
        Self {
            spi_device: "/dev/spidev0.0".into(),
            gpio_chip: "/dev/gpiochip0".into(),
            spi_hz: 16_000_000,
            nss: 25,
            dio7: 22,
            busy: 27,
            reset: 17,
            busy_timeout: Duration::from_millis(250),
        }
    }
}

#[derive(Debug, Error)]
pub enum Error {
    #[error("platform error: {0}")]
    Platform(String),
    #[error(transparent)]
    Driver(#[from] lr2021_sys::Error),
    #[error("DIO7 IRQ timed out after {0:?}")]
    IrqTimeout(Duration),
    #[error("radio IRQ reported failure: mask=0x{irq:08x}, device_errors=0x{device_errors:04x}")]
    RadioIrq { irq: u32, device_errors: u16 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchedulingMode {
    Realtime,
    NiceFallback,
}

#[cfg(target_os = "linux")]
mod platform {
    use super::*;
    use gpio_cdev::{Chip, EventRequestFlags, LineEventHandle, LineHandle, LineRequestFlags};
    use lr2021_sys::{Hal, RawRadio, IRQ_CMD_ERROR, IRQ_ERROR, IRQ_TIMEOUT, IRQ_TX_DONE};
    use spidev::{SpiModeFlags, Spidev, SpidevOptions, SpidevTransfer};
    use std::io;
    use std::os::fd::AsRawFd;
    use std::thread;
    use std::time::Instant;

    const MAX_SPI_FRAME: usize = 2048;

    pub struct LinuxHal {
        spi: Spidev,
        nss: LineHandle,
        busy: LineHandle,
        reset: LineHandle,
        irq: LineEventHandle,
        busy_timeout: Duration,
        tx_scratch: Box<[u8; MAX_SPI_FRAME]>,
        rx_scratch: Box<[u8; MAX_SPI_FRAME]>,
    }

    impl LinuxHal {
        fn open(config: &BoardConfig) -> Result<Self, Error> {
            let mut spi = Spidev::open(&config.spi_device)
                .map_err(|e| Error::Platform(format!("open {}: {e}", config.spi_device)))?;
            let options = SpidevOptions::new()
                .bits_per_word(8)
                .max_speed_hz(config.spi_hz)
                .mode(SpiModeFlags::SPI_MODE_0 | SpiModeFlags::SPI_NO_CS)
                .build();
            spi.configure(&options)
                .map_err(|e| Error::Platform(format!("configure SPI: {e}")))?;

            let mut chip = Chip::new(&config.gpio_chip)
                .map_err(|e| Error::Platform(format!("open {}: {e}", config.gpio_chip)))?;
            let nss = chip
                .get_line(config.nss)
                .and_then(|line| line.request(LineRequestFlags::OUTPUT, 1, "lr2021-nss"))
                .map_err(|e| Error::Platform(format!("request NSS GPIO {}: {e}", config.nss)))?;
            let busy = chip
                .get_line(config.busy)
                .and_then(|line| line.request(LineRequestFlags::INPUT, 0, "lr2021-busy"))
                .map_err(|e| Error::Platform(format!("request BUSY GPIO {}: {e}", config.busy)))?;
            let reset = chip
                .get_line(config.reset)
                .and_then(|line| line.request(LineRequestFlags::OUTPUT, 1, "lr2021-reset"))
                .map_err(|e| Error::Platform(format!("request NRST GPIO {}: {e}", config.reset)))?;
            let irq = chip
                .get_line(config.dio7)
                .and_then(|line| {
                    line.events(
                        LineRequestFlags::INPUT,
                        EventRequestFlags::RISING_EDGE,
                        "lr2021-dio7",
                    )
                })
                .map_err(|e| Error::Platform(format!("request DIO7 GPIO {}: {e}", config.dio7)))?;

            Ok(Self {
                spi,
                nss,
                busy,
                reset,
                irq,
                busy_timeout: config.busy_timeout,
                tx_scratch: Box::new([0; MAX_SPI_FRAME]),
                rx_scratch: Box::new([0; MAX_SPI_FRAME]),
            })
        }

        fn wait_busy_low(&self) -> Result<(), String> {
            let start = Instant::now();
            loop {
                let value = self
                    .busy
                    .get_value()
                    .map_err(|e| format!("read BUSY: {e}"))?;
                if value == 0 {
                    return Ok(());
                }
                if start.elapsed() >= self.busy_timeout {
                    return Err(format!("BUSY stayed high for {:?}", self.busy_timeout));
                }
                thread::sleep(Duration::from_micros(25));
            }
        }

        fn select(&self) -> Result<(), String> {
            self.nss.set_value(0).map_err(|e| format!("NSS low: {e}"))
        }

        fn deselect(&self) -> Result<(), String> {
            self.nss.set_value(1).map_err(|e| format!("NSS high: {e}"))
        }

        fn transaction_write(&mut self, bytes: &[u8]) -> Result<(), String> {
            self.transaction_write_parts(bytes, &[])
        }

        fn transaction_write_parts(&mut self, command: &[u8], data: &[u8]) -> Result<(), String> {
            self.wait_busy_low()?;
            self.select()?;
            let transfer = if data.is_empty() {
                self.spi
                    .transfer(&mut SpidevTransfer::write(command))
                    .map_err(|e| format!("SPI write: {e}"))
            } else {
                let mut transfers = [SpidevTransfer::write(command), SpidevTransfer::write(data)];
                self.spi
                    .transfer_multiple(&mut transfers)
                    .map_err(|e| format!("SPI write: {e}"))
            };
            let deselect = self.deselect();
            transfer.and(deselect)
        }

        fn transaction_read_zeros(
            &mut self,
            command: &[u8],
            dummy_bytes: usize,
            data: &mut [u8],
        ) -> Result<(), String> {
            let total = command.len() + dummy_bytes + data.len();
            if total > MAX_SPI_FRAME {
                return Err(format!(
                    "SPI frame too large: {total} bytes (maximum {MAX_SPI_FRAME})"
                ));
            }
            self.tx_scratch[..command.len()].copy_from_slice(command);
            self.tx_scratch[command.len()..total].fill(0);
            self.rx_scratch[..total].fill(0);

            self.select()?;
            let result = self
                .spi
                .transfer(&mut SpidevTransfer::read_write(
                    &self.tx_scratch[..total],
                    &mut self.rx_scratch[..total],
                ))
                .map_err(|e| format!("SPI transfer: {e}"));
            let deselect = self.deselect();
            result.and(deselect)?;
            let offset = command.len() + dummy_bytes;
            data.copy_from_slice(&self.rx_scratch[offset..total]);
            Ok(())
        }
    }

    impl Hal for LinuxHal {
        fn reset(&mut self) -> Result<(), String> {
            self.reset
                .set_value(0)
                .map_err(|e| format!("NRST low: {e}"))?;
            thread::sleep(Duration::from_millis(1));
            self.reset
                .set_value(1)
                .map_err(|e| format!("NRST high: {e}"))?;
            self.wait_busy_low()
        }

        fn wakeup(&mut self) -> Result<(), String> {
            self.nss
                .set_value(0)
                .map_err(|e| format!("NSS wake low: {e}"))?;
            thread::sleep(Duration::from_millis(1));
            self.nss
                .set_value(1)
                .map_err(|e| format!("NSS wake high: {e}"))?;
            self.wait_busy_low()
        }

        fn write(&mut self, command: &[u8], data: &[u8]) -> Result<(), String> {
            self.transaction_write_parts(command, data)
        }

        fn read(&mut self, command: &[u8], data: &mut [u8]) -> Result<(), String> {
            self.transaction_write(command)?;
            self.wait_busy_low()?;
            self.transaction_read_zeros(&[], 2, data)
        }

        fn direct_read(&mut self, data: &mut [u8]) -> Result<(), String> {
            self.wait_busy_low()?;
            self.transaction_read_zeros(&[], 0, data)
        }

        fn direct_read_fifo(&mut self, command: &[u8], data: &mut [u8]) -> Result<(), String> {
            self.wait_busy_low()?;
            self.transaction_read_zeros(command, 0, data)
        }

        fn wait_irq(&mut self, timeout: Duration) -> Result<bool, String> {
            if timeout.is_zero() {
                return Ok(false);
            }
            // poll(2) takes whole milliseconds. Round a positive sub-ms tail up
            // instead of turning it into a busy loop at the end of a run.
            let timeout_ms = timeout.as_millis().max(1).min(i32::MAX as u128) as i32;
            let mut poll_fd = libc::pollfd {
                fd: self.irq.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            loop {
                let result = unsafe { libc::poll(&mut poll_fd, 1, timeout_ms) };
                if result > 0 {
                    return self
                        .irq
                        .get_event()
                        .map(|_| true)
                        .map_err(|e| format!("read DIO7 event: {e}"));
                } else if result == 0 {
                    return Ok(false);
                } else {
                    let error = io::Error::last_os_error();
                    if error.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(format!("poll DIO7: {error}"));
                }
            }
        }
    }

    pub struct Radio {
        raw: RawRadio,
    }

    impl Radio {
        pub fn open(config: &BoardConfig) -> Result<Self, Error> {
            Ok(Self {
                raw: RawRadio::new(LinuxHal::open(config)?),
            })
        }

        pub fn reset_and_init(&mut self) -> Result<ProbeResult, Error> {
            self.raw.reset_and_init().map_err(Into::into)
        }

        pub fn probe(&mut self) -> Result<ProbeResult, Error> {
            self.raw.probe().map_err(Into::into)
        }

        pub fn configure_flrc(
            &mut self,
            frequency_hz: u32,
            power_dbm: i8,
            coding_rate: CodingRate,
            pulse_shape: PulseShape,
        ) -> Result<(), Error> {
            self.raw
                .configure_flrc(frequency_hz, power_dbm, coding_rate, pulse_shape)
                .map_err(Into::into)
        }

        pub fn start_tx(&mut self, payload: &[u8]) -> Result<(), Error> {
            self.raw.start_tx(payload).map_err(Into::into)
        }

        pub fn start_burst_tx(&mut self, first: &[u8], second: &[u8]) -> Result<(), Error> {
            self.raw.start_burst_tx(first, second).map_err(Into::into)
        }

        pub fn continue_burst_tx(&mut self, next: &[u8]) -> Result<(), Error> {
            self.raw.continue_burst_tx(next).map_err(Into::into)
        }

        pub fn stop_burst_tx(&mut self) -> Result<(), Error> {
            self.raw.stop_burst_tx().map_err(Into::into)
        }

        pub fn send(&mut self, payload: &[u8], timeout: Duration) -> Result<(), Error> {
            self.start_tx(payload)?;
            let deadline = Instant::now() + timeout;
            loop {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() || !self.raw.wait_irq(remaining)? {
                    return Err(Error::IrqTimeout(timeout));
                }
                let irq = self.raw.get_and_clear_irq()?;
                if irq & IRQ_TX_DONE != 0 {
                    return Ok(());
                }
                if irq & (IRQ_ERROR | IRQ_CMD_ERROR | IRQ_TIMEOUT) != 0 {
                    return Err(Error::RadioIrq {
                        irq,
                        device_errors: self.raw.get_errors()?,
                    });
                }
            }
        }

        pub fn start_continuous_rx(&mut self) -> Result<(), Error> {
            self.raw.start_continuous_rx().map_err(Into::into)
        }

        pub fn recover_rx_after_error(&mut self) -> Result<(), Error> {
            self.raw.recover_rx_after_error().map_err(Into::into)
        }

        pub fn reset_rx_stats(&mut self) -> Result<(), Error> {
            self.raw.reset_rx_stats().map_err(Into::into)
        }

        pub fn get_rx_stats(&mut self) -> Result<FlrcRxStats, Error> {
            self.raw.get_rx_stats().map_err(Into::into)
        }

        pub fn wait_irq(&mut self, timeout: Duration) -> Result<Option<u32>, Error> {
            if self.raw.wait_irq(timeout)? {
                Ok(Some(self.raw.get_and_clear_irq()?))
            } else {
                Ok(None)
            }
        }

        pub fn read_packet(&mut self, buffer: &mut [u8]) -> Result<RxResult, Error> {
            self.raw.read_packet(buffer).map_err(Into::into)
        }

        pub fn get_errors(&mut self) -> Result<u16, Error> {
            self.raw.get_errors().map_err(Into::into)
        }

        pub fn get_and_clear_fifo_flags(&mut self) -> Result<(u8, u8), Error> {
            self.raw.get_and_clear_fifo_flags().map_err(Into::into)
        }
    }

    pub fn enable_realtime(cpu: usize, priority: i32) -> Result<SchedulingMode, Error> {
        unsafe {
            if cpu >= libc::CPU_SETSIZE as usize {
                return Err(Error::Platform(format!(
                    "realtime CPU {cpu} exceeds CPU_SETSIZE {}",
                    libc::CPU_SETSIZE
                )));
            }
            let mut set: libc::cpu_set_t = std::mem::zeroed();
            libc::CPU_ZERO(&mut set);
            libc::CPU_SET(cpu, &mut set);

            let mut param: libc::sched_param = std::mem::zeroed();
            param.sched_priority = priority;
            let thread = libc::pthread_self();
            let realtime_result = libc::pthread_setschedparam(thread, libc::SCHED_FIFO, &param);
            if realtime_result != 0 {
                let realtime_error = io::Error::from_raw_os_error(realtime_result);
                // DSI/DRM setup can otherwise deschedule the DIO7/SPI loop for
                // longer than the RX FIFO's one-packet margin. Retain CPU
                // isolation even when this kernel does not implement FIFO
                // scheduling, and combine it with the best nice priority.
                if libc::setpriority(libc::PRIO_PROCESS, 0, -20) != 0 {
                    return Err(Error::Platform(format!(
                        "pthread_setschedparam: {realtime_error}; setpriority(-20): {}",
                        io::Error::last_os_error()
                    )));
                }
                if libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &set) != 0 {
                    return Err(Error::Platform(format!(
                        "pthread_setschedparam: {realtime_error}; sched_setaffinity: {}",
                        io::Error::last_os_error()
                    )));
                }
                return Ok(SchedulingMode::NiceFallback);
            }
            if libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &set) != 0 {
                let affinity_error = io::Error::last_os_error();
                let mut normal: libc::sched_param = std::mem::zeroed();
                normal.sched_priority = 0;
                libc::pthread_setschedparam(thread, libc::SCHED_OTHER, &normal);
                return Err(Error::Platform(format!(
                    "sched_setaffinity: {affinity_error}"
                )));
            }
        }
        Ok(SchedulingMode::Realtime)
    }
}

#[cfg(not(target_os = "linux"))]
mod platform {
    use super::*;

    pub struct Radio;

    impl Radio {
        pub fn open(_: &BoardConfig) -> Result<Self, Error> {
            Err(unsupported())
        }
        pub fn reset_and_init(&mut self) -> Result<ProbeResult, Error> {
            Err(unsupported())
        }
        pub fn probe(&mut self) -> Result<ProbeResult, Error> {
            Err(unsupported())
        }
        pub fn configure_flrc(
            &mut self,
            _: u32,
            _: i8,
            _: CodingRate,
            _: PulseShape,
        ) -> Result<(), Error> {
            Err(unsupported())
        }
        pub fn start_tx(&mut self, _: &[u8]) -> Result<(), Error> {
            Err(unsupported())
        }
        pub fn start_burst_tx(&mut self, _: &[u8], _: &[u8]) -> Result<(), Error> {
            Err(unsupported())
        }
        pub fn continue_burst_tx(&mut self, _: &[u8]) -> Result<(), Error> {
            Err(unsupported())
        }
        pub fn stop_burst_tx(&mut self) -> Result<(), Error> {
            Err(unsupported())
        }
        pub fn send(&mut self, _: &[u8], _: Duration) -> Result<(), Error> {
            Err(unsupported())
        }
        pub fn start_continuous_rx(&mut self) -> Result<(), Error> {
            Err(unsupported())
        }
        pub fn recover_rx_after_error(&mut self) -> Result<(), Error> {
            Err(unsupported())
        }
        pub fn reset_rx_stats(&mut self) -> Result<(), Error> {
            Err(unsupported())
        }
        pub fn get_rx_stats(&mut self) -> Result<FlrcRxStats, Error> {
            Err(unsupported())
        }
        pub fn wait_irq(&mut self, _: Duration) -> Result<Option<u32>, Error> {
            Err(unsupported())
        }
        pub fn read_packet(&mut self, _: &mut [u8]) -> Result<RxResult, Error> {
            Err(unsupported())
        }
        pub fn get_errors(&mut self) -> Result<u16, Error> {
            Err(unsupported())
        }
        pub fn get_and_clear_fifo_flags(&mut self) -> Result<(u8, u8), Error> {
            Err(unsupported())
        }
    }

    pub fn enable_realtime(_: usize, _: i32) -> Result<SchedulingMode, Error> {
        Err(unsupported())
    }

    fn unsupported() -> Error {
        Error::Platform("LR2021 hardware access is supported only on Linux".into())
    }
}

pub use platform::{enable_realtime, Radio};
