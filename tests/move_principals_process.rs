//! `rustical principals move` as an administrator uses it.
use std::{
    io::Write,
    path::PathBuf,
    process::{Command, Stdio},
};
use tempfile::TempDir;

struct Setup(TempDir);

impl Setup {
    /// With `anna` and `ben`
    fn new() -> Self {
        let setup = Self(tempfile::tempdir().unwrap());
        for id in ["anna", "ben"] {
            setup.ok(&["create", id], "");
        }
        setup
    }

    fn db(&self) -> PathBuf {
        self.0.path().join("db")
    }

    fn run(&self, args: &[&str], stdin: &str) -> (bool, String) {
        let mut child = Command::new(env!("CARGO_BIN_EXE_rustical"))
            .arg("principals")
            .args(args)
            .env_clear()
            .env("CONFIG_FILE", self.0.path().join("none.toml"))
            .env("RUSTICAL_DATA_STORE__SQLITE__DB_URL", self.db())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // It may not read it
        let _ = child.stdin.take().unwrap().write_all(stdin.as_bytes());
        let output = child.wait_with_output().unwrap();
        let text = [output.stdout, output.stderr].concat();
        (output.status.success(), String::from_utf8(text).unwrap())
    }

    fn ok(&self, args: &[&str], stdin: &str) -> String {
        let (success, output) = self.run(args, stdin);
        assert!(success, "{args:?}: {output}");
        output
    }

    fn refused(&self, args: &[&str], stdin: &str) -> String {
        let (success, output) = self.run(args, stdin);
        assert!(!success, "{args:?}: {output}");
        output
    }
}

#[test]
fn test_move() {
    let setup = Setup::new();
    let before = setup.ok(&["list"], "");
    let output = setup.ok(&["move", "anna", "1", "--dry-run"], "");
    assert!(output.contains("1 would be moved, nothing was changed"));
    assert_eq!(before, setup.ok(&["list"], ""));

    // One of two is wrong
    let output = setup.refused(&["move", "--list", "-"], "anna\t1\ncarl\t2\n");
    assert!(output.contains(r#""carl" does not exist"#), "{output}");
    assert_eq!(before, setup.ok(&["list"], ""));

    let file = setup.0.path().join("list");
    std::fs::write(&file, "anna\t1\nben\t2\n").unwrap();
    let output = setup.ok(&["move", "--list", file.to_str().unwrap()], "");
    assert!(output.contains("2 moved"), "{output}");
    let list = setup.ok(&["list"], "");
    assert!(
        list.contains("1 (displayname=anna) [INDIVIDUAL] (earlier: anna)"),
        "{list}"
    );
    let output = setup.ok(&["move", "--list", "-"], "anna\t1\nben\t2\n");
    assert!(output.contains("0 moved"), "{output}");

    let output = setup.refused(&["create", "anna"], "");
    assert!(output.contains("earlier"), "{output}");
    setup.ok(&["forget-alias", "anna"], "");
    setup.refused(&["forget-alias", "anna"], "");
    setup.ok(&["create", "anna"], "");
}

/// The move is done, also if nobody can read about it
#[test]
#[cfg(target_os = "linux")]
fn test_output_fails() {
    let setup = Setup::new();
    let status = Command::new(env!("CARGO_BIN_EXE_rustical"))
        .args(["principals", "move", "anna", "1"])
        .env_clear()
        .env("CONFIG_FILE", setup.0.path().join("none.toml"))
        .env("RUSTICAL_DATA_STORE__SQLITE__DB_URL", setup.db())
        .stdout(std::fs::File::create("/dev/full").unwrap())
        .status()
        .unwrap();
    assert!(status.success());
    assert!(setup.ok(&["list"], "").contains("(earlier: anna)"));
}

#[test]
fn test_wrong_usage() {
    let setup = Setup::new();
    for args in [
        &["move"][..],
        &["move", "anna"],
        &["move", "--dry-run"],
        &["move", "anna", "1", "--list", "-"],
        &["move", "--list", "missing"],
    ] {
        setup.refused(args, "");
    }
    // A wrong path must not look like a server without principals
    std::fs::remove_file(setup.db()).unwrap();
    setup.refused(&["move", "anna", "1"], "");
    assert!(!setup.db().exists());
}
