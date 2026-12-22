use std::{env, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=data");
    let target = format!("{}/app.gresource", env::var("OUT_DIR").unwrap());
    let status = Command::new("glib-compile-resources")
        .args(["--sourcedir=data", &format!("--target={target}"), "data/app.gresource.xml"])
        .status()
        .expect("glib-compile-resources not found: install glib2-devel (Arch/Fedora) or libglib2.0-dev-bin (Debian/Ubuntu)");
    assert!(status.success(), "glib-compile-resources failed");
}
