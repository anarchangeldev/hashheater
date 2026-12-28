//! Version string with the git commit, e.g. `0.1.0 (debb6e9)`, so builds can be told apart.
fn main() {
    let sha = std::process::Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    let version = env!("CARGO_PKG_VERSION");
    let full = match sha {
        Some(s) if !s.is_empty() => format!("{version} ({s})"),
        _ => version.to_string(),
    };
    println!("cargo:rustc-env=HASHHEATER_VERSION={full}");
    println!("cargo:rerun-if-changed=../../.git/HEAD");
    println!("cargo:rerun-if-changed=../../.git/refs/heads");
}
