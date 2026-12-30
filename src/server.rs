//! The page for the phone and for the settings on this computer.
//!
//! A small web server is enough: a few files, a few commands. Only devices
//! with a key get an answer. The key travels in a header that other web pages
//! cannot set, so a page from the internet cannot start a recording.

use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, TcpListener, TcpStream, UdpSocket},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use qrcodegen::{QrCode, QrCodeEcc};
use serde_json::{Value, json};

use crate::{
    control::{Command, Phase, Recorder},
    platform,
    settings::{Phone, Settings, Store, hash, random_key},
};

const PAGE: &str = include_str!("../web/index.html");
const ICON: &[u8] = include_bytes!("../web/icon.png");
/// How long a code for a new phone works.
const PAIRING: Duration = Duration::from_secs(600);
const CONNECTIONS: usize = 32;
const LONGEST_BODY: u64 = 16 << 10;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Who {
    /// The page on this computer. It may change everything.
    Here,
    Phone,
}

pub struct Server {
    pub recorder: Recorder,
    pub store: Arc<Store>,
    /// The code of the phone that is being added.
    pairing: Mutex<Option<(String, Instant)>>,
    last_phone: Mutex<Option<Instant>>,
    connections: AtomicUsize,
    port: u16,
    open: bool,
    /// Tells this program from any other that may answer to the same name.
    id: String,
}

struct Call {
    method: String,
    path: String,
    query: String,
    key: Option<String>,
    body: Vec<u8>,
}

struct Reply {
    status: &'static str,
    kind: &'static str,
    /// More lines for the head of the answer.
    extra: &'static str,
    body: Vec<u8>,
}

impl Server {
    /// Starts to answer and returns the address of the page on this computer.
    pub fn start(recorder: Recorder, store: Arc<Store>) -> io::Result<Arc<Self>> {
        let config = store.get();
        let address = if config.remote {
            Ipv4Addr::UNSPECIFIED
        } else {
            Ipv4Addr::LOCALHOST
        };
        let listener = TcpListener::bind((address, config.port))?;
        let server = Arc::new(Self {
            recorder,
            store,
            pairing: Mutex::default(),
            last_phone: Mutex::default(),
            connections: AtomicUsize::new(0),
            port: listener.local_addr()?.port(),
            open: config.remote,
            id: random_key(),
        });
        // Phones that ask for the name may get an address of the newer kind.
        let newer = if config.remote {
            Ipv6Addr::UNSPECIFIED
        } else {
            Ipv6Addr::LOCALHOST
        };
        let newer = TcpListener::bind((newer, server.port)).ok();
        for listener in [Some(listener), newer].into_iter().flatten() {
            let own = server.clone();
            thread::Builder::new().name("page".into()).spawn(move || {
                for stream in listener.incoming().flatten() {
                    own.clone().accept(stream);
                }
            })?;
        }
        Ok(server)
    }

    pub fn local_page(&self) -> String {
        let key = self.store.get().key;
        format!("http://127.0.0.1:{}/#key={key}", self.port)
    }

    fn accept(self: Arc<Self>, stream: TcpStream) {
        if self.connections.fetch_add(1, Ordering::Relaxed) >= CONNECTIONS {
            self.connections.fetch_sub(1, Ordering::Relaxed);
            return;
        }
        let own = self.clone();
        let spawned = thread::Builder::new()
            .name("page request".into())
            .stack_size(256 << 10)
            .spawn(move || {
                // A phone that disappears in the middle is nothing special.
                let _ = own.talk(&stream);
                own.connections.fetch_sub(1, Ordering::Relaxed);
            });
        if spawned.is_err() {
            self.connections.fetch_sub(1, Ordering::Relaxed);
        }
    }

    fn talk(&self, mut stream: &TcpStream) -> io::Result<()> {
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        stream.set_write_timeout(Some(Duration::from_secs(10)))?;
        let peer = stream.peer_addr()?.ip();
        if !neighbour(peer, stream.local_addr()?.ip()) {
            return Ok(());
        }
        let near = peer.is_loopback();
        let reply = match read(stream)? {
            #[cfg(windows)]
            Some(call)
                if call.method == "GET"
                    && call.path == "/api/desktop"
                    && near
                    && self.who(&call, near) == Some(Who::Here) =>
            {
                // This stream can show the desktop before recording. Only the
                // authenticated loopback window may ever subscribe to it.
                stream.set_write_timeout(Some(Duration::from_millis(750)))?;
                stream.set_nodelay(true)?;
                stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\n\
                    Cache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n\
                    Cross-Origin-Resource-Policy: same-origin\r\nConnection: close\r\n\r\n",
                )?;
                return platform::desktop_preview(&self.recorder, stream);
            }
            Some(call) => self.answer(&call, near),
            None => text("400 Bad Request", "This request is not understood"),
        };
        let head = format!(
            "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\n\
             Cache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n\
             Referrer-Policy: no-referrer\r\nX-Frame-Options: DENY\r\n\
             Connection: close\r\n{}\r\n",
            reply.status,
            reply.kind,
            reply.body.len(),
            reply.extra
        );
        stream.write_all(head.as_bytes())?;
        stream.write_all(&reply.body)
    }

    fn who(&self, call: &Call, near: bool) -> Option<Who> {
        let key = hash(call.key.as_deref()?);
        let config = self.store.get();
        if near && key == hash(&config.key) {
            return Some(Who::Here);
        }
        let known = config.phones.iter().any(|phone| phone.key == key);
        known.then_some(Who::Phone)
    }

    fn answer(&self, call: &Call, near: bool) -> Reply {
        match (call.method.as_str(), call.path.as_str()) {
            ("GET", "/") => return ok("text/html; charset=utf-8", PAGE.into()),
            ("GET", "/icon.png") => return ok("image/png", ICON.into()),
            // The page asks this under the name of the computer, to find out
            // whether the phone understands names. It tells nothing else.
            ("GET", "/api/hello") => {
                let mut reply = ok(
                    "application/json",
                    json!({ "id": self.id }).to_string().into(),
                );
                reply.extra = "Access-Control-Allow-Origin: *\r\n";
                return reply;
            }
            ("POST", "/api/pair") => return self.pair(call),
            _ => {}
        }
        let Some(who) = self.who(call, near) else {
            return text("401 Unauthorized", "This device is not connected");
        };
        let command = match (call.method.as_str(), call.path.as_str()) {
            ("GET", "/api/state") => return self.state(call, who),
            ("POST", "/api/start") => Command::Start,
            ("POST", "/api/pause") => Command::Pause,
            ("POST", "/api/resume") => Command::Resume,
            ("POST", "/api/stop") => Command::Stop,
            ("POST", "/api/settings") => return self.settings(call, who),
            ("POST", "/api/invite") if who == Who::Here => return self.invite(),
            ("POST", "/api/forget") if who == Who::Here => return self.forget(call),
            ("POST", "/api/show") if who == Who::Here => {
                let folder = self.store.get().settings.folder;
                let _ = std::fs::create_dir_all(&folder);
                platform::open(&folder.to_string_lossy());
                return ok("application/json", b"{}".to_vec());
            }
            ("POST", "/api/autostart") if who == Who::Here => return self.autostart(call),
            ("POST", "/api/play") if who == Who::Here => return self.play(call),
            _ => return text("404 Not Found", "There is nothing here"),
        };
        self.recorder.send(command);
        ok("application/json", b"{}".to_vec())
    }

    /// Waits for a change so that the page does not have to ask all the time.
    fn state(&self, call: &Call, who: Who) -> Reply {
        // Even idle remotes poll every 20 seconds. Notify the PC on arrival
        // without waking the other long polls on every request.
        const RECENT: Duration = Duration::from_secs(35);
        if who == Who::Phone {
            let previous = self.last_phone.lock().unwrap().replace(Instant::now());
            if previous.is_none_or(|t| t.elapsed() > RECENT) {
                self.recorder.refresh();
            }
        }
        let known = call
            .query
            .split('&')
            .find_map(|pair| pair.strip_prefix("after="))
            .and_then(|version| version.parse().ok());
        let status = match known {
            Some(version) => {
                // Size and free space change without a new version.
                let busy = self.recorder.status().phase == Phase::Recording;
                let limit = Duration::from_secs(if busy { 3 } else { 20 });
                self.recorder.wait(version, limit)
            }
            None => self.recorder.status(),
        };
        let config = self.store.get();
        let (width, height) = match status.phase {
            Phase::Idle => (0, 0),
            _ => (status.width, status.height),
        };
        let mut state = json!({
            "computer": platform::computer(),
            "here": who == Who::Here,
            "status": status,
            "settings": config.settings,
            "codecs": platform::codecs(),
            "films": films(&config.settings.folder),
            // Before a recording, the page estimates with a 4K picture.
            "bits": match (width, height) {
                (0, 0) => {
                    let size = config.settings.picture_size(3840, 2160);
                    config.settings.bits_per_second(size.0, size.1)
                }
                _ => config.settings.bits_per_second(width, height),
            },
        });
        if who == Who::Here {
            let names: Vec<_> = config.phones.iter().map(|p| &p.name).collect();
            state["phones"] = json!(names);
            state["phone_connected"] = json!(
                !config.phones.is_empty()
                    && self
                        .last_phone
                        .lock()
                        .unwrap()
                        .is_some_and(|t| t.elapsed() <= RECENT)
            );
            state["remote"] = json!(self.open);
            state["system"] = json!(platform::SYSTEM);
            state["autostart"] = json!(platform::autostart());
        } else {
            state["id"] = json!(self.id);
            state["name"] = json!(platform::network_name());
            // The phone needs the name of the file, not where it is.
            let file = &mut state["status"]["file"];
            let name = file.as_str().map(PathBuf::from);
            let name = name.as_deref().and_then(|path| path.file_name());
            *file = json!(name.map(|name| name.to_string_lossy()));
            state["settings"]["folder"] = Value::Null;
        }
        ok("application/json", state.to_string().into())
    }

    fn autostart(&self, call: &Call) -> Reply {
        let body: Value = serde_json::from_slice(&call.body).unwrap_or_default();
        match platform::set_autostart(body["on"] == true) {
            Ok(()) => {
                self.recorder.refresh();
                ok("application/json", b"{}".to_vec())
            }
            Err(error) => text("500 Internal Server Error", &error),
        }
    }

    fn play(&self, call: &Call) -> Reply {
        let body: Value = serde_json::from_slice(&call.body).unwrap_or_default();
        let folder = self.store.get().settings.folder;
        // Only what the page has shown can be opened.
        let known = films(&folder);
        let Some(film) = known.iter().find(|film| film["name"] == body["name"]) else {
            return text("404 Not Found", "This recording is gone");
        };
        let path = folder.join(film["name"].as_str().unwrap_or_default());
        platform::open(&path.to_string_lossy());
        ok("application/json", b"{}".to_vec())
    }

    fn settings(&self, call: &Call, who: Who) -> Reply {
        let wrong = || text("400 Bad Request", "These settings are not valid");
        let Ok(Value::Object(changes)) = serde_json::from_slice(&call.body) else {
            return wrong();
        };
        let saved = self.store.change(|config| {
            let mut all = serde_json::to_value(&config.settings).ok()?;
            for (name, value) in changes {
                // A paired phone can't extend its own access to the desktop.
                if name == "folder" && who != Who::Here {
                    return None;
                }
                *all.get_mut(&name)? = value;
            }
            let fresh: Settings = serde_json::from_value(all).ok()?;
            if !fresh.folder.is_absolute() {
                return None;
            }
            config.settings = fresh.checked();
            Some(())
        });
        match saved {
            Ok(Some(())) => {
                self.recorder.refresh();
                ok("application/json", b"{}".to_vec())
            }
            Ok(None) => wrong(),
            Err(error) => text(
                "500 Internal Server Error",
                &format!("The settings could not be saved: {error}"),
            ),
        }
    }

    /// Makes a code for one new phone.
    fn invite(&self) -> Reply {
        let Some(address) = self.open.then(home_address).flatten() else {
            return text("409 Conflict", "This computer is not in a network");
        };
        let code = random_key();
        let link = format!("http://{address}:{}/#pair={code}", self.port);
        *self.pairing.lock().unwrap() = Some((code, Instant::now()));
        let Ok(square) = QrCode::encode_text(&link, QrCodeEcc::Medium) else {
            return text("500 Internal Server Error", "The code is too long");
        };
        let rows: Vec<String> = (0..square.size())
            .map(|y| {
                let dark = |x| if square.get_module(x, y) { '1' } else { '0' };
                (0..square.size()).map(dark).collect()
            })
            .collect();
        let reply = json!({ "link": link, "square": rows });
        ok("application/json", reply.to_string().into())
    }

    fn pair(&self, call: &Call) -> Reply {
        let body: Value = serde_json::from_slice(&call.body).unwrap_or_default();
        let code = body["code"].as_str().unwrap_or_default();
        let mut pairing = self.pairing.lock().unwrap();
        let fits = pairing
            .as_ref()
            .is_some_and(|(right, since)| hash(right) == hash(code) && since.elapsed() < PAIRING);
        if !fits {
            return text("403 Forbidden", "This code is no longer valid");
        }
        let key = random_key();
        let name = body["name"].as_str().unwrap_or("Phone");
        let name = name.chars().filter(|c| !c.is_control()).take(40).collect();
        let phone = Phone {
            name,
            key: hash(&key),
        };
        if let Err(error) = self.store.change(|config| config.phones.push(phone)) {
            return text(
                "500 Internal Server Error",
                &format!("The phone could not be saved: {error}"),
            );
        }
        *pairing = None;
        drop(pairing);
        self.recorder.refresh();
        ok("application/json", json!({ "key": key }).to_string().into())
    }

    fn forget(&self, call: &Call) -> Reply {
        let body: Value = serde_json::from_slice(&call.body).unwrap_or_default();
        let index = body["phone"].as_u64().unwrap_or(u64::MAX) as usize;
        let name = body["name"].as_str().unwrap_or_default().to_owned();
        let _ = self.store.change(|config| {
            // The list may have changed since the page has shown it.
            if config.phones.get(index).is_some_and(|p| p.name == name) {
                config.phones.remove(index);
            }
        });
        self.recorder.refresh();
        ok("application/json", b"{}".to_vec())
    }
}

/// The latest recordings, newest first. Their names begin with the date.
fn films(folder: &Path) -> Vec<Value> {
    let Ok(list) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut films: Vec<_> = list
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let bytes = entry.metadata().ok().filter(|m| m.is_file())?.len();
            name.ends_with(".mp4").then_some((name, bytes))
        })
        .collect();
    films.sort_by(|a, b| b.0.cmp(&a.0));
    films
        .into_iter()
        .take(20)
        .map(|(name, bytes)| json!({ "name": name, "bytes": bytes }))
        .collect()
}

/// Addresses of the newer kind can be reached from the whole internet, because
/// no router has to translate them. Only devices at home get an answer there.
fn neighbour(peer: IpAddr, own: IpAddr) -> bool {
    match (peer, own) {
        (IpAddr::V6(peer), IpAddr::V6(own)) => {
            peer.is_loopback()
                || peer.is_unicast_link_local()
                || peer.is_unique_local()
                || peer.segments()[..4] == own.segments()[..4]
        }
        _ => true,
    }
}

/// The address of this computer in the home network. Nothing is sent.
fn home_address() -> Option<IpAddr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?;
    let address = socket.local_addr().ok()?.ip();
    (!address.is_loopback() && !address.is_unspecified()).then_some(address)
}

fn ok(kind: &'static str, body: Vec<u8>) -> Reply {
    Reply {
        status: "200 OK",
        kind,
        extra: "",
        body,
    }
}

fn text(status: &'static str, text: &str) -> Reply {
    Reply {
        status,
        kind: "text/plain; charset=utf-8",
        extra: "",
        body: text.into(),
    }
}

fn read(stream: &TcpStream) -> io::Result<Option<Call>> {
    let mut input = BufReader::new(stream.take(LONGEST_BODY * 2));
    let mut line = String::new();
    input.read_line(&mut line)?;
    let mut words = line.split_whitespace();
    let (Some(method), Some(target)) = (words.next(), words.next()) else {
        return Ok(None);
    };
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let mut call = Call {
        method: method.into(),
        path: path.into(),
        query: query.into(),
        key: None,
        body: Vec::new(),
    };
    let mut length = 0;
    loop {
        line.clear();
        if input.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        let Some((name, value)) = line.trim_end().split_once(':') else {
            break;
        };
        match name.to_ascii_lowercase().as_str() {
            "x-key" => call.key = Some(value.trim().into()),
            "content-length" => match value.trim().parse() {
                Ok(value) if value <= LONGEST_BODY => length = value,
                _ => return Ok(None),
            },
            _ => {}
        }
    }
    input.take(length).read_to_end(&mut call.body)?;
    Ok((call.body.len() as u64 == length).then_some(call))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(port: u16, method: &str, path: &str, key: &str, body: &str) -> (u16, String) {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let length = body.len();
        write!(
            stream,
            "{method} {path} HTTP/1.1\r\nX-Key: {key}\r\n\
             Content-Length: {length}\r\n\r\n{body}"
        )
        .unwrap();
        let mut reply = String::new();
        stream.read_to_string(&mut reply).unwrap();
        let (head, body) = reply.split_once("\r\n\r\n").unwrap();
        (head[9..12].parse().unwrap(), body.into())
    }

    #[test]
    fn the_internet_gets_no_answer() {
        let ip = |text: &str| text.parse::<IpAddr>().unwrap();
        let own = ip("2001:db8:1:2::10");
        assert!(neighbour(ip("2001:db8:1:2:aa::7"), own));
        assert!(neighbour(ip("fe80::1"), ip("fe80::2")));
        assert!(neighbour(ip("::1"), ip("::1")));
        assert!(!neighbour(ip("2001:db8:1:3::7"), own));
        assert!(neighbour(ip("192.168.1.7"), ip("192.168.1.2")));
    }

    #[test]
    fn only_paired_phones_get_in_and_they_cannot_choose_the_folder() {
        let folder = std::env::temp_dir().join(format!("aruanrec-{}", random_key()));
        let store = Arc::new(Store::open(folder.join("settings.json")));
        // Port 0 takes a free one, and nothing outside can connect.
        store
            .change(|config| (config.port, config.remote) = (0, false))
            .unwrap();
        let recorder = Recorder::new(store.clone(), |_| ());
        let server = Server::start(recorder, store.clone()).unwrap();
        let port = server.port;
        let ask = |method, path, key: &str, body: &str| ask(port, method, path, key, body);

        assert_eq!(ask("GET", "/", "", "").0, 200);
        for path in ["/api/start", "/api/settings", "/api/invite"] {
            assert_eq!(ask("POST", path, "", "{}").0, 401);
        }
        assert_eq!(ask("POST", "/api/pair", "", r#"{"code":""}"#).0, 403);

        let code = random_key();
        *server.pairing.lock().unwrap() = Some((code.clone(), Instant::now()));
        let body = json!({ "code": code, "name": "Test" }).to_string();
        let (status, reply) = ask("POST", "/api/pair", "", &body);
        assert_eq!(status, 200);
        let reply: Value = serde_json::from_str(&reply).unwrap();
        let phone = reply["key"].as_str().unwrap();
        // The code works only once.
        assert_eq!(ask("POST", "/api/pair", "", &body).0, 403);

        assert_eq!(ask("GET", "/api/state", phone, "").0, 200);
        assert_eq!(ask("GET", "/api/preview", "", "").0, 401);
        assert_eq!(ask("GET", "/api/preview", phone, "").0, 404);
        assert_eq!(ask("GET", "/api/desktop", phone, "").0, 404);
        let preview = r#"{"allow_phone_preview":true}"#;
        assert_eq!(ask("POST", "/api/settings", phone, preview).0, 400);
        let switches = r#"{"keep_phone_awake":false,"exclude_taskbar":true,"sounds":false}"#;
        assert_eq!(ask("POST", "/api/settings", phone, switches).0, 200);
        let controls = store.get().settings;
        assert!(controls.exclude_taskbar && !controls.keep_phone_awake && !controls.sounds);
        let rate = r#"{"rate":30}"#;
        assert_eq!(ask("POST", "/api/settings", phone, rate).0, 200);
        assert_eq!(store.get().settings.rate, 30);
        let own = json!({ "folder": folder.join("films") }).to_string();
        assert_eq!(ask("POST", "/api/settings", phone, &own).0, 400);
        assert_eq!(ask("POST", "/api/invite", phone, "").0, 404);
        assert_eq!(
            ask("POST", "/api/autostart", phone, r#"{"on":true}"#).0,
            404
        );
        // Everybody may ask who is there, but learns nothing about the computer.
        let hello = json!({ "id": server.id }).to_string();
        assert_eq!(ask("GET", "/api/hello", "", ""), (200, hello));
        let here = store.get().key;
        assert_eq!(ask("POST", "/api/settings", &here, &own).0, 200);

        let forget = r#"{"phone":0,"name":"Test"}"#;
        assert_eq!(ask("POST", "/api/forget", &here, forget).0, 200);
        assert_eq!(ask("GET", "/api/state", phone, "").0, 401);
        std::fs::remove_dir_all(folder).unwrap();
    }
}
