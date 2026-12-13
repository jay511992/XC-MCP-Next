fn main() {
    println!("cargo:rustc-check-cfg=cfg(xcmcp_loader_harness)");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    println!("cargo:rustc-link-lib=user32");
}
