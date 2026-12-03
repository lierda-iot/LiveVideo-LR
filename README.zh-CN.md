# Lierda第四代LoRa视频传输demo

[English version](README.md)

在 Raspberry Pi 4B 上通过 SPI 驱动利尔达 WP35（Semtech LR2021），使用 FLRC
进行点对点收发、吞吐测试和 H.264 视频传输。FLRC 的 2.6 Mb/s 是物理层速率。
吞吐测试使用 511 字节长包，并分别统计无线载荷吞吐、应用净吞吐和丢包率。

项目面向两台运行 64 位 Raspberry Pi OS 的 Raspberry Pi 4B。视频模式支持
IMX219 摄像头和 DSI 显示，也可以读取 H.264 文件或标准输入。

## 构建与离线验证

需要 Rust 1.85 或更高版本和 C 编译器。在 Raspberry Pi OS 上安装
`build-essential`，在 macOS 上可使用 Xcode Command Line Tools。Semtech C
驱动已随仓库提供，Cargo 按 `Cargo.lock` 获取 Rust 依赖。

首次安装工具链时可参阅 [Rust 官方安装说明](https://rust-lang.org/tools/install/)。

```sh
git clone https://github.com/lierda-iot/LiveVideo-LR.git
cd LiveVideo-LR
cargo build --release --locked
cargo test --workspace --locked
target/release/lr2021-tool analyze --tx examples/tx.json --rx examples/rx.json
```

构建生成 `lr2021-tool` 和 `lr2021-config`。单元测试和示例报告分析均可在
没有无线模块的 Linux 或 macOS 上运行。示例分析应输出 `"passed": true`。
连接 SPI/GPIO、使用视频服务和配置门户需要配套的 Linux/Raspberry Pi OS 环境。

## 接线与探测

WP35 EVK 按开发板说明供电，使用 3.3 V 逻辑电平，和树莓派共地。发射前连接
匹配频段的天线。

| WP35 | Raspberry Pi 4B BCM | 物理针脚 |
| --- | --- | ---: |
| SCK | GPIO11 | 23 |
| MOSI | GPIO10 | 19 |
| MISO | GPIO9 | 21 |
| NSS | GPIO5 | 29 |
| DIO7 / IRQ | GPIO22 | 15 |
| BUSY | GPIO27 | 13 |
| NRST | GPIO17 | 11 |
| GND | GND | 6 |

通过 `sudo raspi-config` 启用 SPI 并重启。确认系统存在 `/dev/spidev0.0`
和 `/dev/gpiochip0`，再在两端各运行一次探测：

```sh
sudo target/release/lr2021-tool probe --spi-hz 2000000
```

确认 `driver_version` 为 `v2.0.2`，`pram_loaded` 为 `true`，芯片版本为
`1.24`，且 `device_errors` 为 `0`。探测通过后可使用默认的 16 MHz SPI
做吞吐测试。设备节点和 GPIO 可以通过命令行覆盖，完整参数见 `probe --help`。

## 吞吐测试

在两端的终端分别设置相同的 `FREQUENCY_HZ`（整数 Hz）。根据使用地点选择
允许的频点、带宽、发射功率和占空比。当前 WP35 板级配置支持 850–940 MHz。

先启动 RX：

```sh
sudo target/release/lr2021-tool bench rx \
  --frequency-hz "${FREQUENCY_HZ:?请先设置频率}" --coding-rate none \
  --test-id 1001 --duration 60 --output rx.json
```

再启动 TX：

```sh
sudo target/release/lr2021-tool bench tx \
  --frequency-hz "${FREQUENCY_HZ:?请先设置频率}" --coding-rate none \
  --tx-power-dbm 0 --test-id 1001 --duration 60 --output tx.json
```

将两份报告复制到同一台电脑，再运行
`target/release/lr2021-tool analyze --tx tx.json --rx rx.json`。
正式验收需要两端成功使用实时调度。只检查连通性时，可以在两端加上
`--no-realtime`。这类报告仍能计算吞吐和丢包率，`analyze` 会将实时调度
验收项标为失败并返回非零退出码。

Burst 模式用 1024 字节 FIFO 排队两个长包，在发送过程中准备后续数据。
双 FIFO 测试、时序约束和 RX 错误统计见 [Burst 测试（英文）](doc/flrc-burst.md)
和 [RX 排查（英文）](doc/rx-reliability.md)。

## 视频与双机配置

TX 的摄像头模式需要 `rpicam-vid`，RX 的 DSI 显示需要 `mpv`。两端运行同一
版本的二进制，使用相同频率、编码率和 stream ID。默认是 720p30、1 Mb/s
Annex-B H.264。先在 RX 启动接收，再在 TX 启动相机发送：

```sh
sudo FREQUENCY_HZ="${FREQUENCY_HZ:?请先设置频率}" ./scripts/video-rx.sh
sudo FREQUENCY_HZ="${FREQUENCY_HZ:?请先设置频率}" ./scripts/video-tx.sh
```

下列配套文档为英文。

- [视频传输](doc/video-streaming.md)说明显示参数、文件输入和报告。
- [systemd 部署](doc/systemd.md)说明如何设置开机启动、更新配置和查看日志。
- [配置门户](doc/config-portal.md)说明如何搭建离线 WPA2 热点并通过手机配置两端。
- [第一阶段测试方案](doc/phase-1-plan.md)记录驱动实现及实机验收矩阵。

## 代码与许可证

| 目录 | 职责 |
| --- | --- |
| `crates/lr2021-sys` | Semtech C 驱动、WP35 适配和 Rust FFI |
| `crates/lr2021-linux` | Linux SPI/GPIO HAL 与无线电接口 |
| `crates/lr2021-tool` | 探测、吞吐测试、报告分析和视频收发 |
| `crates/lr2021-config` | 配置门户、TX agent 和服务设置 |

项目代码采用 [BSD-3-Clause-Clear](LICENSE)，允许商业使用。第三方来源和版权
声明见 [第三方声明（英文）](THIRD_PARTY_NOTICES.md)。提交变更或反馈问题可参阅
[贡献指南（英文）](CONTRIBUTING.md)。
