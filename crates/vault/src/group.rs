//! Whether a group has only its owner in it. Most Linux distributions give each user such a group
//! and let new files be writable for it (umask 002), which then means nothing. OpenSSH on Debian
//! and Ubuntu looks at its own files in the same way.

use std::{
    ffi::{CStr, c_char},
    fs,
};

/// What is unclear counts as somebody else.
pub fn is_private(group: u32, user: u32) -> bool {
    // On macOS every user is in the group `staff`, and the list of users is in no file.
    cfg!(target_os = "linux")
        && match (
            fs::read_to_string("/etc/passwd"),
            fs::read_to_string("/etc/group"),
        ) {
            (Ok(users), Ok(groups)) => {
                let system = known_to_system(group);
                both_have_only(group, user, &users, &groups, system.as_deref())
            }
            _ => false,
        }
}

/// The files and the system have to agree.
fn both_have_only(group: u32, user: u32, users: &str, groups: &str, system: Option<&str>) -> bool {
    has_only(group, user, users, groups)
        && system.is_some_and(|line| has_only(group, user, users, line))
}

/// The group as a line of `/etc/group`, but from the system, which also asks a directory service
/// such as LDAP: that can add members to a group of the files. A program with musl reads only
/// the file. Users whose main group this is, but only in the directory, stay unknown.
fn known_to_system(group: u32) -> Option<String> {
    let mut buffer = vec![0_u8; 4096];
    loop {
        let mut entry = std::mem::MaybeUninit::<libc::group>::uninit();
        let mut found = std::ptr::null_mut();
        // SAFETY: all pointers are valid, and the buffer has the length that is given.
        let result = unsafe {
            libc::getgrgid_r(
                group,
                entry.as_mut_ptr(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                &mut found,
            )
        };
        if result == libc::ERANGE && buffer.len() < 1024 * 1024 {
            buffer.resize(buffer.len() * 4, 0);
            continue;
        }
        if result != 0 || found.is_null() {
            return None;
        }
        // SAFETY: the call has worked, so `found` points to the filled entry. Its texts end with a
        // zero byte and its list of members with a null pointer, all of them in the buffer.
        return unsafe {
            let text = |start: *const c_char| CStr::from_ptr(start).to_str().ok();
            let mut line = format!("{}:x:{group}:", text((*found).gr_name)?);
            let mut member = (*found).gr_mem;
            // macOS doesn't align the list.
            while !member.read_unaligned().is_null() {
                line += text(member.read_unaligned())?;
                line.push(',');
                member = member.add(1);
            }
            Some(line)
        };
    }
}

/// `users` and `groups` are the texts of `/etc/passwd` and `/etc/group`.
fn has_only(group: u32, user: u32, users: &str, groups: &str) -> bool {
    let id = |field: Option<&&str>| field.and_then(|field| field.parse::<u32>().ok());
    // name:password:id:group:...
    let users: Vec<Vec<&str>> = users
        .lines()
        .map(|line| line.split(':').collect())
        .collect();
    let mut in_group = users.iter().filter(|user| id(user.get(3)) == Some(group));
    let (Some(own), None) = (in_group.next(), in_group.next()) else {
        return false;
    };
    // name:password:id:members
    let groups = groups
        .lines()
        .map(|line| line.split(':').collect::<Vec<_>>());
    let entries: Vec<_> = groups
        .filter(|entry| id(entry.get(2)) == Some(group))
        .collect();
    let [entry] = &entries[..] else {
        return false;
    };
    let members = entry.get(3).copied().unwrap_or_default();
    id(own.get(2)) == Some(user)
        // A group that is meant to be shared has another name.
        && entry[0] == own[0]
        && members.split(',').all(|member| member.is_empty() || member == own[0])
}

#[cfg(test)]
mod tests {
    use super::*;

    const USERS: &str = "root:x:0:0:root:/root:/bin/sh\nada:x:1000:1000:,,,:/home/ada:/bin/zsh\n\
                         bob:x:1001:100::/home/bob:/bin/sh\neve:x:1002:100::/:/bin/sh\n";
    const GROUPS: &str = "root:x:0:\nusers:x:100:\nada:x:1000:\nteam:x:2000:ada,bob\n";

    #[test]
    fn only_a_group_with_nobody_else_is_private() {
        assert!(has_only(1000, 1000, USERS, GROUPS));
        assert!(
            !has_only(100, 1001, USERS, GROUPS),
            "it is the group of two"
        );
        assert!(!has_only(2000, 1000, USERS, GROUPS), "others are members");
        assert!(
            !has_only(1000, 1001, USERS, GROUPS),
            "it is somebody else's"
        );
        assert!(!has_only(3000, 1000, USERS, GROUPS), "nobody knows it");
        let own = |line: &str| has_only(1000, 1000, USERS, &format!("{line}\n"));
        assert!(own("ada:x:1000:ada"));
        assert!(!own("ada:x:1000:bob"));
        assert!(!own("team:x:1000:"));
        assert!(!own("ada:x:1000:\nteam:x:1000:bob"));
        assert!(!own("ada"));
        let more = format!("{USERS}mallory:x:1003:1000::/:/bin/sh\n");
        assert!(!has_only(1000, 1000, &more, GROUPS));
        assert!(!has_only(1000, 1000, "", ""));
    }

    #[test]
    fn a_member_that_only_a_directory_service_knows_counts() {
        let private = |system| both_have_only(1000, 1000, USERS, GROUPS, system);
        assert!(private(Some("ada:x:1000:")));
        assert!(private(Some("ada:x:1000:ada,")));
        assert!(!private(Some("ada:x:1000:ada,zoe,")));
        assert!(!private(None));
    }

    #[test]
    fn the_system_names_the_members_of_a_group() {
        // `daemon` has members on macOS, and at least a name everywhere.
        let line = known_to_system(1).unwrap();
        assert!(line.starts_with("daemon:x:1:"), "{line}");
        if cfg!(target_os = "macos") {
            assert!(line.contains("root,"), "{line}");
        }
        assert_eq!(known_to_system(3_999_999_999), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn no_group_is_private_on_macos() {
        // SAFETY: neither has preconditions.
        let (group, user) = unsafe { (libc::getegid(), libc::geteuid()) };
        assert!(!is_private(group, user));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_group_of_root_is_not_private_to_anybody_else() {
        // SAFETY: has no preconditions.
        let user = unsafe { libc::geteuid() };
        assert_ne!(user, 0, "don't run the tests as root");
        assert!(!is_private(0, user));
        assert!(!is_private(3_999_999_999, user));
    }
}
