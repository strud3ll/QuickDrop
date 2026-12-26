use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=assets/icon_64.png");

    if std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default() != "windows" {
        return;
    }

    let target = std::env::var("TARGET").unwrap_or_default();
    if target.contains("gnu") {
        // On x86_64-pc-windows-gnullvm / gnu, lld drops .rsrc from static .a archives created by winres.
        // Compile a COFF .o resource directly with windres and link it with rustc-link-arg so
        // the icon is guaranteed to be embedded in QuickDrop.exe at resource index 0.
        let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
        let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("MANIFEST"));
        let ico_path = manifest_dir.join("assets").join("icon.ico");
        let ico_escaped = ico_path.to_string_lossy().replace('\\', "\\\\");

        let rc_path = out_dir.join("quickdrop.rc");
        let rc_content = format!(
            "1 ICON \"{}\"\n\
             1 VERSIONINFO\n\
             FILEVERSION 1,0,5,0\n\
             PRODUCTVERSION 1,0,5,0\n\
             BEGIN\n\
               BLOCK \"StringFileInfo\"\n\
               BEGIN\n\
                 BLOCK \"040904B0\"\n\
                 BEGIN\n\
                   VALUE \"ProductName\", \"QuickDrop\"\n\
                   VALUE \"FileDescription\", \"QuickDrop - Instant File & Clipboard Sync\"\n\
                   VALUE \"OriginalFilename\", \"QuickDrop.exe\"\n\
                   VALUE \"InternalName\", \"QuickDrop\"\n\
                 END\n\
               END\n\
               BLOCK \"VarFileInfo\"\n\
               BEGIN\n\
                 VALUE \"Translation\", 0x0409, 1200\n\
               END\n\
             END\n",
            ico_escaped
        );
        std::fs::write(&rc_path, rc_content).expect("write quickdrop.rc");

        let obj_path = out_dir.join("quickdrop_res.o");
        let status = Command::new("windres")
            .args([
                rc_path.to_str().unwrap(),
                "-O",
                "coff",
                "-o",
                obj_path.to_str().unwrap(),
            ])
            .status()
            .expect("Failed to execute windres");
        assert!(status.success(), "windres failed to compile quickdrop.rc");

        println!("cargo:rustc-link-arg={}", obj_path.display());
    } else {
        let mut res = winres::WindowsResource::new();
        res.set_icon("assets/icon.ico");
        res.set("ProductName", "QuickDrop");
        res.set("FileDescription", "QuickDrop — Instant File & Clipboard Sync");
        res.set("OriginalFilename", "QuickDrop.exe");
        res.set("InternalName", "QuickDrop");
        res.compile().expect("Failed to compile Windows resources");
    }
}
