use std::{env, path::PathBuf, process::Command};

fn output(command: &mut Command) -> String {
    let result = command.output().expect("execute native build tool");
    assert!(
        result.status.success(),
        "native build command {command:?} failed:\n{}",
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8(result.stdout).expect("UTF-8 build tool output")
}

fn main() {
    // Keep build tooling local to this bridge: system pkg-config, C++17 and ar.
    for name in [
        "PKG_CONFIG_PATH",
        "PKG_CONFIG_LIBDIR",
        "PKG_CONFIG_SYSROOT_DIR",
        "CXX",
        "AR",
        "OPT_LEVEL",
    ] {
        println!("cargo:rerun-if-env-changed={name}");
    }
    println!("cargo:rerun-if-changed=native");
    let libraries = [
        "libraw >= 0.21.2",
        "libheif >= 1.17.6",
        "gexiv2 >= 0.14.2",
        "lcms2 >= 2.14",
        "libtiff-4 >= 4.5",
        "libjpeg >= 2.1",
        "libwebp >= 1.3",
        "libwebpdemux >= 1.3",
    ];
    output(Command::new("pkg-config").arg("--exists").args(libraries));
    let flags = output(Command::new("pkg-config").arg("--cflags").args(libraries));
    let links = output(Command::new("pkg-config").arg("--libs").args(libraries));
    // pkg-config shell quoting is deliberately not interpreted as shell code.
    // Reject escaped/quoted paths rather than silently compiling the wrong flags.
    assert!(
        !flags.contains(['\\', '\'', '"']) && !links.contains(['\\', '\'', '"']),
        "native pkg-config paths with shell quoting are not supported"
    );
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    let optimization = match env::var("OPT_LEVEL").expect("Cargo OPT_LEVEL").as_str() {
        "0" => "-O0",
        "1" => "-O1",
        "2" => "-O2",
        "3" => "-O3",
        // Use the portable size flag for both Cargo size optimization modes.
        "s" | "z" => "-Os",
        _ => panic!("unsupported Cargo OPT_LEVEL"),
    };
    let mut objects = Vec::new();
    for name in [
        "raw_bridge",
        "heif_bridge",
        "metadata_bridge",
        "tiff_bridge",
        "jpeg_bridge",
        "webp_bridge",
    ] {
        let object = out.join(format!("{name}.o"));
        let mut compiler = Command::new(env::var_os("CXX").unwrap_or_else(|| "c++".into()));
        compiler.args(["-std=c++17", "-Wall", "-Wextra", "-Werror"]);
        if target_os != "windows" {
            compiler.arg("-fPIC");
        }
        output(
            compiler
                .arg(optimization)
                .args(flags.split_whitespace())
                .arg("-c")
                .arg(format!("native/{name}.cpp"))
                .arg("-o")
                .arg(&object),
        );
        objects.push(object);
    }
    let archive = out.join("libvisualysium_native.a");
    output(
        Command::new(env::var_os("AR").unwrap_or_else(|| "ar".into()))
            .arg("crs")
            .arg(archive)
            .args(objects),
    );
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static=visualysium_native");
    let mut link_tokens = links.split_whitespace();
    while let Some(flag) = link_tokens.next() {
        if let Some(path) = flag.strip_prefix("-L") {
            println!("cargo:rustc-link-search=native={path}");
        } else if let Some(path) = flag.strip_prefix("-F") {
            println!("cargo:rustc-link-search=framework={path}");
        } else if flag == "-framework" {
            let name = link_tokens
                .next()
                .expect("expected framework name after -framework");
            println!("cargo:rustc-link-lib=framework={name}");
        } else if let Some(name) = flag.strip_prefix("-l") {
            println!("cargo:rustc-link-lib={name}");
        } else if flag == "-fopenmp" {
            println!("cargo:rustc-link-lib=gomp");
        } else if flag != "-pthread" && flag != "-mthreads" {
            panic!("unsupported native linker flag: {flag}");
        }
    }
}
