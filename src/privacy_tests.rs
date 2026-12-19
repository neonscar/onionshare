//! The share must never tell visitors where it runs: no IP address of this computer,
//! no host name, user name or local paths. These tests send every kind of request a
//! visitor can make, including ones that fail, and search all answers for such traces.

use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, UdpSocket};
use std::sync::Arc;

use reqwest::blocking::{Client, Response};
use reqwest::header::ACCEPT;

use crate::chat_room::ChatRoom;
use crate::client_auth::ClientAuthKey;
use crate::keyshare::KeyshareDesk;
use crate::keystore::KeyStore;
use crate::password_guard::PasswordGuard;
use crate::server::{self, ServerState};

const PASSWORD: &str = "geheim123";
#[cfg(unix)]
const READ_ONLY: u32 = 0o500;
#[cfg(unix)]
const WRITABLE: u32 = 0o700;
// Documentation address (RFC 5737): connecting a UDP socket sends nothing,
// it only makes the system pick the address it would use towards the internet
const ROUTED_PROBE: (Ipv4Addr, u16) = (Ipv4Addr::new(192, 0, 2, 1), 9);

/// Everything that would point to this computer if a visitor saw it.
fn local_traces(server: SocketAddr, root: &str) -> Vec<String> {
    let mut traces = vec![
        root.to_owned(),
        server.port().to_string(),
        Ipv4Addr::LOCALHOST.to_string(),
        "localhost".to_owned(),
    ];
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).unwrap();
    if socket.connect(ROUTED_PROBE).is_ok()
        && let Ok(local) = socket.local_addr()
        && local.ip() != IpAddr::V4(Ipv4Addr::UNSPECIFIED)
    {
        traces.push(local.ip().to_string());
    }
    if let Ok(host) = fs::read_to_string("/etc/hostname") {
        traces.push(host.trim().to_owned());
    }
    for variable in ["HOME", "USER", "USERPROFILE", "USERNAME", "COMPUTERNAME"] {
        if let Ok(value) = std::env::var(variable) {
            traces.push(value);
        }
    }
    // Too short values would match by chance, e.g. a port inside a file size
    traces.retain(|trace| trace.len() >= 4);
    traces
}

struct Visit {
    what: String,
    text: String,
}

fn record(what: &str, response: Response) -> Visit {
    let mut text = format!("{}\n", response.status());
    for (name, value) in response.headers() {
        text.push_str(&format!(
            "{name}: {}\n",
            value.to_str().unwrap_or("<binary>")
        ));
    }
    text.push_str(&response.text().unwrap_or_default());
    Visit {
        what: what.to_owned(),
        text,
    }
}

#[test]
fn answers_to_visitors_reveal_nothing_about_this_computer() {
    let dirs = tempfile::tempdir().unwrap();
    let root = dirs.path().join("shared");
    fs::create_dir_all(root.join("sub")).unwrap();
    fs::create_dir(root.join("locked")).unwrap();
    fs::write(root.join("a.txt"), "hello").unwrap();
    let root = root.canonicalize().unwrap();
    // Uploads into this folder fail, and the error must not name the folder.
    // Windows has no such mode for folders, so this case runs on Unix only
    #[cfg(unix)]
    set_mode(&root.join("locked"), READ_ONLY);

    let host_keys = KeyStore::at(dirs.path().join("host-keys"));
    let room = Arc::new(ChatRoom::new(None));
    let desk = Arc::new(KeyshareDesk::new(host_keys, Arc::clone(&room)));
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let state = ServerState {
        root: Arc::new(root.clone()),
        upload: true,
        chat: Some(Arc::clone(&room)),
        password: Some(Arc::new(PasswordGuard::new(PASSWORD).unwrap())),
        keyshare: Some(Arc::clone(&desk)),
    };
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.spawn(server::serve(listener, state, std::future::pending()));

    let base = format!("http://{address}");
    let http = Client::new();
    let get = |path: &str| {
        http.get(format!("{base}{path}"))
            .basic_auth("x", Some(PASSWORD))
    };
    let post = |path: &str| {
        http.post(format!("{base}{path}"))
            .basic_auth("x", Some(PASSWORD))
    };
    let upload = |name: &str| {
        reqwest::blocking::multipart::Form::new().part(
            "file",
            reqwest::blocking::multipart::Part::text("data").file_name(name.to_owned()),
        )
    };

    let mut visits = vec![
        record("no password", http.get(format!("{base}/")).send().unwrap()),
        record("listing", get("/").send().unwrap()),
        record("subfolder", get("/sub/").send().unwrap()),
        record("folder redirect", get("/sub").send().unwrap()),
        record("file", get("/a.txt").send().unwrap()),
        record("missing", get("/nope").send().unwrap()),
        record("traversal", get("/..%2F..%2Fetc%2Fpasswd").send().unwrap()),
        record("hidden", get("/.keys/").send().unwrap()),
        record(
            "method",
            http.delete(format!("{base}/a.txt"))
                .basic_auth("x", Some(PASSWORD))
                .send()
                .unwrap(),
        ),
        record("chat page", get("/.chat/").send().unwrap()),
        record("chat script", get("/.chat/chat.js").send().unwrap()),
        record(
            "chat send",
            post("/.chat/send")
                .form(&[("nick", "eve"), ("text", "hi")])
                .send()
                .unwrap(),
        ),
        record(
            "chat poll",
            get("/.chat/messages?after=0&session=evesession&nick=eve")
                .send()
                .unwrap(),
        ),
        record(
            "upload",
            post("/sub/")
                .header(ACCEPT, "text/plain")
                .multipart(upload("up.txt"))
                .send()
                .unwrap(),
        ),
        record(
            "bad upload name",
            post("/sub/").multipart(upload(".hidden")).send().unwrap(),
        ),
        record(
            "broken upload",
            post("/sub/").body("not multipart").send().unwrap(),
        ),
        record(
            "unoffered keyshare",
            post("/.chat/keyshare")
                .form(&[("session", "evesession"), ("key", "nonsense")])
                .send()
                .unwrap(),
        ),
    ];

    #[cfg(unix)]
    {
        visits.push(record(
            "failing upload",
            post("/locked/").multipart(upload("x.txt")).send().unwrap(),
        ));
        set_mode(&root.join("locked"), WRITABLE);
        assert!(visits.last().unwrap().text.starts_with("500"));
    }

    // A keyshare that fails while storing the key: its reason names local folders.
    // A file where the guests folder belongs makes storing fail on every system
    let eve = room.session_id("evesession").unwrap();
    desk.offer(eve);
    let keys_dir = dirs.path().join("host-keys");
    fs::create_dir_all(&keys_dir).unwrap();
    fs::write(keys_dir.join("guests"), "not a folder").unwrap();
    let line = ClientAuthKey::generate().authorized_client_line();
    visits.push(record(
        "failing keyshare",
        post("/.chat/keyshare")
            .form(&[("session", "evesession"), ("key", line.as_str())])
            .send()
            .unwrap(),
    ));
    assert!(
        visits
            .iter()
            .any(|visit| visit.what == "failing keyshare" && visit.text.starts_with("403"))
    );
    let traces = local_traces(address, root.to_str().unwrap());
    for visit in &visits {
        for trace in &traces {
            assert!(
                !visit.text.contains(trace.as_str()),
                "The answer to '{}' contains {trace:?}:\n{}",
                visit.what,
                visit.text
            );
        }
    }
}

#[cfg(unix)]
fn set_mode(path: &std::path::Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}
