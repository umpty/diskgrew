use std::process::Stdio;

use crate::common::{Run, Tree};

#[test]
fn refuses_wrong_usage() {
    let tree = Tree::new();
    for (arguments, wrong) in [
        (&["--nope"][..], "--nope"),
        (
            &["--since", "last week"],
            "use an age such as 12h, 7d or 2w",
        ),
        (&["--since", "2999-01-01"], "this moment is not in the past"),
        (&["--rows", "0"], "0"),
        (&["--depth", "-1"], "-1"),
        (&[".", "extra"], "extra"),
        (&["completions", "none"], "none"),
    ] {
        let run = tree.run(arguments);
        assert_eq!(
            (run.code, run.stdout.as_str()),
            (Some(2), ""),
            "{arguments:?}"
        );
        assert!(run.stderr.contains(wrong), "{}", run.stderr);
        assert!(run.stderr.contains("Usage: diskgrew"), "{}", run.stderr);
    }
}

#[test]
fn says_what_cannot_be_read() {
    let tree = Tree::new();
    tree.write("file", 1);
    for (path, reason) in [
        (
            "missing\n",
            "cannot read missing\\n: No such file or directory",
        ),
        ("file", "cannot read file: Not a directory"),
        ("", "a value is required"),
    ] {
        let run = tree.run(&[path]);
        assert_ne!(run.code, Some(0));
        assert_eq!(run.stdout, "");
        assert!(run.stderr.contains(reason), "{}", run.stderr);
    }
}

#[test]
fn a_closed_pipe_is_the_end_of_output() {
    let tree = Tree::new();
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let run = Run::from(
        tree.command(&["--no-save", "."])
            .stdout(writer)
            .stderr(Stdio::piped())
            .output()
            .unwrap(),
    );
    assert_eq!((run.code, run.stderr.as_str()), (Some(0), ""));
}

#[test]
#[cfg(target_os = "linux")]
fn output_that_cannot_be_written_is_a_failure() {
    let tree = Tree::new();
    let full = std::fs::File::options()
        .write(true)
        .open("/dev/full")
        .unwrap();
    let run = Run::from(
        tree.command(&["--no-save", "."])
            .stdout(full)
            .stderr(Stdio::piped())
            .output()
            .unwrap(),
    );
    assert_eq!(run.code, Some(1));
    assert!(
        run.stderr.contains("cannot write the output"),
        "{}",
        run.stderr
    );
}
