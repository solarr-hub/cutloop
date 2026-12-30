//! A pinned home wins over CUTLOOP_DB_PATH, so a test can never write to somebody's real database.
//! In a file of its own, because the environment belongs to the whole process.

#[test]
fn a_pinned_home_keeps_its_own_database() {
    let tmp = tempfile::tempdir().unwrap();
    let elsewhere = tmp.path().join("real").join("cutloop.db");
    let home = tmp.path().join("home");
    unsafe { std::env::set_var("CUTLOOP_DB_PATH", &elsewhere) };
    assert_eq!(cutloop::db::db_path(), elsewhere, "without a pinned home the setting counts");
    cutloop::config::set_root_override(&home);
    let used = cutloop::db::db_path();
    assert!(used.ends_with("data/cutloop.db") && used != elsewhere, "{}", used.display());
    cutloop::db::list_vods(Some("nobody"));
    assert!(used.is_file() && !elsewhere.exists());
}
