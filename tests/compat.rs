use ps5_captures::Store;
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    process::{Command, Output},
};
use tempfile::TempDir;

fn fixture() -> (TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::at(dir.path().into()).unwrap();
    fs::write(store.meta(),json!([
        {"item":{"id":"gabc","sceTitleName":"Home / World","ugcType":"1","fileSize":"123","uploadDate":"2025-03-01T10:00:00Z"},"fileName":"custom.png"},
        {"item":{"id":"gabd","sceTitleName":"Two","ugcType":2,"uploadDate":"2025-04-04T11:00:00.234Z"},"fileName":"missing.mp4"},
        {"item":{"id":"empty","ugcType":1},"fileName":"empty.png"},
        {"future":"unsupported"}
    ]).to_string()).unwrap();
    for file in ["custom.png", "clip_gabd.mp4"] {
        fs::write(store.media.join(file), b"content").unwrap()
    }
    fs::write(store.media.join("empty.png"), b"").unwrap();
    (dir, store)
}
fn cli(store: &Store, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ps5ctl"))
        .env("PS5CAPTURES_ROOT", &store.root)
        .args(args)
        .output()
        .unwrap()
}
fn stdout(out: Output) -> String {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

#[test]
fn command_defaults_filters_and_copy_collisions() {
    let (_dir, s) = fixture();
    let latest: Value = serde_json::from_str(&stdout(cli(&s, &["latest", "--json"]))).unwrap();
    assert_eq!(latest[0]["id"], "gabd");
    assert_eq!(
        stdout(cli(&s, &["path"])),
        s.media.join("custom.png").to_str().unwrap()
    );
    assert_eq!(
        stdout(cli(&s, &["path", "BD"])),
        s.media.join("clip_gabd.mp4").to_str().unwrap()
    );
    assert!(!cli(&s, &["path", "gab"]).status.success());
    assert!(!cli(&s, &["list", "-n", "0"]).status.success());
    let json: Value = serde_json::from_str(&stdout(cli(
        &s,
        &["ls", "-g", "world", "-t", "photo", "--json"],
    )))
    .unwrap();
    assert_eq!(json[0]["fileSize"], 123);
    assert_eq!(json[0].as_object().unwrap().len(), 9);
    assert_eq!(json.as_array().unwrap().len(), 1);
    let args = ["copy", "latest", "-o", s.root.to_str().unwrap()];
    let a = stdout(cli(&s, &args));
    let b = stdout(cli(&s, &args));
    assert_ne!(a, b);
    assert!(b.ends_with(" (2).png"));
    assert_eq!(fs::read(a).unwrap(), b"content");
}
#[test]
fn preserves_unknown_records_and_damaged_metadata() {
    let (_dir, s) = fixture();
    assert_eq!(s.repair(|_| {}).unwrap(), 2);
    let records: Value = serde_json::from_slice(&fs::read(s.meta()).unwrap()).unwrap();
    assert_eq!(records[1]["fileName"], "clip_gabd.mp4");
    assert_eq!(records[3]["future"], "unsupported");
    assert_eq!(s.repair(|_| {}).unwrap(), 0);
    fs::write(s.meta(), b"[bad").unwrap();
    assert!(s.repair(|_| {}).is_err());
    assert_eq!(fs::read(s.meta()).unwrap(), b"[bad");
    assert_eq!(
        fs::read_dir(&s.root)
            .unwrap()
            .flatten()
            .filter(|f| f.file_name().to_string_lossy().starts_with("meta.json."))
            .count(),
        2
    );
}
#[test]
fn repair_only_removes_stale_scratch_files_while_locked() {
    use std::time::{Duration, SystemTime};
    let (_dir, s) = fixture();
    let old = SystemTime::now() - Duration::from_secs(3700);
    let stale = [
        ".one.download-123456.part",
        ".two.remux-abcdef.mp4",
        ".screenshot.download-Ax04zf.part",
        ".three.download-20935213-39C3-41FA-989C-2745252EA815.ts",
    ];
    let kept = [
        "one.download-123456.part",
        ".user-file",
        ".tmpfolder",
        ".other.download-notes.txt",
    ];
    for name in stale.iter().chain(&kept) {
        fs::File::create(s.media.join(name))
            .unwrap()
            .set_modified(old)
            .unwrap();
    }
    let link = s.media.join(".link.remux-123456.mp4");
    symlink(s.media.join(kept[0]), &link).unwrap();
    let recent = s.media.join(".new.download-123456.part");
    fs::write(&recent, b"recent").unwrap();
    let lock = fs::File::create(s.root.join(".sync.lock")).unwrap();
    lock.lock().unwrap();
    assert_eq!(s.repair(|_| {}).unwrap(), 0);
    assert!(stale.iter().all(|n| s.media.join(n).exists()));
    lock.unlock().unwrap();
    drop(lock);
    s.repair(|_| {}).unwrap();
    assert!(stale.iter().all(|n| !s.media.join(n).exists()));
    assert!(kept.iter().all(|n| s.media.join(n).exists()));
    assert!(recent.exists() && link.is_symlink());
}

#[test]
fn logout_preserves_a_damaged_session_and_refuses_a_future_version() {
    let (_dir, s) = fixture();
    let path = s.root.join("auth.json");
    fs::write(&path, "{broken").unwrap();
    s.sign_out().unwrap();
    assert!(s.session(false).unwrap().is_none());
    assert!(fs::read_dir(&s.root).unwrap().flatten().any(|f| {
        f.file_name()
            .to_string_lossy()
            .starts_with("auth.json.corrupt-")
    }));
    fs::write(&path, r#"{"version":2}"#).unwrap();
    assert!(s.sign_out().is_err());
    assert!(path.exists());
}

#[test]
fn refuses_links_and_traversal() {
    let (_dir, s) = fixture();
    fs::write(s.root.join("private"), b"outside").unwrap();
    symlink(s.root.join("private"), s.media.join("link.png")).unwrap();
    fs::write(s.meta(),r#"[{"item":{"id":"link"},"fileName":"link.png"},{"item":{"id":"../q"},"fileName":"../private"}]"#).unwrap();
    assert!(s.captures().unwrap().is_empty());
    symlink(s.root.join("private"), s.root.join("auth.json")).unwrap();
    assert!(s.session(false).is_err());
}
#[test]
fn whoami_redacts_tokens_and_preserves_newer_or_corrupt_auth() {
    let (_dir, s) = fixture();
    let auth = s.root.join("auth.json");
    let mut data = json!({"version":1,"accessToken":"secret","refreshToken":"secret","expiresAt":"2099-01-01T00:00:00Z","refreshExpiresAt":"2099-02-01T00:00:00Z"});
    fs::write(&auth, data.to_string()).unwrap();
    let out = stdout(cli(&s, &["whoami", "--json"]));
    assert!(!out.contains("secret"));
    assert!(out.contains("authFile"));
    assert_eq!(
        fs::metadata(&auth).unwrap().permissions().mode() & 0o777,
        0o600
    );
    data["version"] = 2.into();
    fs::write(&auth, data.to_string()).unwrap();
    assert!(s.session(false).is_err());
    assert!(auth.exists());
    fs::write(&auth, "broken").unwrap();
    assert!(s.session(false).is_err());
    assert!(!auth.exists());
    assert!(s.session(false).unwrap().is_none());
}
#[cfg(feature = "desktop")]
#[test]
fn headless_never_requires_a_window_or_login_prompt() {
    let (_dir, s) = fixture();
    let out = Command::new(env!("CARGO_BIN_EXE_PS5Captures"))
        .arg("--sync")
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .env("PS5CAPTURES_ROOT", &s.root)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("Not signed in"));
}
