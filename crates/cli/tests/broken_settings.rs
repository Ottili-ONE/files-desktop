//! A settings file that cannot be read must not send files anywhere the person did not choose.

use std::process::Command;

#[test]
fn run_and_sync_stop_when_the_settings_cannot_be_read() {
    let home = std::env::temp_dir().join(format!("ottili-files-broken-settings-{}", std::process::id()));
    let config = home.join("config/prod");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(config.join("settings.toml"), "sync_root = \"/chosen\"\nsync_root = \"/twice\"\n").unwrap();
    for command in ["run", "sync"] {
        let out = Command::new(env!("CARGO_BIN_EXE_ottili-files"))
            .arg(command)
            .env("HOME", &home)
            .env("OTTILI_FILES_HOME", &home)
            .env("OTTILI_FILES_URL", "http://127.0.0.1:9")
            .env("LANG", "en_US.UTF-8")
            .env_remove("LC_ALL")
            .env_remove("LC_MESSAGES")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{command} went on");
        assert!(said.contains("Nothing was synced"), "{command}: {said}");
        assert!(!home.join("Ottili Files").exists(), "{command} made a folder of its own");
    }
    std::fs::remove_dir_all(&home).unwrap();
}
