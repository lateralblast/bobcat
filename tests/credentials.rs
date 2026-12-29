// The repository holds no credentials: runs tests/credentials.sh (see it for what counts). Unix only, as the script
// is a shell script. The two other tests check that the script still catches a planted password and accepts a
// placeholder, so the first one cannot pass by accident.
#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn script() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("credentials.sh")
}

fn check(dir: &Path) -> std::process::Output {
    Command::new("bash").arg(script()).arg(dir).output().expect("bash runs tests/credentials.sh")
}

// A throwaway git repository with the given files, in the system temporary folder.
fn scratch(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("bobcat-credentials-{}-{}", name, std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    assert!(Command::new("git").arg("init").arg("-q").current_dir(&dir).status().unwrap().success());
    for (file, text) in files {
        fs::write(dir.join(file), text).unwrap();
    }
    assert!(Command::new("git").args(["add", "-A"]).current_dir(&dir).status().unwrap().success());
    dir
}

#[test]
fn the_repository_holds_no_credentials() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let out = check(root);
    assert!(
        out.status.success(),
        "credentials in the repository:\n{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn the_check_finds_a_planted_password() {
    // the value is joined at run time: written out, this file would be the planted password the check finds
    let value = ["hunter2", "hunter2"].concat();
    let text = format!("PASSWORD: \"{value}\"\n");
    let dir = scratch("planted", &[("config.yml", text.as_str())]);
    let out = check(&dir);
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(out.status.code(), Some(1), "expected the planted password to be found");
}

#[test]
fn the_check_accepts_a_placeholder() {
    let dir = scratch("placeholder", &[("config.yml", "PASSWORD: \"${BOBCAT_WINDOWS_PASSWORD:?set it}\"\n")]);
    let out = check(&dir);
    let _ = fs::remove_dir_all(&dir);
    assert!(out.status.success(), "a placeholder was taken for a password");
}
