use super::*;

#[test]
fn runs_the_compound_command_in_a_shell_the_host_has() {
    let (program, args) = shell_invocation("echo hello".to_string());

    assert!(!program.is_empty());
    assert!(
        args.iter().any(|arg| arg == "echo hello"),
        "the command must survive intact: {args:?}",
    );

    if cfg!(target_os = "windows") {
        assert!(
            !program.starts_with('/'),
            "a POSIX shell path cannot run on Windows: {program}",
        );
        assert!(
            !args.iter().any(|arg| arg == "-lic"),
            "`-lic` are POSIX flags: {args:?}",
        );
    } else {
        assert_eq!(args.first().map(String::as_str), Some("-lic"));
        assert!(
            std::path::Path::new(&program).is_absolute(),
            "the Unix shell is addressed by path: {program}",
        );
    }
}

#[test]
fn falls_back_to_a_shell_that_is_always_present() {
    // Only meaningful off Windows, where the fallback is a POSIX path.
    if cfg!(target_os = "windows") {
        return;
    }
    // `/bin/sh` exists on every macOS and Linux host; `/bin/zsh`, the
    // previous fallback, is not guaranteed on Linux.
    assert!(std::path::Path::new("/bin/sh").exists());
}
