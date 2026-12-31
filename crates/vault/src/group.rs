//! Whether a group has only its owner in it. Most Linux distributions give each user such a group
//! and let new files be writable for it (umask 002), which then means nothing. OpenSSH on Debian
//! and Ubuntu looks at its own files in the same way.

use std::fs;

/// What is unclear counts as somebody else.
pub fn is_private(group: u32, user: u32) -> bool {
    // On macOS every user is in the group `staff`, and the list of users is in no file.
    cfg!(target_os = "linux")
        && match (
            fs::read_to_string("/etc/passwd"),
            fs::read_to_string("/etc/group"),
        ) {
            (Ok(users), Ok(groups)) => has_only(group, user, &users, &groups),
            _ => false,
        }
}

/// `users` and `groups` are the texts of `/etc/passwd` and `/etc/group`. Groups of a directory
/// service such as LDAP aren't there, and nobody can tell who else is in one.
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

    #[cfg(target_os = "macos")]
    #[test]
    fn no_group_is_private_on_macos() {
        // SAFETY: neither has preconditions.
        let (group, user) = unsafe { (libc::getegid(), libc::geteuid()) };
        assert!(!is_private(group, user));
    }
}
