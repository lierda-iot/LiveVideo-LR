use std::collections::VecDeque;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command as ProcessCommand, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError, TrySendError};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use clap::{Args, Parser, Subcommand, ValueEnum};
use lr2021_linux::{enable_realtime, BoardConfig, Radio, SchedulingMode};
use lr2021_sys::{
    CodingRate, FlrcRxStats, PulseShape, IRQ_CMD_ERROR, IRQ_CRC_ERROR, IRQ_ERROR, IRQ_LEN_ERROR,
    IRQ_RX_DONE, IRQ_TIMEOUT, IRQ_TX_TIMESTAMP, MAX_PAYLOAD,
};
use serde::{Deserialize, Serialize};

mod video;

#[cfg(test)]
use video::fragment_nal;
use video::{
    decode_packet as decode_video_packet, encode_packet as encode_video_packet, fragment_flags,
    packet_checksum_valid, AnnexBFragmentReader, NalReassembler, VideoFragment, FLAG_DATA,
    FLAG_EOS, FLAG_IDLE, FLAG_NAL_END, VIDEO_MAGIC, VIDEO_VERSION,
};

const PACKET_MAGIC: [u8; 4] = *b"LR21";
const HEADER_SIZE: usize = 16;
const USABLE_SIZE: usize = MAX_PAYLOAD - HEADER_SIZE;
const FIFO_ERROR_MASK: u8 = 0x30;
const VIDEO_QUEUE_PACKETS: usize = 128;
const VIDEO_EOS_REPETITIONS: u64 = 8;
static STOP_REQUESTED: AtomicBool = AtomicBool::new(false);

#[derive(Parser)]
#[command(
    version,
    about = "Raspberry Pi WP35/LR2021 bring-up and FLRC benchmark tool"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Reset, initialize, and read LR2021 identity/errors.
    Probe {
        #[command(flatten)]
        hardware: HardwareArgs,
    },
    /// Run a transmitter or receiver benchmark.
    Bench {
        #[command(subcommand)]
        command: BenchCommand,
    },
    /// Stream Annex-B H.264 over the pipelined LR2021 FLRC link.
    Video {
        #[command(subcommand)]
        command: VideoCommand,
    },
    /// Combine TX and RX reports and evaluate the acceptance gate.
    Analyze {
        #[arg(long)]
        tx: PathBuf,
        #[arg(long)]
        rx: PathBuf,
    },
}

#[derive(Subcommand)]
enum BenchCommand {
    /// Per-packet TX/RX, waiting for TX_DONE between packets.
    Tx(TxArgs),
    Rx(RxArgs),
    /// Pipelined 511-byte FLRC packets using the LR2021 extended FIFO.
    Burst {
        #[command(subcommand)]
        command: BurstCommand,
    },
}

#[derive(Subcommand)]
enum BurstCommand {
    Tx(TxArgs),
    Rx(RxArgs),
}

#[derive(Subcommand)]
enum VideoCommand {
    /// Capture or read H.264 and transmit it.
    Tx(VideoTxArgs),
    /// Receive H.264 and display it with mpv.
    Rx(VideoRxArgs),
}

#[derive(Args, Clone)]
struct HardwareArgs {
    #[arg(long, default_value = "/dev/spidev0.0")]
    spi_device: String,
    #[arg(long, default_value = "/dev/gpiochip0")]
    gpio_chip: String,
    #[arg(long, default_value_t = 16_000_000)]
    spi_hz: u32,
    #[arg(long, default_value_t = 5)]
    nss: u32,
    #[arg(long, default_value_t = 22)]
    dio7: u32,
    #[arg(long, default_value_t = 27)]
    busy: u32,
    #[arg(long, default_value_t = 17)]
    reset: u32,
    #[arg(long, default_value_t = 250)]
    busy_timeout_ms: u64,
}

impl HardwareArgs {
    fn board_config(&self) -> BoardConfig {
        BoardConfig {
            spi_device: self.spi_device.clone(),
            gpio_chip: self.gpio_chip.clone(),
            spi_hz: self.spi_hz,
            nss: self.nss,
            dio7: self.dio7,
            busy: self.busy,
            reset: self.reset,
            busy_timeout: Duration::from_millis(self.busy_timeout_ms),
        }
    }
}

#[derive(Args, Clone)]
struct RadioArgs {
    #[command(flatten)]
    hardware: HardwareArgs,
    /// Required operating frequency. There is deliberately no RF default.
    #[arg(long, value_parser = clap::value_parser!(u32).range(850_000_000..=940_000_000))]
    frequency_hz: u32,
    #[arg(long, value_enum)]
    coding_rate: CodingArg,
    /// FLRC Gaussian pulse shaping. BT=0.5 matches Semtech's Burst example.
    #[arg(long, value_enum, default_value_t = PulseShapeArg::Bt05)]
    pulse_shape: PulseShapeArg,
    #[arg(long, default_value_t = 0, value_parser = clap::value_parser!(i8).range(-9..=22))]
    tx_power_dbm: i8,
    #[arg(long, default_value_t = 1)]
    test_id: u32,
    #[arg(long, default_value_t = 600)]
    duration: u64,
    /// Do not request CPU affinity and SCHED_FIFO (acceptance runs require it).
    #[arg(long)]
    no_realtime: bool,
    #[arg(long, default_value_t = 3)]
    realtime_cpu: usize,
    #[arg(long, default_value_t = 50)]
    realtime_priority: i32,
}

#[derive(Args)]
struct TxArgs {
    #[command(flatten)]
    radio: RadioArgs,
    #[arg(long, default_value = "tx.json")]
    output: PathBuf,
}

#[derive(Args)]
struct RxArgs {
    #[command(flatten)]
    radio: RadioArgs,
    /// Maximum wait for the first matching valid packet; excluded from duration.
    #[arg(long, default_value_t = 60)]
    start_timeout: u64,
    #[arg(long, default_value = "rx.json")]
    output: PathBuf,
}

#[derive(Args, Clone)]
struct VideoRadioArgs {
    #[command(flatten)]
    hardware: HardwareArgs,
    #[arg(long, value_parser = clap::value_parser!(u32).range(850_000_000..=940_000_000))]
    frequency_hz: u32,
    #[arg(long, value_enum)]
    coding_rate: CodingArg,
    #[arg(long, value_enum, default_value_t = PulseShapeArg::Bt05)]
    pulse_shape: PulseShapeArg,
    #[arg(long, default_value_t = 0, value_parser = clap::value_parser!(i8).range(-9..=22))]
    tx_power_dbm: i8,
    #[arg(long, default_value_t = 3001)]
    stream_id: u32,
    /// Zero streams until EOF, EOS, or a termination signal.
    #[arg(long, default_value_t = 0)]
    duration: u64,
    #[arg(long)]
    no_realtime: bool,
    #[arg(long, default_value_t = 3)]
    realtime_cpu: usize,
    #[arg(long, default_value_t = 50)]
    realtime_priority: i32,
}

impl VideoRadioArgs {
    fn radio_args(&self) -> RadioArgs {
        RadioArgs {
            hardware: self.hardware.clone(),
            frequency_hz: self.frequency_hz,
            coding_rate: self.coding_rate,
            pulse_shape: self.pulse_shape,
            tx_power_dbm: self.tx_power_dbm,
            test_id: self.stream_id,
            duration: self.duration,
            no_realtime: self.no_realtime,
            realtime_cpu: self.realtime_cpu,
            realtime_priority: self.realtime_priority,
        }
    }
}

#[derive(Args)]
struct VideoTxArgs {
    #[command(flatten)]
    radio: VideoRadioArgs,
    /// "camera" starts rpicam-vid, "-" reads stdin, otherwise reads a file.
    #[arg(long, default_value = "camera")]
    input: String,
    #[arg(long, default_value_t = 1280)]
    width: u32,
    #[arg(long, default_value_t = 720)]
    height: u32,
    #[arg(long, default_value_t = 30)]
    framerate: u32,
    #[arg(long, default_value_t = 1_000_000)]
    bitrate: u32,
    #[arg(long, default_value = "baseline", value_parser = ["baseline", "main", "high"])]
    profile: String,
    #[arg(long, default_value_t = 10)]
    intra: u32,
    /// Camera requests kept in flight; 0 lets rpicam choose its default.
    #[arg(long, default_value_t = 3)]
    buffer_count: u32,
    /// Camera exposure time in microseconds; 0 leaves exposure fully automatic.
    #[arg(long, default_value_t = 10_000)]
    shutter_us: u32,
    #[arg(long, default_value_t = 1.1)]
    sharpness: f32,
    #[arg(long, default_value_t = 1.05)]
    contrast: f32,
    #[arg(long, default_value_t = 1.0)]
    saturation: f32,
    #[arg(long, default_value = "normal", value_parser = ["sport", "normal", "long"])]
    exposure: String,
    #[arg(long, default_value = "centre", value_parser = ["centre", "spot", "average", "custom"])]
    metering: String,
    #[arg(long, default_value = "auto", value_parser = ["auto", "incandescent", "tungsten", "fluorescent", "indoor", "daylight", "cloudy", "custom"])]
    awb: String,
    #[arg(long, default_value = "auto", value_parser = ["auto", "off", "cdn_off", "cdn_fast", "cdn_hq"])]
    denoise: String,
    #[arg(long, default_value_t = VIDEO_QUEUE_PACKETS)]
    queue_packets: usize,
    #[arg(long, default_value = "/run/lr2021/video-tx.status.json")]
    status: PathBuf,
    #[arg(long, default_value = "video-tx.json")]
    report: PathBuf,
}

#[derive(Args)]
struct VideoRxArgs {
    #[command(flatten)]
    radio: VideoRadioArgs,
    #[arg(long, default_value_t = 60)]
    start_timeout: u64,
    #[arg(long, default_value = "mpv")]
    player: String,
    /// mpv hardware decode selection; falls back to software when unavailable.
    #[arg(long, default_value = "auto-copy-safe")]
    hwdec: String,
    #[arg(long, default_value = "/dev/dri/card1")]
    drm_device: String,
    #[arg(long, default_value = "DSI-1")]
    drm_connector: String,
    #[arg(long, default_value = "720x1280")]
    drm_mode: String,
    #[arg(long, default_value_t = 90)]
    rotate: u16,
    /// Corner in the final physically landscape picture; auto is top-right.
    #[arg(long, value_enum, default_value_t = OverlayPositionArg::Auto)]
    overlay_position: OverlayPositionArg,
    /// Rotate only the information overlay without changing the video.
    #[arg(long, default_value_t = 180)]
    overlay_rotate: u16,
    #[arg(long, default_value_t = 30)]
    framerate: u32,
    /// realtime displays bursts immediately to catch up; smooth paces every frame.
    #[arg(long, default_value = "realtime", value_parser = ["realtime", "smooth"])]
    timing: String,
    #[arg(long, default_value_t = 8)]
    output_queue_nals: usize,
    /// Bounded queue between the dedicated radio loop and video parser.
    #[arg(long, default_value_t = 256)]
    rx_queue_packets: usize,
    /// Receive and reassemble H.264 without starting mpv/DRM output.
    #[arg(long)]
    no_display: bool,
    /// Display video without the top-right resolution/FPS/codec overlay.
    #[arg(long)]
    no_overlay: bool,
    #[arg(long, default_value = "/run/lr2021/video-rx.status.json")]
    status: PathBuf,
    #[arg(long, default_value = "video-rx.json")]
    report: PathBuf,
}

#[derive(Debug, Clone, Copy, ValueEnum, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
enum CodingArg {
    None,
    #[value(name = "3-4")]
    Cr3_4,
}

#[derive(Debug, Clone, Copy, Default, ValueEnum, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
enum PulseShapeArg {
    Off,
    #[value(name = "bt-05")]
    #[serde(rename = "bt-05")]
    #[default]
    Bt05,
    #[value(name = "bt-1")]
    #[serde(rename = "bt-1")]
    Bt1,
}

#[derive(Debug, Clone, Copy, Default, ValueEnum, PartialEq, Eq)]
enum OverlayPositionArg {
    #[default]
    Auto,
    TopRight,
    TopLeft,
    BottomRight,
    BottomLeft,
}

impl From<CodingArg> for CodingRate {
    fn from(value: CodingArg) -> Self {
        match value {
            CodingArg::None => Self::None,
            CodingArg::Cr3_4 => Self::Cr3_4,
        }
    }
}

impl From<PulseShapeArg> for PulseShape {
    fn from(value: PulseShapeArg) -> Self {
        match value {
            PulseShapeArg::Off => Self::Off,
            PulseShapeArg::Bt05 => Self::Bt05,
            PulseShapeArg::Bt1 => Self::Bt1,
        }
    }
}

#[derive(Debug, Serialize)]
struct ProbeOutput<'a> {
    chip_version: String,
    expected_chip_version: &'a str,
    driver_version: &'a str,
    expected_driver_version: &'a str,
    driver_version_matches: bool,
    pram_loaded: bool,
    pram_type: u8,
    pram_version: u8,
    device_errors: u16,
    initialization_warnings: u16,
    version_matches: bool,
    dio7_irq_configured: bool,
}

#[derive(Debug, Serialize, Deserialize)]
struct BenchReport {
    schema: u32,
    role: String,
    test_id: u32,
    frequency_hz: u32,
    coding_rate: CodingArg,
    #[serde(default)]
    pulse_shape: PulseShapeArg,
    tx_power_dbm: i8,
    started_unix_ms: u128,
    requested_duration_seconds: u64,
    elapsed_seconds: f64,
    realtime_active: bool,
    packet_size: usize,
    header_size: usize,
    packets: u64,
    unique_packets: u64,
    duplicate_packets: u64,
    internal_sequence_gaps: u64,
    first_sequence: Option<u64>,
    last_sequence: Option<u64>,
    foreign_packets: u64,
    pattern_errors: u64,
    crc_errors: u64,
    length_errors: u64,
    #[serde(default)]
    hardware_received_packets: u64,
    #[serde(default)]
    hardware_crc_errors: u64,
    #[serde(default)]
    hardware_length_errors: u64,
    #[serde(default)]
    hardware_crc_ok: u64,
    irq_timeouts: u64,
    radio_errors: u64,
    device_errors: u16,
    fifo_rx_flags: u8,
    fifo_tx_flags: u8,
    payload_bytes: u64,
    usable_bytes: u64,
    payload_mbps: f64,
    usable_mbps: f64,
    rssi_min_dbm: Option<f32>,
    rssi_max_dbm: Option<f32>,
    rssi_avg_dbm: Option<f32>,
}

#[derive(Debug, Serialize)]
struct Analysis {
    test_id: u32,
    coding_rate: CodingArg,
    pulse_shape: PulseShapeArg,
    tx_packets: u64,
    rx_unique_packets: u64,
    rx_hardware_received_packets: u64,
    rx_hardware_crc_errors: u64,
    rx_hardware_crc_ok: u64,
    lost_packets: u64,
    packet_error_rate: f64,
    rx_usable_mbps: f64,
    required_usable_mbps: f64,
    throughput_pass: bool,
    per_pass: bool,
    integrity_pass: bool,
    realtime_pass: bool,
    passed: bool,
}

#[derive(Debug, Serialize)]
struct VideoReport {
    schema: u32,
    role: String,
    stream_id: u32,
    frequency_hz: u32,
    coding_rate: CodingArg,
    pulse_shape: PulseShapeArg,
    tx_power_dbm: i8,
    started_unix_ms: u128,
    elapsed_seconds: f64,
    realtime_active: bool,
    packets: u64,
    data_packets: u64,
    idle_packets: u64,
    eos_packets: u64,
    packet_sequence_gaps: u64,
    duplicate_packets: u64,
    crc_errors: u64,
    length_errors: u64,
    invalid_packets: u64,
    checksum_errors: u64,
    magic_errors: u64,
    version_errors: u64,
    rx_queue_drops: u64,
    fifo_resyncs: u64,
    irq_events: u64,
    rx_done_events: u64,
    fifo_reads: u64,
    foreign_packets: u64,
    completed_nals: u64,
    dropped_nals: u64,
    dropped_output_nals: u64,
    latest_queue_resets: u64,
    awaited_idr_count: u64,
    max_output_queue_depth: usize,
    video_bytes: u64,
    video_mbps: f64,
    source_queue_peak: usize,
    irq_timeouts: u64,
    radio_errors: u64,
    device_errors: u16,
    fifo_rx_flags: u8,
    fifo_tx_flags: u8,
    hardware_received_packets: u64,
    hardware_crc_errors: u64,
    hardware_length_errors: u64,
    hardware_crc_ok: u64,
    rssi_min_dbm: Option<f32>,
    rssi_max_dbm: Option<f32>,
    rssi_avg_dbm: Option<f32>,
}

#[derive(Debug, Serialize)]
struct VideoRuntimeStatus<'a> {
    schema: u32,
    role: &'a str,
    state: &'a str,
    stream_id: u32,
    frequency_hz: u32,
    framerate: u32,
    actual_fps: f32,
    bitrate: u32,
    profile: &'a str,
    packets: u64,
    data_packets: u64,
    video_mbps: f64,
    queue_depth: usize,
    queue_peak: usize,
    crc_errors: u64,
    packet_sequence_gaps: u64,
    rssi_avg_dbm: Option<f32>,
    updated_unix_ms: u128,
}

struct StatusFile(PathBuf);

impl StatusFile {
    fn new(path: PathBuf) -> Self {
        Self(path)
    }

    fn write<T: Serialize>(&self, value: &T) -> Result<()> {
        atomic_write_json(&self.0, value)
    }
}

impl Drop for StatusFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Command::Probe { hardware } => probe(&hardware),
        Command::Bench { command } => match command {
            BenchCommand::Tx(args) => run_tx(args),
            BenchCommand::Rx(args) => run_rx(args, "rx"),
            BenchCommand::Burst { command } => match command {
                BurstCommand::Tx(args) => run_burst_tx(args),
                BurstCommand::Rx(args) => run_rx(args, "burst-rx"),
            },
        },
        Command::Video { command } => match command {
            VideoCommand::Tx(args) => run_video_tx(args),
            VideoCommand::Rx(args) => run_video_rx(args),
        },
        Command::Analyze { tx, rx } => analyze(&tx, &rx),
    }
}

fn probe(hardware: &HardwareArgs) -> Result<()> {
    let mut radio = Radio::open(&hardware.board_config())?;
    let probe = radio.reset_and_init()?;
    let output = ProbeOutput {
        chip_version: format!("{}.{}", probe.major, probe.minor),
        expected_chip_version: "1.24 (0x01.0x18)",
        driver_version: probe.driver_version,
        expected_driver_version: "v2.0.2",
        driver_version_matches: probe.driver_version == "v2.0.2",
        pram_loaded: probe.pram_loaded,
        pram_type: probe.pram_type,
        pram_version: probe.pram_version,
        device_errors: probe.errors,
        initialization_warnings: probe.initialization_warnings,
        version_matches: probe.major == 0x01 && probe.minor == 0x18,
        dio7_irq_configured: true,
    };
    println!("{}", serde_json::to_string_pretty(&output)?);
    if probe.errors != 0 {
        bail!("LR2021 reported device errors: 0x{:04x}", probe.errors);
    }
    if !output.driver_version_matches {
        bail!(
            "unexpected LR20xx driver version {} (expected v2.0.2)",
            probe.driver_version
        );
    }
    if !probe.pram_loaded {
        bail!("LR2021 PRAM patch did not become active");
    }
    if !output.version_matches {
        bail!("unexpected LR2021 firmware version {}", output.chip_version);
    }
    Ok(())
}

fn open_configured(args: &RadioArgs) -> Result<(Radio, bool)> {
    let mut radio = Radio::open(&args.hardware.board_config())?;
    let probe = radio.reset_and_init()?;
    if probe.initialization_warnings != 0 {
        eprintln!(
            "warning: LR2021 initialization warnings: 0x{:04x}; in-band signal affected unused SRC calibration, continuing",
            probe.initialization_warnings
        );
    }
    if probe.driver_version != "v2.0.2" {
        bail!(
            "unexpected LR20xx driver version {} (expected v2.0.2)",
            probe.driver_version
        );
    }
    if probe.major != 0x01 || probe.minor != 0x18 {
        bail!(
            "unexpected LR2021 version {}.{} (expected 1.24)",
            probe.major,
            probe.minor
        );
    }
    if probe.errors != 0 {
        bail!("device errors after initialization: 0x{:04x}", probe.errors);
    }
    if !probe.pram_loaded {
        bail!("LR2021 PRAM patch did not become active");
    }
    radio.configure_flrc(
        args.frequency_hz,
        args.tx_power_dbm,
        args.coding_rate.into(),
        args.pulse_shape.into(),
    )?;

    let realtime = if args.no_realtime {
        false
    } else {
        match enable_realtime(args.realtime_cpu, args.realtime_priority) {
            Ok(SchedulingMode::Realtime) => true,
            Ok(SchedulingMode::NiceFallback) => {
                eprintln!("warning: SCHED_FIFO is unavailable; using nice -20 with CPU affinity");
                false
            }
            Err(error) => {
                eprintln!("warning: real-time scheduling is inactive: {error}");
                false
            }
        }
    };
    Ok((radio, realtime))
}

fn run_tx(args: TxArgs) -> Result<()> {
    let (mut radio, realtime) = open_configured(&args.radio)?;
    let requested = Duration::from_secs(args.radio.duration);
    let started_wall = unix_ms();
    let started = Instant::now();
    let mut last_stats = started;
    let mut sequence = 0_u64;
    let mut packet = [0_u8; MAX_PAYLOAD];

    while started.elapsed() < requested {
        fill_packet(&mut packet, args.radio.test_id, sequence);
        radio
            .send(&packet, Duration::from_millis(100))
            .with_context(|| format!("TX sequence {sequence}"))?;
        sequence += 1;
        if last_stats.elapsed() >= Duration::from_secs(5) {
            let mbps =
                sequence as f64 * USABLE_SIZE as f64 * 8.0 / started.elapsed().as_secs_f64() / 1e6;
            eprintln!("tx packets={sequence} usable={mbps:.3} Mb/s");
            last_stats = Instant::now();
        }
    }

    let elapsed = started.elapsed().as_secs_f64();
    let mut report = make_report(
        "tx",
        &args.radio,
        started_wall,
        elapsed,
        realtime,
        sequence,
        sequence,
    );
    let (fifo_rx, fifo_tx) = radio.get_and_clear_fifo_flags()?;
    report.fifo_rx_flags = fifo_rx;
    report.fifo_tx_flags = fifo_tx;
    report.device_errors = radio.get_errors()?;
    write_report(&args.output, &report)?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

fn run_burst_tx(args: TxArgs) -> Result<()> {
    let (mut radio, realtime) = open_configured(&args.radio)?;
    let requested = Duration::from_secs(args.radio.duration);
    let started_wall = unix_ms();
    let started = Instant::now();
    let mut last_stats = started;
    let mut sent = 0_u64;
    let mut next_sequence = 2_u64;
    let mut first = [0_u8; MAX_PAYLOAD];
    let mut second = [0_u8; MAX_PAYLOAD];
    let mut next = [0_u8; MAX_PAYLOAD];
    fill_packet(&mut first, args.radio.test_id, 0);
    fill_packet(&mut second, args.radio.test_id, 1);
    radio.start_burst_tx(&first, &second)?;

    while started.elapsed() < requested {
        let Some(irq) = radio.wait_irq(Duration::from_millis(100))? else {
            radio.stop_burst_tx()?;
            bail!("burst TX timestamp timed out after 100ms; sent {sent} packets");
        };
        if irq & (IRQ_ERROR | IRQ_CMD_ERROR | IRQ_TIMEOUT) != 0 {
            let device_errors = radio.get_errors()?;
            radio.stop_burst_tx()?;
            bail!(
                "burst TX radio IRQ failure: mask=0x{irq:08x}, device_errors=0x{device_errors:04x}"
            );
        }
        if irq & IRQ_TX_TIMESTAMP == 0 {
            continue;
        }

        sent += 1;
        if started.elapsed() >= requested {
            break;
        }

        fill_packet(&mut next, args.radio.test_id, next_sequence);
        radio
            .continue_burst_tx(&next)
            .with_context(|| format!("queue burst TX sequence {next_sequence}"))?;
        next_sequence += 1;

        if last_stats.elapsed() >= Duration::from_secs(5) {
            let mbps =
                sent as f64 * USABLE_SIZE as f64 * 8.0 / started.elapsed().as_secs_f64() / 1e6;
            eprintln!("burst tx packets={sent} usable={mbps:.3} Mb/s");
            last_stats = Instant::now();
        }
    }

    radio.stop_burst_tx()?;
    let elapsed = started.elapsed().as_secs_f64();
    let mut report = make_report(
        "burst-tx",
        &args.radio,
        started_wall,
        elapsed,
        realtime,
        sent,
        sent,
    );
    let (fifo_rx, fifo_tx) = radio.get_and_clear_fifo_flags()?;
    report.fifo_rx_flags = fifo_rx;
    report.fifo_tx_flags = fifo_tx;
    report.device_errors = radio.get_errors()?;
    write_report(&args.output, &report)?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

enum SourceMessage {
    Fragment(VideoFragment),
    End,
    Error(String),
}

#[derive(Default)]
struct QueueDepth {
    current: AtomicUsize,
    peak: AtomicUsize,
}

impl QueueDepth {
    fn pushed(&self) {
        let current = self.current.fetch_add(1, Ordering::Relaxed) + 1;
        self.peak.fetch_max(current, Ordering::Relaxed);
    }

    fn popped(&self) {
        let _ = self
            .current
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
                value.checked_sub(1)
            });
    }

    fn peak(&self) -> usize {
        self.peak.load(Ordering::Relaxed)
    }

    fn current(&self) -> usize {
        self.current.load(Ordering::Relaxed)
    }
}

fn install_signal_handlers() {
    STOP_REQUESTED.store(false, Ordering::SeqCst);
    unsafe {
        libc::signal(
            libc::SIGINT,
            request_stop as *const () as libc::sighandler_t,
        );
        libc::signal(
            libc::SIGTERM,
            request_stop as *const () as libc::sighandler_t,
        );
    }
}

extern "C" fn request_stop(_: libc::c_int) {
    STOP_REQUESTED.store(true, Ordering::SeqCst);
}

fn open_video_input(args: &VideoTxArgs) -> Result<(Box<dyn Read + Send>, Option<Child>)> {
    match args.input.as_str() {
        "camera" => {
            let mut camera_args = vec![
                "-n".to_owned(),
                "-t".to_owned(),
                "0".to_owned(),
                "--width".to_owned(),
                args.width.to_string(),
                "--height".to_owned(),
                args.height.to_string(),
                "--framerate".to_owned(),
                args.framerate.to_string(),
            ];
            if args.shutter_us != 0 {
                camera_args.extend(["--shutter".to_owned(), args.shutter_us.to_string()]);
            }
            if args.buffer_count != 0 {
                camera_args.extend(["--buffer-count".to_owned(), args.buffer_count.to_string()]);
            }
            camera_args.extend([
                "--low-latency".to_owned(),
                "--sharpness".to_owned(),
                args.sharpness.to_string(),
                "--contrast".to_owned(),
                args.contrast.to_string(),
                "--saturation".to_owned(),
                args.saturation.to_string(),
                "--exposure".to_owned(),
                args.exposure.clone(),
                "--metering".to_owned(),
                args.metering.clone(),
                "--awb".to_owned(),
                args.awb.clone(),
                "--denoise".to_owned(),
                args.denoise.clone(),
                "--codec".to_owned(),
                "h264".to_owned(),
                "--profile".to_owned(),
                args.profile.clone(),
                "--bitrate".to_owned(),
                args.bitrate.to_string(),
                "--intra".to_owned(),
                args.intra.to_string(),
                "--inline".to_owned(),
                "--flush".to_owned(),
                "-o".to_owned(),
                "-".to_owned(),
            ]);
            let mut child = ProcessCommand::new("rpicam-vid")
                .args(camera_args)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::inherit())
                .spawn()
                .context("start rpicam-vid")?;
            let output = child
                .stdout
                .take()
                .context("rpicam-vid stdout was not piped")?;
            Ok((Box::new(output), Some(child)))
        }
        "-" => Ok((Box::new(io::stdin()), None)),
        path => Ok((
            Box::new(fs::File::open(path).with_context(|| format!("open H.264 input {path}"))?),
            None,
        )),
    }
}

fn spawn_video_packetizer(
    reader: Box<dyn Read + Send>,
    capacity: usize,
) -> (Receiver<SourceMessage>, Arc<QueueDepth>) {
    let (sender, receiver) = mpsc::sync_channel(capacity.max(2));
    let depth = Arc::new(QueueDepth::default());
    let worker_depth = depth.clone();
    thread::spawn(move || {
        let result = packetize_video_source(reader, &sender, &worker_depth);
        let message = match result {
            Ok(()) => SourceMessage::End,
            Err(error) => SourceMessage::Error(error.to_string()),
        };
        let _ = sender.send(message);
    });
    (receiver, depth)
}

fn packetize_video_source(
    reader: Box<dyn Read + Send>,
    sender: &SyncSender<SourceMessage>,
    depth: &QueueDepth,
) -> Result<()> {
    let mut reader = AnnexBFragmentReader::new(reader);
    while !STOP_REQUESTED.load(Ordering::Relaxed) {
        let Some(fragment) = reader
            .next_fragment()
            .context("stream Annex-B H.264 fragment")?
        else {
            break;
        };
        depth.pushed();
        if sender.send(SourceMessage::Fragment(fragment)).is_err() {
            depth.popped();
            bail!("video transmitter stopped");
        }
    }
    Ok(())
}

struct QueuedVideoPacket {
    bytes: [u8; MAX_PAYLOAD],
    flags: u8,
    video_bytes: usize,
}

struct VideoPacketSource {
    receiver: Receiver<SourceMessage>,
    depth: Arc<QueueDepth>,
    stream_id: u32,
    packet_sequence: u64,
    source_done: bool,
    eos_remaining: u64,
    error: Option<String>,
}

impl VideoPacketSource {
    fn new(receiver: Receiver<SourceMessage>, depth: Arc<QueueDepth>, stream_id: u32) -> Self {
        Self {
            receiver,
            depth,
            stream_id,
            packet_sequence: 0,
            source_done: false,
            eos_remaining: 0,
            error: None,
        }
    }

    fn next_packet(&mut self) -> QueuedVideoPacket {
        let mut fragment = None;
        let flags = loop {
            if self.source_done {
                if self.eos_remaining > 0 {
                    self.eos_remaining -= 1;
                    break FLAG_EOS;
                }
                break FLAG_IDLE;
            }
            match self.receiver.try_recv() {
                Ok(SourceMessage::Fragment(value)) => {
                    self.depth.popped();
                    let flags = fragment_flags(&value);
                    fragment = Some(value);
                    break flags;
                }
                Ok(SourceMessage::End) => {
                    self.source_done = true;
                    self.eos_remaining = VIDEO_EOS_REPETITIONS;
                }
                Ok(SourceMessage::Error(error)) => {
                    self.error = Some(error);
                    self.source_done = true;
                }
                Err(TryRecvError::Empty) => break FLAG_IDLE,
                Err(TryRecvError::Disconnected) => {
                    self.source_done = true;
                    self.eos_remaining = VIDEO_EOS_REPETITIONS;
                }
            }
        };
        let video_bytes = fragment.as_ref().map_or(0, |value| value.data.len());
        let mut bytes = [0_u8; MAX_PAYLOAD];
        encode_video_packet(
            &mut bytes,
            self.stream_id,
            self.packet_sequence,
            fragment.as_ref(),
            flags,
        );
        self.packet_sequence = self.packet_sequence.wrapping_add(1);
        QueuedVideoPacket {
            bytes,
            flags,
            video_bytes,
        }
    }
}

fn run_video_tx(args: VideoTxArgs) -> Result<()> {
    install_signal_handlers();
    if args.width == 0
        || args.height == 0
        || args.framerate == 0
        || args.bitrate == 0
        || args.intra == 0
    {
        bail!("video dimensions, frame rate, bitrate, and intra period must be non-zero");
    }
    if [args.sharpness, args.contrast, args.saturation]
        .iter()
        .any(|value| !value.is_finite() || !(0.0..=4.0).contains(value))
    {
        bail!("camera sharpness, contrast, and saturation must be finite values from 0 through 4");
    }
    if args.buffer_count > 16 {
        bail!("camera buffer count must be 0 through 16");
    }
    if args.shutter_us != 0 && u64::from(args.shutter_us) * u64::from(args.framerate) > 1_000_000 {
        bail!("camera shutter must fit within one video frame, or be 0 for automatic exposure");
    }
    if args.input == "camera" {
        let shutter = if args.shutter_us == 0 {
            "auto".to_owned()
        } else {
            format!("{}us", args.shutter_us)
        };
        eprintln!(
            "video-tx camera={}fps shutter={} buffers={} low-latency=yes exposure={} metering={} awb={} denoise={} sharpness={:.2} contrast={:.2} saturation={:.2}",
            args.framerate,
            shutter,
            if args.buffer_count == 0 {
                "auto".to_owned()
            } else {
                args.buffer_count.to_string()
            },
            args.exposure,
            args.metering,
            args.awb,
            args.denoise,
            args.sharpness,
            args.contrast,
            args.saturation
        );
    }
    let status_file = StatusFile::new(args.status.clone());
    let _ = status_file.write(&VideoRuntimeStatus {
        schema: 1,
        role: "video-tx",
        state: "starting",
        stream_id: args.radio.stream_id,
        frequency_hz: args.radio.frequency_hz,
        framerate: args.framerate,
        actual_fps: 0.0,
        bitrate: args.bitrate,
        profile: "fixed",
        packets: 0,
        data_packets: 0,
        video_mbps: 0.0,
        queue_depth: 0,
        queue_peak: 0,
        crc_errors: 0,
        packet_sequence_gaps: 0,
        rssi_avg_dbm: None,
        updated_unix_ms: unix_ms(),
    });
    let radio_args = args.radio.radio_args();
    let (mut radio, realtime) = open_configured(&radio_args)?;
    let (reader, mut camera) = match open_video_input(&args) {
        Ok(value) => value,
        Err(error) => return Err(error),
    };
    let (receiver, depth) = spawn_video_packetizer(reader, args.queue_packets);
    let mut source = VideoPacketSource::new(receiver, depth.clone(), args.radio.stream_id);
    let started_wall = unix_ms();
    let started = Instant::now();
    let requested = (args.radio.duration > 0).then(|| Duration::from_secs(args.radio.duration));
    let mut last_stats = started;
    let mut last_status = started;
    let mut scheduled = VecDeque::with_capacity(2);
    let first = source.next_packet();
    let second = source.next_packet();
    if let Err(error) = radio.start_burst_tx(&first.bytes, &second.bytes) {
        if let Some(child) = camera.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
        return Err(error.into());
    }
    scheduled.push_back(first);
    scheduled.push_back(second);

    let mut packets = 0_u64;
    let mut data_packets = 0_u64;
    let mut idle_packets = 0_u64;
    let mut eos_packets = 0_u64;
    let mut video_bytes = 0_u64;
    let mut irq_timeouts = 0_u64;
    let mut radio_errors = 0_u64;
    let mut loop_error = None;

    while !STOP_REQUESTED.load(Ordering::Relaxed)
        && requested.map_or(true, |duration| started.elapsed() < duration)
    {
        let irq = match radio.wait_irq(Duration::from_millis(100)) {
            Ok(Some(irq)) => irq,
            Ok(None) => {
                irq_timeouts += 1;
                loop_error = Some(anyhow::anyhow!(
                    "video TX timestamp timed out after 100ms; sent {packets} packets"
                ));
                break;
            }
            Err(error) => {
                loop_error = Some(error.into());
                break;
            }
        };
        if irq & (IRQ_ERROR | IRQ_CMD_ERROR | IRQ_TIMEOUT) != 0 {
            radio_errors += 1;
            let device_errors = radio.get_errors().unwrap_or_default();
            loop_error = Some(anyhow::anyhow!(
                "video TX radio IRQ failure: mask=0x{irq:08x}, device_errors=0x{device_errors:04x}"
            ));
            break;
        }
        if irq & IRQ_TX_TIMESTAMP == 0 {
            continue;
        }

        if let Some(sent) = scheduled.pop_front() {
            packets += 1;
            if sent.flags & FLAG_DATA != 0 {
                data_packets += 1;
                video_bytes += sent.video_bytes as u64;
            } else if sent.flags == FLAG_EOS {
                eos_packets += 1;
            } else {
                idle_packets += 1;
            }
        }
        if eos_packets >= VIDEO_EOS_REPETITIONS {
            break;
        }
        if let Some(error) = source.error.take() {
            loop_error = Some(anyhow::anyhow!("video source failed: {error}"));
            break;
        }

        let next = source.next_packet();
        if let Err(error) = radio.continue_burst_tx(&next.bytes) {
            loop_error = Some(error.into());
            break;
        }
        scheduled.push_back(next);

        if last_status.elapsed() >= Duration::from_secs(1) {
            let elapsed = started.elapsed().as_secs_f64().max(f64::EPSILON);
            if let Err(error) = status_file.write(&VideoRuntimeStatus {
                schema: 1,
                role: "video-tx",
                state: "streaming",
                stream_id: args.radio.stream_id,
                frequency_hz: args.radio.frequency_hz,
                framerate: args.framerate,
                actual_fps: args.framerate as f32,
                bitrate: args.bitrate,
                profile: "fixed",
                packets,
                data_packets,
                video_mbps: video_bytes as f64 * 8.0 / elapsed / 1e6,
                queue_depth: depth.current(),
                queue_peak: depth.peak(),
                crc_errors: 0,
                packet_sequence_gaps: 0,
                rssi_avg_dbm: None,
                updated_unix_ms: unix_ms(),
            }) {
                eprintln!("warning: update video TX status: {error}");
            }
            last_status = Instant::now();
        }

        if last_stats.elapsed() >= Duration::from_secs(5) {
            let mbps = video_bytes as f64 * 8.0 / started.elapsed().as_secs_f64() / 1e6;
            eprintln!(
                "video tx packets={packets} data={data_packets} idle={idle_packets} input={mbps:.3} Mb/s queue_peak={}",
                depth.peak()
            );
            last_stats = Instant::now();
        }
    }

    let stop_result = radio.stop_burst_tx();
    STOP_REQUESTED.store(true, Ordering::Release);
    if let Some(child) = camera.as_mut() {
        let _ = child.kill();
        let _ = child.wait();
    }
    stop_result?;

    let elapsed = started.elapsed().as_secs_f64().max(f64::EPSILON);
    let (fifo_rx, fifo_tx) = radio.get_and_clear_fifo_flags()?;
    let report = VideoReport {
        schema: 1,
        role: "video-tx".into(),
        stream_id: args.radio.stream_id,
        frequency_hz: args.radio.frequency_hz,
        coding_rate: args.radio.coding_rate,
        pulse_shape: args.radio.pulse_shape,
        tx_power_dbm: args.radio.tx_power_dbm,
        started_unix_ms: started_wall,
        elapsed_seconds: elapsed,
        realtime_active: realtime,
        packets,
        data_packets,
        idle_packets,
        eos_packets,
        packet_sequence_gaps: 0,
        duplicate_packets: 0,
        crc_errors: 0,
        length_errors: 0,
        invalid_packets: 0,
        checksum_errors: 0,
        magic_errors: 0,
        version_errors: 0,
        rx_queue_drops: 0,
        fifo_resyncs: 0,
        irq_events: 0,
        rx_done_events: 0,
        fifo_reads: 0,
        foreign_packets: 0,
        completed_nals: 0,
        dropped_nals: 0,
        dropped_output_nals: 0,
        latest_queue_resets: 0,
        awaited_idr_count: 0,
        max_output_queue_depth: 0,
        video_bytes,
        video_mbps: video_bytes as f64 * 8.0 / elapsed / 1e6,
        source_queue_peak: depth.peak(),
        irq_timeouts,
        radio_errors,
        device_errors: radio.get_errors()?,
        fifo_rx_flags: fifo_rx,
        fifo_tx_flags: fifo_tx,
        hardware_received_packets: 0,
        hardware_crc_errors: 0,
        hardware_length_errors: 0,
        hardware_crc_ok: 0,
        rssi_min_dbm: None,
        rssi_max_dbm: None,
        rssi_avg_dbm: None,
    };
    write_video_report(&args.report, &report)?;
    eprintln!("{}", serde_json::to_string_pretty(&report)?);
    if let Some(error) = loop_error {
        return Err(error);
    }
    Ok(())
}

struct LatestNalQueueState {
    queue: VecDeque<Vec<u8>>,
    capacity: usize,
    closed: bool,
    awaiting_idr: bool,
    sps: Option<Vec<u8>>,
    pps: Option<Vec<u8>>,
    latest_queue_resets: u64,
    awaited_idr_count: u64,
    dropped_nals: u64,
    max_depth: usize,
    dropping_stream: bool,
}

struct LatestNalQueue {
    state: Mutex<LatestNalQueueState>,
    ready: Condvar,
}

#[derive(Clone, Copy, Default)]
struct LatestNalQueueSnapshot {
    latest_queue_resets: u64,
    awaited_idr_count: u64,
    dropped_nals: u64,
    max_depth: usize,
}

enum LatestNalPush {
    Queued,
    Dropped,
    Closed,
}

impl LatestNalQueue {
    fn new(capacity: usize) -> Self {
        Self {
            state: Mutex::new(LatestNalQueueState {
                queue: VecDeque::with_capacity(capacity.max(3)),
                capacity: capacity.max(3),
                closed: false,
                awaiting_idr: true,
                sps: None,
                pps: None,
                latest_queue_resets: 0,
                awaited_idr_count: 1,
                dropped_nals: 0,
                max_depth: 0,
                dropping_stream: false,
            }),
            ready: Condvar::new(),
        }
    }

    fn enter_awaiting_idr(state: &mut LatestNalQueueState) {
        state.dropped_nals += state.queue.len() as u64;
        state.queue.clear();
        if !state.awaiting_idr {
            state.awaiting_idr = true;
            state.awaited_idr_count += 1;
        }
    }

    fn push(&self, nal: Vec<u8>) -> LatestNalPush {
        let nal_type = nal.get(4).map_or(0, |byte| byte & 0x1f);
        let mut state = self.state.lock().unwrap();
        if state.closed {
            return LatestNalPush::Closed;
        }
        match nal_type {
            7 => state.sps = Some(nal.clone()),
            8 => state.pps = Some(nal.clone()),
            _ => {}
        }

        if !state.awaiting_idr && state.queue.len() >= state.capacity {
            state.latest_queue_resets += 1;
            Self::enter_awaiting_idr(&mut state);
        }

        if state.awaiting_idr {
            if nal_type != 5 {
                if matches!(nal_type, 7 | 8) {
                    return LatestNalPush::Queued;
                }
                state.dropped_nals += 1;
                return LatestNalPush::Dropped;
            }
            state.queue.clear();
            if let Some(sps) = state.sps.clone() {
                state.queue.push_back(sps);
            }
            if let Some(pps) = state.pps.clone() {
                state.queue.push_back(pps);
            }
            state.queue.push_back(nal);
            state.awaiting_idr = false;
        } else {
            state.queue.push_back(nal);
        }
        state.max_depth = state.max_depth.max(state.queue.len());
        self.ready.notify_one();
        LatestNalPush::Queued
    }

    fn push_stream_fragment(
        &self,
        nal_type: u8,
        is_start: bool,
        is_end: bool,
        data: Vec<u8>,
    ) -> LatestNalPush {
        let mut state = self.state.lock().unwrap();
        if state.closed {
            return LatestNalPush::Closed;
        }

        if is_start {
            state.dropping_stream = false;
            if !state.awaiting_idr && state.queue.len() >= state.capacity {
                state.latest_queue_resets += 1;
                Self::enter_awaiting_idr(&mut state);
            }
            if state.awaiting_idr {
                if nal_type != 5 {
                    state.dropped_nals += 1;
                    state.dropping_stream = !is_end;
                    return LatestNalPush::Dropped;
                }
                state.queue.clear();
                if let Some(sps) = state.sps.clone() {
                    state.queue.push_back(sps);
                }
                if let Some(pps) = state.pps.clone() {
                    state.queue.push_back(pps);
                }
                state.awaiting_idr = false;
            }
        } else if state.awaiting_idr || state.dropping_stream {
            if is_end {
                state.dropping_stream = false;
            }
            return LatestNalPush::Dropped;
        }

        if state.queue.len() >= state.capacity {
            state.latest_queue_resets += 1;
            Self::enter_awaiting_idr(&mut state);
            state.dropping_stream = !is_end;
            return LatestNalPush::Dropped;
        }
        state.queue.push_back(data);
        state.max_depth = state.max_depth.max(state.queue.len());
        if is_end {
            state.dropping_stream = false;
        }
        self.ready.notify_one();
        LatestNalPush::Queued
    }

    fn discontinuity(&self) {
        let mut state = self.state.lock().unwrap();
        if state.closed {
            return;
        }
        state.latest_queue_resets += 1;
        Self::enter_awaiting_idr(&mut state);
    }

    fn pop(&self) -> Option<Vec<u8>> {
        let mut state = self.state.lock().unwrap();
        loop {
            if let Some(nal) = state.queue.pop_front() {
                return Some(nal);
            }
            if state.closed {
                return None;
            }
            state = self.ready.wait(state).unwrap();
        }
    }

    fn close(&self) {
        let mut state = self.state.lock().unwrap();
        state.closed = true;
        self.ready.notify_all();
    }

    fn snapshot(&self) -> LatestNalQueueSnapshot {
        let state = self.state.lock().unwrap();
        LatestNalQueueSnapshot {
            latest_queue_resets: state.latest_queue_resets,
            awaited_idr_count: state.awaited_idr_count,
            dropped_nals: state.dropped_nals,
            max_depth: state.max_depth,
        }
    }
}

struct VideoPlayer {
    child: Child,
    output: Option<Arc<LatestNalQueue>>,
    writer: thread::JoinHandle<Result<(), String>>,
    overlay: Option<VideoOverlay>,
}

struct VideoOverlayState {
    fps_x10: AtomicU64,
    stop: AtomicBool,
}

struct VideoOverlay {
    state: Arc<VideoOverlayState>,
    worker: Option<thread::JoinHandle<()>>,
}

impl VideoOverlay {
    fn shutdown(&mut self) {
        self.state.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct ReceivedVideoPacket {
    bytes: [u8; MAX_PAYLOAD],
    rssi_x2: i16,
}

#[derive(Default)]
struct VideoRxShared {
    matched: AtomicBool,
    eos: AtomicBool,
    stop: AtomicBool,
    queue_drops: AtomicU64,
    radio_crc_errors: AtomicU64,
    radio_magic_errors: AtomicU64,
    radio_version_errors: AtomicU64,
    fifo_resyncs: AtomicU64,
    irq_events: AtomicU64,
    rx_done_events: AtomicU64,
    fifo_reads: AtomicU64,
    valid_packets: AtomicU64,
    data_packets: AtomicU64,
    video_bytes: AtomicU64,
    packet_gaps: AtomicU64,
    fps_x10: AtomicU64,
    rssi_sum_x2: AtomicI64,
    rssi_count: AtomicU64,
}

#[derive(Default)]
struct VideoRxProcessingStats {
    sequences: SequenceStats,
    packets: u64,
    data_packets: u64,
    idle_packets: u64,
    eos_packets: u64,
    invalid_packets: u64,
    checksum_errors: u64,
    magic_errors: u64,
    version_errors: u64,
    foreign_packets: u64,
    completed_nals: u64,
    dropped_nals: u64,
    dropped_output_nals: u64,
    latest_queue_resets: u64,
    awaited_idr_count: u64,
    max_output_queue_depth: usize,
    video_bytes: u64,
    rssi_sum_x2: i64,
    rssi_count: u64,
    rssi_min_x2: i16,
    rssi_max_x2: i16,
    error: Option<String>,
}

#[derive(Default)]
struct StreamingNalOrder {
    current: Option<(u32, u16, u8)>,
}

struct StreamingFragmentStatus {
    accepted: bool,
    discontinuity: bool,
    is_start: bool,
    is_end: bool,
}

impl StreamingNalOrder {
    fn observe(&mut self, packet: &video::VideoPacket<'_>) -> StreamingFragmentStatus {
        let is_start = packet.fragment_index == 0;
        let is_end = packet.flags & FLAG_NAL_END != 0;
        if is_start {
            let discontinuity = self.current.take().is_some();
            if !is_end {
                self.current = Some((packet.nal_sequence, 1, packet.nal_type));
            }
            return StreamingFragmentStatus {
                accepted: true,
                discontinuity,
                is_start,
                is_end,
            };
        }

        let accepted = self.current.is_some_and(|(sequence, next, nal_type)| {
            sequence == packet.nal_sequence
                && next == packet.fragment_index
                && nal_type == packet.nal_type
        });
        if accepted {
            if is_end {
                self.current = None;
            } else if let Some((_, next, _)) = self.current.as_mut() {
                *next = next.saturating_add(1);
            }
        } else {
            self.current = None;
        }
        StreamingFragmentStatus {
            accepted,
            discontinuity: !accepted,
            is_start,
            is_end,
        }
    }

    fn reset(&mut self) {
        self.current = None;
    }
}

fn spawn_video_processor(
    receiver: Receiver<ReceivedVideoPacket>,
    output: Option<Arc<LatestNalQueue>>,
    overlay: Option<Arc<VideoOverlayState>>,
    stream_id: u32,
    shared: Arc<VideoRxShared>,
) -> thread::JoinHandle<VideoRxProcessingStats> {
    thread::spawn(move || {
        let mut stats = VideoRxProcessingStats {
            rssi_min_x2: i16::MAX,
            rssi_max_x2: i16::MIN,
            ..Default::default()
        };
        let mut reassembler = NalReassembler::default();
        let mut streaming_order = StreamingNalOrder::default();
        let mut started = None;
        let mut last_stats = Instant::now();
        let mut last_fps_update = Instant::now();
        let mut completed_vcl_frames = 0_u64;

        loop {
            let frame = match receiver.recv_timeout(Duration::from_millis(250)) {
                Ok(frame) => Some(frame),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            };

            let fps_elapsed = last_fps_update.elapsed();
            if fps_elapsed >= Duration::from_secs(1) {
                let fps_x10 =
                    (completed_vcl_frames as f64 * 10.0 / fps_elapsed.as_secs_f64()).round();
                shared.fps_x10.store(
                    fps_x10.clamp(0.0, u64::MAX as f64) as u64,
                    Ordering::Relaxed,
                );
                if let Some(overlay) = overlay.as_ref() {
                    overlay.fps_x10.store(
                        fps_x10.clamp(0.0, u64::MAX as f64) as u64,
                        Ordering::Relaxed,
                    );
                }
                completed_vcl_frames = 0;
                last_fps_update = Instant::now();
            }

            if last_stats.elapsed() >= Duration::from_secs(5) {
                let elapsed = started
                    .map(|start: Instant| start.elapsed().as_secs_f64())
                    .unwrap_or_default()
                    .max(f64::EPSILON);
                let mbps = stats.video_bytes as f64 * 8.0 / elapsed / 1e6;
                let radio_magic = shared.radio_magic_errors.load(Ordering::Relaxed);
                let radio_version = shared.radio_version_errors.load(Ordering::Relaxed);
                let output_stats = output
                    .as_ref()
                    .map_or_else(LatestNalQueueSnapshot::default, |queue| queue.snapshot());
                eprintln!(
                    "video rx packets={} data={} video={mbps:.3} Mb/s irq={} rx_done={} fifo_read={} crc={} checksum={} invalid={} magic={} version={} queue_drop={} resync={} gaps={} nals={} dropped={} out_drop={} latest_reset={} await_idr={} out_depth={}",
                    stats.packets,
                    stats.data_packets,
                    shared.irq_events.load(Ordering::Relaxed),
                    shared.rx_done_events.load(Ordering::Relaxed),
                    shared.fifo_reads.load(Ordering::Relaxed),
                    shared.radio_crc_errors.load(Ordering::Relaxed),
                    stats.checksum_errors,
                    stats.invalid_packets + radio_magic + radio_version,
                    stats.magic_errors + radio_magic,
                    stats.version_errors + radio_version,
                    shared.queue_drops.load(Ordering::Relaxed),
                    shared.fifo_resyncs.load(Ordering::Relaxed),
                    stats.sequences.gaps,
                    reassembler.completed,
                    reassembler.dropped,
                    output_stats.dropped_nals,
                    output_stats.latest_queue_resets,
                    output_stats.awaited_idr_count,
                    output_stats.max_depth
                );
                last_stats = Instant::now();
            }

            let Some(frame) = frame else {
                continue;
            };
            if frame.bytes[..4] != VIDEO_MAGIC {
                stats.invalid_packets += 1;
                stats.magic_errors += 1;
                continue;
            }
            if frame.bytes[4] != VIDEO_VERSION {
                stats.invalid_packets += 1;
                stats.version_errors += 1;
                continue;
            }
            if !packet_checksum_valid(&frame.bytes) {
                stats.checksum_errors += 1;
                streaming_order.reset();
                reassembler.discard_partial();
                if let Some(output) = output.as_ref() {
                    output.discontinuity();
                }
                continue;
            }
            let Some(packet) = decode_video_packet(&frame.bytes) else {
                stats.invalid_packets += 1;
                streaming_order.reset();
                reassembler.discard_partial();
                if let Some(output) = output.as_ref() {
                    output.discontinuity();
                }
                continue;
            };
            if packet.stream_id != stream_id {
                stats.foreign_packets += 1;
                continue;
            }

            shared.matched.store(true, Ordering::Release);
            started.get_or_insert_with(Instant::now);
            if stats
                .sequences
                .restart_if_rolled_back(packet.packet_sequence)
            {
                streaming_order.reset();
                reassembler.discard_partial();
                if let Some(output) = output.as_ref() {
                    output.discontinuity();
                }
            }
            let unique = stats
                .sequences
                .last
                .map_or(true, |last| packet.packet_sequence > last);
            let gaps_before = stats.sequences.gaps;
            stats.sequences.observe(packet.packet_sequence);
            shared
                .packet_gaps
                .store(stats.sequences.gaps, Ordering::Relaxed);
            if stats.sequences.gaps != gaps_before {
                // 这里只统计 RF transport packet loss。
                //
                // 不要在这里直接 reset H.264 output，
                // 因为丢失的 packet 可能只是 FLAG_IDLE。
                // if let Some(output) = output.as_ref() {
                //     output.discontinuity();
                // }
                // reassembler.discard_partial();
            }
            if !unique {
                continue;
            }
            stats.packets += 1;
            shared.valid_packets.store(stats.packets, Ordering::Relaxed);
            stats.rssi_min_x2 = stats.rssi_min_x2.min(frame.rssi_x2);
            stats.rssi_max_x2 = stats.rssi_max_x2.max(frame.rssi_x2);
            stats.rssi_sum_x2 += frame.rssi_x2 as i64;
            stats.rssi_count += 1;
            shared
                .rssi_sum_x2
                .fetch_add(frame.rssi_x2 as i64, Ordering::Relaxed);
            shared.rssi_count.fetch_add(1, Ordering::Relaxed);

            if packet.flags & FLAG_DATA != 0 {
                stats.data_packets += 1;
                shared
                    .data_packets
                    .store(stats.data_packets, Ordering::Relaxed);
                let stream_status = streaming_order.observe(&packet);
                if stream_status.discontinuity {
                    if let Some(output) = output.as_ref() {
                        output.discontinuity();
                    }
                }
                if stream_status.accepted && !matches!(packet.nal_type, 7 | 8) {
                    let mut chunk = Vec::with_capacity(
                        packet.data.len() + if stream_status.is_start { 4 } else { 0 },
                    );
                    if stream_status.is_start {
                        chunk.extend_from_slice(&[0, 0, 0, 1]);
                    }
                    chunk.extend_from_slice(packet.data);
                    if let Some(output) = output.as_ref() {
                        match output.push_stream_fragment(
                            packet.nal_type,
                            stream_status.is_start,
                            stream_status.is_end,
                            chunk,
                        ) {
                            LatestNalPush::Queued => {}
                            LatestNalPush::Dropped => stats.dropped_output_nals += 1,
                            LatestNalPush::Closed => {
                                stats.error = Some("video player input closed".into());
                                shared.stop.store(true, Ordering::Release);
                                break;
                            }
                        }
                    }
                }

                let dropped_before = reassembler.dropped;
                let completed = reassembler.push(&packet);
                if reassembler.dropped != dropped_before {
                    // 当前 NAL 已由 reassembler 丢弃。
                    // 不立即让输出队列等待 IDR。
                    // 继续向 decoder 输送后续完整 NAL，
                    // 依赖 H.264 decoder 的错误隐藏，并由后续 IDR 自然恢复。
                    // if let Some(output) = output.as_ref() {
                    //     output.discontinuity();
                    // }
                }
                if let Some(nal) = completed {
                    if nal.get(4).is_some_and(|byte| matches!(byte & 0x1f, 1 | 5)) {
                        completed_vcl_frames += 1;
                    }
                    stats.video_bytes += nal.len().saturating_sub(4) as u64;
                    shared
                        .video_bytes
                        .store(stats.video_bytes, Ordering::Relaxed);
                    if matches!(nal.get(4).map(|byte| byte & 0x1f), Some(7 | 8)) {
                        if let Some(output) = output.as_ref() {
                            match output.push(nal) {
                                LatestNalPush::Queued => {}
                                LatestNalPush::Dropped => stats.dropped_output_nals += 1,
                                LatestNalPush::Closed => {
                                    stats.error = Some("video player input closed".into());
                                    shared.stop.store(true, Ordering::Release);
                                    break;
                                }
                            }
                        }
                    }
                }
            } else if packet.flags & FLAG_EOS != 0 {
                stats.eos_packets += 1;
                reassembler.discard_partial();
                shared.eos.store(true, Ordering::Release);
                break;
            } else {
                stats.idle_packets += 1;
            }
        }

        reassembler.discard_partial();
        stats.completed_nals = reassembler.completed;
        stats.dropped_nals = reassembler.dropped;
        if let Some(output) = output.as_ref() {
            let output_stats = output.snapshot();
            stats.dropped_output_nals = output_stats.dropped_nals;
            stats.latest_queue_resets = output_stats.latest_queue_resets;
            stats.awaited_idr_count = output_stats.awaited_idr_count;
            stats.max_output_queue_depth = output_stats.max_depth;
            output.close();
        }
        if let Some(overlay) = overlay.as_ref() {
            overlay.fps_x10.store(0, Ordering::Relaxed);
            overlay.stop.store(true, Ordering::Release);
        }
        stats
    })
}

fn overlay_text(fps_x10: u64) -> String {
    format!("720P {}.{} FPS H.264", fps_x10 / 10, fps_x10 % 10)
}

fn requested_overlay_corner(position: OverlayPositionArg) -> OverlayPositionArg {
    match position {
        OverlayPositionArg::Auto => OverlayPositionArg::TopRight,
        value => value,
    }
}

fn opposite_overlay_corner(position: OverlayPositionArg) -> OverlayPositionArg {
    match position {
        OverlayPositionArg::TopRight => OverlayPositionArg::BottomLeft,
        OverlayPositionArg::TopLeft => OverlayPositionArg::BottomRight,
        OverlayPositionArg::BottomRight => OverlayPositionArg::TopLeft,
        OverlayPositionArg::BottomLeft => OverlayPositionArg::TopRight,
        OverlayPositionArg::Auto => unreachable!("auto is resolved before rotating the overlay"),
    }
}

fn panel_compensated_overlay_corner(position: OverlayPositionArg) -> OverlayPositionArg {
    // The DSI panel is physically mounted 180 degrees from the landscape
    // camera coordinate system: a source bottom-left overlay is observed at
    // the physical top-right. Resolve user-facing positions in physical
    // screen coordinates, then compensate that corner inversion here.
    opposite_overlay_corner(requested_overlay_corner(position))
}

fn video_overlay_filter(
    path: &Path,
    position: OverlayPositionArg,
    rotate: u16,
    overlay_rotate: u16,
) -> String {
    // Draw in the camera's landscape coordinate system, then rotate the
    // complete frame into the DSI panel's native portrait mode. The text is
    // therefore horizontal on the physically landscape screen.
    let desired_corner = panel_compensated_overlay_corner(position);
    let (draw_corner, prefix, output_rotation) = match overlay_rotate {
        0 => (desired_corner, "", rotate),
        180 => (
            opposite_overlay_corner(desired_corner),
            "hflip,vflip,",
            (rotate + 180) % 360,
        ),
        _ => unreachable!("overlay rotation is validated before building the video filter"),
    };
    let (x, y) = match draw_corner {
        OverlayPositionArg::TopRight => ("w-text_w-24", "24"),
        OverlayPositionArg::TopLeft => ("24", "24"),
        OverlayPositionArg::BottomRight => ("w-text_w-24", "h-text_h-24"),
        OverlayPositionArg::BottomLeft => ("24", "h-text_h-24"),
        OverlayPositionArg::Auto => unreachable!("auto is resolved before drawing"),
    };
    let rotation = match output_rotation {
        0 => "",
        90 => ",transpose=clock",
        180 => ",hflip,vflip",
        270 => ",transpose=cclock",
        _ => unreachable!("rotation is validated before building the video filter"),
    };
    format!(
        "lavfi=[{prefix}drawtext=textfile={}:reload=1:fontcolor=white:fontsize=26:box=1:boxcolor=black@0.65:boxborderw=8:x={x}:y={y}{rotation}]",
        path.display()
    )
}

fn write_overlay_text(path: &Path, fps_x10: u64) -> io::Result<()> {
    let temporary = path.with_extension("tmp");
    fs::write(&temporary, overlay_text(fps_x10))?;
    fs::rename(temporary, path)
}

fn spawn_video_overlay(text_path: PathBuf) -> VideoOverlay {
    let state = Arc::new(VideoOverlayState {
        fps_x10: AtomicU64::new(0),
        stop: AtomicBool::new(false),
    });
    let worker_state = state.clone();
    let worker = thread::spawn(move || {
        let mut last_update = Instant::now() - Duration::from_secs(1);
        while !worker_state.stop.load(Ordering::Acquire) {
            if last_update.elapsed() >= Duration::from_secs(1) {
                let fps_x10 = worker_state.fps_x10.load(Ordering::Relaxed);
                let _ = write_overlay_text(&text_path, fps_x10);
                last_update = Instant::now();
            }
            thread::sleep(Duration::from_millis(50));
        }
        let _ = fs::remove_file(&text_path);
        let _ = fs::remove_file(text_path.with_extension("tmp"));
    });
    VideoOverlay {
        state,
        worker: Some(worker),
    }
}

fn spawn_video_player(args: &VideoRxArgs) -> Result<VideoPlayer> {
    if !matches!(args.rotate, 0 | 90 | 180 | 270) {
        bail!("--rotate must be 0, 90, 180, or 270 degrees");
    }
    if !args.no_overlay && !matches!(args.overlay_rotate, 0 | 180) {
        bail!("--overlay-rotate must be 0 or 180 degrees");
    }
    let overlay_path = std::env::temp_dir().join(format!(
        "lr2021-overlay-{}-{}.txt",
        std::process::id(),
        unix_ms()
    ));
    let _ = fs::remove_file(&overlay_path);
    let mut command = ProcessCommand::new(&args.player);
    command
        .arg("--no-config")
        .arg("--vo=drm")
        .arg("--profile=low-latency")
        .arg("--profile=sw-fast")
        .arg("--cache=no")
        .arg("--audio=no")
        .arg("--video-latency-hacks=yes")
        .arg("--framedrop=vo")
        .arg(format!("--hwdec={}", args.hwdec))
        .arg("--demuxer-lavf-format=h264")
        .arg("--correct-pts=no")
        .arg(format!("--container-fps-override={}", args.framerate))
        .arg(format!("--drm-device={}", args.drm_device))
        .arg(format!("--drm-connector={}", args.drm_connector))
        .arg(format!("--drm-mode={}", args.drm_mode));

    if args.timing == "realtime" {
        // The radio carries an encoded frame burst faster than its average
        // source rate. Display that burst immediately so an IDR does not
        // become permanent latency inside mpv.
        command
            .arg("--untimed=yes")
            .arg("--demuxer-readahead-secs=0");
    } else {
        command.arg("--video-sync=audio");
    }

    if !args.no_overlay {
        write_overlay_text(&overlay_path, 0).context("create video overlay text file")?;
        command.arg("--video-rotate=0").arg(format!(
            "--vf={}",
            video_overlay_filter(
                &overlay_path,
                args.overlay_position,
                args.rotate,
                args.overlay_rotate,
            )
        ));
    } else {
        command.arg(format!("--video-rotate={}", args.rotate));
    }
    command
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());

    eprintln!(
        "video-rx player={} timing={} fps={} correct-pts=no hwdec={}",
        args.player, args.timing, args.framerate, args.hwdec
    );

    #[cfg(target_os = "linux")]
    if !args.radio.no_realtime {
        use std::os::unix::process::CommandExt;

        let radio_cpu = args.radio.realtime_cpu;
        let online_cpus = unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) };
        if online_cpus > 1 {
            let online_cpus = (online_cpus as usize).min(libc::CPU_SETSIZE as usize);
            unsafe {
                command.pre_exec(move || {
                    let mut set: libc::cpu_set_t = std::mem::zeroed();
                    libc::CPU_ZERO(&mut set);
                    for cpu in 0..online_cpus {
                        if cpu != radio_cpu {
                            libc::CPU_SET(cpu, &mut set);
                        }
                    }
                    if libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &set) != 0
                    {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }
    }

    let mut child = match command
        .spawn()
        .with_context(|| format!("start video player {}", args.player))
    {
        Ok(child) => child,
        Err(error) => {
            let _ = fs::remove_file(&overlay_path);
            return Err(error);
        }
    };
    let mut input = child.stdin.take().context("mpv stdin was not piped")?;
    let output = Arc::new(LatestNalQueue::new(args.output_queue_nals));
    let overlay = (!args.no_overlay).then(|| spawn_video_overlay(overlay_path));
    let writer_output = output.clone();
    let writer = thread::spawn(move || {
        let result = (|| {
            while let Some(nal) = writer_output.pop() {
                input
                    .write_all(&nal)
                    .map_err(|error| format!("write H.264 to player: {error}"))?;
            }
            input
                .flush()
                .map_err(|error| format!("flush H.264 player input: {error}"))
        })();
        writer_output.close();
        result
    });
    Ok(VideoPlayer {
        child,
        output: Some(output),
        writer,
        overlay,
    })
}

#[derive(Default)]
struct VideoRadioStats {
    realtime: bool,
    started_unix_ms: u128,
    elapsed_seconds: f64,
    hardware: HardwareRxTotals,
    length_errors: u64,
    transport_invalid_packets: u64,
    irq_timeouts: u64,
    radio_errors: u64,
    device_errors: u16,
    fifo_rx_flags: u8,
    fifo_tx_flags: u8,
    error: Option<String>,
}

fn run_video_radio_thread(
    radio_args: RadioArgs,
    start_timeout_seconds: u64,
    packet_sender: SyncSender<ReceivedVideoPacket>,
    shared: Arc<VideoRxShared>,
    ready: SyncSender<Result<(), String>>,
) -> Result<VideoRadioStats> {
    // open_configured applies SCHED_FIFO/nice to the calling thread. Calling it
    // here ensures the priority belongs to the thread that actually services
    // DIO7 and SPI rather than the coordinator or player thread.
    let (mut radio, realtime) = match open_configured(&radio_args) {
        Ok(value) => value,
        Err(error) => {
            let message = error.to_string();
            let _ = ready.send(Err(message.clone()));
            bail!(message);
        }
    };
    if let Err(error) = radio
        .reset_rx_stats()
        .and_then(|_| radio.start_continuous_rx())
    {
        let message = error.to_string();
        let _ = ready.send(Err(message.clone()));
        bail!(message);
    }
    if ready.send(Ok(())).is_err() {
        bail!("video RX coordinator stopped during radio initialization");
    }

    let wait_started = Instant::now();
    let start_timeout = Duration::from_secs(start_timeout_seconds);
    let requested = (radio_args.duration > 0).then(|| Duration::from_secs(radio_args.duration));
    let started_unix_ms = unix_ms();
    let mut active_start: Option<Instant> = None;
    let mut hardware = HardwareRxTotals::default();
    let mut buffer = [0_u8; MAX_PAYLOAD];
    let mut last_hardware_sample = Instant::now();
    let mut length_errors = 0_u64;
    let mut transport_invalid_packets = 0_u64;
    let mut irq_timeouts = 0_u64;
    let mut radio_errors = 0_u64;
    let mut loop_error = None;

    loop {
        if STOP_REQUESTED.load(Ordering::Relaxed) || shared.stop.load(Ordering::Acquire) {
            break;
        }
        if active_start.is_none() && shared.matched.load(Ordering::Acquire) {
            active_start = Some(Instant::now());
        }
        if shared.eos.load(Ordering::Acquire) {
            break;
        }
        if let Some(start) = active_start {
            if requested.is_some_and(|duration| start.elapsed() >= duration) {
                break;
            }
        } else if wait_started.elapsed() >= start_timeout {
            loop_error = Some(format!(
                "no matching video packet received within {start_timeout:?}"
            ));
            break;
        }

        let wait = active_start
            .map(|start| {
                requested
                    .map(|duration| duration.saturating_sub(start.elapsed()))
                    .unwrap_or(Duration::from_secs(1))
                    .min(Duration::from_secs(1))
            })
            .unwrap_or_else(|| {
                start_timeout
                    .saturating_sub(wait_started.elapsed())
                    .min(Duration::from_secs(1))
            });
        let irq = match radio.wait_irq(wait) {
            Ok(Some(irq)) => irq,
            Ok(None) => {
                irq_timeouts += 1;
                continue;
            }
            Err(error) => {
                loop_error = Some(error.to_string());
                break;
            }
        };
        shared.irq_events.fetch_add(1, Ordering::Relaxed);

        let crc_error = irq & IRQ_CRC_ERROR != 0;
        let length_error = irq & IRQ_LEN_ERROR != 0;
        shared
            .radio_crc_errors
            .fetch_add(u64::from(crc_error), Ordering::Relaxed);
        length_errors += u64::from(length_error);
        if irq & (IRQ_ERROR | IRQ_CMD_ERROR | IRQ_TIMEOUT) != 0 {
            radio_errors += 1;
        }
        if crc_error || length_error {
            shared.fifo_resyncs.fetch_add(1, Ordering::Relaxed);
            if let Err(error) = radio.recover_rx_after_error() {
                loop_error = Some(error.to_string());
                break;
            }
            continue;
        }
        if irq & IRQ_RX_DONE == 0 {
            continue;
        }
        shared.rx_done_events.fetch_add(1, Ordering::Relaxed);
        shared.fifo_reads.fetch_add(1, Ordering::Relaxed);

        let rx = match radio.read_packet(&mut buffer) {
            Ok(rx) => rx,
            Err(error) => {
                transport_invalid_packets += 1;
                eprintln!("warning: video RX FIFO read failed: {error}");
                continue;
            }
        };
        if rx.length != MAX_PAYLOAD {
            transport_invalid_packets += 1;
            continue;
        }
        // Validate only the fixed five-byte transport signature here. Keeping
        // malformed frames out of the software queue makes recovery edge
        // triggered: one bad FIFO read causes one synchronous radio restart,
        // rather than thousands of queued bad frames requesting more resets.
        let header_error = if buffer[..4] != VIDEO_MAGIC {
            shared.radio_magic_errors.fetch_add(1, Ordering::Relaxed);
            true
        } else if buffer[4] != VIDEO_VERSION {
            shared.radio_version_errors.fetch_add(1, Ordering::Relaxed);
            true
        } else {
            false
        };
        if header_error {
            shared.fifo_resyncs.fetch_add(1, Ordering::Relaxed);
            if let Err(error) = radio.recover_rx_after_error() {
                loop_error = Some(error.to_string());
                break;
            }
            continue;
        }
        let frame = ReceivedVideoPacket {
            bytes: buffer,
            rssi_x2: rx.rssi_x2,
        };
        match packet_sender.try_send(frame) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                shared.queue_drops.fetch_add(1, Ordering::Relaxed);
            }
            Err(TrySendError::Disconnected(_)) => break,
        }

        if last_hardware_sample.elapsed() >= Duration::from_secs(20) {
            match radio.get_rx_stats() {
                Ok(stats) => hardware.sample(stats),
                Err(error) => {
                    loop_error = Some(error.to_string());
                    break;
                }
            }
            last_hardware_sample = Instant::now();
        }
    }

    let elapsed_seconds = active_start
        .map(|start| start.elapsed().as_secs_f64())
        .unwrap_or_else(|| wait_started.elapsed().as_secs_f64())
        .max(f64::EPSILON);
    if let Ok(stats) = radio.get_rx_stats() {
        hardware.sample(stats);
    }
    let (fifo_rx_flags, fifo_tx_flags) = match radio.get_and_clear_fifo_flags() {
        Ok(flags) => flags,
        Err(error) => {
            loop_error.get_or_insert_with(|| error.to_string());
            (0, 0)
        }
    };
    let device_errors = match radio.get_errors() {
        Ok(errors) => errors,
        Err(error) => {
            loop_error.get_or_insert_with(|| error.to_string());
            0
        }
    };

    Ok(VideoRadioStats {
        realtime,
        started_unix_ms,
        elapsed_seconds,
        hardware,
        length_errors,
        transport_invalid_packets,
        irq_timeouts,
        radio_errors,
        device_errors,
        fifo_rx_flags,
        fifo_tx_flags,
        error: loop_error,
    })
}

fn run_video_rx(args: VideoRxArgs) -> Result<()> {
    install_signal_handlers();
    if args.framerate == 0 {
        bail!("video frame rate must be non-zero");
    }
    let status_file = StatusFile::new(args.status.clone());
    let _ = status_file.write(&VideoRuntimeStatus {
        schema: 1,
        role: "video-rx",
        state: "starting",
        stream_id: args.radio.stream_id,
        frequency_hz: args.radio.frequency_hz,
        framerate: args.framerate,
        actual_fps: 0.0,
        bitrate: 0,
        profile: "receive",
        packets: 0,
        data_packets: 0,
        video_mbps: 0.0,
        queue_depth: 0,
        queue_peak: 0,
        crc_errors: 0,
        packet_sequence_gaps: 0,
        rssi_avg_dbm: None,
        updated_unix_ms: unix_ms(),
    });
    let mut player = if args.no_display {
        eprintln!("video-rx display disabled; receiving and reassembling only");
        None
    } else {
        Some(spawn_video_player(&args)?)
    };
    let overlay = player
        .as_ref()
        .and_then(|player| player.overlay.as_ref())
        .map(|overlay| overlay.state.clone());
    let output = player.as_mut().and_then(|player| player.output.take());
    let (packet_sender, packet_receiver) = mpsc::sync_channel(args.rx_queue_packets.max(2));
    let shared = Arc::new(VideoRxShared::default());
    let processor = spawn_video_processor(
        packet_receiver,
        output,
        overlay,
        args.radio.stream_id,
        shared.clone(),
    );
    let radio_args = args.radio.radio_args();
    let (ready_sender, ready_receiver) = mpsc::sync_channel(1);
    let radio_shared = shared.clone();
    let start_timeout = args.start_timeout;
    let radio_thread = thread::spawn(move || {
        run_video_radio_thread(
            radio_args,
            start_timeout,
            packet_sender,
            radio_shared,
            ready_sender,
        )
    });
    match ready_receiver.recv() {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            shared.stop.store(true, Ordering::Release);
            let _ = radio_thread.join();
            let _ = processor.join();
            if let Some(player) = player.as_mut() {
                if let Some(overlay) = player.overlay.as_mut() {
                    overlay.shutdown();
                }
                let _ = player.child.kill();
                let _ = player.child.wait();
            }
            bail!(error);
        }
        Err(_) => {
            shared.stop.store(true, Ordering::Release);
            let _ = radio_thread.join();
            let _ = processor.join();
            if let Some(player) = player.as_mut() {
                if let Some(overlay) = player.overlay.as_mut() {
                    overlay.shutdown();
                }
                let _ = player.child.kill();
                let _ = player.child.wait();
            }
            bail!("video radio thread stopped during initialization");
        }
    }
    eprintln!(
        "video-rx armed; waiting for stream-id {}",
        args.radio.stream_id
    );
    let status_stop = Arc::new(AtomicBool::new(false));
    let status_worker_stop = status_stop.clone();
    let status_shared = shared.clone();
    let status_path = args.status.clone();
    let status_stream_id = args.radio.stream_id;
    let status_frequency_hz = args.radio.frequency_hz;
    let status_framerate = args.framerate;
    let status_started = Instant::now();
    let status_worker = thread::spawn(move || {
        while !status_worker_stop.load(Ordering::Acquire) {
            let elapsed = status_started.elapsed().as_secs_f64().max(f64::EPSILON);
            let video_bytes = status_shared.video_bytes.load(Ordering::Relaxed);
            let rssi_count = status_shared.rssi_count.load(Ordering::Relaxed);
            let value = VideoRuntimeStatus {
                schema: 1,
                role: "video-rx",
                state: if status_shared.matched.load(Ordering::Acquire) {
                    "streaming"
                } else {
                    "armed"
                },
                stream_id: status_stream_id,
                frequency_hz: status_frequency_hz,
                framerate: status_framerate,
                actual_fps: status_shared.fps_x10.load(Ordering::Relaxed) as f32 / 10.0,
                bitrate: 0,
                profile: "receive",
                packets: status_shared.valid_packets.load(Ordering::Relaxed),
                data_packets: status_shared.data_packets.load(Ordering::Relaxed),
                video_mbps: video_bytes as f64 * 8.0 / elapsed / 1e6,
                queue_depth: 0,
                queue_peak: 0,
                crc_errors: status_shared.radio_crc_errors.load(Ordering::Relaxed),
                packet_sequence_gaps: status_shared.packet_gaps.load(Ordering::Relaxed),
                rssi_avg_dbm: (rssi_count > 0).then(|| {
                    status_shared.rssi_sum_x2.load(Ordering::Relaxed) as f32
                        / rssi_count as f32
                        / 2.0
                }),
                updated_unix_ms: unix_ms(),
            };
            if let Err(error) = atomic_write_json(&status_path, &value) {
                eprintln!("warning: update video RX status: {error}");
            }
            thread::sleep(Duration::from_secs(1));
        }
    });
    let radio_result = radio_thread.join();
    status_stop.store(true, Ordering::Release);
    let _ = status_worker.join();
    let radio = radio_result.map_err(|_| anyhow::anyhow!("video radio thread panicked"))??;
    let processing = processor
        .join()
        .map_err(|_| anyhow::anyhow!("video parser thread panicked"))?;
    let mut loop_error = processing.error.or(radio.error);
    let mut report = VideoReport {
        schema: 1,
        role: "video-rx".into(),
        stream_id: args.radio.stream_id,
        frequency_hz: args.radio.frequency_hz,
        coding_rate: args.radio.coding_rate,
        pulse_shape: args.radio.pulse_shape,
        tx_power_dbm: args.radio.tx_power_dbm,
        started_unix_ms: radio.started_unix_ms,
        elapsed_seconds: radio.elapsed_seconds,
        realtime_active: radio.realtime,
        packets: processing.packets,
        data_packets: processing.data_packets,
        idle_packets: processing.idle_packets,
        eos_packets: processing.eos_packets,
        packet_sequence_gaps: processing.sequences.gaps,
        duplicate_packets: processing.sequences.duplicates,
        crc_errors: shared.radio_crc_errors.load(Ordering::Relaxed),
        length_errors: radio.length_errors,
        invalid_packets: processing.invalid_packets
            + radio.transport_invalid_packets
            + shared.radio_magic_errors.load(Ordering::Relaxed)
            + shared.radio_version_errors.load(Ordering::Relaxed),
        checksum_errors: processing.checksum_errors,
        magic_errors: processing.magic_errors + shared.radio_magic_errors.load(Ordering::Relaxed),
        version_errors: processing.version_errors
            + shared.radio_version_errors.load(Ordering::Relaxed),
        rx_queue_drops: shared.queue_drops.load(Ordering::Relaxed),
        fifo_resyncs: shared.fifo_resyncs.load(Ordering::Relaxed),
        irq_events: shared.irq_events.load(Ordering::Relaxed),
        rx_done_events: shared.rx_done_events.load(Ordering::Relaxed),
        fifo_reads: shared.fifo_reads.load(Ordering::Relaxed),
        foreign_packets: processing.foreign_packets,
        completed_nals: processing.completed_nals,
        dropped_nals: processing.dropped_nals,
        dropped_output_nals: processing.dropped_output_nals,
        latest_queue_resets: processing.latest_queue_resets,
        awaited_idr_count: processing.awaited_idr_count,
        max_output_queue_depth: processing.max_output_queue_depth,
        video_bytes: processing.video_bytes,
        video_mbps: processing.video_bytes as f64 * 8.0 / radio.elapsed_seconds / 1e6,
        source_queue_peak: 0,
        irq_timeouts: radio.irq_timeouts,
        radio_errors: radio.radio_errors,
        device_errors: radio.device_errors,
        fifo_rx_flags: radio.fifo_rx_flags,
        fifo_tx_flags: radio.fifo_tx_flags,
        hardware_received_packets: radio.hardware.received_packets,
        hardware_crc_errors: radio.hardware.crc_errors,
        hardware_length_errors: radio.hardware.length_errors,
        hardware_crc_ok: radio.hardware.crc_ok,
        rssi_min_dbm: None,
        rssi_max_dbm: None,
        rssi_avg_dbm: None,
    };
    if processing.rssi_count > 0 {
        report.rssi_min_dbm = Some(processing.rssi_min_x2 as f32 / 2.0);
        report.rssi_max_dbm = Some(processing.rssi_max_x2 as f32 / 2.0);
        report.rssi_avg_dbm =
            Some(processing.rssi_sum_x2 as f32 / processing.rssi_count as f32 / 2.0);
    }
    if let Some(mut player) = player {
        if let Some(overlay) = player.overlay.as_mut() {
            overlay.shutdown();
        }
        let writer_result = player
            .writer
            .join()
            .map_err(|_| anyhow::anyhow!("video player writer thread panicked"))?;
        if let Err(error) = writer_result {
            loop_error.get_or_insert(error);
        }
        let mut child = player.child;
        let _ = child.wait();
    }
    write_video_report(&args.report, &report)?;
    eprintln!("{}", serde_json::to_string_pretty(&report)?);
    if let Some(error) = loop_error {
        bail!(error);
    }
    Ok(())
}

#[derive(Debug, Default)]
struct SequenceStats {
    unique: u64,
    duplicates: u64,
    gaps: u64,
    first: Option<u64>,
    last: Option<u64>,
}

impl SequenceStats {
    fn restart_if_rolled_back(&mut self, sequence: u64) -> bool {
        let Some(last) = self.last else {
            return false;
        };
        // Video TX starts at sequence zero. A large rollback therefore means
        // that its service restarted, while a small rollback can still be a
        // duplicated FIFO read. Keep aggregate counters but start a new epoch.
        if last.saturating_sub(sequence) > 512 {
            self.last = None;
            true
        } else {
            false
        }
    }

    fn observe(&mut self, sequence: u64) {
        let Some(last) = self.last else {
            self.first.get_or_insert(sequence);
            self.last = Some(sequence);
            self.unique += 1;
            return;
        };
        if sequence > last {
            self.gaps += sequence - last - 1;
            self.last = Some(sequence);
            self.unique += 1;
        } else {
            // A single transmitter emits monotonically increasing sequence
            // numbers, so an older value can only be a repeated packet.
            self.duplicates += 1;
        }
    }
}

#[derive(Debug, Default)]
struct HardwareRxTotals {
    last: FlrcRxStats,
    received_packets: u64,
    crc_errors: u64,
    length_errors: u64,
    crc_ok: u64,
}

impl HardwareRxTotals {
    fn sample(&mut self, current: FlrcRxStats) {
        self.received_packets += current
            .received_packets
            .wrapping_sub(self.last.received_packets) as u64;
        self.crc_errors += current.crc_errors.wrapping_sub(self.last.crc_errors) as u64;
        self.length_errors += current.length_errors.wrapping_sub(self.last.length_errors) as u64;
        self.crc_ok += current.crc_ok.wrapping_sub(self.last.crc_ok) as u64;
        self.last = current;
    }
}

fn run_rx(args: RxArgs, role: &'static str) -> Result<()> {
    let (mut radio, realtime) = open_configured(&args.radio)?;
    radio.reset_rx_stats()?;
    radio.start_continuous_rx()?;
    eprintln!("{role} armed; waiting for test-id {}", args.radio.test_id);

    let wait_started = Instant::now();
    let start_timeout = Duration::from_secs(args.start_timeout);
    let requested = Duration::from_secs(args.radio.duration);
    let started_wall = unix_ms();
    let mut active_start: Option<Instant> = None;
    let mut sequences = SequenceStats::default();
    let mut hardware = HardwareRxTotals::default();
    let mut foreign = 0_u64;
    let mut pattern_errors = 0_u64;
    let mut crc_errors = 0_u64;
    let mut length_errors = 0_u64;
    let mut irq_timeouts = 0_u64;
    let mut radio_errors = 0_u64;
    let mut rssi_sum_x2 = 0_i64;
    let mut rssi_count = 0_u64;
    let mut rssi_min_x2 = i16::MAX;
    let mut rssi_max_x2 = i16::MIN;
    let mut buffer = [0_u8; MAX_PAYLOAD];
    let mut last_stats = Instant::now();
    let mut last_hardware_sample = Instant::now();

    loop {
        if let Some(start) = active_start {
            if start.elapsed() >= requested {
                break;
            }
        } else if wait_started.elapsed() >= start_timeout {
            bail!("no matching valid packet received within {start_timeout:?}");
        }

        let wait = active_start
            .map(|start| {
                requested
                    .saturating_sub(start.elapsed())
                    .min(Duration::from_secs(1))
            })
            .unwrap_or_else(|| {
                start_timeout
                    .saturating_sub(wait_started.elapsed())
                    .min(Duration::from_secs(1))
            });
        let Some(irq) = radio.wait_irq(wait)? else {
            irq_timeouts += 1;
            continue;
        };

        let crc_error = irq & IRQ_CRC_ERROR != 0;
        let length_error = irq & IRQ_LEN_ERROR != 0;
        if crc_error {
            crc_errors += 1;
        }
        if length_error {
            length_errors += 1;
        }
        if irq & (IRQ_ERROR | IRQ_CMD_ERROR | IRQ_TIMEOUT) != 0 {
            radio_errors += 1;
        }
        if crc_error || length_error {
            radio.recover_rx_after_error()?;
            continue;
        }
        if irq & IRQ_RX_DONE == 0 {
            continue;
        }

        let rx = match radio.read_packet(&mut buffer) {
            Ok(rx) => rx,
            Err(error) => {
                pattern_errors += 1;
                eprintln!("warning: RX FIFO read failed: {error}");
                continue;
            }
        };
        if rx.length != MAX_PAYLOAD {
            pattern_errors += 1;
            continue;
        }
        let Some((test_id, sequence)) = parse_packet(&buffer) else {
            pattern_errors += 1;
            continue;
        };
        if test_id != args.radio.test_id {
            foreign += 1;
            continue;
        }
        if !verify_packet(&buffer, test_id, sequence) {
            pattern_errors += 1;
            continue;
        }

        active_start.get_or_insert_with(Instant::now);
        let was_unique = sequences.last.map_or(true, |last| sequence > last);
        sequences.observe(sequence);
        if was_unique {
            rssi_min_x2 = rssi_min_x2.min(rx.rssi_x2);
            rssi_max_x2 = rssi_max_x2.max(rx.rssi_x2);
            rssi_sum_x2 += rx.rssi_x2 as i64;
            rssi_count += 1;
        }

        if last_hardware_sample.elapsed() >= Duration::from_secs(20) {
            hardware.sample(radio.get_rx_stats()?);
            last_hardware_sample = Instant::now();
        }
        if last_stats.elapsed() >= Duration::from_secs(5) {
            let elapsed = active_start
                .unwrap()
                .elapsed()
                .as_secs_f64()
                .max(f64::EPSILON);
            let mbps = sequences.unique as f64 * USABLE_SIZE as f64 * 8.0 / elapsed / 1e6;
            eprintln!(
                "rx unique={} usable={mbps:.3} Mb/s crc={crc_errors} len={length_errors}",
                sequences.unique
            );
            last_stats = Instant::now();
        }
    }

    let elapsed = active_start.unwrap().elapsed().as_secs_f64();
    hardware.sample(radio.get_rx_stats()?);
    let unique = sequences.unique;
    let mut report = make_report(
        role,
        &args.radio,
        started_wall,
        elapsed,
        realtime,
        unique + sequences.duplicates,
        unique,
    );
    report.duplicate_packets = sequences.duplicates;
    report.first_sequence = sequences.first;
    report.last_sequence = sequences.last;
    report.internal_sequence_gaps = sequences.gaps;
    report.foreign_packets = foreign;
    report.pattern_errors = pattern_errors;
    report.crc_errors = crc_errors;
    report.length_errors = length_errors;
    report.hardware_received_packets = hardware.received_packets;
    report.hardware_crc_errors = hardware.crc_errors;
    report.hardware_length_errors = hardware.length_errors;
    report.hardware_crc_ok = hardware.crc_ok;
    report.irq_timeouts = irq_timeouts;
    report.radio_errors = radio_errors;
    report.device_errors = radio.get_errors()?;
    let (fifo_rx, fifo_tx) = radio.get_and_clear_fifo_flags()?;
    report.fifo_rx_flags = fifo_rx;
    report.fifo_tx_flags = fifo_tx;
    if rssi_count > 0 {
        report.rssi_min_dbm = Some(rssi_min_x2 as f32 / 2.0);
        report.rssi_max_dbm = Some(rssi_max_x2 as f32 / 2.0);
        report.rssi_avg_dbm = Some(rssi_sum_x2 as f32 / rssi_count as f32 / 2.0);
    }
    write_report(&args.output, &report)?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

fn make_report(
    role: &str,
    args: &RadioArgs,
    started_unix_ms: u128,
    elapsed_seconds: f64,
    realtime_active: bool,
    packets: u64,
    unique_packets: u64,
) -> BenchReport {
    let payload_bytes = unique_packets * MAX_PAYLOAD as u64;
    let usable_bytes = unique_packets * USABLE_SIZE as u64;
    BenchReport {
        schema: 1,
        role: role.into(),
        test_id: args.test_id,
        frequency_hz: args.frequency_hz,
        coding_rate: args.coding_rate,
        pulse_shape: args.pulse_shape,
        tx_power_dbm: args.tx_power_dbm,
        started_unix_ms,
        requested_duration_seconds: args.duration,
        elapsed_seconds,
        realtime_active,
        packet_size: MAX_PAYLOAD,
        header_size: HEADER_SIZE,
        packets,
        unique_packets,
        duplicate_packets: 0,
        internal_sequence_gaps: 0,
        first_sequence: (unique_packets > 0).then_some(0),
        last_sequence: unique_packets.checked_sub(1),
        foreign_packets: 0,
        pattern_errors: 0,
        crc_errors: 0,
        length_errors: 0,
        hardware_received_packets: 0,
        hardware_crc_errors: 0,
        hardware_length_errors: 0,
        hardware_crc_ok: 0,
        irq_timeouts: 0,
        radio_errors: 0,
        device_errors: 0,
        fifo_rx_flags: 0,
        fifo_tx_flags: 0,
        payload_bytes,
        usable_bytes,
        payload_mbps: payload_bytes as f64 * 8.0 / elapsed_seconds / 1e6,
        usable_mbps: usable_bytes as f64 * 8.0 / elapsed_seconds / 1e6,
        rssi_min_dbm: None,
        rssi_max_dbm: None,
        rssi_avg_dbm: None,
    }
}

fn analyze(tx_path: &Path, rx_path: &Path) -> Result<()> {
    let tx: BenchReport = serde_json::from_slice(&fs::read(tx_path)?)?;
    let rx: BenchReport = serde_json::from_slice(&fs::read(rx_path)?)?;
    let roles_match =
        (tx.role == "tx" && rx.role == "rx") || (tx.role == "burst-tx" && rx.role == "burst-rx");
    if !roles_match {
        bail!("expected matching normal TX/RX or burst TX/RX reports");
    }
    if tx.test_id != rx.test_id
        || tx.frequency_hz != rx.frequency_hz
        || tx.coding_rate != rx.coding_rate
        || tx.pulse_shape != rx.pulse_shape
    {
        bail!("TX/RX reports do not describe the same test");
    }
    let lost = tx.packets.saturating_sub(rx.unique_packets);
    let per = if tx.packets == 0 {
        1.0
    } else {
        lost as f64 / tx.packets as f64
    };
    let required = match tx.coding_rate {
        CodingArg::None => 1.8,
        CodingArg::Cr3_4 => 1.4,
    };
    let throughput_pass = rx.usable_mbps >= required;
    let per_pass = per < 0.01;
    let integrity_pass = rx.pattern_errors == 0
        && rx.radio_errors == 0
        && tx.pattern_errors == 0
        && tx.radio_errors == 0
        && rx.device_errors == 0
        && tx.device_errors == 0
        && rx.fifo_rx_flags & FIFO_ERROR_MASK == 0
        && rx.fifo_tx_flags & FIFO_ERROR_MASK == 0
        && tx.fifo_rx_flags & FIFO_ERROR_MASK == 0
        && tx.fifo_tx_flags & FIFO_ERROR_MASK == 0
        && rx.length_errors == 0;
    let realtime_pass = tx.realtime_active && rx.realtime_active;
    let result = Analysis {
        test_id: tx.test_id,
        coding_rate: tx.coding_rate,
        pulse_shape: tx.pulse_shape,
        tx_packets: tx.packets,
        rx_unique_packets: rx.unique_packets,
        rx_hardware_received_packets: rx.hardware_received_packets,
        rx_hardware_crc_errors: rx.hardware_crc_errors,
        rx_hardware_crc_ok: rx.hardware_crc_ok,
        lost_packets: lost,
        packet_error_rate: per,
        rx_usable_mbps: rx.usable_mbps,
        required_usable_mbps: required,
        throughput_pass,
        per_pass,
        integrity_pass,
        realtime_pass,
        passed: throughput_pass && per_pass && integrity_pass && realtime_pass,
    };
    println!("{}", serde_json::to_string_pretty(&result)?);
    if !result.passed {
        bail!("benchmark did not meet the phase-1 acceptance gate");
    }
    Ok(())
}

fn write_report(path: &Path, report: &BenchReport) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(report)?;
    fs::write(path, bytes).with_context(|| format!("write {}", path.display()))
}

fn write_video_report(path: &Path, report: &VideoReport) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(report)?;
    fs::write(path, bytes).with_context(|| format!("write {}", path.display()))
}

fn atomic_write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)
            .with_context(|| format!("create status directory {}", parent.display()))?;
    }
    let temporary = path.with_extension(format!("tmp-{}", std::process::id()));
    let bytes = serde_json::to_vec(value)?;
    let mut file =
        fs::File::create(&temporary).with_context(|| format!("create {}", temporary.display()))?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    fs::rename(&temporary, path).with_context(|| format!("replace status file {}", path.display()))
}

fn unix_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

fn fill_packet(packet: &mut [u8; MAX_PAYLOAD], test_id: u32, sequence: u64) {
    packet[..4].copy_from_slice(&PACKET_MAGIC);
    packet[4..8].copy_from_slice(&test_id.to_be_bytes());
    packet[8..16].copy_from_slice(&sequence.to_be_bytes());
    fill_pattern(&mut packet[HEADER_SIZE..], test_id, sequence);
}

fn parse_packet(packet: &[u8]) -> Option<(u32, u64)> {
    if packet.len() != MAX_PAYLOAD || packet[..4] != PACKET_MAGIC {
        return None;
    }
    let test_id = u32::from_be_bytes(packet[4..8].try_into().ok()?);
    let sequence = u64::from_be_bytes(packet[8..16].try_into().ok()?);
    Some((test_id, sequence))
}

fn verify_packet(packet: &[u8], test_id: u32, sequence: u64) -> bool {
    let mut expected = [0_u8; USABLE_SIZE];
    fill_pattern(&mut expected, test_id, sequence);
    packet.get(HEADER_SIZE..) == Some(expected.as_slice())
}

fn fill_pattern(output: &mut [u8], test_id: u32, sequence: u64) {
    let mut state = sequence ^ ((test_id as u64) << 32) ^ 0x9E37_79B9_7F4A_7C15;
    for byte in output {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        *byte = state as u8;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packet_round_trip_and_corruption_detection() {
        let mut packet = [0_u8; MAX_PAYLOAD];
        fill_packet(&mut packet, 42, u64::MAX - 1);
        assert_eq!(parse_packet(&packet), Some((42, u64::MAX - 1)));
        assert!(verify_packet(&packet, 42, u64::MAX - 1));
        packet[510] ^= 1;
        assert!(!verify_packet(&packet, 42, u64::MAX - 1));
    }

    #[test]
    fn packet_is_exactly_511_bytes_with_495_usable_bytes() {
        assert_eq!(MAX_PAYLOAD, 511);
        assert_eq!(USABLE_SIZE, 495);
    }

    #[test]
    fn burst_tx_command_is_exposed() {
        let cli = Cli::try_parse_from([
            "lr2021-tool",
            "bench",
            "burst",
            "tx",
            "--frequency-hz",
            "920500000",
            "--coding-rate",
            "none",
            "--duration",
            "30",
        ])
        .unwrap();
        match cli.command {
            Command::Bench {
                command:
                    BenchCommand::Burst {
                        command: BurstCommand::Tx(args),
                    },
            } => {
                assert_eq!(args.radio.hardware.spi_hz, 16_000_000);
                assert_eq!(args.radio.duration, 30);
                assert_eq!(args.radio.pulse_shape, PulseShapeArg::Bt05);
            }
            _ => panic!("bench burst tx parsed as the wrong command"),
        }
    }

    #[test]
    fn video_commands_expose_camera_and_dsi_defaults() {
        let tx = Cli::try_parse_from([
            "lr2021-tool",
            "video",
            "tx",
            "--frequency-hz",
            "920500000",
            "--coding-rate",
            "none",
        ])
        .unwrap();
        match tx.command {
            Command::Video {
                command: VideoCommand::Tx(args),
            } => {
                assert_eq!(args.input, "camera");
                assert_eq!((args.width, args.height, args.framerate), (1280, 720, 30));
                assert_eq!(args.bitrate, 1_000_000);
                assert_eq!(args.profile, "baseline");
                assert_eq!(args.intra, 10);
                assert_eq!(args.buffer_count, 3);
                assert_eq!(args.shutter_us, 10_000);
                assert_eq!(args.sharpness, 1.1);
                assert_eq!(args.contrast, 1.05);
                assert_eq!(args.saturation, 1.0);
                assert_eq!(args.exposure, "normal");
                assert_eq!(args.metering, "centre");
                assert_eq!(args.awb, "auto");
                assert_eq!(args.denoise, "auto");
                assert_eq!(args.radio.hardware.spi_hz, 16_000_000);
                assert_eq!(args.radio.duration, 0);
            }
            _ => panic!("video tx parsed as the wrong command"),
        }

        let rx = Cli::try_parse_from([
            "lr2021-tool",
            "video",
            "rx",
            "--frequency-hz",
            "920500000",
            "--coding-rate",
            "none",
        ])
        .unwrap();
        match rx.command {
            Command::Video {
                command: VideoCommand::Rx(args),
            } => {
                assert_eq!(args.drm_device, "/dev/dri/card1");
                assert_eq!(args.drm_connector, "DSI-1");
                assert_eq!(args.drm_mode, "720x1280");
                assert_eq!(args.rotate, 90);
                assert_eq!(args.overlay_position, OverlayPositionArg::Auto);
                assert_eq!(args.overlay_rotate, 180);
                assert_eq!(args.hwdec, "auto-copy-safe");
                assert_eq!(args.rx_queue_packets, 256);
                assert_eq!(args.output_queue_nals, 8);
                assert_eq!(args.timing, "realtime");
                assert!(!args.no_display);
                assert!(!args.no_overlay);
            }
            _ => panic!("video rx parsed as the wrong command"),
        }
    }

    #[test]
    fn video_tx_accepts_supported_h264_profiles() {
        for profile in ["baseline", "main", "high"] {
            let cli = Cli::try_parse_from([
                "lr2021-tool",
                "video",
                "tx",
                "--frequency-hz",
                "920500000",
                "--coding-rate",
                "none",
                "--profile",
                profile,
            ])
            .unwrap();
            match cli.command {
                Command::Video {
                    command: VideoCommand::Tx(args),
                } => assert_eq!(args.profile, profile),
                _ => panic!("video tx parsed as the wrong command"),
            }
        }
        assert!(Cli::try_parse_from([
            "lr2021-tool",
            "video",
            "tx",
            "--frequency-hz",
            "920500000",
            "--coding-rate",
            "none",
            "--profile",
            "unsupported",
        ])
        .is_err());
    }

    #[test]
    fn video_processor_reassembles_without_blocking_radio_queue() {
        let (packet_sender, packet_receiver) = mpsc::sync_channel(8);
        let output = Arc::new(LatestNalQueue::new(4));
        let shared = Arc::new(VideoRxShared::default());
        let processor = spawn_video_processor(
            packet_receiver,
            Some(output.clone()),
            None,
            3001,
            shared.clone(),
        );

        let mut packet_sequence = 0_u64;
        for (nal_sequence, nal) in [
            vec![0x67, 1],
            vec![0x68, 2],
            vec![0x65; video::VIDEO_DATA_SIZE + 5],
        ]
        .iter()
        .enumerate()
        {
            for fragment in fragment_nal(nal, nal_sequence as u32).unwrap().iter() {
                let mut bytes = [0_u8; MAX_PAYLOAD];
                encode_video_packet(
                    &mut bytes,
                    3001,
                    packet_sequence,
                    Some(fragment),
                    fragment_flags(fragment),
                );
                packet_sequence += 1;
                packet_sender
                    .send(ReceivedVideoPacket {
                        bytes,
                        rssi_x2: -80,
                    })
                    .unwrap();
            }
        }
        drop(packet_sender);
        let stats = processor.join().unwrap();
        assert_eq!(output.pop().unwrap()[4] & 0x1f, 7);
        assert_eq!(output.pop().unwrap()[4] & 0x1f, 8);
        let idr = output.pop().unwrap();
        assert_eq!(idr[4] & 0x1f, 5);
        assert!(shared.matched.load(Ordering::Acquire));
        assert_eq!(stats.completed_nals, 3);
        assert_eq!(stats.invalid_packets, 0);
    }

    #[test]
    fn latest_nal_queue_drops_old_frames_and_recovers_at_idr() {
        let queue = LatestNalQueue::new(3);
        assert!(matches!(
            queue.push(vec![0, 0, 0, 1, 0x67]),
            LatestNalPush::Queued
        ));
        assert!(matches!(
            queue.push(vec![0, 0, 0, 1, 0x68]),
            LatestNalPush::Queued
        ));
        assert!(matches!(
            queue.push(vec![0, 0, 0, 1, 0x65]),
            LatestNalPush::Queued
        ));
        assert_eq!(queue.pop().unwrap()[4] & 0x1f, 7);
        assert_eq!(queue.pop().unwrap()[4] & 0x1f, 8);
        assert_eq!(queue.pop().unwrap()[4] & 0x1f, 5);

        for _ in 0..3 {
            assert!(matches!(
                queue.push(vec![0, 0, 0, 1, 0x41]),
                LatestNalPush::Queued
            ));
        }
        assert!(matches!(
            queue.push(vec![0, 0, 0, 1, 0x41]),
            LatestNalPush::Dropped
        ));
        assert!(matches!(
            queue.push(vec![0, 0, 0, 1, 0x65]),
            LatestNalPush::Queued
        ));
        assert_eq!(queue.pop().unwrap()[4] & 0x1f, 7);
        assert_eq!(queue.pop().unwrap()[4] & 0x1f, 8);
        assert_eq!(queue.pop().unwrap()[4] & 0x1f, 5);
        let snapshot = queue.snapshot();
        assert_eq!(snapshot.latest_queue_resets, 1);
        assert_eq!(snapshot.awaited_idr_count, 2);
        assert_eq!(snapshot.max_depth, 3);
    }

    #[test]
    fn latest_nal_queue_streams_idr_fragments_after_cached_headers() {
        let queue = LatestNalQueue::new(8);
        assert!(matches!(
            queue.push(vec![0, 0, 0, 1, 0x67, 1]),
            LatestNalPush::Queued
        ));
        assert!(matches!(
            queue.push(vec![0, 0, 0, 1, 0x68, 2]),
            LatestNalPush::Queued
        ));
        assert!(matches!(
            queue.push_stream_fragment(5, true, false, vec![0, 0, 0, 1, 0x65, 3]),
            LatestNalPush::Queued
        ));
        assert!(matches!(
            queue.push_stream_fragment(5, false, true, vec![4, 5]),
            LatestNalPush::Queued
        ));
        assert_eq!(queue.pop().unwrap()[4] & 0x1f, 7);
        assert_eq!(queue.pop().unwrap()[4] & 0x1f, 8);
        assert_eq!(queue.pop().unwrap(), vec![0, 0, 0, 1, 0x65, 3]);
        assert_eq!(queue.pop().unwrap(), vec![4, 5]);
    }

    #[test]
    fn invalid_video_header_is_dropped_without_requesting_fifo_recovery() {
        let (packet_sender, packet_receiver) = mpsc::sync_channel(2);
        let shared = Arc::new(VideoRxShared::default());
        let processor = spawn_video_processor(packet_receiver, None, None, 3001, shared.clone());
        packet_sender
            .send(ReceivedVideoPacket {
                bytes: [0xA5; MAX_PAYLOAD],
                rssi_x2: -80,
            })
            .unwrap();
        drop(packet_sender);

        let stats = processor.join().unwrap();
        assert_eq!(stats.invalid_packets, 1);
        assert_eq!(stats.magic_errors, 1);
        assert_eq!(shared.fifo_resyncs.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn sequence_stats_count_gaps_without_a_hash_set() {
        let mut stats = SequenceStats::default();
        for sequence in [15, 16, 20, 20, 23] {
            stats.observe(sequence);
        }
        assert_eq!(stats.first, Some(15));
        assert_eq!(stats.last, Some(23));
        assert_eq!(stats.unique, 4);
        assert_eq!(stats.duplicates, 1);
        assert_eq!(stats.gaps, 5);
    }

    #[test]
    fn sequence_stats_accept_transmitter_restart() {
        let mut stats = SequenceStats::default();
        stats.observe(10_000);
        assert!(stats.restart_if_rolled_back(0));
        stats.observe(0);
        stats.observe(1);
        assert_eq!(stats.last, Some(1));
        assert_eq!(stats.unique, 3);
        assert_eq!(stats.duplicates, 0);
    }

    #[test]
    fn overlay_text_reports_tenths_of_a_frame_per_second() {
        assert_eq!(overlay_text(0), "720P 0.0 FPS H.264");
        assert_eq!(overlay_text(298), "720P 29.8 FPS H.264");
    }

    #[test]
    fn overlay_corner_compensates_the_physically_inverted_panel() {
        assert_eq!(
            requested_overlay_corner(OverlayPositionArg::Auto),
            OverlayPositionArg::TopRight
        );
        assert_eq!(
            panel_compensated_overlay_corner(OverlayPositionArg::TopRight),
            OverlayPositionArg::BottomLeft
        );
        assert_eq!(
            panel_compensated_overlay_corner(OverlayPositionArg::TopLeft),
            OverlayPositionArg::BottomRight
        );
        assert_eq!(
            panel_compensated_overlay_corner(OverlayPositionArg::BottomRight),
            OverlayPositionArg::TopLeft
        );
        assert_eq!(
            panel_compensated_overlay_corner(OverlayPositionArg::BottomLeft),
            OverlayPositionArg::TopRight
        );
    }

    #[test]
    fn overlay_filter_draws_text_then_rotates_it_with_the_video() {
        let filter = video_overlay_filter(
            Path::new("/tmp/lr2021-overlay.txt"),
            OverlayPositionArg::Auto,
            90,
            0,
        );
        assert!(filter.starts_with("lavfi=[drawtext=textfile=/tmp/lr2021-overlay.txt:reload=1:"));
        assert!(filter.contains(":x=24:y=h-text_h-24,transpose=clock]"));
    }

    #[test]
    fn overlay_can_turn_180_degrees_without_moving_or_rotating_the_video() {
        let filter = video_overlay_filter(
            Path::new("/tmp/lr2021-overlay.txt"),
            OverlayPositionArg::BottomLeft,
            90,
            180,
        );
        assert!(filter
            .starts_with("lavfi=[hflip,vflip,drawtext=textfile=/tmp/lr2021-overlay.txt:reload=1:"));
        assert!(filter.contains(":x=24:y=h-text_h-24,transpose=cclock]"));
    }

    #[test]
    fn hardware_stats_accumulate_across_u16_wrap() {
        let mut totals = HardwareRxTotals {
            last: FlrcRxStats {
                received_packets: u16::MAX - 2,
                crc_errors: u16::MAX,
                length_errors: 7,
                crc_ok: u16::MAX - 1,
            },
            ..Default::default()
        };
        totals.sample(FlrcRxStats {
            received_packets: 2,
            crc_errors: 3,
            length_errors: 9,
            crc_ok: 1,
        });
        assert_eq!(totals.received_packets, 5);
        assert_eq!(totals.crc_errors, 4);
        assert_eq!(totals.length_errors, 2);
        assert_eq!(totals.crc_ok, 3);
    }
}
