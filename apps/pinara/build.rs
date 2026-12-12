fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rerun-if-changed=assets/app/pinara.rc");
        println!("cargo:rerun-if-changed=assets/app/pinara.ico");
        embed_resource::compile("assets/app/pinara.rc", embed_resource::NONE)
            .manifest_optional()
            .expect("failed to embed Windows app icon");
    }
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        // Match Linux/macOS 8 MiB default main-thread stack on Windows MSVC so deep GPUI
        // render/prepaint/event-dispatch trees cannot hit the 1 MiB PE default limit.
        println!("cargo:rustc-link-arg-bin=pinara=/STACK:8388608");
    }
}
