//! Connection files as the engine and the commands use them, with real keys from `ssh-keygen`
//! and with the `age` program on the other side.
#![allow(clippy::unwrap_used)]

use std::{
    fs::{self, Permissions},
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::Command,
};

use base64::{Engine, prelude::BASE64_STANDARD};
use querent_core::{DatabaseKind, Login, Profile, ProfileStore, Secret, StoreError};
use querent_vault::{PublicKey, Vault, check_host, parse};
use tempfile::TempDir;

const PASSPHRASE: &str = "correct horse";
const PASSWORD: &str = "hunter2 \"\\ü";

/// A config folder and the keys that a test makes.
struct Home(TempDir);

impl Home {
    fn new() -> Self {
        // Some systems let the group write to new files, and Querent refuses such files.
        // SAFETY: this only changes a number of the process, to the same value in every test.
        unsafe { libc::umask(0o022) };
        Self(tempfile::tempdir().unwrap())
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    fn file(&self, name: &str) -> PathBuf {
        self.path("config/connections").join(name)
    }

    fn key(&self, name: &str, kind: &[&str], passphrase: &str) -> PathBuf {
        let path = self.path(name);
        run(Command::new("ssh-keygen")
            .args(["-q", "-C", name, "-N", passphrase, "-f"])
            .arg(&path)
            .args(kind));
        path
    }

    fn ed25519(&self, name: &str) -> PathBuf {
        self.key(name, &["-t", "ed25519"], "")
    }

    fn vault(&self, key: &Path) -> Vault {
        Vault::new(self.path("config"), key.to_owned())
    }
}

fn run(command: &mut Command) -> String {
    let output = command.output().unwrap();
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{command:?}: {error}");
    String::from_utf8(output.stdout).unwrap()
}

fn public(key: &Path) -> PublicKey {
    PublicKey::parse(&fs::read_to_string(key.with_extension("pub")).unwrap()).unwrap()
}

fn profile() -> Profile {
    Profile {
        host: Some("db.example.com".to_owned()),
        user: Some("app".to_owned()),
        password: Some(Secret::new(PASSWORD.to_owned())),
        agent_login: Some(Login {
            user: "reader".to_owned(),
            password: Some(Secret::new(format!("agent {PASSWORD}"))),
        }),
        ..Profile::new(DatabaseKind::Postgres)
    }
}

/// The text of the error, after a check that it gives nothing away.
fn text<T>(result: Result<T, StoreError>) -> String {
    let error = result.err().unwrap();
    let text = format!("{error} {error:?}");
    assert!(
        !text.contains("hunter2") && !text.contains(PASSPHRASE),
        "{text}"
    );
    error.to_string()
}

#[test]
fn every_kind_of_key_that_works_opens_its_files() {
    let home = Home::new();
    for (name, kind, passphrase) in [
        ("ed", vec!["-t", "ed25519"], ""),
        ("ed-locked", vec!["-t", "ed25519"], PASSPHRASE),
        ("rsa", vec!["-t", "rsa", "-b", "2048"], ""),
        ("rsa-locked", vec!["-t", "rsa", "-b", "2048"], PASSPHRASE),
        ("rsa-pem", vec!["-t", "rsa", "-b", "2048", "-m", "PEM"], ""),
    ] {
        let key = home.key(name, &kind, passphrase);
        let vault = home.vault(&key);
        // Writing needs only the public part.
        vault.create(name, &profile(), Vec::new()).unwrap();
        assert_eq!(
            vault.own_key().unwrap().has_passphrase,
            !passphrase.is_empty()
        );
        assert_eq!(vault.own_key().unwrap().public, public(&key));
        assert_eq!(vault.is_locked(), !passphrase.is_empty(), "{name}");
        if vault.is_locked() {
            assert_eq!(vault.load(name), Err(StoreError::Locked));
            for wrong in ["", "wrong", &format!("{PASSPHRASE} ")] {
                let result = vault.unlock(&Secret::new(wrong.to_owned()));
                assert_eq!(result, Err(StoreError::WrongPassphrase));
            }
            assert!(vault.is_locked());
        }
        // Without a passphrase this does nothing.
        vault.unlock(&Secret::new(PASSPHRASE.to_owned())).unwrap();
        assert!(!vault.is_locked());
        assert_eq!(vault.load(name).unwrap(), profile());
    }
}

#[test]
fn keys_that_cannot_work_are_explained() {
    let home = Home::new();
    let hardware = home.path("hardware");
    fs::write(&hardware, hardware_key()).unwrap();
    let not_a_key = home.path("text");
    fs::write(&not_a_key, "hunter2").unwrap();
    let ed25519 = home.ed25519("ed").with_extension("pub");
    for (key, expected) in [
        (home.path("missing"), "there is no SSH key at"),
        (home.key("ecdsa", &["-t", "ecdsa"], ""), "ECDSA keys can't"),
        (
            home.key("ecdsa-locked", &["-t", "ecdsa"], PASSPHRASE),
            "ECDSA keys can't",
        ),
        (
            home.key("ecdsa-pem", &["-t", "ecdsa", "-m", "PEM"], ""),
            "ECDSA keys can't",
        ),
        (
            home.key("old", &["-t", "rsa", "-b", "2048", "-m", "PEM"], PASSPHRASE),
            "old format",
        ),
        (
            home.key("pkcs8", &["-t", "rsa", "-b", "2048", "-m", "PKCS8"], ""),
            "not in the format of OpenSSH",
        ),
        (hardware, "hardware device"),
        (ed25519, "it is a public key"),
        (not_a_key, "it is not an SSH private key"),
        (home.path(""), "it is not a file"),
    ] {
        let vault = home.vault(&key);
        // Asking for a passphrase would lead nowhere.
        assert!(!vault.is_locked(), "{key:?}");
        let error = text(vault.create("x", &profile(), Vec::new()));
        assert!(error.contains(expected), "{key:?}: {error}");
        assert!(error.contains(key.to_str().unwrap()), "{error}");
        assert!(!vault.exists("x"));
    }
}

/// A file as `ssh-keygen -t ed25519-sk` makes it, which itself needs the device.
fn hardware_key() -> String {
    fn string(bytes: &[u8]) -> Vec<u8> {
        [&(bytes.len() as u32).to_be_bytes(), bytes].concat()
    }
    let kind = string(b"sk-ssh-ed25519@openssh.com");
    let public = [&*kind, &string(&[7; 32]), &string(b"ssh:")].concat();
    let private = [&[1; 8], &*public, &[1; 16]].concat();
    let none = string(b"none");
    let content = [
        b"openssh-key-v1\0",
        &*none,
        &none,
        &string(b""),
        &1_u32.to_be_bytes(),
        &string(&public),
        &string(&private),
    ]
    .concat();
    let lines: Vec<String> = BASE64_STANDARD
        .encode(content)
        .as_bytes()
        .chunks(70)
        .map(|line| String::from_utf8(line.to_vec()).unwrap())
        .collect();
    format!(
        "-----BEGIN OPENSSH PRIVATE KEY-----\n{}\n-----END OPENSSH PRIVATE KEY-----\n",
        lines.join("\n")
    )
}

#[test]
fn a_public_key_is_checked_before_it_is_used() {
    let home = Home::new();
    let key = home.ed25519("ed");
    let line = fs::read_to_string(key.with_extension("pub")).unwrap();
    let parsed = PublicKey::parse(&line).unwrap();
    assert_eq!(parsed.line(), line.trim());
    assert_eq!(parsed.comment(), "ed");
    let printed = run(Command::new("ssh-keygen").arg("-lf").arg(&key));
    assert!(
        printed.contains(&format!(" {} ", parsed.fingerprint())),
        "{printed}"
    );

    let ecdsa = home
        .key("ecdsa", &["-t", "ecdsa"], "")
        .with_extension("pub");
    let small = home
        .key("small", &["-t", "rsa", "-b", "1024"], "")
        .with_extension("pub");
    for (line, expected) in [
        (fs::read_to_string(&key).unwrap(), "this is a private key"),
        (fs::read_to_string(ecdsa).unwrap(), "ECDSA keys can't"),
        (fs::read_to_string(small).unwrap(), "less than 2048 bits"),
        ("hunter2".to_owned(), "not an SSH public key"),
        (line.replace("AAAA", "AAAB"), "not an SSH public key"),
        (format!("command=\"x\" {line}"), "not an SSH public key"),
    ] {
        let error = PublicKey::parse(&line).unwrap_err();
        assert!(error.contains(expected), "{line}: {error}");
        assert!(!error.contains("hunter2"));
    }
}

#[test]
fn the_age_program_opens_a_file_and_only_with_the_right_key() {
    let home = Home::new();
    let [own, server, stranger] = ["own", "server", "stranger"].map(|name| home.ed25519(name));
    let vault = home.vault(&own);
    let readers = vault
        .create("shop", &profile(), vec![public(&server)])
        .unwrap();
    assert_eq!(readers, [public(&own), public(&server)]);
    let age = |key: &Path| {
        let mut command = Command::new("age");
        command
            .arg("-d")
            .arg("-i")
            .arg(key)
            .arg(home.file("shop.age"));
        command
    };
    for key in [&own, &server] {
        let content = parse(run(&mut age(key)).as_bytes()).unwrap();
        assert_eq!(content.name.as_deref(), Some("shop"));
        assert_eq!(content.profile, profile());
        assert_eq!(content.readers.len(), 2);
    }
    assert!(!age(&stranger).output().unwrap().status.success());
    let error = text(home.vault(&stranger).load("shop"));
    assert!(error.contains("not encrypted for the SSH key"), "{error}");

    // Nothing but the name can be read without a key.
    let content = fs::read_to_string(home.file("shop.age")).unwrap();
    assert!(content.starts_with("-----BEGIN AGE ENCRYPTED FILE-----"));
    let body: String = content
        .lines()
        .filter(|line| !line.contains("--"))
        .collect();
    let bytes = BASE64_STANDARD.decode(body).unwrap();
    let visible = String::from_utf8_lossy(&bytes);
    assert!(!visible.contains("example") && !visible.contains("hunter"));
}

#[test]
fn the_public_file_gives_a_key_its_name_and_nothing_else() {
    let home = Home::new();
    let [own, stranger] = ["own", "stranger"].map(|name| home.ed25519(name));
    let vault = home.vault(&own);
    assert_eq!(vault.own_key().unwrap().public.comment(), "own");
    fs::copy(stranger.with_extension("pub"), own.with_extension("pub")).unwrap();
    let readers = vault.create("shop", &profile(), Vec::new()).unwrap();
    assert_eq!(readers[0].comment(), "");
    assert_ne!(readers[0], public(&stranger));
    vault.load("shop").unwrap();
    text(home.vault(&stranger).load("shop"));
}

/// Encrypts any text with the `age` program.
fn age_encrypt(home: &Home, name: &str, content: &[u8], flags: &[&str], key: &Path) {
    let plain = home.path("plain");
    fs::write(&plain, content).unwrap();
    fs::create_dir_all(home.path("config/connections")).unwrap();
    run(Command::new("age")
        .args(flags)
        .arg("-R")
        .arg(key.with_extension("pub"))
        .arg("-o")
        .arg(home.file(name))
        .arg(&plain));
}

#[test]
fn a_file_that_age_wrote_can_be_read_and_changed() {
    let home = Home::new();
    let own = home.ed25519("own");
    let vault = home.vault(&own);
    let content = b"kind = \"postgres\"\nhost = \"db.example.com\"\npassword = 'hunter2'";
    for (name, flags) in [("armored", vec!["-a"]), ("binary", vec![])] {
        age_encrypt(&home, &format!("{name}.age"), content, &flags, &own);
        let profile = vault.load(name).unwrap();
        assert_eq!(profile.password.unwrap().expose(), "hunter2");
        // It doesn't say for whom it is, so writing it must not happen by accident.
        let mut file = vault.read(name).unwrap();
        assert!(file.readers.is_empty());
        let error = text(vault.update(name, &file));
        assert!(error.contains("your own key is not in its list"), "{error}");
        file.readers.push(public(&own));
        file.profile.port = Some(1);
        vault.update(name, &file).unwrap();
        assert_eq!(vault.read(name).unwrap().profile.port, Some(1));
    }
}

#[test]
fn mistakes_and_damage_are_told_apart_without_quoting() {
    let home = Home::new();
    let own = home.ed25519("own");
    let vault = home.vault(&own);
    let write = |name: &str, content: &[u8]| age_encrypt(&home, name, content, &["-a"], &own);
    write("syntax.age", b"kind = \"demo\"\npassword = hunter2");
    write("value.age", b"kind = \"demo\"\nport = \"hunter2\"");
    write("reader.age", b"kind = \"demo\"\nreaders = [\"hunter2\"]");
    write("good.age", b"kind = \"demo\"\npassword = \"hunter2\"");
    let good = fs::read(home.file("good.age")).unwrap();
    fs::write(home.file("cut.age"), &good[..good.len() / 2]).unwrap();
    let mut changed = good.clone();
    let middle = changed.len() - 60;
    changed[middle] = if changed[middle] == b'A' { b'B' } else { b'A' };
    fs::write(home.file("changed.age"), changed).unwrap();
    fs::write(home.file("empty.age"), "").unwrap();
    fs::write(home.file("plain.age"), "password = \"hunter2\"").unwrap();
    for (name, expected) in [
        ("syntax", "line 2 (`password`)"),
        ("value", "line 2: the value of `port`"),
        ("cut", "it is damaged"),
        ("changed", "it is damaged"),
        ("empty", "it is damaged"),
        ("plain", "it is damaged"),
    ] {
        let error = text(vault.load(name));
        assert!(error.contains(expected), "{name}: {error}");
        assert!(error.contains(&format!("{name}.age")), "{error}");
    }
    let error = text(vault.read("reader"));
    assert!(error.contains("key 1 in `readers`"), "{error}");
    // Reading alone doesn't need them.
    vault.load("reader").unwrap();
}

#[test]
fn only_files_with_a_valid_name_are_connections() {
    let home = Home::new();
    let own = home.ed25519("own");
    let vault = home.vault(&own);
    assert_eq!(vault.names().unwrap(), Vec::<String>::new());
    vault.create("b", &profile(), Vec::new()).unwrap();
    vault.create("a.b_c-1", &profile(), Vec::new()).unwrap();
    for other in [".hidden.age", "a b.age", "notes.txt", ".age", "-x.age"] {
        fs::write(home.file(other), "").unwrap();
    }
    assert_eq!(vault.names().unwrap(), ["a.b_c-1", "b"]);

    fs::copy(home.file("b.age"), home.path("config/x.age")).unwrap();
    for bad in ["../x", "", ".", "/x", "a/b", ".hidden", "a\0b"] {
        assert_eq!(vault.load(bad), Err(StoreError::NotFound(bad.to_owned())));
        assert_eq!(vault.remove(bad), Err(StoreError::NotFound(bad.to_owned())));
        assert!(text(vault.create(bad, &profile(), Vec::new())).contains("a name has only"));
    }
    assert!(home.path("config/x.age").exists());
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().mode() & 0o777
}

#[test]
fn files_and_folders_are_closed_to_others() {
    let home = Home::new();
    let vault = home.vault(&home.ed25519("own"));
    let folder = home.path("config/connections");
    fs::create_dir_all(&folder).unwrap();
    fs::set_permissions(&folder, Permissions::from_mode(0o755)).unwrap();
    vault.create("shop", &profile(), Vec::new()).unwrap();
    assert_eq!(mode(&folder), 0o700);
    assert_eq!(mode(&home.path("config")), 0o700);
    assert_eq!(mode(&home.file("shop.age")), 0o600);

    fs::set_permissions(&folder, Permissions::from_mode(0o750)).unwrap();
    fs::set_permissions(home.file("shop.age"), Permissions::from_mode(0o644)).unwrap();
    let file = vault.read("shop").unwrap();
    vault.update("shop", &file).unwrap();
    assert_eq!(mode(&folder), 0o700);
    assert_eq!(mode(&home.file("shop.age")), 0o600);
}

/// With umask 002, as on most Linux distributions. macOS has no such groups.
#[cfg(target_os = "linux")]
#[test]
fn a_file_that_only_a_group_without_others_can_write_is_fine() {
    let ask = |program: &str, arguments: &[&str]| {
        let output = std::process::Command::new(program).args(arguments).output();
        String::from_utf8(output.unwrap().stdout)
            .unwrap()
            .trim()
            .to_owned()
    };
    let (user, group) = (ask("id", &["-un"]), ask("id", &["-gn"]));
    let entry = ask("getent", &["group", &group]);
    let is_private = user == group && entry.ends_with(':');
    let home = Home::new();
    let vault = home.vault(&home.ed25519("own"));
    vault.create("shop", &profile(), Vec::new()).unwrap();
    fs::set_permissions(home.file("shop.age"), Permissions::from_mode(0o664)).unwrap();
    fs::set_permissions(
        home.path("config/connections"),
        Permissions::from_mode(0o775),
    )
    .unwrap();
    assert_eq!(vault.load("shop").is_ok(), is_private, "{user} in {entry}");
}

#[test]
fn nothing_is_read_or_written_where_others_can_write() {
    let home = Home::new();
    let vault = home.vault(&home.ed25519("own"));
    vault.create("shop", &profile(), Vec::new()).unwrap();
    let dotfiles = home.path("dotfiles");
    fs::create_dir(&dotfiles).unwrap();
    fs::copy(home.file("shop.age"), dotfiles.join("shop.age")).unwrap();
    vault.remove("shop").unwrap();
    symlink(dotfiles.join("shop.age"), home.file("shop.age")).unwrap();
    let file = vault.read("shop").unwrap();

    let folder = home.path("config/connections");
    for (open, normal) in [
        (home.path("config"), 0o700),
        (folder.clone(), 0o700),
        (dotfiles.clone(), 0o755),
        (dotfiles.join("shop.age"), 0o600),
    ] {
        // On Linux the group often has only the user in it, see `group.rs`.
        let bits = [0o777, 0o770];
        for bits in &bits[..if cfg!(target_os = "macos") { 2 } else { 1 }] {
            fs::set_permissions(&open, Permissions::from_mode(*bits)).unwrap();
            for error in [text(vault.load("shop")), text(vault.read("shop"))] {
                assert!(error.contains("other users can write to"), "{error}");
                assert!(error.contains("chmod go-w"), "{error}");
            }
            text(vault.update("shop", &file));
            assert_eq!(mode(&open), *bits, "it must not be closed quietly");
        }
        fs::set_permissions(&open, Permissions::from_mode(normal)).unwrap();
        vault.load("shop").unwrap();
    }
    fs::set_permissions(&folder, Permissions::from_mode(0o777)).unwrap();
    text(vault.names());
    text(vault.create("new", &profile(), Vec::new()));
    assert!(fs::read_dir(&folder).unwrap().count() == 1);
    // In a folder like `/tmp` others can add files but not replace this one.
    fs::set_permissions(&folder, Permissions::from_mode(0o700)).unwrap();
    fs::set_permissions(&dotfiles, Permissions::from_mode(0o1777)).unwrap();
    vault.load("shop").unwrap();
}

#[test]
fn a_file_under_another_name_is_refused() {
    let home = Home::new();
    let vault = home.vault(&home.ed25519("own"));
    let dev = Profile::new(DatabaseKind::Demo);
    vault.create("prod", &profile(), Vec::new()).unwrap();
    vault.create("dev", &dev, Vec::new()).unwrap();
    let old = vault.read("dev").unwrap();
    // This needs no key.
    fs::copy(home.file("prod.age"), home.file("dev.age")).unwrap();
    for error in [
        text(vault.load("dev")),
        text(vault.read("dev")),
        text(vault.rename("dev", &old, "x")),
    ] {
        assert!(
            error.contains("the connection `prod`, not `dev`") || error.contains("changed it"),
            "{error}"
        );
    }
    vault.load("prod").unwrap();
}

#[test]
fn a_file_made_by_hand_gets_its_name_with_the_first_change() {
    let home = Home::new();
    let own = home.ed25519("own");
    let vault = home.vault(&own);
    age_encrypt(&home, "shop.age", b"kind = \"demo\"", &["-a"], &own);
    let mut file = vault.read("shop").unwrap();
    fs::copy(home.file("shop.age"), home.file("copy.age")).unwrap();
    vault.load("copy").unwrap();
    file.readers.push(public(&own));
    vault.update("shop", &file).unwrap();
    fs::copy(home.file("shop.age"), home.file("copy.age")).unwrap();
    assert!(text(vault.load("copy")).contains("`shop`, not `copy`"));

    // A name can't pretend to be more than that.
    let forged = b"kind = \"demo\"\nname = \"x`\\nhunter2\"";
    age_encrypt(&home, "forged.age", forged, &["-a"], &own);
    assert!(text(vault.load("forged")).contains("`?`, not `forged`"));
}

#[test]
fn renaming_changes_the_name_inside_and_outside() {
    let home = Home::new();
    let [own, server] = ["own", "server"].map(|name| home.ed25519(name));
    let vault = home.vault(&own);
    vault
        .create("old", &profile(), vec![public(&server)])
        .unwrap();
    vault.create("other", &profile(), Vec::new()).unwrap();
    let file = vault.read("old").unwrap();
    for taken in ["other", "old"] {
        assert!(text(vault.rename("old", &file, taken)).contains("already a connection"));
    }
    assert!(text(vault.rename("old", &file, "../x")).contains("a name has only"));
    assert_eq!(vault.names().unwrap(), ["old", "other"]);

    assert_eq!(vault.rename("old", &file, "new").unwrap(), None);
    assert_eq!(vault.names().unwrap(), ["new", "other"]);
    let renamed = vault.read("new").unwrap();
    assert_eq!(renamed.profile, profile());
    assert_eq!(renamed.readers, file.readers);
    home.vault(&server).load("new").unwrap();

    // Of a link only the link goes away.
    let target = home.path("dotfile");
    fs::rename(home.file("new.age"), &target).unwrap();
    symlink(&target, home.file("new.age")).unwrap();
    let file = vault.read("new").unwrap();
    assert_eq!(
        vault.rename("new", &file, "last").unwrap(),
        Some(target.canonicalize().unwrap())
    );
    assert!(target.exists() && !vault.exists("new"));
    vault.load("last").unwrap();
}

#[test]
fn what_a_killed_command_left_behind_disappears_with_the_next_write() {
    let home = Home::new();
    let vault = home.vault(&home.ed25519("own"));
    vault.create("shop", &profile(), Vec::new()).unwrap();
    let left = home.file(".querent-aB3xYz");
    let others = [".querent-notes", ".other", "querent-aB3xYz"].map(|name| home.file(name));
    for write in [0, 1] {
        for path in others.iter().chain([&left]) {
            fs::write(path, "").unwrap();
        }
        if write == 0 {
            vault.create("new", &profile(), Vec::new()).unwrap();
        } else {
            vault.update("shop", &vault.read("shop").unwrap()).unwrap();
        }
        assert!(!left.exists());
        assert!(others.iter().all(|path| path.exists()));
    }
}

#[test]
fn a_url_is_not_a_host_and_is_not_quoted() {
    for host in ["db.example.com", "::1", "127.0.0.1", "/tmp"] {
        check_host(host).unwrap();
    }
    for host in [
        "postgres://app:hunter2@db/shop",
        "app:hunter2@db",
        "db/shop",
        "a b",
        "",
    ] {
        assert!(!check_host(host).unwrap_err().contains("hunter2"));
    }
    // The engine never gets such a host, but it can be read to correct it.
    let home = Home::new();
    let vault = home.vault(&home.ed25519("own"));
    let mut wrong = profile();
    wrong.host = Some("app:hunter2@db".to_owned());
    vault.create("shop", &wrong, Vec::new()).unwrap();
    assert!(text(vault.load("shop")).contains("not a URL"));
    vault.read("shop").unwrap();
}

#[test]
fn a_new_connection_never_replaces_or_follows_anything() {
    let home = Home::new();
    let vault = home.vault(&home.ed25519("own"));
    vault.create("shop", &profile(), Vec::new()).unwrap();
    let before = fs::read(home.file("shop.age")).unwrap();
    let error = text(vault.create("shop", &Profile::new(DatabaseKind::Demo), Vec::new()));
    assert!(error.contains("already a connection"), "{error}");
    assert_eq!(fs::read(home.file("shop.age")).unwrap(), before);

    // A link to nowhere, which would otherwise create a file at a place of somebody's choice.
    let elsewhere = home.path("elsewhere");
    symlink(&elsewhere, home.file("trap.age")).unwrap();
    let error = text(vault.create("trap", &profile(), Vec::new()));
    assert!(error.contains("already a connection"), "{error}");
    assert!(!elsewhere.exists());
    let error = text(vault.load("trap"));
    assert!(
        error.contains("a link to a file that doesn't exist"),
        "{error}"
    );
}

#[test]
fn a_link_stays_a_link_when_its_file_changes() {
    let home = Home::new();
    let vault = home.vault(&home.ed25519("own"));
    vault.create("shop", &profile(), Vec::new()).unwrap();
    let dotfiles = home.path("dotfiles");
    fs::create_dir(&dotfiles).unwrap();
    let target = dotfiles.join("shop.age");
    fs::rename(home.file("shop.age"), &target).unwrap();
    // Two links in a row, one of them relative.
    symlink("shop.age", dotfiles.join("link")).unwrap();
    symlink(dotfiles.join("link"), home.file("shop.age")).unwrap();

    let mut file = vault.read("shop").unwrap();
    file.profile.port = Some(1234);
    vault.update("shop", &file).unwrap();
    assert!(
        fs::symlink_metadata(home.file("shop.age"))
            .unwrap()
            .is_symlink()
    );
    assert!(fs::symlink_metadata(&target).unwrap().is_file());
    assert_eq!(vault.load("shop").unwrap().port, Some(1234));
    assert_eq!(fs::read_dir(&dotfiles).unwrap().count(), 2);

    // What a link points to can be anything, so it is never deleted.
    let left = vault.remove("shop").unwrap();
    assert_eq!(left, Some(target.canonicalize().unwrap()));
    assert!(!vault.exists("shop"));
    assert!(target.exists());
}

#[test]
fn a_link_to_something_strange_cannot_hang_or_leak() {
    let home = Home::new();
    let vault = home.vault(&home.ed25519("own"));
    vault.create("shop", &profile(), Vec::new()).unwrap();
    let pipe = home.path("pipe");
    run(Command::new("mkfifo").arg(&pipe));
    let secret = home.path("secret");
    fs::write(&secret, "hunter2").unwrap();
    let large = home.path("large");
    fs::File::create(&large).unwrap().set_len(5 << 30).unwrap();
    for (target, expected) in [
        (pipe, "it is not a file"),
        (PathBuf::from("/dev/zero"), "it is not a file"),
        (home.path("config"), "it is not a file"),
        (large, "it is too large"),
        (secret.clone(), "it is damaged"),
    ] {
        symlink(target, home.file("trap.age")).unwrap();
        let error = text(vault.load("trap"));
        assert!(error.contains(expected), "{error}");
        vault.remove("trap").unwrap();
    }
    assert_eq!(fs::read_to_string(secret).unwrap(), "hunter2");
}

#[test]
fn a_change_by_another_program_is_not_overwritten() {
    let home = Home::new();
    let vault = home.vault(&home.ed25519("own"));
    for name in ["shop", "other"] {
        vault.create(name, &profile(), Vec::new()).unwrap();
    }
    let changed = "please try again";
    let mut file = vault.read("shop").unwrap();
    file.profile.port = Some(1);
    vault.update("shop", &file).unwrap();
    // The content that was read first is an old one now.
    file.profile.port = Some(2);
    assert!(text(vault.update("shop", &file)).contains(changed));
    assert_eq!(vault.load("shop").unwrap().port, Some(1));

    // The same content, but it is somewhere else now.
    let file = vault.read("shop").unwrap();
    fs::rename(home.file("shop.age"), home.path("moved")).unwrap();
    assert!(text(vault.update("shop", &file)).contains(changed));
    assert!(!vault.exists("shop"), "a deleted file must not come back");
    symlink(home.path("moved"), home.file("shop.age")).unwrap();
    assert!(text(vault.update("shop", &file)).contains(changed));
    assert_eq!(
        fs::read_dir(home.path("config/connections"))
            .unwrap()
            .count(),
        2
    );
}

/// An engine runs for a long time.
#[test]
fn a_key_that_was_replaced_is_forgotten() {
    let home = Home::new();
    let own = home.key("own", &["-t", "ed25519"], PASSPHRASE);
    let vault = home.vault(&own);
    vault.create("old", &profile(), Vec::new()).unwrap();
    vault.unlock(&Secret::new(PASSPHRASE.to_owned())).unwrap();
    vault.load("old").unwrap();
    let foreign = home.ed25519("foreign");
    home.vault(&foreign)
        .create("foreign", &profile(), Vec::new())
        .unwrap();
    assert!(text(vault.load("foreign")).contains("not encrypted for"));
    assert!(!vault.is_locked(), "the open key is still the right one");

    for name in ["own", "own.pub"] {
        fs::remove_file(home.path(name)).unwrap();
    }
    home.key("own", &["-t", "ed25519"], "another one");
    home.vault(&own)
        .create("new", &profile(), Vec::new())
        .unwrap();
    assert_eq!(vault.load("new"), Err(StoreError::Locked));
    assert!(vault.is_locked());
    vault
        .unlock(&Secret::new("another one".to_owned()))
        .unwrap();
    vault.load("new").unwrap();
    assert!(text(vault.load("old")).contains("not encrypted for"));

    // One without a passphrase works at once.
    for name in ["own", "own.pub"] {
        fs::remove_file(home.path(name)).unwrap();
    }
    home.ed25519("own");
    home.vault(&own)
        .create("newer", &profile(), Vec::new())
        .unwrap();
    vault.load("newer").unwrap();
}

/// The lock that every writer takes: with it, nothing else may change a name.
#[test]
fn removing_and_changes_through_a_link_wait_for_each_other() {
    let home = Home::new();
    let own = home.ed25519("own");
    let vault = home.vault(&own);
    for name in ["shop", "linked", "old"] {
        vault.create(name, &profile(), Vec::new()).unwrap();
    }
    fs::create_dir(home.path("dotfiles")).unwrap();
    fs::rename(home.file("linked.age"), home.path("dotfiles/linked.age")).unwrap();
    symlink("../../dotfiles/linked.age", home.file("linked.age")).unwrap();
    let [linked, old] = ["linked", "old"].map(|name| vault.read(name).unwrap());

    let lock = fs::File::open(home.path("config/connections")).unwrap();
    lock.lock().unwrap();
    std::thread::scope(|scope| {
        let changes = [
            scope.spawn(|| drop(vault.remove("shop").unwrap())),
            scope.spawn(|| vault.update("linked", &linked).unwrap()),
            scope.spawn(|| drop(vault.rename("old", &old, "new").unwrap())),
        ];
        std::thread::sleep(std::time::Duration::from_millis(300));
        let waiting = changes.each_ref().map(|change| !change.is_finished());
        // Before the check, or a failure would leave them waiting.
        lock.unlock().unwrap();
        assert_eq!(waiting, [true; 3]);
    });
    assert_eq!(vault.names().unwrap(), ["linked", "new"]);
}

/// Whether the disk tells `shop` from `Shop` or not.
#[test]
fn a_name_is_the_one_in_the_folder() {
    let home = Home::new();
    let vault = home.vault(&home.ed25519("own"));
    vault.create("shop", &profile(), Vec::new()).unwrap();
    assert!(!vault.exists("SHOP"));
    for error in [
        text(vault.load("SHOP")),
        text(vault.read("SHOP")),
        text(vault.remove("SHOP")),
    ] {
        assert!(error.contains("no connection named `SHOP`"), "{error}");
    }
    let is_one = home.file("SHOP.age").exists();
    assert_eq!(vault.check_new_name("SHOP", None).is_err(), is_one);
    if is_one {
        let error = text(vault.create("SHOP", &profile(), Vec::new()));
        assert!(
            error.contains("already a connection named `shop`"),
            "{error}"
        );
    }

    let file = vault.read("shop").unwrap();
    vault.rename("shop", &file, "Shop").unwrap();
    assert_eq!(vault.names().unwrap(), ["Shop"]);
    assert_eq!(vault.load("Shop").unwrap(), profile());
    let file = vault.read("Shop").unwrap();
    assert!(text(vault.rename("Shop", &file, "Shop")).contains("already a connection"));

    // The same for a link.
    fs::rename(home.file("Shop.age"), home.path("dotfile")).unwrap();
    symlink(home.path("dotfile"), home.file("Shop.age")).unwrap();
    let file = vault.read("Shop").unwrap();
    assert!(vault.rename("Shop", &file, "shop").unwrap().is_some());
    assert!(home.path("dotfile").exists());
    assert_eq!(vault.names().unwrap(), ["shop"]);
    vault.load("shop").unwrap();
}

#[test]
fn a_reader_that_was_removed_cannot_open_the_new_file() {
    let home = Home::new();
    let [own, server] = ["own", "server"].map(|name| home.ed25519(name));
    let vault = home.vault(&own);
    vault
        .create("shop", &profile(), vec![public(&server)])
        .unwrap();
    let theirs = home.vault(&server);
    assert_eq!(theirs.load("shop").unwrap(), profile());

    let mut file = vault.read("shop").unwrap();
    file.readers.retain(|reader| *reader != public(&server));
    vault.update("shop", &file).unwrap();
    assert!(text(theirs.load("shop")).contains("not encrypted for"));

    // Nobody can lock themselves out.
    file = vault.read("shop").unwrap();
    file.readers = vec![public(&server)];
    assert!(text(vault.update("shop", &file)).contains("could not open it any more"));
    vault.load("shop").unwrap();
}

#[test]
fn a_folder_that_cannot_be_written_keeps_the_old_file() {
    let home = Home::new();
    let vault = home.vault(&home.ed25519("own"));
    vault.create("shop", &profile(), Vec::new()).unwrap();
    let mut file = vault.read("shop").unwrap();
    file.profile.port = Some(1);
    let folder = home.path("config/connections");
    fs::set_permissions(&folder, Permissions::from_mode(0o500)).unwrap();
    let error = text(vault.update("shop", &file));
    fs::set_permissions(&folder, Permissions::from_mode(0o700)).unwrap();
    assert!(error.contains("cannot write it"), "{error}");
    assert_eq!(vault.load("shop").unwrap(), profile());
}

#[test]
fn nothing_that_is_printed_contains_a_secret() {
    let home = Home::new();
    let key = home.key("own", &["-t", "ed25519"], PASSPHRASE);
    let vault = home.vault(&key);
    vault.create("shop", &profile(), Vec::new()).unwrap();
    vault.unlock(&Secret::new(PASSPHRASE.to_owned())).unwrap();
    let file = vault.read("shop").unwrap();
    let printed = format!(
        "{vault:?} {file:?} {file:#?} {:?}",
        vault.own_key().unwrap()
    );
    assert!(printed.contains("db.example.com"));
    for secret in ["hunter2", PASSPHRASE] {
        assert!(!printed.contains(secret), "{printed}");
    }
}
