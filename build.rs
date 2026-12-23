use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=app.rc");
    println!("cargo:rerun-if-changed=app.manifest");
    println!("cargo:rerun-if-changed=assets/app_icon.ico");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "windows" {
        return;
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR not set"));
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();

    if target_env == "gnu" {
        let obj_path = out_dir.join("app_res.o");
        let windres_candidates = ["x86_64-w64-mingw32-windres", "windres"];
        let mut compiled = false;

        for windres in windres_candidates {
            match Command::new(windres)
                .args(["app.rc", "-O", "coff", "-o"])
                .arg(&obj_path)
                .status()
            {
                Ok(status) if status.success() => {
                    compiled = true;
                    break;
                }
                Ok(status) => {
                    println!("cargo:warning={windres} exited with status {status}");
                }
                Err(_) => continue,
            }
        }

        if !compiled {
            panic!("Failed to compile app.rc with windres (tried x86_64-w64-mingw32-windres and windres)");
        }

        // Link the COFF resource object directly into the main binary so .rsrc is never dropped.
        println!(
            "cargo:rustc-link-arg-bin=comfy-companion={}",
            obj_path.display()
        );
    } else if target_env == "msvc" {
        let res_path = out_dir.join("app_res.res");
        let rc_exe = find_rc_exe();
        let status = Command::new(&rc_exe)
            .args(["/nologo", "/fo"])
            .arg(&res_path)
            .arg("app.rc")
            .status()
            .unwrap_or_else(|e| panic!("Failed to execute {} to compile app.rc: {e}", rc_exe.display()));

        if !status.success() {
            panic!("rc.exe ({}) failed with status {status}", rc_exe.display());
        }

        println!(
            "cargo:rustc-link-arg-bin=comfy-companion={}",
            res_path.display()
        );
    }
}

#[allow(dead_code)]
fn find_rc_exe() -> PathBuf {
    if Command::new("rc.exe").arg("/?").output().is_ok() {
        return PathBuf::from("rc.exe");
    }

    let kits_bin = PathBuf::from(r"C:\Program Files (x86)\Windows Kits\10\bin");
    if let Ok(entries) = std::fs::read_dir(&kits_bin) {
        let mut versions: Vec<PathBuf> = entries
            .filter_map(|e| e.ok())
            .map(|e| e.path().join("x64").join("rc.exe"))
            .filter(|p| p.is_file())
            .collect();
        versions.sort();
        if let Some(latest) = versions.pop() {
            return latest;
        }
    }

    PathBuf::from("rc.exe")
}
