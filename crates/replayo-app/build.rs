//! Embeds Windows application icon and VERSIONINFO metadata into `Replayo.exe`.

fn main() {
    println!("cargo:rerun-if-changed=../../assets/replayo.ico");
    println!("cargo:rerun-if-env-changed=CARGO_PKG_VERSION");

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
