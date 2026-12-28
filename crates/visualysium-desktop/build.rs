use std::{env, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=resources/app.gresource.xml");
    println!("cargo:rerun-if-changed=resources/style.css");
    println!(
        "cargo:rerun-if-changed=resources/icons/512x512/apps/io.github.visualysium.Visualysium.png"
    );
    println!("cargo:rerun-if-changed=resources/brand/main_logo_black.png");
    println!("cargo:rerun-if-changed=resources/brand/main_logo.png");
    let target =
        PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR")).join("visualysium.gresource");
    let output = Command::new("glib-compile-resources")
        .args([
            "resources/app.gresource.xml",
            "--sourcedir=resources",
            "--target",
        ])
        .arg(target)
        .output()
        .expect("glib-compile-resources is required");
    assert!(
        output.status.success(),
        "resource compilation failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}
