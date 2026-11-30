#![cfg(unix)]

use std::{fs, os::unix::fs::PermissionsExt, process::Command};

#[test]
fn snap_git_uses_host_config_only_when_permission_is_connected() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let real_home = root.join("home");
    let snap_home = root.join("snap-home");
    let bin = root.join("bin");
    let snap = root.join("snap");
    for path in [
        &real_home.join(".config/git"),
        &snap_home,
        &bin,
        &snap.join("usr/bin"),
    ] {
        fs::create_dir_all(path).unwrap();
    }
    fs::write(
        real_home.join(".gitconfig"),
        "[user]\nname = Host User\n[include]\npath = ~/.config/git/identity.inc\n",
    )
    .unwrap();
    fs::write(
        real_home.join(".config/git/identity.inc"),
        "[user]\nemail = host@example.invalid\n",
    )
    .unwrap();
    fs::write(
        real_home.join(".config/git/config"),
        "[test]\nxdg = available\n",
    )
    .unwrap();
    fs::write(snap_home.join(".gitconfig"), "[user]\nname = Snap User\n").unwrap();
    let override_config = root.join("override.gitconfig");
    fs::write(&override_config, "[user]\nname = Override User\n").unwrap();
    for (path, script) in [
        (
            bin.join("snapctl"),
            "#!/bin/sh\n[ \"$1\" = is-connected ] && [ \"$2\" = git-config ] && [ \"$TEST_CONNECTED\" = yes ]\n",
        ),
        (
            snap.join("usr/bin/git"),
            "#!/bin/sh\nif [ \"$1\" = --print-snap-git-env ]; then\n    printf '%s\\n' \"$GIT_EXEC_PATH\" \"$GIT_TEMPLATE_DIR\" \"$GIT_TEXTDOMAINDIR\"\n    exit\nfi\nunset GIT_EXEC_PATH GIT_TEMPLATE_DIR GIT_TEXTDOMAINDIR\nexec git \"$@\"\n",
        ),
    ] {
        fs::write(&path, script).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = std::env::join_paths(
        std::iter::once(bin).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    for (connected, key, override_global, expected) in [
        ("yes", "user.name", false, "Host User"),
        ("yes", "user.email", false, "host@example.invalid"),
        ("yes", "test.xdg", false, "available"),
        ("no", "user.name", false, "Snap User"),
        ("yes", "user.name", true, "Override User"),
    ] {
        let mut command = Command::new("sh");
        command
            .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/snap/local/git"))
            .args(["config", "--get", key])
            .current_dir(root)
            .env("PATH", &path)
            .env("HOME", &snap_home)
            .env("SNAP_REAL_HOME", &real_home)
            .env("SNAP", &snap)
            .env("TEST_CONNECTED", connected)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("XDG_CONFIG_HOME", snap_home.join(".config"))
            .env_remove("GIT_CONFIG_GLOBAL")
            .env_remove("GIT_CONFIG_COUNT")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE");
        if override_global {
            command.env("GIT_CONFIG_GLOBAL", &override_config);
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(String::from_utf8(output.stdout).unwrap().trim(), expected);
    }

    let output = Command::new("sh")
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/snap/local/git"))
        .arg("--print-snap-git-env")
        .env("PATH", &path)
        .env("SNAP", &snap)
        .env("TEST_CONNECTED", "no")
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        [
            snap.join("usr/lib/git-core").to_str().unwrap(),
            snap.join("usr/share/git-core/templates").to_str().unwrap(),
            snap.join("usr/share/locale").to_str().unwrap(),
        ]
    );
}
