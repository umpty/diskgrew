use crate::common::Tree;

#[test]
fn prints_the_version() {
    let run = Tree::new().run(&["--version"]);
    assert_eq!(
        run.stdout,
        format!("diskgrew {}\n", env!("CARGO_PKG_VERSION"))
    );
    assert_eq!(run.code, Some(0));
}

#[test]
fn help_describes_every_option() {
    let tree = Tree::new();
    let mut command = tree.command(&["--help"]);
    let output = command.env("COLUMNS", "80").output().unwrap();
    assert_eq!(output.status.code(), Some(0));
    insta::assert_snapshot!("help", String::from_utf8(output.stdout).unwrap());
}

#[test]
fn prints_completions_and_the_manual_page() {
    let tree = Tree::new();
    for (arguments, expected) in [
        (&["completions", "bash"][..], "--since"),
        (&["completions", "zsh"], "--since"),
        (&["completions", "fish"], "since"),
        (&["man"], "\\-\\-since"),
    ] {
        let run = tree.run(arguments);
        assert_eq!((run.code, run.stderr.as_str()), (Some(0), ""));
        assert!(
            run.stdout.contains(expected),
            "{arguments:?}: {}",
            run.stdout
        );
    }
}
