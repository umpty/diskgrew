use std::fs::{self, Permissions};
use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Stdio;

use serde_json::Value;

use crate::common::{MB, Tree, is_root, rows};

/// The part of each path below the examined directory.
fn below(tree: &Tree, path: &Value) -> String {
    let path = Path::new(path.as_str().unwrap()).strip_prefix(tree.root());
    path.unwrap().to_str().unwrap().to_owned()
}

#[test]
fn the_second_run_compares_with_the_first() {
    let tree = Tree::new();
    tree.write("log/debug", 2 * MB);
    tree.write("old/a", 3 * MB);
    tree.write("data/large", 4 * MB);
    let first = tree.run(&["."]);
    assert_eq!(first.code, Some(0));
    assert!(
        first.stderr.starts_with("diskgrew: saved a snapshot of "),
        "{}",
        first.stderr
    );
    tree.append("log/debug", 5 * MB + 100_000);
    tree.write("new/b", 6 * MB);
    fs::remove_dir_all(tree.path("old")).unwrap();
    fs::rename(tree.path("data"), tree.path("moved")).unwrap();
    let json = tree.json(&["--since", "last"]);
    assert_eq!(json["basis"], "snapshot");
    assert_eq!(
        rows(&tree, &json["grew"]),
        [("new/b".into(), 6), ("log/debug".into(), 5)]
    );
    let row = &json["grew"]["rows"][1];
    assert!(row["then"].as_u64().unwrap() >= 2 * MB as u64);
    assert!(row["now"].as_u64().unwrap() >= 7 * MB as u64);
    assert_eq!((&row["new"], &row["gone"]), (&false.into(), &false.into()));
    assert_eq!(json["grew"]["rows"][0]["new"], true);
    assert_eq!(rows(&tree, &json["shrank"]), [("old/a".into(), 3)]);
    assert_eq!(json["shrank"]["rows"][0]["gone"], true);
    let moved = &json["moved"][0];
    let [from, to] = ["from", "to"].map(|end| below(&tree, &moved[end]["path"]));
    assert_eq!((from, to), ("data".into(), "moved".into()));
    let text = tree.run(&["--since", "last", "."]).stdout;
    let root = tree.root();
    let root = root.display();
    for line in [
        "compared with the snapshot of that moment.\n",
        &format!(" new  {root}/new/b\n"),
        &format!(" 2.0 MB -> 7.1 MB  {root}/log/debug\n"),
        &format!("  gone  {root}/old/a\n"),
        &format!("\nMoved, and not counted\n  4.0 MB  {root}/data\n          to {root}/moved\n"),
    ] {
        assert!(text.contains(line), "{line}{text}");
    }
}

#[test]
fn the_differences_are_those_of_du() {
    let tree = Tree::new();
    for index in 0..40 {
        tree.write(format!("{}/{index}", index % 5), 1000 * index * index);
    }
    tree.save();
    let before = tree.du();
    fs::remove_dir_all(tree.path("1")).unwrap();
    fs::rename(tree.path("2"), tree.path("3/2")).unwrap();
    fs::hard_link(tree.path("4/39"), tree.path("same")).unwrap();
    fs::hard_link(tree.path("4/4"), tree.path("small")).unwrap();
    tree.append("4/9", 3 * MB);
    tree.write("5/a/b", 70_000);
    tree.sparse("sparse", 5_000_000_000);
    let after = tree.du();
    let json = tree.json(&["--since", "last"]);
    let [grew, shrank] =
        ["grew", "shrank"].map(|part| json[part]["bytes"].as_u64().unwrap() / 1024);
    assert_eq!(before + grew, after + shrank);
}

#[test]
fn a_file_that_crosses_one_megabyte_is_neither_new_nor_gone() {
    let tree = Tree::new();
    tree.write("log/up", 1000);
    tree.write("log/down", 3 * MB);
    tree.save();
    tree.moment();
    tree.append("log/up", 9 * MB);
    fs::File::options()
        .write(true)
        .open(tree.path("log/down"))
        .unwrap()
        .set_len(10)
        .unwrap();
    let json = tree.json(&["--since", "last"]);
    let (up, down) = (&json["grew"]["rows"][0], &json["shrank"]["rows"][0]);
    assert_eq!((&up["new"], &up["then"]), (&false.into(), &Value::Null));
    assert_eq!((&down["gone"], &down["now"]), (&false.into(), &Value::Null));
    let text = tree.run(&["--since", "last", "."]).stdout;
    assert!(
        text.contains("  elsewhere or under 1.0 MB -> 9.0 MB  "),
        "{text}"
    );
    assert!(text.contains("  3.0 MB -> under 1.0 MB  "), "{text}");
}

#[test]
fn an_estimate_names_the_snapshot_that_there_is() {
    let tree = Tree::new();
    tree.save();
    let text = tree.run(&["--no-save", "."]).stdout;
    let (_, rest) = text
        .split_once("There is a snapshot to compare with: --since \"")
        .unwrap();
    let (moment, _) = rest.split_once('"').unwrap();
    // A command that is printed has to work, also some seconds later.
    std::thread::sleep(std::time::Duration::from_secs(6));
    assert_eq!(tree.json(&["--since", moment])["basis"], "snapshot");
}

#[test]
fn without_a_snapshot_the_last_one_is_a_failure() {
    let tree = Tree::new();
    let run = tree.run(&["--since", "last", "."]);
    assert_eq!((run.code, run.stdout.as_str()), (Some(1), ""));
    assert!(
        run.stderr.contains("there is no snapshot of "),
        "{}",
        run.stderr
    );
    assert_eq!(tree.snapshots().len(), 0);
}

#[test]
fn nobody_else_can_read_a_snapshot() {
    let tree = Tree::new();
    tree.save();
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&tree.snapshots()[0]), 0o600);
    assert_eq!(mode(&tree.state()), 0o700);
}

#[test]
fn a_run_can_save_nothing() {
    let tree = Tree::new();
    let run = tree.run(&["--no-save", "."]);
    assert_eq!((run.code, run.stderr.as_str()), (Some(0), ""));
    assert!(!tree.state().exists());
}

#[test]
fn a_snapshot_that_cannot_be_saved_is_told_after_the_answer() {
    let tree = Tree::new();
    fs::write(tree.state().parent().unwrap(), "in the way").unwrap();
    let run = tree.run(&["."]);
    assert_eq!(run.code, Some(3));
    assert!(run.stdout.contains("New files, "), "{}", run.stdout);
    assert!(
        run.stderr.contains("the snapshot was not saved: "),
        "{}",
        run.stderr
    );
}

#[test]
fn a_damaged_snapshot_is_told_and_not_used() {
    let tree = Tree::new();
    tree.save();
    let file = &tree.snapshots()[0];
    let content = fs::read(file).unwrap();
    fs::write(file, &content[..content.len() - 6]).unwrap();
    let run = tree.run(&["--since", "last", "--no-save", "."]);
    assert_eq!((run.code, run.stdout.as_str()), (Some(1), ""));
    assert!(
        run.stderr.contains(".snapshot: damaged\n"),
        "{}",
        run.stderr
    );
    fs::write(file, "diskgrew snapshot 9\n").unwrap();
    let run = tree.run(&["list"]);
    assert_eq!(run.code, Some(3));
    assert!(
        run.stderr.contains(".snapshot: made by a newer diskgrew\n"),
        "{}",
        run.stderr
    );
    assert_eq!(fs::read(file).unwrap(), b"diskgrew snapshot 9\n");
}

#[test]
fn a_snapshot_with_an_unreadable_start_is_told_by_every_run_it_concerns() {
    let tree = Tree::new();
    tree.write("in/a", 1);
    tree.write("other/a", 1);
    let inside = tree.path("in");
    let other = tree.path("other");
    tree.run(&["--quiet", inside.to_str().unwrap()]);
    let file = &tree.snapshots()[0];
    let content = fs::read(file).unwrap();
    for (start, reason) in [
        (&b"diXkgrew snapshot 1\n"[..], "damaged"),
        (b"diskgrew snapshot 2\n", "made by a newer diskgrew"),
    ] {
        fs::write(file, [start, &content[start.len()..]].concat()).unwrap();
        let line = format!(": {reason}\n");
        for arguments in [
            &["--no-save"][..],
            &["--quiet"],
            &["--since", "last", "--no-save"],
        ] {
            let run = tree.run(&[arguments, &[inside.to_str().unwrap()]].concat());
            assert_ne!(run.code, Some(0), "{arguments:?}");
            assert!(run.stderr.contains(&line), "{arguments:?} {}", run.stderr);
        }
        let run = tree.run(&["--no-save", other.to_str().unwrap()]);
        assert_eq!((run.code, run.stderr.as_str()), (Some(0), ""));
    }
}

#[test]
fn every_damaged_byte_is_told_or_harmless() {
    let tree = Tree::new();
    tree.write("a", 2 * MB);
    tree.save();
    let file = &tree.snapshots()[0];
    let content = fs::read(file).unwrap();
    let list: Value = serde_json::from_str(&tree.run(&["list", "--json"]).stdout).unwrap();
    let moment = list["snapshots"][0]["at"].as_str().unwrap();
    for place in 0..content.len() {
        let mut content = content.clone();
        content[place] ^= 1;
        fs::write(file, content).unwrap();
        let run = tree.run(&["--json", "--no-save", "--since", moment, "."]);
        let is_told = run.code == Some(3) && run.stderr.contains("cannot use the snapshot");
        let json: Value = serde_json::from_str(&run.stdout).unwrap();
        let is_harmless =
            run.code == Some(0) && json["basis"] == "snapshot" && json["grew"]["bytes"] == 0;
        assert!(
            is_told || is_harmless,
            "byte {place}: {:?} {}{}",
            run.code,
            run.stderr,
            run.stdout
        );
    }
}

#[test]
fn a_damaged_snapshot_leaves_an_estimate_and_another_exit_code() {
    let tree = Tree::new();
    tree.save();
    let file = &tree.snapshots()[0];
    let content = fs::read(file).unwrap();
    fs::write(file, &content[..content.len() - 6]).unwrap();
    let at = tree.run(&["list", "--json"]);
    let json: Value = serde_json::from_str(&at.stdout).unwrap();
    let moment = json["snapshots"][0]["at"].as_str().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    let run = tree.run(&["--since", moment, "--no-save", "."]);
    assert_eq!(run.code, Some(3));
    assert!(
        run.stdout.contains("estimated from the times"),
        "{}",
        run.stdout
    );
}

#[test]
fn a_snapshot_of_a_directory_above_the_path_is_used() {
    let tree = Tree::new();
    tree.write("home/anna/large", 5 * MB);
    tree.write("home/small", 1000);
    tree.write("srv/other", 6 * MB);
    tree.write("srv/more", 2 * MB);
    tree.save();
    tree.moment();
    tree.append("home/anna/large", 2 * MB);
    fs::rename(tree.path("srv/other"), tree.path("home/other")).unwrap();
    let home = tree.path("home");
    let run = tree.run(&["--since", "last", "--no-save", home.to_str().unwrap()]);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let root = home.display();
    for line in [
        format!("  elsewhere or under 1.0 MB -> 6.0 MB  {root}/other\n"),
        format!("  5.0 MB -> 7.0 MB  {root}/anna/large\n"),
        "\nShrank, 0 B\n".to_owned(),
    ] {
        assert!(run.stdout.contains(&line), "{line}{}", run.stdout);
    }
    fs::create_dir(tree.path("new")).unwrap();
    let new = tree.path("new");
    let run = tree.run(&["--since", "last", new.to_str().unwrap()]);
    assert_eq!(run.code, Some(1), "{}", run.stdout);
    fs::remove_dir_all(&home).unwrap();
    fs::create_dir(&home).unwrap();
    let run = tree.run(&["--since", "last", home.to_str().unwrap()]);
    assert_eq!(run.code, Some(1), "{}", run.stdout);
}

#[test]
fn a_signal_ends_a_run_that_waits_to_save() {
    let tree = Tree::new();
    tree.save();
    let store = fs::File::open(tree.state()).unwrap();
    store.lock().unwrap();
    let mut command = tree.command(&["."]);
    let mut run = command
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    // The answer comes before the snapshot. The end of it is when saving starts.
    let mut answer = BufReader::new(run.stdout.take().unwrap()).lines();
    assert!(answer.any(|line| line.unwrap().starts_with("Changed files, ")));
    std::thread::sleep(std::time::Duration::from_millis(500));
    let process = rustix::process::Pid::from_child(&run);
    rustix::process::kill_process(process, rustix::process::Signal::TERM).unwrap();
    assert_eq!(run.wait().unwrap().code(), Some(143));
    assert_eq!(tree.snapshots().len(), 1);
}

#[test]
fn keeps_the_last_snapshots_and_cleans_up() {
    let tree = Tree::new();
    tree.save();
    fs::write(tree.state().join(".unfinished-1"), "half").unwrap();
    fs::write(tree.state().join("mine"), "not a snapshot").unwrap();
    for _ in 0..4 {
        tree.save();
    }
    let names: Vec<String> = tree
        .snapshots()
        .iter()
        .map(|path| path.file_name().unwrap().to_str().unwrap().to_owned())
        .collect();
    let of_snapshots = names
        .iter()
        .filter(|name| name.ends_with(".snapshot"))
        .count();
    // Around midnight the last one of the day before stays too.
    assert!((3..=4).contains(&of_snapshots), "{names:?}");
    assert_eq!(names.len(), of_snapshots + 1);
    assert!(names.contains(&"mine".into()));
}

#[test]
fn lists_the_snapshots() {
    let tree = Tree::new();
    let run = tree.run(&["list"]);
    assert_eq!((run.code, run.stdout.as_str()), (Some(0), ""));
    assert_eq!(run.stderr, "diskgrew: there are no snapshots yet\n");
    tree.write("a", 2 * MB);
    tree.save();
    let run = tree.run(&["list"]);
    let end = format!("  {}\n", tree.root().display());
    assert!(
        run.stdout.contains("2.0 MB in files") && run.stdout.ends_with(&end),
        "{}",
        run.stdout
    );
    let json: Value = serde_json::from_str(&tree.run(&["list", "--json"]).stdout).unwrap();
    assert_eq!(json["snapshots"][0]["path"], tree.root().to_str().unwrap());
    assert!(json["snapshots"][0]["at"].as_str().unwrap().ends_with('Z'));
}

#[test]
fn runs_at_the_same_time_all_save() {
    let tree = Tree::new();
    tree.write("a", 1000);
    let runs: Vec<_> = (0..3)
        .map(|_| tree.command(&["--quiet", "."]).spawn().unwrap())
        .collect();
    for mut run in runs {
        assert!(run.wait().unwrap().success());
    }
    assert_eq!(tree.snapshots().len(), 3);
    assert_eq!(tree.json(&["--since", "last"])["grew"]["bytes"], 0);
}

#[test]
fn a_directory_that_could_not_be_read_then_is_no_growth() {
    if is_root() {
        return;
    }
    let tree = Tree::new();
    tree.write("secret/large", 5 * MB);
    tree.write("open/a", 1000);
    let secret = tree.path("secret");
    fs::set_permissions(&secret, Permissions::from_mode(0o000)).unwrap();
    let quiet = tree.run(&["--quiet", "."]);
    fs::set_permissions(&secret, Permissions::from_mode(0o700)).unwrap();
    assert_eq!((quiet.code, quiet.stdout.as_str()), (Some(3), ""));
    let line = format!(
        "diskgrew: Could not read 1 directory: {}\n",
        secret.display()
    );
    assert_eq!(quiet.stderr, line);
    let run = tree.run(&["--since", "last", "--json", "--no-save", "."]);
    assert_eq!(run.code, Some(3));
    let json: Value = serde_json::from_str(&run.stdout).unwrap();
    assert_eq!(json["grew"]["bytes"], 0);
    assert_eq!(below(&tree, &json["unknown"][0]["path"]), "secret");
}

#[test]
fn a_snapshot_of_another_disk_is_not_used() {
    let tree = Tree::new();
    tree.write("a", 2 * MB);
    tree.save();
    fs::rename(tree.root(), tree.root().with_extension("before")).unwrap();
    fs::create_dir(tree.root()).unwrap();
    let text = tree.run(&["--no-save", "."]).stdout;
    assert!(!text.contains("There is a snapshot"), "{text}");
    let run = tree.run(&["--since", "last", "."]);
    assert_eq!(run.code, Some(1));
    assert!(
        run.stderr.contains("there is no snapshot of "),
        "{}",
        run.stderr
    );
}

#[test]
fn the_answer_can_be_cut_off_and_the_snapshot_is_saved() {
    let tree = Tree::new();
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let status = tree.command(&["."]).stdout(writer).status().unwrap();
    assert_eq!(status.code(), Some(0));
    assert_eq!(tree.snapshots().len(), 1);
}
