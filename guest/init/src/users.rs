use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use crate::files;
use crate::spawn::Identity;

pub struct User {
    pub name: String,
    pub identity: Identity,
    pub home: PathBuf,
}

#[derive(Debug, PartialEq, Eq)]
pub struct NoSuchUser(pub String);

/// The user `user` names in the machine at `root`, by its tables read as
/// bytes: a line that is no UTF-8 (a full name in Latin-1) hides no other
/// user. A table that cannot be read is taken as empty.
pub fn find(root: &Path, user: Option<&str>) -> Result<User, NoSuchUser> {
    let passwd = std::fs::read(root.join("etc/passwd")).unwrap_or_default();
    let group = std::fs::read(root.join("etc/group")).unwrap_or_default();
    resolve(&passwd, &group, user)
}

pub fn resolve(passwd: &[u8], group: &[u8], user: Option<&str>) -> Result<User, NoSuchUser> {
    let written = user.unwrap_or("0");
    let user = files::from_tables(passwd, group, written).map_err(NoSuchUser)?;
    Ok(User {
        name: user.name,
        identity: Identity {
            uid: user.uid,
            gid: user.gid,
            groups: user.groups,
        },
        home: PathBuf::from(OsString::from_vec(user.home)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PASSWD: &str = "root:x:0:0:root:/root:/bin/bash\nada:x:1000:1000::/home/ada:/bin/sh\n";
    const GROUP: &str = "root:x:0:\nada:x:1000:\ndocker:x:998:ada\n";

    #[test]
    fn no_user_is_root() {
        let user = resolve(PASSWD.as_bytes(), GROUP.as_bytes(), None).unwrap();
        assert_eq!((user.identity.uid, user.identity.gid), (0, 0));
        assert_eq!(user.home, PathBuf::from("/root"));
    }

    #[test]
    fn a_name_takes_its_ids_home_and_groups() {
        let user = resolve(PASSWD.as_bytes(), GROUP.as_bytes(), Some("ada")).unwrap();
        assert_eq!((user.identity.uid, user.identity.gid), (1000, 1000));
        assert_eq!(user.identity.groups, vec![998, 1000]);
        assert_eq!(user.home, PathBuf::from("/home/ada"));
    }

    #[test]
    fn a_number_and_a_group_are_taken_as_given() {
        let user = resolve(PASSWD.as_bytes(), GROUP.as_bytes(), Some("4242:docker")).unwrap();
        assert_eq!((user.identity.uid, user.identity.gid), (4242, 998));
    }

    #[test]
    fn a_number_the_machine_lacks_is_its_own_group_with_home_at_the_root() {
        let user = resolve(PASSWD.as_bytes(), GROUP.as_bytes(), Some("4242")).unwrap();
        assert_eq!((user.identity.uid, user.identity.gid), (4242, 4242));
        assert_eq!(user.identity.groups, vec![4242]);
        assert_eq!(user.home, PathBuf::from("/"));
        assert_eq!(user.name, "4242");
        let user = resolve(b"", b"", None).unwrap();
        assert_eq!((user.identity.uid, user.home), (0, PathBuf::from("/")));
    }

    #[test]
    fn an_unknown_name_is_no_such_user() {
        assert_eq!(
            resolve(PASSWD.as_bytes(), GROUP.as_bytes(), Some("bob")).err(),
            Some(NoSuchUser("bob".into()))
        );
        assert_eq!(
            resolve(PASSWD.as_bytes(), GROUP.as_bytes(), Some("ada:nobody")).err(),
            Some(NoSuchUser("ada:nobody".into()))
        );
    }
}

#[cfg(test)]
mod not_utf8 {
    use std::path::PathBuf;

    use super::find;

    /// A table with a line that is no UTF-8 (a full name in Latin-1) is read
    /// all the same: its other users are found by name, and root keeps its
    /// home; the user of that line too, by number.
    #[test]
    fn a_line_that_is_no_utf8_hides_no_user() {
        let root = tempfile::tempdir().expect("a directory");
        std::fs::create_dir_all(root.path().join("etc")).expect("etc");
        std::fs::write(
            root.path().join("etc/passwd"),
            b"root:x:0:0:root:/root:/bin/sh\njose:x:1001:1001:Jos\xe9:/home/jose:/bin/sh\nada:x:1000:1000::/home/ada:/bin/sh\n",
        )
        .expect("passwd");
        std::fs::write(
            root.path().join("etc/group"),
            b"root:x:0:\nada:x:1000:\nl\xe9gion:x:998:ada\n",
        )
        .expect("group");
        let ada = find(root.path(), Some("ada")).expect("ada is there");
        assert_eq!((ada.identity.uid, ada.identity.gid), (1000, 1000));
        assert_eq!(ada.home, PathBuf::from("/home/ada"));
        assert_eq!(ada.identity.groups, vec![998, 1000]);
        let root_user = find(root.path(), None).expect("root");
        assert_eq!(root_user.home, PathBuf::from("/root"));
        let jose = find(root.path(), Some("1001")).expect("by number");
        assert_eq!(jose.home, PathBuf::from("/home/jose"));
    }
}
