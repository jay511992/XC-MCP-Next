use std::{env, path::PathBuf};

fn main() {
    if env::var_os("CARGO_FEATURE_XCGUI_LINK").is_some() {
        let repo = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap())
            .ancestors()
            .nth(3)
            .unwrap()
            .to_owned();
        println!("cargo:rustc-link-search=native={}", repo.join("lib").display());
        println!("cargo:rustc-link-lib=dylib=XCGUI");
        println!("cargo:rerun-if-changed={}", repo.join("lib/XCGUI.lib").display());
    }
}
