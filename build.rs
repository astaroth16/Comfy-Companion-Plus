use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=app.rc");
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
        let status = Command::new("rc.exe")
            .arg(format!("/fo{}", res_path.display()))
            .arg("app.rc")
            .status()
            .expect("Failed to execute rc.exe to compile app.rc");

        if !status.success() {
            panic!("rc.exe failed with status {status}");
        }

        println!(
            "cargo:rustc-link-arg-bin=comfy-companion={}",
            res_path.display()
        );
    }
}
