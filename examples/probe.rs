//! Checks the real Wi-Fi adapter: `cargo run --example probe`
//!
//! Prints each setting, then switches background scan off and streaming mode on
//! for a moment, watching from a second session, and undoes both again.

use lagnosis::engine::{Choices, Engine, Radio, Tweak};
use lagnosis::wlan::Client;

fn show(label: &str, client: &Client) {
    for a in client.adapters().expect("list adapters") {
        println!("{label:<34} {:?}", a.link);
        for t in Tweak::ALL {
            match client.get(a.id, t) {
                Ok(v) => println!("    {t:?}: {}", if v { "on" } else { "off" }),
                Err(e) => println!("    {t:?}: n/a ({e})"),
            }
        }
    }
}

fn main() {
    let watcher = Client::open().expect("open the Wi-Fi service");
    show("before", &watcher);

    let worker = Client::open().expect("open a second session");
    let mut engine = Engine::new(false);
    let choices = Choices {
        disable_autoconfig: false,
        disable_background_scan: true,
        enable_streaming_mode: true,
    };
    for r in engine.apply(&worker, &choices).expect("apply") {
        println!("applied to {}; refused: {:?}", r.adapter.name, r.refused);
    }
    show("tweaked", &watcher);

    engine.release_all(&worker);
    show("after undoing", &watcher);

    engine.apply(&worker, &choices).expect("apply again");
    show("tweaked again", &watcher);
    drop(worker); // what a crash looks like to Windows
    std::thread::sleep(std::time::Duration::from_millis(500));
    show("after closing without undoing", &watcher);
}
