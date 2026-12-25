use std::{env, fs, path::PathBuf};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Limit the linker argument to this cdylib, preserving CoreKit's SDK flags.
    if env::var("TARGET")? == "aarch64-apple-ios" {
        let plugin = "shinki.emu.flyingshine-dsf";
        println!("cargo:rustc-cdylib-link-arg=-Wl,-install_name,@rpath/{plugin}.framework/{plugin}");
    }
    let root = PathBuf::from(env::var("CARGO_MANIFEST_DIR")?).canonicalize()?;
    let mut licenses = Vec::new();
    for (source, dest) in [
        ("LICENSE", "licenses/GPL-3.0.txt"),
        ("THIRD_PARTY_NOTICES.md", "licenses/THIRD_PARTY_NOTICES.md"),
        ("Resources/OFL-NotoSansSC.txt", "licenses/NotoSansSC-OFL.txt"),
    ] {
        let source = root.join(source).canonicalize()?;
        println!("cargo:rerun-if-changed={}", source.display());
        licenses.push(serde_json::json!({
            "source": source.to_string_lossy(),
            "dest": dest,
        }));
    }
    let manifest = serde_json::json!({
        "plugin_id": "shinki.emu.flyingshine-dsf",
        "target": env::var("TARGET")?,
        "artifact_kind": "rust-cdylib",
        "native_library": null,
        "resources": [],
        "licenses": licenses,
    });
    let out = PathBuf::from(env::var("OUT_DIR")?);
    fs::create_dir_all(&out)?;
    fs::write(
        out.join("core-build.json"),
        serde_json::to_vec_pretty(&manifest)?,
    )?;
    Ok(())
}
