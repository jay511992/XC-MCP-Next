fn main() {
    println!("cargo:rustc-check-cfg=cfg(xcmcp_loader_harness)");
}
