fn main() {
    let out_dir = std::env::var("OUT_DIR").expect("OUT_DIR environment variable not set");
    let out_dir = std::path::Path::new(&out_dir);

    // `cfg(web)` marks the browser build (see `web/`).
    println!("cargo::rustc-check-cfg=cfg(web)");
    if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("wasm32") {
        println!("cargo::rustc-cfg=web");
    }

    std::fs::create_dir_all("./frontend/static")
        .expect("Failed to create frontend/static directory");

    #[cfg(feature = "memory-serve")]
    memory_serve::load_directory("./frontend/static");

    eks_locales::load_locales(out_dir, std::path::Path::new("./locales"));
    eks_districts_codegen::generate_election_tree(out_dir);
}
