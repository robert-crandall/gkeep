#![cfg(feature = "cli")]

use std::process::Command;

#[test]
fn rejects_arguments_and_redirected_token_output_without_echoing_input() {
    for args in [
        vec!["token"],
        vec!["token", "private"],
        vec!["lists", "private"],
        vec!["private"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_gkeep"))
            .env_clear()
            .args(args)
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&output.stderr).contains("private"));
    }
}
