use std::{env, fs, path::PathBuf, process::Command};

#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};

const DUMMY: &str = "0123abcd";

struct Fixture(PathBuf);

impl Fixture {
    fn new(test: &str) -> Self {
        let path = env::temp_dir().join(format!("directory-check-{}-{test}", std::process::id()));
        let mut dir = fs::DirBuilder::new();
        #[cfg(unix)]
        dir.mode(0o700);
        dir.create(&path).unwrap();
        let fixture = Self(path);
        fixture.key("a.key", &DUMMY.repeat(8));
        fixture.key("tls.key", "test-only");
        fixture
    }

    fn key(&self, name: &str, value: &str) {
        let path = self.0.join(name);
        fs::write(&path, value).unwrap();
        #[cfg(unix)]
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }

    fn reject(&self, extra: &str, expected: &str) {
        let header = "listen='127.0.0.1:42001'\ncertificate='cert.pem'\nprivate_key='tls.key'\n";
        let config = self.0.join("directory.toml");
        fs::write(&config, format!("{header}{extra}")).unwrap();
        let result = Command::new(env!("CARGO_BIN_EXE_room-directory"))
            .arg("--check")
            .arg(config)
            .output()
            .unwrap();
        let error = String::from_utf8_lossy(&result.stderr);
        let stdout = String::from_utf8_lossy(&result.stdout);
        assert!(
            !error.contains(DUMMY) && !stdout.contains(DUMMY),
            "credential leaked"
        );
        assert!(
            !result.status.success(),
            "accepted config expecting {expected}"
        );
        assert!(error.contains(expected), "expected {expected}, got {error}");
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn requires_explicit_capacity_and_rejects_legacy_or_unknown_configuration() {
    let f = Fixture::new("limits");
    f.reject("", "invalid directory TOML");
    for n in [0, 17, 1000] {
        f.reject(&format!("room_limit={n}"), "room_limit must be");
    }
    for old in [
        "guest_rooms=4",
        "[[rooms]]\nname='IMN0'",
        "password_dir='.'",
        "guest_idle_s=30",
        "typo=1",
        "room_limit=2",
    ] {
        f.reject(&format!("room_limit=8\n{old}"), "invalid directory TOML");
    }
    f.reject(
        &format!("room_limit=8\npassword='{DUMMY}'"),
        "invalid directory TOML",
    );
}

#[test]
fn relay_and_idle_limits_are_bounded() {
    let f = Fixture::new("relay");
    for extra in ["relay_port=0", "relay_port=1023"] {
        f.reject(&format!("room_limit=8\n{extra}"), "IPv4");
    }
    for extra in [
        "relay_kib_s=15",
        "relay_kib_s=32769",
        "idle_s=4",
        "idle_s=86401",
    ] {
        f.reject(&format!("room_limit=8\n{extra}"), "must be");
    }
}

#[test]
fn admin_listener_and_credentials_are_private() {
    let f = Fixture::new("admin");
    let cfg = "room_limit=8\n[admin]\nlisten='127.0.0.1:42080'\ntoken_file='a.key'";
    for addr in ["0.0.0.0:42080", "[::]:42080", "127.0.0.1:0"] {
        f.reject(&cfg.replace("127.0.0.1:42080", addr), "loopback");
    }
    for invalid in [DUMMY.repeat(7), format!("{}Z", &DUMMY.repeat(8)[1..])] {
        f.key("a.key", &invalid);
        f.reject(cfg, "64 hexadecimal characters");
    }
    fs::set_permissions(f.0.join("a.key"), fs::Permissions::from_mode(0o640)).unwrap();
    f.reject(cfg, "admin token must be private");
    fs::set_permissions(f.0.join("tls.key"), fs::Permissions::from_mode(0o640)).unwrap();
    f.reject("room_limit=8", "TLS private key must be private");
}
