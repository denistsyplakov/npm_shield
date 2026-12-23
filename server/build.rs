//! Rebuilds the server when the built web UI changes: release builds embed it.

use std::env;

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    // Debug builds read the UI from the disk at run time.
    if env::var("PROFILE").is_ok_and(|profile| profile == "release") {
        println!("cargo::rerun-if-changed=../client/dist");
    }
}
