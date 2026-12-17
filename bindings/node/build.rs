fn main() {
    napi_build::setup();
    // The `napi_*` symbols come from the Node process that loads the addon. napi-build
    // lets the cdylib leave them unresolved; the unit-test binary (`cargo test -p
    // agenz-node`) needs the same, and never calls them.
    match std::env::var("CARGO_CFG_TARGET_OS").as_deref() {
        Ok("macos") => println!("cargo:rustc-link-arg=-Wl,-undefined,dynamic_lookup"),
        Ok("linux") => println!("cargo:rustc-link-arg=-Wl,--unresolved-symbols=ignore-all"),
        _ => {}
    }
}
