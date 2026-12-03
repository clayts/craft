//! Bundles Craft's icon and GNOME Builder's icons for kinds of files, from
//! `data/icons`, into Craft as a `GResource`.

use std::env;
use std::path::PathBuf;
use std::process::Command;

/// The icons, and the manifest listing them.
const ICONS: &str = "data/icons";
const MANIFEST: &str = "data/icons/icons.gresource.xml";

fn main() {
    println!("cargo::rerun-if-changed={ICONS}");
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR"));
    let status = Command::new("glib-compile-resources")
        .arg("--sourcedir")
        .arg(ICONS)
        .arg("--target")
        .arg(out.join("icons.gresource"))
        .arg(MANIFEST)
        .status()
        .unwrap_or_else(|err| panic!("could not run glib-compile-resources: {err}"));
    assert!(status.success(), "glib-compile-resources failed");
}
