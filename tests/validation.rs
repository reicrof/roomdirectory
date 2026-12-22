use std::{env, fs, path::PathBuf, process::Command};

#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};

const ROOM: &str = "[[rooms]]\nhost='arena.test'\nport=42000\nkey_file='a.key'\n";
const OTHER: &str = "[[rooms]]\nhost='arena.test'\nport=42001\nkey_file='b.key'\n";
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
        fixture.key("b.key", &"7654dcba".repeat(8));
        fixture
    }

    fn key(&self, name: &str, value: &str) {
        let path = self.0.join(name);
        fs::write(&path, value).unwrap();
        #[cfg(unix)]
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }

    fn reject(&self, rooms: &str, expected: &str) {
        let header = "listen='127.0.0.1:42001'\ncertificate='cert.pem'\nprivate_key='tls.key'\n";
        let config = self.0.join("directory.toml");
        fs::write(&config, format!("{header}{rooms}")).unwrap();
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
fn invalid_or_reused_credentials() {
    let f = Fixture::new("keys");
    f.key("b.key", &DUMMY.repeat(8));
    f.reject(&format!("{ROOM}{OTHER}"), "unique registration key");
    for invalid in [DUMMY.repeat(7), format!("{}Z", &DUMMY.repeat(8)[1..])] {
        f.key("a.key", &invalid);
        f.reject(ROOM, "64 hexadecimal characters");
    }
    #[cfg(unix)]
    {
        f.key("a.key", &DUMMY.repeat(8));
        fs::set_permissions(f.0.join("a.key"), fs::Permissions::from_mode(0o640)).unwrap();
        f.reject(ROOM, "registration key must be private");
    }
}

#[test]
fn conflicting_destinations_and_case_insensitive_names() {
    let f = Fixture::new("duplicates");
    let duplicate = OTHER
        .replace("arena.test", "ARENA.TEST")
        .replace("42001", "42000");
    f.reject(&format!("{ROOM}{duplicate}"), "duplicate destination");
    let pair = format!("{ROOM}name='CHARLES'\nalias='ABCD'\n{OTHER}");
    for fields in [
        "name='charles'",
        "name='aBcd'",
        "name='other'\nalias='abcd'",
    ] {
        f.reject(&format!("{pair}{fields}"), "duplicate name or alias");
    }
}

#[test]
fn imn_reservations_require_an_explicit_name() {
    let f = Fixture::new("reserved");
    // Accepting an operator's name must reach key validation without needing a TLS fixture.
    f.key("a.key", DUMMY);
    for digit in 0..=9 {
        let name = format!("iMn{digit}");
        f.reject(&format!("{ROOM}name='{name}'"), "64 hexadecimal characters");
        f.reject(
            &format!("{ROOM}name='other'\nalias='{name}'"),
            "alias requires",
        );
    }
}

#[test]
fn invalid_hosts_and_unknown_options() {
    let f = Fixture::new("options");
    for host in [
        "0.0.0.0",
        "ff02::1",
        "-bad.test",
        "bad..test",
        "game.test/path",
    ] {
        f.reject(&ROOM.replace("arena.test", host), "invalid destination");
    }
    f.reject(
        &format!("{ROOM}name='imn0'\non_demand=true"),
        "named and on demand",
    );
    f.reject(&format!("{ROOM}key='{DUMMY}'"), "invalid directory TOML");
}

#[test]
fn stored_assignment_must_be_a_unique_generated_code() {
    let f = Fixture::new("leases");
    let pool = format!("{ROOM}on_demand=true\nlease_file='active.lease'\n");
    for invalid in ["IMN0", "AB", "GAME\n", "5555", ""] {
        fs::write(f.0.join("active.lease"), invalid).unwrap();
        f.reject(&pool, "invalid lease");
    }
    fs::write(f.0.join("active.lease"), "GAME").unwrap();
    f.reject(
        &format!("{pool}{OTHER}name='game'"),
        "duplicate name or alias",
    );
    f.reject(
        &format!("{pool}{OTHER}on_demand=true\nlease_file='active.lease'"),
        "duplicate lease file",
    );
}

#[test]
fn admin_requires_loopback_and_a_separate_private_token() {
    let f = Fixture::new("admin");
    let check = |listen: &str, token: &str, why: &str| {
        f.reject(
            &format!("[admin]\nlisten='{listen}'\ntoken_file='{token}'\n{ROOM}"),
            why,
        );
    };
    for invalid in [
        "0.0.0.0:8080",
        "[::]:8080",
        "192.168.1.20:8080",
        "127.0.0.1:0",
    ] {
        check(invalid, "b.key", "loopback address");
    }
    check("127.0.0.1:8080", "a.key", "separate admin token");
    check("[::1]:8080", "missing.key", "reading admin token");
    fs::set_permissions(f.0.join("b.key"), fs::Permissions::from_mode(0o644)).unwrap();
    check("127.0.0.1:8080", "b.key", "admin token must be private");
}

#[test]
fn relay_port_is_unprivileged_and_may_share_discovery() {
    let f = Fixture::new("relay-port");
    for port in [0, 53, 1023] {
        f.reject(
            &format!("relay_port = {port}\n{ROOM}"),
            "relay_port requires",
        );
    }
    // Both modes must get past port validation without requiring a TLS fixture.
    for port in [42001, 42006] {
        f.reject(
            &format!("relay_port = {port}\n{ROOM}"),
            "reading TLS private key",
        );
    }
}

#[test]
fn guest_capacity_requires_an_ipv4_relay_and_has_a_hard_cap() {
    let f = Fixture::new("guest");
    f.reject("guest_rooms=1\n", "requires relay_port");
    f.reject("guest_rooms=17\nrelay_port=42001\n", "up to 16");
    f.reject("guest_rooms=0\n", "at least one room");
}

#[test]
fn live_limit_defaults_require_their_respective_service_and_are_bounded() {
    let f = Fixture::new("limits");
    f.reject(&format!("relay_kib_s=512\n{ROOM}"), "relay_kib_s requires");
    f.reject(
        &format!("guest_idle_s=90\nrelay_port=42001\n{ROOM}"),
        "guest_idle_s requires",
    );
    for (rate, seconds, expected) in [
        (15, 600, "relay_kib_s requires"),
        (32769, 600, "relay_kib_s requires"),
        (16, 4, "guest_idle_s requires"),
        (16, 86401, "guest_idle_s requires"),
        (16, 5, "reading TLS private key"),
        (32768, 86400, "reading TLS private key"),
    ] {
        f.reject(
            &format!(
                "guest_rooms=1\nrelay_port=42001\nrelay_kib_s={rate}\nguest_idle_s={seconds}\n"
            ),
            expected,
        );
    }
}
