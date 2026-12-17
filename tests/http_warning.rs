use std::{env, fs, process::Command};

#[test]
fn only_non_loopback_http_warns_and_startup_continues() {
    let directory = env::temp_dir().join(format!("media-log-test-{}", std::process::id()));
    fs::create_dir(&directory).unwrap();
    let config = directory.join("config.toml");
    // Stop after logging, before any network access, by blocking lock creation.
    fs::create_dir(directory.join("config.toml.lock")).unwrap();

    for (host, should_warn) in [
        ("http://localhost", false),
        ("http://LOCALHOST", false),
        ("http://127.0.0.1", false),
        ("http://127.0.0.2", false),
        ("http://[::1]", false),
        ("https://media.example", false),
        ("http://192.168.1.21", true),
        ("http://10.0.0.1", true),
        ("http://[fd00::1]", true),
        ("http://localhost.example", true),
        ("http://media.local", true),
        ("http://203.0.113.1", true),
    ] {
        for debug in [false, true] {
            let settings = include_str!("../config.example.toml")
                .replace("REPLACE_ME", "SecretTestToken123")
                .replace("http://127.0.0.1", host);
            fs::write(&config, settings).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&config, fs::Permissions::from_mode(0o600)).unwrap();
            }
            let mut command = Command::new(env!("CARGO_BIN_EXE_truenas-app-updater"));
            command.arg("--config").arg(&config).arg("--dry-run");
            if debug {
                command.arg("--debug");
            }
            let output = command.output().unwrap();
            let logs = String::from_utf8([output.stdout, output.stderr].concat()).unwrap();
            assert!(!logs.contains("SecretTestToken123"));
            assert!(!logs.contains(host));
            assert!(logs.contains("Cannot open local updater lock"), "{logs}");
            for service in ["Plex", "Jellyfin"] {
                let message = format!("{service} uses unencrypted HTTP");
                let mut count = 0;
                for line in logs.lines().filter(|line| line.contains(&message)) {
                    let level = line.split(']').next().unwrap().split_whitespace().last();
                    assert_eq!(level, Some("WARN"), "{service}, {host}, debug={debug}");
                    count += 1;
                }
                assert_eq!(count, usize::from(should_warn), "{host}, debug={debug}");
            }
        }
    }
    fs::remove_dir_all(directory).unwrap();
}
