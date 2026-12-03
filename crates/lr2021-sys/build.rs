use std::env;
use std::path::PathBuf;

fn main() {
    let crate_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let driver = crate_dir.join("vendor/lr20xx_driver");
    let src = driver.join("src");
    let inc = driver.join("inc");

    let sources = [
        "lr20xx_driver_version.c",
        "lr20xx_patch.c",
        "lr20xx_pram_load.c",
        "lr20xx_radio_common.c",
        "lr20xx_radio_fifo.c",
        "lr20xx_radio_flrc.c",
        "lr20xx_regmem.c",
        "lr20xx_system.c",
        "lr20xx_workarounds.c",
    ];

    let mut build = cc::Build::new();
    build
        .include(&inc)
        .include(crate_dir.join("c"))
        .warnings(true);
    for source in sources {
        build.file(src.join(source));
    }
    build.file(crate_dir.join("c/wp35_adapter.c"));
    build.compile("lr20xx_driver");

    println!(
        "cargo:rerun-if-changed={}",
        crate_dir.join("c/wp35_adapter.c").display()
    );
    println!(
        "cargo:rerun-if-changed={}",
        crate_dir.join("c/wp35_adapter.h").display()
    );
    println!("cargo:rerun-if-changed={}", inc.display());
    println!("cargo:rerun-if-changed={}", src.display());
}
