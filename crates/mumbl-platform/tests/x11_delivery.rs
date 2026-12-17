use mumbl_platform::{
    DeliveryOutcome, FocusTarget, deliver_text, deliver_text_to_checked, focused_window,
};
use std::{env, fs, os::unix::fs::PermissionsExt, process::Command};

#[test]
fn x11_automatic_paste_requires_a_valid_initial_window() {
    const CHILD: &str = "MUMBL_TEST_X11_DELIVERY";
    if env::var_os(CHILD).is_none() {
        // Isolate the helper PATH and leave the real display and clipboard alone.
        let dir = tempfile::tempdir().unwrap();
        let output = Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "x11_automatic_paste_requires_a_valid_initial_window",
            ])
            .current_dir(dir.path())
            .env_clear()
            .env(CHILD, "1")
            .env("PATH", dir.path())
            .env("XDG_SESSION_TYPE", "x11")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    let helper = |name, script| {
        fs::write(name, script).unwrap();
        fs::set_permissions(name, fs::Permissions::from_mode(0o700)).unwrap();
    };
    helper(
        "xclip",
        r#"#!/bin/sh
if [ "$1" = -o ]; then
    printf 'read %s\n' "$*" >>trace
    /bin/cat clipboard
    exit
fi
IFS= read -r text
printf 'copy %s\n' "$text" >>trace
printf '%s' "$text" >clipboard
"#,
    );
    helper(
        "xdotool",
        r#"#!/bin/sh
printf '%s\n' "$*" >>trace
if [ "$1" = windowactivate ] && [ -f steal ]; then
    printf 'NEW COPY' >clipboard
fi
if [ "$1" = getactivewindow ]; then
    /bin/cat window
    [ ! -f failed ]
fi
"#,
    );

    let trace = || {
        let calls = fs::read_to_string("trace").unwrap();
        fs::remove_file("trace").unwrap();
        calls
    };
    let automatic = |target: Option<&FocusTarget>| {
        deliver_text_to_checked("text", target, || true, false).unwrap()
    };
    for (window, failed) in [
        ("", true),
        ("42\n", true), // An error can still leave plausible stdout.
        ("", false),
        (" \n", false),
        ("0\n", false),
        ("+42\n", false),
        ("042\n", false),
        ("invalid\n", false),
        ("4294967296\n", false),
    ] {
        fs::write("window", window).unwrap();
        if failed {
            fs::write("failed", "").unwrap();
        }
        let target = focused_window();
        if failed {
            fs::remove_file("failed").unwrap();
        }
        // A different window can be active by the time recognition finishes.
        fs::write("window", "7\n").unwrap();
        let outcome = automatic(target.as_ref());
        assert_eq!(
            trace(),
            "getactivewindow\ncopy text\n",
            "{window:?}, failed={failed}"
        );
        assert_eq!(outcome, DeliveryOutcome::ManualRequired);
        assert_eq!(target, None);
    }

    // Callers can also construct a target directly.
    let invalid = FocusTarget {
        window_id: "0".into(),
        app_name: None,
    };
    assert_eq!(automatic(Some(&invalid)), DeliveryOutcome::ManualRequired);
    assert_eq!(trace(), "copy text\n");

    assert_eq!(
        deliver_text_to_checked("cancelled", None, || false, false).unwrap(),
        DeliveryOutcome::Cancelled
    );
    assert!(!std::path::Path::new("trace").exists());

    fs::write("window", "42\n").unwrap();
    let target = focused_window().unwrap();
    assert_eq!(automatic(Some(&target)), DeliveryOutcome::Attempted);
    assert_eq!(
        trace(),
        "getactivewindow\ncopy text\nwindowactivate --sync 42\nread -o -selection clipboard\ngetactivewindow\nkey --clearmodifiers ctrl+v\n"
    );

    // A copy made while the window activates is kept, and nothing is pasted.
    fs::write("steal", "").unwrap();
    assert_eq!(automatic(Some(&target)), DeliveryOutcome::ClipboardChanged);
    assert_eq!(
        trace(),
        "copy text\nwindowactivate --sync 42\nread -o -selection clipboard\n"
    );
    assert_eq!(fs::read_to_string("clipboard").unwrap(), "NEW COPY");
    fs::remove_file("steal").unwrap();

    // The test-insert command deliberately pastes into the current field.
    assert_eq!(deliver_text("probe").unwrap(), DeliveryOutcome::Attempted);
    assert_eq!(
        trace(),
        "copy probe\nread -o -selection clipboard\nkey --clearmodifiers ctrl+v\n"
    );
}

#[test]
fn x11_whole_field_capture_and_replace_restores_clipboard() {
    use mumbl_platform::{capture_focused_field, replace_focused_field};
    const CHILD: &str = "MUMBL_TEST_X11_FIELD";
    if env::var_os(CHILD).is_none() {
        let dir = tempfile::tempdir().unwrap();
        let output = Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "x11_whole_field_capture_and_replace_restores_clipboard",
            ])
            .current_dir(dir.path())
            .env_clear()
            .env(CHILD, "1")
            .env("PATH", dir.path())
            .env("XDG_SESSION_TYPE", "x11")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    let helper = |name, script| {
        fs::write(name, script).unwrap();
        fs::set_permissions(name, fs::Permissions::from_mode(0o700)).unwrap();
    };
    helper(
        "xclip",
        r#"#!/bin/sh
if [ "$1" = -o ]; then
    if [ "$4" = -t ] && [ "$5" = TARGETS ]; then
        if [ -f targets ]; then
            /bin/cat targets
            exit
        fi
        printf 'UTF8_STRING\n'
        exit
    fi
    if [ "$4" = -t ] && [ "$5" = TIMESTAMP ]; then
        exit 1
    fi
    /bin/cat clipboard
    exit
fi
/bin/cat >clipboard
"#,
    );
    helper(
        "xdotool",
        r#"#!/bin/sh
printf '%s\n' "$*" >>trace
if [ "$1" = getactivewindow ]; then
    printf '42\n'
    exit
fi
if [ "$1" = key ] && [ "$3" = ctrl+c ] && [ -f field ]; then
    /bin/cat field >clipboard
fi
if [ "$1" = key ] && [ "$3" = ctrl+v ]; then
    /bin/cat clipboard >pasted
fi
"#,
    );

    let target = FocusTarget {
        window_id: "42".into(),
        app_name: Some("Firefox".into()),
    };

    // Empty field: sentinel stays unchanged, original clipboard is restored.
    fs::write("clipboard", "saved clip").unwrap();
    assert!(capture_focused_field(Some(&target), || true).is_err());
    assert_eq!(fs::read_to_string("clipboard").unwrap(), "saved clip");

    // Non-empty field: captures field text and restores original clipboard.
    fs::write("field", "um hello world").unwrap();
    fs::write("clipboard", "saved clip").unwrap();
    let captured = capture_focused_field(Some(&target), || true).unwrap();
    assert_eq!(captured, "um hello world");
    assert_eq!(fs::read_to_string("clipboard").unwrap(), "saved clip");

    // Replace field: sends Ctrl+A then Ctrl+V and restores original clipboard.
    let (outcome, restore_failed) =
        replace_focused_field("Hello world.", Some(&target), || true, || true).unwrap();
    assert_eq!(outcome, DeliveryOutcome::Attempted);
    assert!(!restore_failed);
    assert_eq!(fs::read_to_string("pasted").unwrap(), "Hello world.");
    assert_eq!(fs::read_to_string("clipboard").unwrap(), "saved clip");

    // Empty original clipboard + empty field clears probe sentinel completely.
    fs::remove_file("field").unwrap();
    fs::write("clipboard", "").unwrap();
    assert!(capture_focused_field(Some(&target), || true).is_err());
    assert_eq!(fs::read_to_string("clipboard").unwrap(), "");

    // Unsupported/rich clipboard target (JPEG or HTML alongside UTF8_STRING) aborts before overwriting.
    for targets in ["image/jpeg\n", "UTF8_STRING\ntext/html\n"] {
        fs::write("targets", targets).unwrap();
        fs::write("clipboard", "rich-bytes").unwrap();
        assert!(
            capture_focused_field(Some(&target), || true)
                .unwrap_err()
                .is::<mumbl_platform::ClipboardUnavailable>(),
            "{targets}"
        );
        assert_eq!(fs::read_to_string("clipboard").unwrap(), "rich-bytes");
    }
}
