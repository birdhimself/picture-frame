//! Tells systemd how the program is doing. Outside of systemd it does nothing.

use std::os::unix::net::UnixDatagram;

pub fn ready() {
    notify("READY=1");
}

/// Must be called more often than the service's WatchdogSec, or it's restarted.
pub fn alive() {
    notify("WATCHDOG=1");
}

fn notify(message: &str) {
    if let Some(path) = std::env::var_os("NOTIFY_SOCKET") {
        let sent = UnixDatagram::unbound().and_then(|socket| socket.send_to(message.as_bytes(), path));
        if let Err(err) = sent {
            eprintln!("systemd: {err}");
        }
    }
}
