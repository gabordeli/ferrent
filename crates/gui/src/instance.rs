//! One GUI process per user.
//!
//! Opening a `.torrent` runs `ferrent-gui %F` from the desktop entry, which
//! without a hand-over is a second window next to the running one. The first
//! process binds a per-user socket; a later start forwards its positional
//! arguments and exits, and the running window opens the Add modal with them.
//!
//! The socket is best-effort: when it cannot be bound the GUI still starts,
//! it just loses the single-instance property for that run.

use std::path::PathBuf;

use iced::futures::Stream;

/// The harness (`--measure`) starts its own window next to any real one, and
/// a forwarded instance would print nothing, so it always runs on its own.
fn harness() -> bool {
    std::env::args_os().any(|arg| arg == "--measure" || arg == "--auto")
}

/// The per-user socket: `$XDG_RUNTIME_DIR` when it exists, else the temp
/// directory with the user's name in the file name.
#[cfg(unix)]
fn socket_path() -> PathBuf {
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR") {
        let dir = PathBuf::from(dir);
        if dir.is_dir() {
            return dir.join("ferrent-gui.sock");
        }
    }
    let user = std::env::var("USER")
        .or_else(|_| std::env::var("LOGNAME"))
        .unwrap_or_else(|_| "ferrent".to_owned());
    std::env::temp_dir().join(format!("ferrent-gui-{user}.sock"))
}

/// The primary instance's listener; set once in [`forward_or_listen`].
#[cfg(unix)]
static LISTENER: std::sync::OnceLock<std::os::unix::net::UnixListener> = std::sync::OnceLock::new();

/// True when this process should run the app; false when it handed its
/// arguments to the already running instance and should exit.
#[cfg(unix)]
pub fn forward_or_listen() -> bool {
    use std::os::unix::fs::PermissionsExt as _;

    if harness() {
        return true;
    }
    let path = socket_path();
    if hand_over(&path) {
        return false;
    }
    // A socket file without a listener is left behind by a crash.
    let _ = std::fs::remove_file(&path);
    let Ok(listener) = std::os::unix::net::UnixListener::bind(&path) else {
        return true;
    };
    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    let _ = listener.set_nonblocking(true);
    let _ = LISTENER.set(listener);
    true
}

/// Hands the positional arguments to the running instance.
#[cfg(unix)]
fn hand_over(path: &std::path::Path) -> bool {
    use std::io::Write as _;

    let Ok(mut socket) = std::os::unix::net::UnixStream::connect(path) else {
        return false;
    };
    let _ = socket.set_write_timeout(Some(std::time::Duration::from_secs(2)));
    if socket.write_all(&payload()).is_err() {
        return false;
    }
    let _ = socket.flush();
    true
}

/// One positional argument per line; flags are the second instance's own.
#[cfg(any(unix, test))]
fn payload() -> Vec<u8> {
    let mut text = String::new();
    for arg in std::env::args_os().skip(1) {
        let arg = arg.to_string_lossy();
        if arg.starts_with('-') || arg.contains('\n') {
            continue;
        }
        text.push_str(&arg);
        text.push('\n');
    }
    text.into_bytes()
}

/// The arguments another instance handed over, one batch per connection.
#[cfg(unix)]
pub fn stream() -> impl Stream<Item = Vec<PathBuf>> {
    use std::time::Duration;

    iced::futures::stream::unfold(None::<tokio::net::UnixListener>, |listener| async move {
        let listener = match listener {
            Some(listener) => listener,
            None => {
                let std_listener = LISTENER.get()?.try_clone().ok()?;
                tokio::net::UnixListener::from_std(std_listener).ok()?
            }
        };
        loop {
            match listener.accept().await {
                Ok((socket, _)) => return Some((read_args(socket).await, Some(listener))),
                Err(_) => tokio::time::sleep(Duration::from_millis(200)).await,
            }
        }
    })
}

#[cfg(unix)]
async fn read_args(mut socket: tokio::net::UnixStream) -> Vec<PathBuf> {
    use tokio::io::AsyncReadExt as _;

    let mut text = String::new();
    let mut buffer = [0u8; 4096];
    loop {
        match socket.read(&mut buffer).await {
            Ok(0) => break,
            Ok(read) => {
                text.push_str(&String::from_utf8_lossy(&buffer[..read]));
                if text.len() > 64 * 1024 {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(PathBuf::from)
        .collect()
}

#[cfg(not(unix))]
pub fn forward_or_listen() -> bool {
    true
}

#[cfg(not(unix))]
pub fn stream() -> impl Stream<Item = Vec<PathBuf>> {
    iced::futures::stream::empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_payload_keeps_positional_args_only() {
        // The test binary's own arguments are flags, so the payload is empty;
        // the shape is what matters here (one path per line, no flags).
        let text = String::from_utf8(payload()).expect("utf-8");
        assert!(!text.lines().any(|line| line.starts_with('-')));
    }
}
