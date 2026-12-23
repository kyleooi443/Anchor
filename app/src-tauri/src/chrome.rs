use crate::model::Rect;
use crate::platform::{Browser, ChromeWindow};
use interprocess::local_socket::{prelude::*, ListenerOptions, Name, Stream};
use serde_json::{json, Value};
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const MAX_FRAME: usize = 1024 * 1024;
const HOST: &str = "org.workspacegroups.host";
// From the "key" in extension/manifest.json.
const EXTENSION_ID: &str = "inlcagknbadkldiacichjdnhjeanddnk";

pub fn write_frame(out: &mut impl Write, value: &Value) -> io::Result<()> {
    let body = serde_json::to_vec(value)?;
    out.write_all(&(body.len() as u32).to_ne_bytes())?;
    out.write_all(&body)?;
    out.flush()
}

pub fn read_frame(input: &mut impl Read) -> io::Result<Value> {
    let mut length = [0; 4];
    input.read_exact(&mut length)?;
    let length = u32::from_ne_bytes(length) as usize;
    if length > MAX_FRAME {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "message too large"));
    }
    let mut body = vec![0; length];
    input.read_exact(&mut body)?;
    Ok(serde_json::from_slice(&body)?)
}

/// Where the app keeps its files. On Mac the folder is private to the user.
pub fn data_dir() -> PathBuf {
    #[cfg(windows)]
    let dir = PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join("org.workspacegroups");
    #[cfg(not(windows))]
    let dir = PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
        .join("Library/Application Support/org.workspacegroups");
    let _ = std::fs::create_dir_all(&dir);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    dir
}

/// Socket path on Mac, pipe name on Windows.
pub fn default_endpoint() -> String {
    #[cfg(windows)]
    return format!("{HOST}.{}", std::env::var("USERNAME").unwrap_or_default());
    #[cfg(not(windows))]
    data_dir().join("chrome.sock").to_string_lossy().into_owned()
}

fn name(endpoint: &str) -> io::Result<Name<'_>> {
    #[cfg(windows)]
    return endpoint.to_ns_name::<interprocess::local_socket::GenericNamespaced>();
    #[cfg(not(windows))]
    endpoint.to_fs_name::<interprocess::local_socket::GenericFilePath>()
}

fn connect(endpoint: &str) -> io::Result<Stream> {
    Stream::connect(name(endpoint)?)
}

struct Connection { stream: Arc<Stream>, replies: Receiver<Value> }

pub struct ChromeBridge { connection: Arc<Mutex<Option<Connection>>>, next: AtomicU64 }

impl ChromeBridge {
    pub fn listen(endpoint: &str) -> Result<ChromeBridge, String> {
        #[cfg(unix)]
        let _ = std::fs::remove_file(endpoint); // left over from a previous run
        let listener = name(endpoint)
            .and_then(|n| ListenerOptions::new().name(n).create_sync())
            .map_err(|e| e.to_string())?;
        let connection = Arc::new(Mutex::new(None));
        let slot = connection.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let stream = Arc::new(stream);
                let recv = stream.clone();
                let (tx, replies) = channel();
                std::thread::spawn(move || {
                    while let Ok(value) = read_frame(&mut &*recv) {
                        if tx.send(value).is_err() { break; }
                    }
                });
                // The newest connection wins: version 1 supports one Chrome profile.
                *slot.lock().unwrap() = Some(Connection { stream, replies });
            }
        });
        Ok(ChromeBridge { connection, next: AtomicU64::new(0) })
    }

    fn request(&self, mut message: Value) -> Result<Value, String> {
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        message["id"] = id.into();
        let mut slot = self.connection.lock().unwrap();
        let connection = slot.as_mut().ok_or("extension not connected")?;
        let reply = write_frame(&mut &*connection.stream, &message).map_err(|e| e.to_string()).and_then(|_| loop {
            let reply = connection.replies.recv_timeout(Duration::from_secs(5))
                .map_err(|_| "extension not connected".to_string())?;
            if reply["id"] == id { break Ok(reply); }
        });
        match reply {
            Ok(reply) if reply["ok"] == true => Ok(reply["data"].clone()),
            Ok(reply) => Err(reply["data"].as_str().unwrap_or("Chrome refused").to_string()),
            Err(e) => { *slot = None; Err(e) }
        }
    }
}

impl Browser for ChromeBridge {
    fn windows(&self) -> Result<Vec<ChromeWindow>, String> {
        serde_json::from_value(self.request(json!({ "cmd": "list" }))?).map_err(|e| e.to_string())
    }
    fn open(&self, tabs: &[String], frame: Option<Rect>) -> Result<i64, String> {
        self.request(json!({ "cmd": "open", "tabs": tabs, "frame": frame }))?
            .as_i64().ok_or_else(|| "Chrome did not return a window".into())
    }
    fn close(&self, id: i64) -> Result<(), String> {
        self.request(json!({ "cmd": "close", "windowId": id })).map(|_| ())
    }
}

/// Chrome starts this process; it passes messages between Chrome and the running app.
pub fn run_relay() {
    let Ok(stream) = connect(&default_endpoint()) else { return };
    let stream = Arc::new(stream);
    let send = stream.clone();
    std::thread::spawn(move || {
        let mut stdin = io::stdin().lock();
        while let Ok(value) = read_frame(&mut stdin) {
            if write_frame(&mut &*send, &value).is_err() { break; }
        }
        std::process::exit(0);
    });
    let mut stdout = io::stdout().lock();
    while let Ok(value) = read_frame(&mut &*stream) {
        if write_frame(&mut stdout, &value).is_err() { break; }
    }
}

/// Tells Chrome where the relay program is.
pub fn register_host() -> Result<(), String> {
    let manifest = json!({
        "name": HOST,
        "description": "Workspace Groups",
        "path": std::env::current_exe().map_err(|e| e.to_string())?,
        "type": "stdio",
        "allowed_origins": [format!("chrome-extension://{EXTENSION_ID}/")],
    });
    #[cfg(windows)]
    let folder = data_dir();
    #[cfg(not(windows))]
    let folder = PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
        .join("Library/Application Support/Google/Chrome/NativeMessagingHosts");
    let file = folder.join(format!("{HOST}.json"));
    std::fs::create_dir_all(&folder)
        .and_then(|_| std::fs::write(&file, manifest.to_string()))
        .map_err(|e| format!("{}: {e}", file.display()))?;
    #[cfg(windows)]
    {
        let key = format!(r"HKCU\Software\Google\Chrome\NativeMessagingHosts\{HOST}");
        use std::os::windows::process::CommandExt;
        let status = std::process::Command::new("reg")
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW: no console flash
            .args(["add", &key, "/ve", "/t", "REG_SZ", "/d"]).arg(&file).arg("/f")
            .status().map_err(|e| e.to_string())?;
        if !status.success() { return Err("could not register with Chrome".into()); }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::Browser;

    #[test]
    fn frame_round_trips() {
        let mut bytes = Vec::new();
        write_frame(&mut bytes, &serde_json::json!({ "id": 1 })).unwrap();
        assert_eq!(read_frame(&mut bytes.as_slice()).unwrap()["id"], 1);
    }

    #[test]
    fn oversized_frame_is_an_error() {
        let bytes = (MAX_FRAME as u32 + 1).to_ne_bytes();
        assert!(read_frame(&mut bytes.as_slice()).is_err());
    }

    fn endpoint(name: &str) -> String {
        if cfg!(windows) { format!("wg-test-{name}-{}", std::process::id()) }
        else { format!("/tmp/wg-test-{name}-{}.sock", std::process::id()) }
    }

    #[test]
    fn without_extension_the_error_says_so() {
        let bridge = ChromeBridge::listen(&endpoint("none")).unwrap();
        assert!(bridge.windows().unwrap_err().contains("not connected"));
    }

    #[test]
    fn lists_windows_from_a_connected_peer() {
        let at = endpoint("peer");
        let bridge = ChromeBridge::listen(&at).unwrap();
        let peer = connect(&at).unwrap();
        std::thread::spawn(move || {
            let request = read_frame(&mut &peer).unwrap();
            assert_eq!(request["cmd"], "list");
            let window = serde_json::json!({ "id": 5, "tabs": ["a"], "frame": { "x": 0, "y": 0, "w": 1, "h": 1 }, "incognito": false });
            write_frame(&mut &peer, &serde_json::json!({ "id": request["id"], "ok": true, "data": [window] })).unwrap();
        });
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert_eq!(bridge.windows().unwrap()[0].id, 5);
    }
}
