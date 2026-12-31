//! `querent format`, the way a shell uses it. It needs neither the engine nor a database.
#![allow(clippy::unwrap_used)]

use std::{
    fs,
    io::{Read, Write},
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    path::Path,
    process::{Command, Output, Stdio},
};

fn format(folder: &Path, arguments: &[&str], input: &[u8]) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_querent"))
        .arg("format")
        .args(arguments)
        .current_dir(folder)
        .env("QUERENT_STATE_DIR", folder.join("state"))
        .env("QUERENT_CONFIG_DIR", folder.join("config"))
        // Never the user's own, whatever the program does.
        .env("QUERENT_SSH_KEY", folder.join("key"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // It may end before it reads.
    let _ = child.stdin.take().unwrap().write_all(input);
    let output = child.wait_with_output().unwrap();
    assert!(!folder.join("state").exists(), "no engine is needed");
    output
}

fn text(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).unwrap()
}

#[test]
fn what_comes_from_stdin_goes_to_stdout() {
    let folder = tempfile::tempdir().unwrap();
    for arguments in [&[] as &[&str], &["-"]] {
        let output = format(
            folder.path(),
            arguments,
            b"select  a,b from t\nwhere x=1;\n",
        );
        assert!(output.status.success());
        // The line that was broken stays broken.
        assert_eq!(text(&output.stdout), "select a, b\nfrom t\nwhere x = 1;\n");
        assert_eq!(text(&output.stderr), "");
    }
    let output = format(
        folder.path(),
        &["--width", "20", "--indent", "2", "--keywords", "upper"],
        b"select a from t where b = 1 and c = 2;",
    );
    assert_eq!(
        text(&output.stdout),
        "SELECT a\nFROM t\nWHERE b = 1\n  AND c = 2;"
    );
}

#[test]
fn a_file_is_changed_only_with_write() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("a.sql");
    fs::write(&file, "\u{feff}select  1;\r\n").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();
    symlink("a.sql", folder.path().join("link.sql")).unwrap();

    let output = format(folder.path(), &["a.sql"], b"");
    assert_eq!(text(&output.stdout), "\u{feff}select 1;\r\n");
    assert_eq!(fs::read_to_string(&file).unwrap(), "\u{feff}select  1;\r\n");

    let output = format(folder.path(), &["--write", "link.sql"], b"");
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(text(&output.stdout), "");
    assert_eq!(fs::read_to_string(&file).unwrap(), "\u{feff}select 1;\r\n");
    assert_eq!(
        fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o640
    );
    assert!(folder.path().join("link.sql").is_symlink());
    // Nothing is left behind.
    assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 2);
}

#[test]
fn what_is_not_understood_stays_and_is_said() {
    let folder = tempfile::tempdir().unwrap();
    let input = b"select  `a b` from t;\nselect  1;\n";
    let output = format(folder.path(), &[], input);
    assert_eq!(text(&output.stdout), "select  `a b` from t;\nselect 1;\n");
    let note = text(&output.stderr);
    assert!(note.contains("the input, line 1: "), "{note}");
    assert!(note.contains("--dialect"), "{note}");
    assert_eq!(note.lines().count(), 1, "{note}");

    let output = format(folder.path(), &["--dialect", "mariadb"], input);
    assert_eq!(text(&output.stdout), "select `a b` from t;\nselect 1;\n");
    assert_eq!(text(&output.stderr), "");
}

#[test]
fn mistakes_in_the_call_change_nothing() {
    let folder = tempfile::tempdir().unwrap();
    let output = format(folder.path(), &["--write"], b"");
    assert!(!output.status.success());

    let output = format(folder.path(), &["--write", "-"], b"select  1");
    assert!(!output.status.success());
    assert!(text(&output.stderr).contains("needs a file"));

    let output = format(folder.path(), &["missing.sql"], b"");
    assert!(!output.status.success());
    assert!(text(&output.stderr).contains("can't read missing.sql"));

    fs::write(folder.path().join("latin.sql"), b"select  '\xe9'").unwrap();
    let output = format(folder.path(), &["--write", "latin.sql"], b"");
    assert!(!output.status.success());
    assert!(text(&output.stderr).contains("isn't UTF-8"));
    let kept = fs::read(folder.path().join("latin.sql")).unwrap();
    assert_eq!(kept, b"select  '\xe9'");
}

#[test]
fn a_part_can_be_chosen_by_lines() {
    let folder = tempfile::tempdir().unwrap();
    let input = b"select  1;\nselect  2;\nselect  3;\n";
    let output = format(folder.path(), &["--lines", "2:2"], input);
    assert_eq!(text(&output.stdout), "select  1;\nselect 2;\nselect  3;\n");
    let output = format(folder.path(), &["--lines", "3:1"], input);
    assert!(!output.status.success());

    let output = format(
        folder.path(),
        &["--tabs", "--width", "20", "--lines", "1:1"],
        b"select a from t where b = 1 and c = 2;",
    );
    assert_eq!(
        text(&output.stdout),
        "select a\nfrom t\nwhere b = 1\n\tand c = 2;"
    );
}

#[test]
fn the_plugin_learns_the_changes_and_why_something_stays() {
    let folder = tempfile::tempdir().unwrap();
    let answer = |arguments: &[&str], input: &str| -> serde_json::Value {
        let output = format(folder.path(), arguments, input.as_bytes());
        assert!(output.status.success(), "{}", text(&output.stderr));
        serde_json::from_slice(&output.stdout).unwrap()
    };
    let input = "select  'ä';\ngrant select on t to u;\nselect (1;\n";
    let all = answer(&["--json"], input);
    assert_eq!(all["edits"].as_array().unwrap().len(), 1, "{all}");
    assert_eq!(all["left"][0]["kind"], "layout");
    assert_eq!(all["left"][0]["long"], false);
    assert_eq!(all["left"][0]["why"], "no layout for `grant`");
    assert_eq!(all["left"][1]["kind"], "mistake");
    assert_eq!(all["left"][1]["line"], 3);

    // Columns count bytes, and the statement at a place is the one that would run.
    let one = answer(&["--json", "--at", "0:13"], input);
    assert_eq!(one["edits"][0]["range"]["start"]["character"], 6);
    assert_eq!(one["left"], serde_json::json!([]));
    let nothing = answer(&["--json", "--at", "0:0"], "\n\n\nselect 1;");
    assert_eq!(nothing["nothing"], true);
}

#[test]
fn what_stays_is_named_with_its_line_and_reason() {
    let folder = tempfile::tempdir().unwrap();
    fs::write(
        folder.path().join("a.sql"),
        "select  1;\ndrop table if exists a_table_with_a_long_name, another_one cascade\n;\nselect (1;\n",
    )
    .unwrap();
    let output = format(folder.path(), &["--dialect", "postgres", "a.sql"], b"");
    let note = text(&output.stderr);
    assert!(
        note.contains("a.sql, line 4: has a mistake: There is no `)`"),
        "{note}"
    );
    // A short `drop` is as it should be.
    assert!(!note.contains("line 2"), "{note}");
    // Nothing changes at all, so it is said.
    let output = format(folder.path(), &[], b"drop table t;\n");
    let note = text(&output.stderr);
    assert!(
        note.contains("line 1: no layout for `drop table`"),
        "{note}"
    );

    let many = "select (1;\n".repeat(15);
    let output = format(folder.path(), &[], many.as_bytes());
    let note = text(&output.stderr);
    assert!(note.contains("and 5 statements more"), "{note}");
    assert_eq!(note.lines().count(), 11, "{note}");
}

#[test]
fn check_changes_nothing_and_fails_when_there_is_something_to_do() {
    let folder = tempfile::tempdir().unwrap();
    for (input, good) in [
        ("select 1;\n", true),
        ("grant select on t to u;\n", true),
        ("select  1;\n", false),
        ("select (1;\n", false),
    ] {
        fs::write(folder.path().join("a.sql"), input).unwrap();
        let output = format(folder.path(), &["--check", "a.sql"], b"");
        assert_eq!(
            output.status.success(),
            good,
            "{input} {}",
            text(&output.stderr)
        );
        assert_eq!(text(&output.stdout), "");
        assert_eq!(
            fs::read_to_string(folder.path().join("a.sql")).unwrap(),
            input
        );
    }
    let output = format(folder.path(), &["--check"], b"select  1;");
    assert_eq!(output.status.code(), Some(1));
    let output = format(folder.path(), &["--check", "--write", "a.sql"], b"");
    assert!(!output.status.success());
}

#[test]
fn write_replaces_the_file_as_a_whole_and_minds_what_it_is() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("a.sql");
    fs::write(&file, "select  1;\n").unwrap();
    let before = fs::metadata(&file).unwrap().ino();
    if cfg!(target_os = "macos") {
        let done = Command::new("xattr")
            .args(["-w", "com.example.label", "red"])
            .arg(&file)
            .status()
            .unwrap();
        assert!(done.success());
    }
    let output = format(folder.path(), &["-w", "a.sql"], b"");
    assert!(output.status.success(), "{}", text(&output.stderr));
    // Another file stands there, so a full disk or a crash can't leave a half one.
    assert_ne!(fs::metadata(&file).unwrap().ino(), before);
    if cfg!(target_os = "macos") {
        let label = Command::new("xattr")
            .args(["-p", "com.example.label"])
            .arg(&file)
            .output()
            .unwrap();
        assert_eq!(text(&label.stdout), "red\n");
    }

    // Nobody may write to it.
    fs::write(&file, "select  2;\n").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o444)).unwrap();
    let output = format(folder.path(), &["-w", "a.sql"], b"");
    assert!(!output.status.success());
    assert!(text(&output.stderr).contains("can't write a.sql"));
    assert_eq!(fs::read_to_string(&file).unwrap(), "select  2;\n");

    // It has another name, which would keep the old text.
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    fs::hard_link(&file, folder.path().join("b.sql")).unwrap();
    let output = format(folder.path(), &["-w", "a.sql"], b"");
    assert!(!output.status.success());
    assert!(
        text(&output.stderr).contains("hard link"),
        "{}",
        text(&output.stderr)
    );
    assert_eq!(fs::read_to_string(&file).unwrap(), "select  2;\n");
    assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 2);
}

#[test]
fn a_reader_that_has_had_enough_is_no_error() {
    let folder = tempfile::tempdir().unwrap();
    // More than a pipe holds.
    fs::write(folder.path().join("a.sql"), "select  1;\n".repeat(100_000)).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_querent"))
        .args(["format", "a.sql"])
        .current_dir(folder.path())
        .env("QUERENT_STATE_DIR", folder.path().join("state"))
        .env("QUERENT_CONFIG_DIR", folder.path().join("config"))
        .env("QUERENT_SSH_KEY", folder.path().join("key"))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut first = [0; 10];
    let mut stdout = child.stdout.take().unwrap();
    stdout.read_exact(&mut first).unwrap();
    drop(stdout);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(text(&output.stderr), "");
}
