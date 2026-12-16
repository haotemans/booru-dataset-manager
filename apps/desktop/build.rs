fn main() {
    brand();
    println!("cargo:rerun-if-env-changed=GITHUB_SHA");
    println!("cargo:rerun-if-changed=../../.git/HEAD");
    println!("cargo:rerun-if-changed=../../.git/refs/heads/main");
    let revision = std::env::var("GITHUB_SHA")
        .ok()
        .or_else(|| {
            let output = std::process::Command::new("git")
                .args(["rev-parse", "HEAD"])
                .output()
                .ok()?;
            output
                .status
                .success()
                .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        })
        .unwrap_or_else(|| "unknown".into());
    println!("cargo:rustc-env=BDM_GIT_REVISION={revision}");
}

mod brand_icon;

fn brand() {
    use std::{env, fs, path::PathBuf, process::Command};
    println!("cargo:rustc-check-cfg=cfg(bdm_brand_icon)");
    println!("cargo:rerun-if-changed=brand");
    println!("cargo:rerun-if-changed=brand_icon.rs");
    let Some(ico) =
        brand_icon::pack(std::path::Path::new("brand")).expect("invalid desktop brand assets")
    else {
        return;
    };
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    fs::write(out.join("bdm.ico"), ico).unwrap();
    println!("cargo:rustc-cfg=bdm_brand_icon");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows")
        || env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc")
    {
        return;
    }
    fs::write(out.join("brand.rc"), "1 ICON \"bdm.ico\"\r\n").unwrap();
    // Hosted MSVC runners need not put the Windows SDK on PATH.
    let mut compilers = Vec::new();
    if let Some(programs) = env::var_os("ProgramFiles(x86)") {
        let kits = PathBuf::from(programs).join("Windows Kits/10/bin");
        if let Ok(dirs) = fs::read_dir(kits) {
            for dir in dirs.flatten() {
                let compiler = dir.path().join("x64/rc.exe");
                if compiler.is_file() {
                    compilers.push(compiler);
                }
            }
        }
    }
    let rc = compilers
        .into_iter()
        .max()
        .unwrap_or_else(|| PathBuf::from("rc.exe"));
    let ok = Command::new(rc)
        .current_dir(&out)
        .args(["/nologo", "/fo", "brand.res", "brand.rc"])
        .status()
        .expect("Windows SDK rc.exe required for approved icons");
    assert!(ok.success(), "failed to compile the approved desktop icon");
    println!(
        "cargo:rustc-link-arg-bin=bdm-desktop={}",
        out.join("brand.res").display()
    );
}
