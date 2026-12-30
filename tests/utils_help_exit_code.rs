//! `rustdesk-utils` exit codes: asking for the help text is a request (0), a
//! missing or unknown command is a usage error (1).

use std::process::Command;

fn run(arg: Option<&str>) -> (i32, String) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_rustdesk-utils"));
    if let Some(arg) = arg {
        command.arg(arg);
    }
    let output = command.output().unwrap();
    (
        output.status.code().unwrap(),
        String::from_utf8(output.stdout).unwrap(),
    )
}

#[test]
fn asking_for_help_exits_zero() {
    for arg in ["-h", "--help", "help"] {
        let (code, stdout) = run(Some(arg));
        assert_eq!(code, 0, "`{arg}` must exit 0: {stdout}");
        assert!(
            stdout.starts_with("Usage:"),
            "`{arg}` did not print the usage: {stdout}"
        );
    }
}

#[test]
fn missing_or_unknown_command_exits_one() {
    for arg in [None, Some("--nonsense")] {
        let (code, stdout) = run(arg);
        assert_eq!(code, 1, "{arg:?} is a usage error: {stdout}");
        assert!(stdout.starts_with("Usage:"), "no usage printed: {stdout}");
    }
}

#[test]
fn help_fits_an_80_column_terminal() {
    let (_, stdout) = run(Some("--help"));
    let widest = stdout.lines().map(str::len).max().unwrap();
    assert!(widest <= 80, "the help is {widest} columns wide: {stdout}");
    // A truncated or empty help would also fit: the text itself is pinned.
    for command in ["genkeypair", "validatekeypair", "doctor"] {
        assert!(
            stdout.contains(command),
            "the help lost the {command} command: {stdout}"
        );
    }
    // The doctor line was the one that did not fit: it is wrapped.
    assert!(
        stdout.contains("Check for server connection\n")
            && stdout.contains("problems"),
        "the doctor line was not wrapped: {stdout}"
    );
}
