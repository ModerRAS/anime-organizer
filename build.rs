fn main() {
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os == "windows" {
        let mut resource = winres::WindowsResource::new();
        resource.set_icon("assets/win/aniorg.ico");
        resource.set("ProductName", "anime-organizer");
        resource.set("FileDescription", "anime-organizer");
        resource.set("CompanyName", "ModerRAS");
        resource.set("LegalCopyright", "AGPL-3.0");
        resource
            .compile()
            .expect("failed to compile Windows resources");

        // winres emits a package-wide link-library directive, but the self-contained tray binary
        // did not inherit it in MSVC release builds (its version info and icon were missing).
        // Pass the compiled resource explicitly to the binaries, and keep the GNU path safe from
        // static-archive member pruning as well.
        let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
        let out_dir =
            std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR is set by Cargo"));
        if target_env == "msvc" {
            println!(
                "cargo:rustc-link-arg-bin=aniorg-tray={}",
                out_dir.join("resource.lib").display()
            );
        } else if target_env == "gnu" {
            // GNU ld does not pull an unreferenced member out of a static archive, so pass the
            // resource object directly to both binaries.
            let object = out_dir.join("resource.o");
            println!("cargo:rustc-link-arg-bin=aniorg={}", object.display());
            println!("cargo:rustc-link-arg-bin=aniorg-tray={}", object.display());
        }
    }

    #[cfg(all(windows, feature = "anifilebert"))]
    {
        // Pyke's Windows ORT packages are built with DirectML support even for CPU use.
        // When callers prefer dynamic linking via ORT_LIB_LOCATION/ORT_PREFER_DYNAMIC_LINK,
        // the final link still needs these system import libs.
        println!("cargo:rustc-link-lib=DirectML");
        println!("cargo:rustc-link-lib=dxguid");
        println!("cargo:rustc-link-lib=DXCORE");
        println!("cargo:rustc-link-lib=DXGI");
        println!("cargo:rustc-link-lib=D3D12");
    }

    #[cfg(feature = "clouddrive")]
    {
        tonic_build::configure()
            .compile_well_known_types(false)
            .build_server(false)
            .compile_protos(&["proto/clouddrive.proto"], &["proto"])
            .expect("failed to compile clouddrive.proto");
    }
}
