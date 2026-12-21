//! Compile the bundled icon GResource so the app ships its own symbolic icons
//! and never shows broken/missing glyphs when the system icon theme lacks them.

fn main() {
    // Expose a git-derived version string at build time (mirrors
    // `scripts/sync_rust_version.py`), falling back to the Cargo version.
    if let Some(v) = std::process::Command::new("git")
        .args(["describe", "--tags", "--always", "--dirty"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
    {
        println!("cargo:rustc-env=BIGTUBE_GIT_VERSION={v}");
    }
    println!("cargo:rerun-if-changed=../../../.git/HEAD");

    glib_build_tools::compile_resources(
        &["icons"],
        "icons/bigtube.gresource.xml",
        "bigtube.gresource",
    );
}
