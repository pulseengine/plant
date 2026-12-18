//! `plant relax` on a diff that holds bytes which are not UTF-8 (plant#76).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn scratch(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

fn relax(dir: &Path, args: &[&str]) -> (Option<i32>, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_plant"))
        .arg("relax")
        .args(args)
        .current_dir(dir)
        .env("PLANT_PR_BODY", "")
        .output()
        .unwrap();
    let text = [out.stdout, out.stderr].concat();
    (
        out.status.code(),
        String::from_utf8_lossy(&text).into_owned(),
    )
}

fn diff(step: &[u8]) -> Vec<u8> {
    [
        b"diff --git a/n.txt b/n.txt\n--- a/n.txt\n+++ b/n.txt\n@@ -0,0 +1 @@\n+caf\xe9\n\
          diff --git a/.github/workflows/ci.yml b/.github/workflows/ci.yml\n\
          --- a/.github/workflows/ci.yml\n+++ b/.github/workflows/ci.yml\n@@ -4,0 +5 @@\n+"
            .as_slice(),
        step,
        b"\n",
    ]
    .concat()
}

// rivet: verifies REQ-037
#[test]
fn a_diff_file_that_is_not_utf8_is_still_judged() {
    let d = scratch("relax-diff");
    fs::write(d.join("ok.diff"), diff(b"      - run: make")).unwrap();
    // The relaxation shares its line with a byte that is not UTF-8.
    fs::write(
        d.join("bad.diff"),
        diff(b"      - run: make || true # \xe9"),
    )
    .unwrap();
    let (code, text) = relax(&d, &["--diff", "ok.diff"]);
    assert_eq!(code, Some(0), "{text}");
    let (code, text) = relax(&d, &["--diff", "bad.diff"]);
    assert_eq!(code, Some(1), "{text}");
    assert!(text.contains("error swallowed"), "{text}");
}

// rivet: verifies REQ-037
#[test]
fn a_git_diff_that_is_not_utf8_is_still_judged() {
    let d = scratch("relax-git");
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(&d)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["commit", "-q", "--allow-empty", "-m", "base"]);
    git(&["checkout", "-q", "-b", "pr"]);
    fs::write(d.join("n.txt"), b"caf\xe9\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "text"]);
    let (code, text) = relax(&d, &["--base", "main"]);
    assert_eq!(code, Some(0), "{text}");
    fs::write(d.join("ci.sh"), "make || true\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "relax"]);
    let (code, text) = relax(&d, &["--base", "main"]);
    assert_eq!(code, Some(1), "{text}");
}
