fn main() {
    println!("cargo:rerun-if-changed=assets/app.ico");
    println!("cargo:rerun-if-changed=assets/app.rc");
    let target = std::env::var("TARGET").unwrap_or_default();
    if target.contains("windows-gnu") {
        let out = std::env::var("OUT_DIR").unwrap();
        let res = format!("{out}/app_res.o");
        let status = std::process::Command::new("x86_64-w64-mingw32-windres")
            .args(["assets/app.rc", "-O", "coff", "-o", &res])
            .status()
            .expect("windres");
        assert!(status.success(), "windres failed");
        println!("cargo:rustc-link-arg={res}");
    }
}
