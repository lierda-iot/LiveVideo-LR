# Third-Party Notices

## Semtech LR20xx C driver v2.0.2

The repository includes the C source files, headers, and upstream license
required to build the driver in `crates/lr2021-sys/vendor/lr20xx_driver/`.
These files match the Semtech USP snapshot at commit
[`045e836c9e06a9a7bc35e69aee24559dadd2d005`](https://github.com/Lora-net/usp/tree/045e836c9e06a9a7bc35e69aee24559dadd2d005/smtc_rac_lib/radio_drivers/lr20xx_driver)
on `branch/v1.1.2-feature-202604`.

The driver is licensed under BSD-3-Clause-Clear. Copyright years are listed in
the file headers. The [upstream license](crates/lr2021-sys/vendor/lr20xx_driver/LICENSE.txt)
is included with the source. The PRAM headers contain the data arrays required
to load the patch onto the chip.

## WP35 board parameters

The RF switch settings, PA configuration, and power table in
`crates/lr2021-sys/c/wp35_adapter.c` come from
[`lierda-iot/esp_lora_driver` 0.0.7 in the Espressif Component Registry](https://components.espressif.com/components/lierda-iot/esp_lora_driver/versions/0.0.7/readme).
The corresponding commit is `285d12d6644a1bc197fc6f0308af4e9c13d526d5`.
The component archive SHA-256 is
`dbed8bdf7f3f0bebd0a09e4d5e5a04a2d4457d31cd1210467f3439241802dae8`.
The original license is BSD-3-Clause-Clear. [WP35 source license](crates/lr2021-sys/vendor/WP35-LICENSE.txt)

When distributing binaries, include the project license, these third-party
notices, and both upstream licenses. Cargo dependency versions are pinned in
`Cargo.lock`. Retain notices for those dependencies as required by their
respective licenses.
