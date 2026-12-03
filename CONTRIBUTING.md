# Contributing

Use Rust 1.85 or later and a C compiler. Run these checks from the repository
root before submitting a change.

```sh
cargo fmt --all -- --check
cargo test --workspace --locked
cargo run --locked -p lr2021-tool -- analyze --tx examples/tx.json --rx examples/rx.json
for script in scripts/*.sh; do sh -n "$script" || exit; done
```

Describe what changed and which checks you ran in your pull request. For changes
to SPI/GPIO, IRQ handling, the FIFO, Burst timing, or video deployment, include
the Raspberry Pi OS version, module model, test commands, and relevant reports.
The [Phase 1 test plan](doc/phase-1-plan.md) describes how to verify changes on
hardware.

When reporting an issue, include the steps to reproduce it, the expected
behavior, and the actual output. For radio link issues, attach both TX and RX
reports and specify the test frequency, SPI clock, and wiring. Remove Wi-Fi
passwords, the portal administrator password, and the TX agent token before
sharing logs or configuration files.

When updating the Semtech driver, update the source files, upstream commit
reference, and license together. Keep test reports and machine-generated
configuration files in your working directory. JSON files submitted under
`examples/` should be suitable for public distribution.
