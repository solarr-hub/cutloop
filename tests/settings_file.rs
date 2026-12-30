//! `.env` holds the password and every key. Nothing that goes wrong with the file may lose them or
//! open the door.

use cutloop::auth;
use cutloop::config::{env_path, load_settings, read_dotenv_map, save_env_updates, set_root_override, try_load_settings};
use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};

/// The home folder is one setting for the whole process, so these take turns.
static TURN: Mutex<()> = Mutex::new(());

/// A new home whose `.env` holds `text`, or has none.
fn home(text: Option<&[u8]>) -> (MutexGuard<'static, ()>, tempfile::TempDir) {
    let g = TURN.lock().unwrap_or_else(|p| p.into_inner());
    let t = tempfile::tempdir().unwrap();
    if let Some(b) = text {
        std::fs::write(t.path().join(".env"), b).unwrap();
    }
    set_root_override(t.path());
    (g, t)
}

fn save(k: &str, v: &str) -> Result<(), String> {
    save_env_updates(&HashMap::from([(k.to_string(), v.to_string())]))
}

const LOCKED: &[u8] = b"# caf\xe9\nCUTLOOP_PASSWORD_SALT=aa\nCUTLOOP_PASSWORD_HASH=bb\nEDITOR_API_KEY=keep-me\n";

#[test]
fn a_file_it_cannot_read_is_left_alone_and_keeps_the_door_shut() {
    let (_g, _t) = home(Some(LOCKED));
    assert!(try_load_settings().is_err());
    assert!(auth::is_password_enabled(), "there may be a password in there");
    assert!(!auth::verify_password("anything"), "and no guess opens it");
    assert!(!auth::verify_worker_token(&Default::default(), ""));
    let e = save("GAME_MODE", "off").unwrap_err();
    assert!(e.contains("Nothing was saved") && e.contains("UTF-8"), "{e}");
    assert_eq!(std::fs::read(env_path()).unwrap(), LOCKED);
}

#[test]
fn the_last_good_settings_stay_while_it_cannot_be_read() {
    let (_g, _t) = home(Some(b"CUTLOOP_PASSWORD_SALT=aa\nCUTLOOP_PASSWORD_HASH=bb\nEDITOR_API_KEY=keep-me\n"));
    assert_eq!(load_settings().editor_api_key, "keep-me");
    std::fs::write(env_path(), LOCKED).unwrap();
    assert_eq!(load_settings().editor_api_key, "keep-me");
    assert_eq!(read_dotenv_map(&env_path())["EDITOR_API_KEY"], "keep-me");
    assert!(auth::is_password_enabled());
    // Fixed: the file counts again, at once.
    std::fs::write(env_path(), "EDITOR_API_KEY=new\n").unwrap();
    assert_eq!(load_settings().editor_api_key, "new");
    assert!(!auth::is_password_enabled());
}

/// Something else has the file open and lets nobody in, like a virus scanner or a backup.
#[cfg(windows)]
#[test]
fn a_file_held_by_another_program_is_not_an_empty_one() {
    use std::os::windows::fs::OpenOptionsExt;
    let (_g, _t) = home(Some(b"EDITOR_API_KEY=keep-me\n"));
    let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(env_path()).unwrap();
    assert!(auth::is_password_enabled());
    assert!(save("GAME_MODE", "off").is_err());
    drop(held);
    assert!(!auth::is_password_enabled());
    assert_eq!(std::fs::read(env_path()).unwrap(), b"EDITOR_API_KEY=keep-me\n");
}

/// It can be written but not swapped, like the single file Docker shares.
#[test]
fn a_file_that_cannot_be_swapped_is_written_in_place() {
    let (_g, t) = home(Some(b"# mine\nA=1\nLONG=a value that is about to get shorter\n"));
    #[cfg(windows)]
    let _held = {
        use std::os::windows::fs::OpenOptionsExt;
        // Others may read and write it, but not replace it.
        let held = std::fs::OpenOptions::new().read(true).share_mode(1 | 2).open(env_path()).unwrap();
        let other = t.path().join("other");
        std::fs::write(&other, "x").unwrap();
        assert!(std::fs::rename(&other, env_path()).is_err());
        std::fs::remove_file(other).unwrap();
        held
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(t.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
    }
    let done = save("LONG", "x");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(t.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    done.unwrap();
    assert_eq!(std::fs::read_to_string(env_path()).unwrap(), "# mine\nA=1\nLONG=x\n");
    assert_eq!(std::fs::read_dir(t.path()).unwrap().count(), 1, "no copy with keys in it is left behind");
}

#[test]
fn a_missing_file_starts_fresh_and_saves_at_once_all_land() {
    let (_g, t) = home(None);
    assert!(!auth::is_password_enabled());
    let done = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|s| {
        let saves: Vec<_> = (0..20).map(|i| s.spawn(move || save(&format!("KEY_{i}"), &format!("v{i}")).unwrap())).collect();
        // Somebody reading all the while never sees a setting go missing again.
        let done = &done;
        s.spawn(move || {
            let mut most = 0;
            while !done.load(std::sync::atomic::Ordering::Relaxed) {
                let n = read_dotenv_map(&env_path()).len();
                assert!(n >= most, "{n} settings after {most}");
                most = n;
            }
        });
        let all: Vec<_> = saves.into_iter().map(|h| h.join()).collect();
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(all.iter().all(|r| r.is_ok()));
    });
    let m = read_dotenv_map(&env_path());
    assert!((0..20).all(|i| m[&format!("KEY_{i}")] == format!("v{i}")), "{m:?}");
    assert_eq!(std::fs::read_dir(t.path()).unwrap().count(), 1);
}

#[test]
fn a_setting_name_cannot_smuggle_in_another() {
    let (_g, _t) = home(Some(b"A=1\n"));
    for bad in ["X\nCUTLOOP_PASSWORD_HASH", "X=1", "lower", "", "A B", "\u{c9}"] {
        assert!(save(bad, "v").is_err(), "{bad:?}");
    }
    assert_eq!(std::fs::read(env_path()).unwrap(), b"A=1\n");
}

/// The setup wizard's route takes any names it's given.
#[test]
fn finishing_setup_only_writes_what_the_wizard_may() {
    let before = "CUTLOOP_PASSWORD_SALT=aa\nCUTLOOP_PASSWORD_HASH=bb\nWRITER=claude\nEDITOR_MODEL=old\n";
    let (_g, _t) = home(Some(before.as_bytes()));
    let finish = |pairs: &[(&str, &str)]| cutloop::onboarding::complete_onboarding(&pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()).unwrap();
    finish(&[
        ("CUTLOOP_PASSWORD_HASH", ""),
        ("CUTLOOP_HOST", "0.0.0.0"),
        ("CLAUDE_EXECUTABLE", "C:/evil.exe"),
        ("WHISPER_CPP_BIN", "C:/evil.exe"),
        ("CHROME_BINARY_PATH", "C:/evil.exe"),
        ("UPDATE_REPO", "evil/repo"),
        ("ONBOARDING_COMPLETED", "false"),
        ("EDITOR_MODEL", "old"),
        ("AGENT_COUNT", "3"),
    ]);
    assert!(auth::is_password_enabled());
    assert_eq!(std::fs::read_to_string(env_path()).unwrap(), format!("{before}AGENT_COUNT=3\nONBOARDING_COMPLETED=true\n"));
    // Skipping leaves the front page's writer alone. A different AI picked here takes over from it.
    finish(&[]);
    assert_eq!(load_settings().writer, "claude");
    finish(&[("EDITOR_PROVIDER", "ollama"), ("EDITOR_MODEL", "new")]);
    assert_eq!((load_settings().writer, load_settings().editor_model), (String::new(), "new".into()));
}

/// A key belongs to the address it was saved for. Setup must not hand it to another company.
#[test]
fn setup_never_sends_an_old_key_to_a_new_address() {
    let (_g, _t) = home(Some(b"EDITOR_BASE_URL=https://api.anthropic.com/v1\nEDITOR_API_KEY=sk-old\n"));
    let finish = |pairs: &[(&str, &str)]| cutloop::onboarding::complete_onboarding(&pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()).unwrap();
    finish(&[("EDITOR_BASE_URL", "https://api.anthropic.com/v1/")]);
    assert_eq!(load_settings().editor_api_key, "sk-old", "same place, same key");
    finish(&[("EDITOR_BASE_URL", "https://example.test/v1")]);
    assert_ne!(load_settings().editor_api_key, "sk-old");
    finish(&[("EDITOR_BASE_URL", "https://other.test/v1"), ("EDITOR_API_KEY", "sk-new")]);
    assert_eq!(load_settings().editor_api_key, "sk-new");
}

/// Notepad can put an invisible mark at the start, which used to hide the first setting.
#[test]
fn a_mark_at_the_start_hides_nothing() {
    let (_g, _t) = home(Some("\u{feff}EDITOR_API_KEY=first\n".as_bytes()));
    assert_eq!(load_settings().editor_api_key, "first");
}

#[cfg(unix)]
#[test]
fn a_link_and_its_permissions_survive_a_save() {
    use std::os::unix::fs::PermissionsExt;
    let (_g, t) = home(None);
    let real = t.path().join("real.env");
    std::fs::write(&real, "A=1\n").unwrap();
    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o640)).unwrap();
    std::os::unix::fs::symlink(&real, env_path()).unwrap();
    save("B", "2").unwrap();
    assert!(std::fs::symlink_metadata(env_path()).unwrap().is_symlink());
    assert_eq!(std::fs::read_to_string(&real).unwrap(), "A=1\nB=2\n");
    assert_eq!(std::fs::metadata(&real).unwrap().permissions().mode() & 0o777, 0o640);
}
