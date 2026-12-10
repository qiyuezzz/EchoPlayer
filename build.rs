//! 构建时将应用图标编译为 GResource，供主程序嵌入并在启动时注册。

use std::{env, path::PathBuf, process::Command};

fn main() {
    let manifest = "data/resources.gresource.xml";
    let scalable_icon = "data/icons/hicolor/scalable/apps/io.github.echoplayer.Desktop.svg";
    let symbolic_icon =
        "data/icons/hicolor/symbolic/apps/io.github.echoplayer.Desktop-symbolic.svg";

    println!("cargo:rerun-if-changed={manifest}");
    println!("cargo:rerun-if-changed={scalable_icon}");
    println!("cargo:rerun-if-changed={symbolic_icon}");

    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR not set"));
    let target = out_dir.join("echoplayer.gresource");

    let status = Command::new("glib-compile-resources")
        .arg("--sourcedir=data")
        .arg(format!("--target={}", target.display()))
        .arg(manifest)
        .status()
        .expect("failed to execute glib-compile-resources");

    assert!(
        status.success(),
        "glib-compile-resources exited with status: {status}"
    );
}
