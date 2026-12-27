use std::fs::{self, Permissions};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{PermissionsExt, symlink};

use crate::common::{MB, Tree, is_root, rows};

#[test]
fn a_new_file_is_new_and_an_old_one_is_not() {
    let tree = Tree::new();
    tree.write("old/a", 3 * MB);
    let since = tree.moment();
    tree.write("new/b", 2 * MB);
    let json = tree.json(&["--since", &since]);
    assert_eq!(rows(&tree, &json["new"]), [("new/b".into(), 2)]);
    assert_eq!(json["new"]["files"], 1);
    assert_eq!(json["changed"]["bytes"], 0);
    assert_eq!(json["basis"], "file_times");
}

#[test]
fn a_byte_added_to_an_old_file_does_not_make_it_new() {
    let tree = Tree::new();
    tree.write("db/data", 5 * MB);
    let since = tree.moment();
    tree.append("db/data", 1);
    let json = tree.json(&["--since", &since]);
    assert_eq!(json["new"]["bytes"], 0);
    assert_eq!(rows(&tree, &json["changed"]), [("db/data".into(), 5)]);
    let text = tree.run(&["--since", &since, "."]).stdout;
    assert!(
        text.contains("Changed files, grew by at most 5.0 MB\n"),
        "{text}"
    );
}

#[test]
fn an_unpacked_file_with_an_old_date_is_new() {
    let tree = Tree::new();
    tree.write("old", 1);
    let since = tree.moment();
    tree.write("first", 1);
    tree.write("package/large", 2 * MB);
    tree.backdate("package/large");
    for name in ["package/a", "package/b"] {
        tree.write(name, 500_000);
        tree.backdate(name);
    }
    let json = tree.json(&["--since", &since]);
    assert_eq!(rows(&tree, &json["new"]), [("package".into(), 3)]);
    assert_eq!(
        (&json["changed"]["files"], &json["unclear"]["files"]),
        (&0.into(), &0.into())
    );
}

#[test]
fn a_file_with_only_a_new_name_is_counted_as_unclear() {
    let tree = Tree::new();
    tree.write("a/large", 2 * MB);
    tree.write("a/small", 1000);
    tree.write("last", 1);
    let since = tree.moment();
    fs::rename(tree.path("a/large"), tree.path("large")).unwrap();
    fs::set_permissions(tree.path("a/small"), Permissions::from_mode(0o600)).unwrap();
    let json = tree.json(&["--since", &since]);
    let files = |part: &str| json[part]["files"].as_u64().unwrap();
    assert_eq!(
        (files("new"), files("changed"), files("unclear")),
        (0, 0, 2)
    );
}

#[test]
fn growth_behind_an_old_date_is_at_most_and_never_nothing() {
    let tree = Tree::new();
    tree.write("vm/image", 1000);
    tree.backdate("vm/image");
    tree.write("last", 1);
    let since = tree.moment();
    tree.append("vm/image", 5 * MB);
    tree.backdate("vm/image");
    let json = tree.json(&["--since", &since]);
    assert_eq!(rows(&tree, &json["unclear"]), [("vm/image".into(), 5)]);
    let text = tree.run(&["--no-save", "--since", &since, "."]).stdout;
    let title = "Changed, or only renamed or given other permissions, grew by at most 5.0 MB\n";
    assert!(text.contains(title), "{text}");
    let path = tree.path("vm/image");
    assert!(
        text.contains(&format!("  1 file  {}\n", path.display())),
        "{text}"
    );
}

#[test]
fn says_that_what_moved_here_is_not_known() {
    let tree = Tree::new();
    tree.write("other/directory/large", 5 * MB);
    tree.write("here/a", 1);
    let since = tree.moment();
    fs::rename(tree.path("other/directory"), tree.path("here/directory")).unwrap();
    let here = tree.path("here");
    let run = tree.run(&["--no-save", "--since", &since, here.to_str().unwrap()]);
    let sentence = "What was deleted, or moved here from elsewhere on the disk, is not\nknown.\n";
    assert!(run.stdout.contains(sentence), "{}", run.stdout);
}

#[test]
fn the_sum_is_that_of_du() {
    let tree = Tree::new();
    fs::remove_dir(tree.root()).unwrap();
    let since = tree.moment();
    fs::create_dir(tree.root()).unwrap();
    tree.write("a/large", 2 * MB);
    for (index, bytes) in [0, 1, 4096, 5000, 70_000, 999_999, MB]
        .into_iter()
        .enumerate()
    {
        tree.write(format!("a/b/{index}"), bytes);
    }
    fs::hard_link(tree.path("a/large"), tree.path("a/b/same")).unwrap();
    fs::hard_link(tree.path("a/b/4"), tree.path("same")).unwrap();
    symlink("nowhere", tree.path("symbolic")).unwrap();
    symlink("a", tree.path("directory")).unwrap();
    tree.sparse("sparse", 10_000_000_000);
    let json = tree.json(&["--since", &since]);
    assert_eq!(json["new"]["bytes"].as_u64().unwrap() / 1024, tree.du());
    assert_eq!(json["new"]["files"], 11);
}

#[test]
fn a_directory_without_permission_is_named() {
    if is_root() {
        return;
    }
    let tree = Tree::new();
    tree.write("open/a", 1000);
    for name in ["1", "2", "3", "4"] {
        fs::create_dir(tree.path(name)).unwrap();
        fs::set_permissions(tree.path(name), Permissions::from_mode(0o000)).unwrap();
    }
    let run = tree.run(&["--verbose", "."]);
    for name in ["1", "2", "3", "4"] {
        fs::set_permissions(tree.path(name), Permissions::from_mode(0o700)).unwrap();
    }
    assert_eq!(run.code, Some(3));
    let root = tree.root();
    let root = root.display();
    let named = format!("Could not read 4 directories: {root}/1, {root}/2, {root}/3 and 1 more\n");
    assert!(run.stdout.contains(&named), "{}", run.stdout);
    let reason = format!("diskgrew: cannot read {root}/4: Permission denied (os error 13)\n");
    assert!(run.stderr.contains(&reason), "{}", run.stderr);
}

#[test]
fn a_directory_that_can_be_listed_and_not_entered_is_named() {
    if is_root() || cfg!(target_os = "macos") {
        return;
    }
    let tree = Tree::new();
    tree.write("half/a", 1000);
    fs::set_permissions(tree.path("half"), Permissions::from_mode(0o400)).unwrap();
    let run = tree.run(&["."]);
    fs::set_permissions(tree.path("half"), Permissions::from_mode(0o700)).unwrap();
    assert_eq!(run.code, Some(3), "{}", run.stdout);
    assert!(run.stdout.contains("Could not read 1 directory: "));
}

#[test]
fn a_name_cannot_control_the_terminal_or_make_a_line() {
    let tree = Tree::new();
    let since = tree.moment();
    tree.write("a\n+9.0 GB  /etc\x1b[31m\u{202e}", 2 * MB);
    let run = tree.run(&["--since", &since, "."]);
    let name = "/a\\n+9.0 GB  /etc\\u{1b}[31m\\u{202e}\n";
    assert!(run.stdout.contains(name), "{}", run.stdout);
}

#[test]
fn a_name_that_is_not_text_is_exact_in_json() {
    let tree = Tree::new();
    let since = tree.moment();
    let name = std::ffi::OsStr::from_bytes(b"b\xff");
    if fs::write(tree.path(name), vec![1; 2 * MB]).is_err() {
        // APFS takes only names that are text.
        return;
    }
    let json = tree.json(&["--since", &since]);
    let row = &json["new"]["rows"][0];
    assert!(
        row["path_hex"].as_str().unwrap().ends_with("2f62ff"),
        "{row}"
    );
}

#[test]
fn reads_below_a_path_that_is_longer_than_a_path_can_be() {
    let tree = Tree::new();
    let since = tree.moment();
    let name = "n".repeat(200);
    let mut directory = fs::File::open(tree.root()).unwrap();
    for _ in 0..30 {
        rustix::fs::mkdirat(&directory, &name, 0o700.into()).unwrap();
        let flags = rustix::fs::OFlags::RDONLY;
        directory = rustix::fs::openat(&directory, &name, flags, 0.into())
            .unwrap()
            .into();
    }
    let flags = rustix::fs::OFlags::CREATE | rustix::fs::OFlags::RDWR;
    let file = rustix::fs::openat(&directory, "deep", flags, 0o600.into()).unwrap();
    std::io::Write::write_all(&mut fs::File::from(file), &vec![1; 2 * MB]).unwrap();
    let json = tree.json(&["--since", &since]);
    let path = json["new"]["rows"][0]["path"].as_str().unwrap();
    assert!(path.ends_with("/deep") && path.len() > 6000, "{path}");
}

#[test]
fn limits_the_rows_and_their_depth() {
    let tree = Tree::new();
    let since = tree.moment();
    tree.write("home/anna/a", 3 * MB);
    tree.write("home/bob/b", 2 * MB);
    tree.write("srv/c", MB);
    let shown = |arguments: &[&str]| {
        let json = tree.json(&[&["--since", &since], arguments].concat());
        rows(&tree, &json["new"])
    };
    let row = |path: &str, size| (path.to_owned(), size);
    assert_eq!(
        shown(&[]),
        [row("home/anna/a", 3), row("home/bob/b", 2), row("srv/c", 1)]
    );
    assert_eq!(shown(&["--depth", "1"]), [row("home", 5), row("srv", 1)]);
    assert_eq!(shown(&["--rows", "1"]), [row("", 6)]);
}

#[test]
fn everything_adds_up_with_many_directories() {
    let tree = Tree::new();
    let since = tree.moment();
    for index in 0..300 {
        tree.write(format!("{}/{index}/file", index % 7), 100 + index);
    }
    let new = &tree.json(&["--since", &since])["new"];
    let rows = new["rows"].as_array().unwrap().iter();
    let shown: u64 = rows.map(|row| row["bytes"].as_u64().unwrap()).sum();
    assert_eq!(
        shown + new["elsewhere"]["bytes"].as_u64().unwrap(),
        new["bytes"].as_u64().unwrap()
    );
    assert_eq!(new["files"], 300);
}

#[test]
#[cfg(target_os = "macos")]
fn tells_how_much_of_a_new_file_is_shared() {
    let tree = Tree::new();
    tree.write("a", 5 * MB);
    let since = tree.moment();
    fs::copy(tree.path("a"), tree.path("copy")).unwrap();
    // Nothing certainly new came before it, so it is new or changed.
    let json = tree.json(&["--since", &since]);
    assert_eq!(rows(&tree, &json["changed"]), [("copy".into(), 5)]);
    assert_eq!(json["shared"], json["changed"]["rows"][0]["bytes"]);
    let since = tree.moment();
    tree.write("first", 1);
    fs::copy(tree.path("a"), tree.path("again")).unwrap();
    let json = tree.json(&["--since", &since]);
    assert_eq!(rows(&tree, &json["new"]), [("again".into(), 5)]);
    assert_eq!(json["shared"], json["new"]["rows"][0]["bytes"]);
    let text = tree.run(&["--no-save", "--since", &since, "."]).stdout;
    let line =
        "\nOf the new and changed files, 5.0 MB is shared with other files and may take nothing\n";
    assert!(text.contains(line), "{text}");
}
