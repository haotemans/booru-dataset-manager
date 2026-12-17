fn main() {
    brand();
    println!("cargo:rerun-if-env-changed=GITHUB_SHA");
    let revision = std::env::var("GITHUB_SHA")
        .ok()
        .or_else(checkout_revision)
        .unwrap_or_else(|| "unknown".into());
    println!("cargo:rustc-env=BDM_GIT_REVISION={revision}");
}

// Ask Git where it stores the checked-out ref. A linked worktree has
// its own HEAD but usually keeps refs and packed-refs in the common dir.
fn checkout_revision() -> Option<String> {
    use std::{path::Path, process::Command};

    // A source archive may itself be unpacked inside some unrelated checkout.
    if !Path::new("../../.git").exists() {
        return None;
    }
    let git = |args: &[&str]| -> Option<String> {
        let output = Command::new("git").args(args).output().ok()?;
        output.status.success().then_some(())?;
        Some(String::from_utf8(output.stdout).ok()?.trim_end().to_owned())
    };
    let git_path = |name: &str| git(&["rev-parse", "--git-path", name]);
    let watch = |path: &Path| println!("cargo:rerun-if-changed={}", path.display());
    watch(Path::new(&git_path("HEAD")?));
    let reftable = "reftable/tables.list";
    if let Some(tables) = git_path(reftable).filter(|p| Path::new(p).is_file()) {
        let tables = Path::new(&tables);
        watch(tables);
        // Linked worktrees have private ref tables; moving a branch updates
        // the common ref table even when the worktree's table is unchanged.
        if let Some(common) = git(&["rev-parse", "--git-common-dir"]) {
            let shared = Path::new(&common).join(reftable);
            if shared != tables && shared.is_file() {
                watch(&shared);
            }
        }
    } else if let Some(branch) = git(&["symbolic-ref", "--quiet", "HEAD"]) {
        let loose = git_path(&branch)?;
        let loose = Path::new(&loose);
        if !loose.exists() {
            if let Some(packed) = git_path("packed-refs").filter(|p| Path::new(p).is_file()) {
                watch(Path::new(&packed));
            }
        }
        // A commit on a packed branch creates a loose ref without changing
        // packed-refs. Watch its closest existing directory in the interim.
        watch(loose.ancestors().find(|p| p.exists())?);
    }
    git(&["rev-parse", "--verify", "HEAD"])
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
