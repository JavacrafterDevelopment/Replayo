//! Embeds Windows application icon and VERSIONINFO metadata into `Replayo.exe`, and sets the size of
//! its main thread's stack.

/// What Linux and macOS give the main thread, and what the FilmCraft editor is developed with.
/// Windows' default of 1 MB is a hard limit that ends the process when graphics drivers compile
/// shaders below a deep UI call stack.
const MAIN_STACK_BYTES: u32 = 8 << 20;

fn main() {
    println!("cargo:rerun-if-changed=../../assets/replayo.ico");
    println!("cargo:rerun-if-env-changed=CARGO_PKG_VERSION");

    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/STACK:{MAIN_STACK_BYTES}");
    }

    #[cfg(windows)]
    {
        if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
            let mut res = winresource::WindowsResource::new();
            res.set_icon("../../assets/replayo.ico");
            res.set("ProductName", "Replayo");
            res.set("FileDescription", "Replayo — Game Clipping & Multi-Track Editor");
            res.set("CompanyName", "JavacrafterDevelopment");
            res.set("InternalName", "Replayo");
            res.set("OriginalFilename", "Replayo.exe");
            if let Err(err) = res.compile() {
                println!("cargo:warning=winresource skipped/failed: {err}");
            }
        }
    }
}
