use std::process::Command;

fn git_stdout(args: &[&str]) -> Option<String> {
    let mut cmd = Command::new("git");
    cmd.args(["-c", "safe.directory=*"]);
    cmd.args(args);
    cmd.output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
}

fn normalize_semver(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    let mut parts = stripped.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next()?.parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(format!("{}.{}.{}", major, minor, patch))
}

fn main() {
    println!("cargo:rustc-link-lib=SDL2");
    if let Ok(lib_dir) = std::env::var("QUOS_SDL2_LIB_DIR") {
        println!("cargo:rustc-link-search=native={}", lib_dir);
    }

    println!("cargo:rerun-if-env-changed=YASUMU_RELEASE_VERSION");
    println!("cargo:rerun-if-env-changed=YASUMU_BUILD_ID");
    println!("cargo:rerun-if-changed=.git/HEAD");
    println!("cargo:rerun-if-changed=.git/refs/tags");
    println!("cargo:rerun-if-changed=.git/packed-refs");

    let semver = std::env::var("YASUMU_RELEASE_VERSION")
        .ok()
        .and_then(|s| normalize_semver(&s))
        .or_else(|| {
            git_stdout(&["describe", "--tags", "--abbrev=0", "--match", "v[0-9]*.[0-9]*.[0-9]*"])
                .and_then(|s| normalize_semver(&s))
        })
        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string());

    let build_id = std::env::var("YASUMU_BUILD_ID")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| git_stdout(&["rev-parse", "--short", "HEAD"]))
        .or_else(|| {
            Command::new("date")
                .args(["-u", "+%Y%m%d"])
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| "dev".to_string());

    println!("cargo:rustc-env=YASUMU_SEMVER={}", semver);
    println!("cargo:rustc-env=YASUMU_VERSION=v{} ({})", semver, build_id);
}
