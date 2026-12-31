//! Reads the files in which DataGrip and the other programs of JetBrains keep their data
//! sources. It only reads what a folder holds that the user has named, and follows nothing that
//! a file points to. The files can come from a repository that somebody else has written, so
//! everything in them is only a claim, and no error quotes them.
//!
//! What is where, learned from the importers of dbento and DBeaver:
//!
//! - `dataSources.xml`: each source with its name, `jdbc-url`, `driver-ref` and `read-only`.
//! - `dataSources.local.xml`: the user name, `ssh-properties` and `ssl-config` of each.
//! - `sshConfigs.xml`: the SSH servers, in a project or in the settings of the program.
//! - `databaseColors.xml` and `workspace.xml`: the colors of the sources.
//!
//! Passwords are in none of them: they are in the Keychain or a KeePass file, which Querent
//! never opens.

use std::{
    collections::HashMap,
    fs::{self, OpenOptions},
    io::{self, Read},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

use roxmltree::{Document, Node, ParsingOptions};

use crate::terminal::{printable, set_apart};

/// Real files have some kilobytes, and `workspace.xml` some more.
const MAX_FILE: u64 = 8 * 1024 * 1024;
const MAX_NODES: u32 = 500_000;
const MAX_SOURCES: usize = 500;
/// Folders in `projects` of the settings.
const MAX_PROJECTS: usize = 500;
/// Projects that the settings list elsewhere, which are named to the user.
const MAX_ELSEWHERE: usize = 20;

/// A data source as the files describe it.
#[derive(Debug, Default)]
pub struct Source {
    pub name: String,
    pub driver: Option<String>,
    pub url: Option<String>,
    pub read_only: bool,
    pub user: Option<String>,
    pub properties: Vec<(String, String)>,
    pub ssh: Option<SshUse>,
    pub ssl: Option<Ssl>,
    pub color: Option<String>,
    /// The folder in the tree of DataGrip that holds it.
    pub group: Option<String>,
    /// How DataGrip signs in, when not with user and password.
    pub sign_in: Option<String>,
    /// The setting with which DataGrip makes a way to the server itself, such as into a
    /// Kubernetes cluster.
    pub forwarded_by: Option<String>,
    /// The folder of the project, which relative paths and `$PROJECT_DIR$` mean.
    pub project: PathBuf,
    /// Which of the folders of XML files it is from, see [`Found::folders`].
    pub folder: usize,
}

#[derive(Debug, Default)]
pub struct SshUse {
    pub is_on: bool,
    /// An entry of `sshConfigs.xml`.
    pub config: Option<String>,
    /// Older versions write the server here instead.
    pub server: Option<SshConfig>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SshConfig {
    pub host: String,
    pub port: Option<String>,
    pub user: Option<String>,
    /// `PASSWORD`, `KEY_PAIR` or `OPEN_SSH`.
    pub auth: Option<String>,
    pub key_file: Option<String>,
    pub has_proxy: bool,
}

#[derive(Debug, Default)]
pub struct Ssl {
    pub is_on: bool,
    pub mode: Option<String>,
    pub ca_file: Option<String>,
    pub has_client_certificate: bool,
}

#[derive(Debug, Default)]
pub struct Found {
    pub sources: Vec<Source>,
    /// What each folder of XML files holds apart from its sources. Ids are only unique within
    /// one: a copied project keeps them.
    pub folders: Vec<FolderContent>,
    /// What couldn't be read, with the reason.
    pub problems: Vec<String>,
    /// Projects that the settings of DataGrip list outside of the named folders.
    pub elsewhere: Vec<String>,
}

#[derive(Debug, Default)]
pub struct FolderContent {
    pub path: PathBuf,
    /// The SSH servers by their ids.
    pub ssh: HashMap<String, SshConfig>,
}

/// A folder of XML files, with the folder that nothing in it may lead out of.
struct Folder {
    files: PathBuf,
    project: PathBuf,
    named: PathBuf,
}

impl Folder {
    /// The folder `files` of the project at `project`, which the path to it names without
    /// following links.
    fn new(files: &Path, project: &Path) -> Result<Self, String> {
        let real = |path: &Path| {
            fs::canonicalize(path)
                .map_err(|error| format!("cannot open this path: {error}\n{}", shown(path)))
        };
        Ok(Self {
            files: files.to_path_buf(),
            project: real(project)?,
            named: real(project)?,
        })
    }
}

/// Where the files usually are.
pub const WHERE: &str = "\
Name the folder of a project, which holds `.idea/dataSources.xml`, or the folder with the \
settings of DataGrip itself. Querent only reads what you name.

DataGrip keeps its own projects, one of them called `default` or `untitled`, below its \
settings folder, which usually is:
  macOS  ~/Library/Application Support/JetBrains/DataGrip<version>
  Linux  ~/.config/JetBrains/DataGrip<version>

In DataGrip, `Help | Edit Custom Properties` and `File | Manage IDE Settings` show paths. A \
project that you have opened is a folder of your own.

SSH servers are often only in the settings folder, also when the data sources are in a \
project. Then name both:
  querent connection import datagrip ~/work/shop ~/Library/Application\\ Support/JetBrains/DataGrip2026.2";

pub fn read(paths: &[PathBuf]) -> Result<Found, String> {
    let mut found = Found::default();
    let mut folders = Vec::new();
    for path in paths {
        match locate(path) {
            Ok(located) => folders.extend(located),
            Err(problem) => found.problems.push(problem),
        }
    }
    for folder in &folders {
        // A folder is taken whole or not at all: without its local file a source could look as
        // if it needed no SSH server.
        match read_folder(folder, found.folders.len()) {
            Ok((sources, content)) => {
                found.sources.extend(sources);
                found.folders.push(content);
            }
            Err(problem) => found.problems.push(problem),
        }
        if found.sources.len() > MAX_SOURCES {
            return Err(format!("there are more than {MAX_SOURCES} data sources"));
        }
    }
    found.elsewhere = elsewhere(&folders);
    if found.folders.is_empty() {
        return Err(found.problems.join("\n"));
    }
    Ok(found)
}

fn read_folder(folder: &Folder, number: usize) -> Result<(Vec<Source>, FolderContent), String> {
    let mut content = FolderContent {
        path: folder.files.clone(),
        ..FolderContent::default()
    };
    let mut order: Vec<String> = Vec::new();
    let mut sources: HashMap<String, Source> = HashMap::new();
    let mut colors = HashMap::new();
    // The shared file first: what the local one says goes before it.
    for file in [
        "dataSources.xml",
        "dataSources.local.xml",
        "sshConfigs.xml",
        "databaseColors.xml",
        "workspace.xml",
    ] {
        let Some(text) = text_of(folder, file)? else {
            continue;
        };
        let document = parse(&folder.files.join(file), &text)?;
        for node in document.descendants().filter(Node::is_element) {
            match node.tag_name().name() {
                "data-source" if file.starts_with("dataSources") => {
                    let Some(uuid) = node.attribute("uuid").filter(|id| !id.is_empty()) else {
                        continue;
                    };
                    if !sources.contains_key(uuid) {
                        if order.len() == MAX_SOURCES {
                            return Err(format!("there are more than {MAX_SOURCES} sources"));
                        }
                        order.push(uuid.to_owned());
                    }
                    let source = sources.entry(uuid.to_owned()).or_insert_with(|| Source {
                        project: folder.project.clone(),
                        folder: number,
                        ..Source::default()
                    });
                    read_source(source, node);
                }
                "sshConfig" => {
                    if let Some(id) = node.attribute("id").filter(|id| !id.is_empty()) {
                        content
                            .ssh
                            .entry(id.to_owned())
                            .or_insert_with(|| ssh_config(node));
                    }
                }
                "component"
                    if matches!(
                        node.attribute("name"),
                        Some("DatabaseColorSettings" | "DatabaseLocalColorSettings")
                    ) =>
                {
                    for entry in node.descendants().filter(|n| n.has_tag_name("entry")) {
                        if let (Some(key), Some(value)) =
                            (entry.attribute("key"), entry.attribute("value"))
                            && !value.is_empty()
                        {
                            colors.insert(key.to_owned(), value.to_owned());
                        }
                    }
                }
                _ => {}
            }
        }
    }
    let sources = order.iter().filter_map(|uuid| {
        let mut source = sources.remove(uuid)?;
        source.color = colors.get(uuid).cloned();
        // An entry that only the local file has says nothing about where to connect.
        (source.url.is_some() || source.driver.is_some()).then_some(source)
    });
    Ok((sources.collect(), content))
}

/// The projects that `recentProjects.xml` of the settings lists outside of what has been named.
/// Only their names are taken: nothing is looked at there.
fn elsewhere(folders: &[Folder]) -> Vec<String> {
    let home = std::env::var("HOME").unwrap_or_default();
    let mut elsewhere: Vec<String> = Vec::new();
    for folder in folders.iter().filter(|folder| {
        folder
            .files
            .file_name()
            .is_some_and(|name| name == "options")
    }) {
        let Ok(Some(text)) = text_of(folder, "recentProjects.xml") else {
            continue;
        };
        let Ok(document) = parse(&folder.files.join("recentProjects.xml"), &text) else {
            continue;
        };
        let listed = document
            .descendants()
            .filter_map(|node| match node.tag_name().name() {
                "entry" => node.attribute("key"),
                "option" if node.attribute("name") == Some("lastOpenedProject") => {
                    node.attribute("value")
                }
                _ => None,
            });
        for path in listed {
            let path = path.replace("$USER_HOME$", &home);
            let is_named = folders
                .iter()
                .any(|folder| Path::new(&path).starts_with(&folder.named));
            if path.starts_with('/')
                && !is_named
                && !elsewhere.contains(&path)
                && elsewhere.len() < MAX_ELSEWHERE
            {
                elsewhere.push(path);
            }
        }
    }
    elsewhere
}

/// The folders of XML files below a path that the user has named. A link counts as what it is
/// named, never as what it leads to: a repository could otherwise lead anywhere.
fn locate(path: &Path) -> Result<Vec<Folder>, String> {
    let named = std::path::absolute(path)
        .map_err(|error| format!("cannot open this path: {error}\n{}", shown(path)))?;
    let shown = shown(path);
    let metadata =
        fs::metadata(&named).map_err(|error| format!("cannot open this path: {error}\n{shown}"))?;
    if !metadata.is_dir() {
        if fs::symlink_metadata(&named).is_ok_and(|found| found.is_symlink()) {
            return Err(format!(
                "this is a link to a file, so Querent doesn't read it. Name the file or the \
                 folder of the project itself:\n{shown}"
            ));
        }
        if named
            .file_name()
            .is_none_or(|name| name != "dataSources.xml")
        {
            return Err(format!(
                "this file is not a `dataSources.xml`. Name that file or the folder of the \
                 project:\n{shown}"
            ));
        }
        let files = named.parent().unwrap_or(&named);
        return Ok(vec![Folder::new(files, project_of(files))?]);
    }
    let has_sources = |folder: &Path| folder.join("dataSources.xml").exists();
    if has_sources(&named.join(".idea")) {
        return Ok(vec![Folder::new(&named.join(".idea"), &named)?]);
    }
    if has_sources(&named) {
        return Ok(vec![Folder::new(&named, project_of(&named))?]);
    }
    // The settings of the program: its own data sources, and the projects that it keeps there.
    let is_settings = named.join("options").is_dir() || named.join("projects").is_dir();
    let mut folders = Vec::new();
    let options = named.join("options");
    if options.is_dir() {
        folders.push(Folder::new(&options, &named)?);
    }
    // Else a folder that holds projects, as `~/DataGripProjects` does.
    let parent = if is_settings {
        named.join("projects")
    } else {
        named.clone()
    };
    let mut projects: Vec<PathBuf> = fs::read_dir(parent)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .take(MAX_PROJECTS)
        .collect();
    projects.sort();
    let real = fs::canonicalize(&named)
        .map_err(|error| format!("cannot open this path: {error}\n{shown}"))?;
    for project in projects {
        let files = [project.join(".idea"), project.clone()]
            .into_iter()
            .find(|files| has_sources(files));
        let Some(files) = files else {
            continue;
        };
        let folder = Folder::new(&files, &project)?;
        // A link in the named folder that leads out of it.
        if folder.named.starts_with(&real) {
            folders.push(folder);
        }
    }
    let has_any = folders
        .iter()
        .any(|folder| has_sources(&folder.files) || folder.files.join("sshConfigs.xml").exists());
    if !has_any {
        return Err(format!(
            "there are no data sources in this folder. Querent looks for \
             `.idea/dataSources.xml`, `dataSources.xml`, `options/dataSources.xml`, \
             `projects/*/.idea/dataSources.xml` and `*/.idea/dataSources.xml`:\n{shown}"
        ));
    }
    Ok(folders)
}

/// A path for an error. Its names are a stranger's where the folder is a repository.
fn shown(path: &Path) -> String {
    set_apart(&printable(&path.display().to_string()))
}

/// The project that a folder of XML files belongs to.
fn project_of(files: &Path) -> &Path {
    match files.parent() {
        Some(parent) if files.file_name().is_some_and(|name| name == ".idea") => parent,
        _ => files,
    }
}

/// The content of a file, or `None` when there is none.
fn text_of(folder: &Folder, name: &str) -> Result<Option<String>, String> {
    let path = folder.files.join(name);
    let shown = shown(&path);
    let failed = |error: io::Error| format!("cannot read this file: {error}\n{shown}");
    let real = match fs::canonicalize(&path) {
        Ok(real) => real,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(failed(error)),
    };
    // A link in a repository could lead anywhere, such as to a key.
    if !real.starts_with(&folder.named) {
        return Err(format!(
            "this file is a link to one outside of the folder that you have named, so Querent \
             doesn't read it:\n{shown}"
        ));
    }
    let mut bytes = Vec::new();
    open_file(&real)
        .map_err(failed)?
        .ok_or_else(|| format!("this is not a file:\n{shown}"))?
        .take(MAX_FILE + 1)
        .read_to_end(&mut bytes)
        .map_err(failed)?;
    if bytes.len() as u64 > MAX_FILE {
        return Err(format!("this file is larger than 8 MB:\n{shown}"));
    }
    let text =
        String::from_utf8(bytes).map_err(|_| format!("this file is not UTF-8 text:\n{shown}"))?;
    Ok(Some(
        text.strip_prefix('\u{feff}').unwrap_or(&text).to_owned(),
    ))
}

/// Opens a file, or `None` for anything else. Without blocking, and then looking at what was
/// opened: something could put a pipe in place of the file at any moment, which would otherwise
/// stop the program until somebody writes into it.
fn open_file(path: &Path) -> io::Result<Option<fs::File>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    Ok(file.metadata()?.is_file().then_some(file))
}

/// The error names the line and nothing from it: the file can hold passwords of other programs.
fn parse<'a>(path: &Path, text: &'a str) -> Result<Document<'a>, String> {
    // No DTD, so no entity can grow a small file into a huge one.
    let options = ParsingOptions {
        nodes_limit: MAX_NODES,
        ..ParsingOptions::default()
    };
    Document::parse_with_options(text, options).map_err(|error| {
        format!(
            "this file is not XML that Querent reads, at line {}:\n{}",
            error.pos().row,
            shown(path)
        )
    })
}

fn child<'a, 'i>(node: Node<'a, 'i>, tag: &str) -> Option<Node<'a, 'i>> {
    node.children().find(|child| child.has_tag_name(tag))
}

/// The text of a child, without the blanks around it.
fn text(node: Node<'_, '_>, tag: &str) -> Option<String> {
    let text = child(node, tag)?.text()?.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

fn read_source(source: &mut Source, node: Node<'_, '_>) {
    let set = |value: &mut Option<String>, tag| {
        if let Some(found) = text(node, tag) {
            *value = Some(found);
        }
    };
    set(&mut source.driver, "driver-ref");
    set(&mut source.url, "jdbc-url");
    set(&mut source.user, "user-name");
    // The shared file names it; the local one may still have an old name.
    if let Some(name) = node.attribute("name").filter(|_| source.name.is_empty()) {
        name.clone_into(&mut source.name);
    }
    source.read_only |= node.attribute("read-only") == Some("true");
    let group = node
        .attribute("group-name")
        .or_else(|| node.attribute("group"));
    if let Some(group) = group {
        group.clone_into(source.group.get_or_insert_default());
    }
    set(&mut source.sign_in, "auth-provider");
    // Such as `com.intellij.clouds.kubernetes.db.enabled`.
    let forwarding = child(node, "jdbc-additional-properties").and_then(|properties| {
        properties.children().find_map(|property| {
            let name = property.attribute("name")?;
            let is_on = property.attribute("value") == Some("true");
            (is_on && name.starts_with("com.intellij.clouds.") && name.ends_with(".enabled"))
                .then(|| name.to_owned())
        })
    });
    source.forwarded_by = forwarding.or(source.forwarded_by.take());
    if let Some(properties) = child(node, "driver-properties") {
        let pairs = properties
            .children()
            .filter(|child| child.has_tag_name("property"))
            .filter_map(|property| {
                let name = property.attribute("name")?.to_owned();
                Some((
                    name,
                    property.attribute("value").unwrap_or_default().to_owned(),
                ))
            });
        source.properties.extend(pairs);
    }
    let is_on = |node: Node<'_, '_>| text(node, "enabled").is_some_and(|value| value == "true");
    if let Some(ssh) = child(node, "ssh-properties") {
        let server = text(ssh, "proxy-host").map(|host| SshConfig {
            host,
            port: text(ssh, "proxy-port").or_else(|| text(ssh, "port")),
            user: text(ssh, "user"),
            auth: text(ssh, "auth-type"),
            key_file: text(ssh, "private-key-path"),
            has_proxy: false,
        });
        source.ssh = Some(SshUse {
            is_on: is_on(ssh),
            config: text(ssh, "ssh-config-id"),
            server,
        });
    }
    if let Some(ssl) = child(node, "ssl-config") {
        source.ssl = Some(Ssl {
            is_on: is_on(ssl),
            mode: text(ssl, "mode"),
            ca_file: text(ssl, "ca-cert"),
            has_client_certificate: text(ssl, "client-cert").is_some()
                || text(ssl, "client-key").is_some(),
        });
    }
}

fn ssh_config(node: Node<'_, '_>) -> SshConfig {
    let attribute = |name| {
        node.attribute(name)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned)
    };
    SshConfig {
        host: attribute("host").unwrap_or_default(),
        port: attribute("port"),
        user: attribute("username"),
        auth: attribute("authType"),
        key_file: attribute("keyPath"),
        has_proxy: has_proxy(node.attribute("connectionConfig").unwrap_or_default()),
    }
}

/// Newer versions keep a proxy in a text of JSON: `"proxyHost":"..."`.
fn has_proxy(config: &str) -> bool {
    config.split("\"proxyHost\"").skip(1).any(|after| {
        let value = after
            .trim_start()
            .strip_prefix(':')
            .unwrap_or(after)
            .trim_start();
        !(value.starts_with("\"\"") || value.starts_with("null"))
    })
}

#[cfg(test)]
mod tests {
    use std::{ffi::CString, os::unix::ffi::OsStrExt, sync::mpsc, thread, time::Duration};

    use super::*;

    /// As when a pipe takes the place of a file between the check and the opening.
    #[test]
    fn opening_a_pipe_does_not_block() {
        let folder = tempfile::tempdir().unwrap();
        let pipe = folder.path().join("dataSources.xml");
        let path = CString::new(pipe.as_os_str().as_bytes()).unwrap();
        // SAFETY: the path ends with a zero and is only read.
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
        let (send, receive) = mpsc::channel();
        thread::spawn(move || send.send(open_file(&pipe).map(|file| file.is_some())));
        let opened = receive.recv_timeout(Duration::from_secs(5));
        assert!(matches!(opened, Ok(Ok(false))), "{opened:?}");
    }
}
