//! Single instance (plan §7.0): a second `kdcp` (for example Finder opening a project while KDCP
//! is running) hands its paths to the running one over a Unix socket and exits.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

use crossbeam_channel::{Receiver, Sender, unbounded};

/// What this process is.
pub enum Role {
    /// The running instance: paths other launches sent arrive on the receiver.
    Primary(Receiver<Vec<PathBuf>>),
    /// Another instance is running and has been given the paths: quit.
    Forwarded,
}

fn socket_path(config_dir: &Path) -> PathBuf {
    config_dir.join("kdcp.sock")
}

/// Forwards `paths` to a running instance, or becomes the primary one. `wake` is called when
/// paths arrive (to repaint the window).
pub fn claim(
    config_dir: &Path,
    paths: &[PathBuf],
    wake: impl Fn() + Send + 'static,
) -> std::io::Result<Role> {
    std::fs::create_dir_all(config_dir)?;
    let sock = socket_path(config_dir);
    if let Ok(mut stream) = UnixStream::connect(&sock) {
        // An empty message just brings the running window to the front.
        let mut msg = String::new();
        for p in paths {
            msg += &p.to_string_lossy();
            msg.push('\n');
        }
        msg.push('\n');
        stream.write_all(msg.as_bytes())?;
        return Ok(Role::Forwarded);
    }
    // Nobody answered: a leftover socket file is stale.
    let _ = std::fs::remove_file(&sock);
    let listener = UnixListener::bind(&sock)?;
    let (tx, rx) = unbounded();
    std::thread::spawn(move || serve(listener, tx, wake));
    Ok(Role::Primary(rx))
}

fn serve(listener: UnixListener, tx: Sender<Vec<PathBuf>>, wake: impl Fn()) {
    for stream in listener.incoming().flatten() {
        let mut paths = Vec::new();
        for line in BufReader::new(stream).lines().map_while(Result::ok) {
            if line.is_empty() {
                break;
            }
            paths.push(PathBuf::from(line));
        }
        if tx.send(paths).is_err() {
            return;
        }
        wake();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn second_launch_hands_over_its_paths() {
        let dir = tempfile::tempdir().unwrap();
        let Role::Primary(rx) = claim(dir.path(), &[], || {}).unwrap() else {
            panic!("first launch is the primary")
        };
        let paths = vec![PathBuf::from("/a/Film"), PathBuf::from("/b/dcp")];
        assert!(matches!(
            claim(dir.path(), &paths, || {}).unwrap(),
            Role::Forwarded
        ));
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), paths);
    }

    #[test]
    fn a_stale_socket_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        // A socket file nobody listens on (as after a crash).
        drop(UnixListener::bind(socket_path(dir.path())).unwrap());
        assert!(matches!(
            claim(dir.path(), &[], || {}).unwrap(),
            Role::Primary(_)
        ));
    }
}
