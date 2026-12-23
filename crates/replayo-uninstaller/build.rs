//! Embeds Replayo icon, Common Controls v6 manifest, and VERSIONINFO into `Replayo-Uninstaller.exe`.

fn main() {
    println!("cargo:rerun-if-changed=../../assets/replayo.ico");
    println!("cargo:rerun-if-env-changed=CARGO_PKG_VERSION");

    #[cfg(windows)]
    {
        if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
            let mut res = winresource::WindowsResource::new();
            res.set_icon("../../assets/replayo.ico");
            res.set("ProductName", "Replayo");
            res.set("FileDescription", "Replayo Uninstaller");
            res.set("CompanyName", "JavacrafterDevelopment");
            res.set("InternalName", "Replayo-Uninstaller");
            res.set("OriginalFilename", "Replayo-Uninstaller.exe");
            res.set_manifest(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity version="1.0.0.0" processorArchitecture="*" name="JavacrafterDevelopment.Replayo.Uninstaller" type="win32"/>
  <description>Replayo Uninstaller</description>
  <dependency>
    <dependentAssembly>
      <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
    </dependentAssembly>
  </dependency>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
</assembly>"#,
            );
            if let Err(err) = res.compile() {
                println!("cargo:warning=winresource skipped/failed: {err}");
            }
        }
    }
}
