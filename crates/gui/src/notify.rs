//! Desktop notifications ("this computer was signed out", "many files were removed"). Best effort:
//! a system without a notification service simply shows nothing, the status window says it anyway.
pub fn show(title: &str, body: &str) {
    let (title, body) = (title.to_string(), body.to_string());
    // Some systems block until the bubble is gone, so never do this on the interface thread.
    std::thread::spawn(move || {
        let mut n = notify_rust::Notification::new();
        n.summary(&title).body(&body).appname("Ottili Files");
        let _ = n.show();
    });
}
