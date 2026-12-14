fn main() {
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap();
    println!("cargo:rerun-if-changed=src/camera_nv12.h");
    let mut build = cc::Build::new();
    let file = match os.as_str() {
        "macos" => {
            for framework in ["CoreMediaIO", "CoreMedia", "CoreVideo", "CoreFoundation"] {
                println!("cargo:rustc-link-lib=framework={framework}");
            }
            "src/macos/camera.c"
        }
        "linux" => "src/linux/camera.c",
        "windows" => {
            println!("cargo:rerun-if-changed=src/windows/camera.h");
            for lib in ["mfplat", "ole32", "advapi32"] {
                println!("cargo:rustc-link-lib={lib}");
            }
            build.cpp(true).std("c++17").flag_if_supported("/EHsc");
            "src/windows/camera.cpp"
        }
        _ => return,
    };
    println!("cargo:rerun-if-changed={file}");
    build.file(file).compile("roomkit_camera");
}
