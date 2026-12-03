//! The server side of the endpoint: an accept thread, one thread per client
//! and the hand-off to the application thread.
//!
//! Requests that act on the session (`send`, `status`, ...) are jobs the
//! application thread takes with `take_jobs` and answers. Requests that wait
//! for received text (`read`, `expect`, `subscribe`) never reach the
//! application: its loop calls `publish` with the text it received, and the
//! client threads wait on that.

use std::io::BufReader;
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use interprocess::local_socket::traits::Listener as _;
use interprocess::local_socket::{Listener, Stream};

use super::endpoint::{BindError, Endpoint};
use super::protocol::{
    parse_request, read_line, write_reply, Action, Matcher, Reply, Request, MAX_LINE, MAX_PAYLOAD,
};

/// Clients served at once.
const MAX_CLIENTS: usize = 32;
/// Text chunks a waiting client may fall behind before it is dropped.
const CHUNK_QUEUE: usize = 1024;
/// How long a client thread waits for the application thread.
const APP_TIMEOUT: Duration = Duration::from_secs(5);
/// An empty frame `subscribe` sends this often, which also finds a gone client.
const HEARTBEAT: Duration = Duration::from_secs(5);
const ACCEPT_RETRY: Duration = Duration::from_millis(100);
const STOPPED: &str = "endpoint closed or receiving too slowly";

/// A request for the application thread.
pub struct Job {
    pub action: Action,
    reply: Sender<Reply>,
}

impl Job {
    pub fn answer(self, reply: Reply) {
        // The client may have given up already.
        let _ = self.reply.send(reply);
    }
}

#[derive(Default)]
struct HubState {
    closed: bool,
    waiting: Vec<SyncSender<String>>,
}

/// Fans received text out to the clients that wait for it.
#[derive(Default)]
struct Hub {
    state: Mutex<HubState>,
}

impl Hub {
    fn lock(&self) -> std::sync::MutexGuard<'_, HubState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Text published from now on. Dropping the receiver unsubscribes.
    fn subscribe(&self) -> Receiver<String> {
        let (sender, receiver) = mpsc::sync_channel(CHUNK_QUEUE);
        let mut state = self.lock();
        if !state.closed {
            state.waiting.push(sender);
        }
        receiver
    }

    /// Never blocks: a client that fell `CHUNK_QUEUE` chunks behind or went
    /// away is dropped.
    fn publish(&self, text: &str) {
        if text.is_empty() {
            return;
        }
        let mut state = self.lock();
        state
            .waiting
            .retain(|sender| sender.try_send(text.to_string()).is_ok());
    }

    fn close(&self) {
        let mut state = self.lock();
        state.closed = true;
        state.waiting.clear();
    }
}

struct Shared {
    hub: Hub,
    jobs: Sender<Job>,
    clients: AtomicUsize,
}

/// One of the `MAX_CLIENTS` places; given back on drop.
struct Slot(Arc<Shared>);

impl Slot {
    fn take(shared: &Arc<Shared>) -> Option<Self> {
        if shared.clients.fetch_add(1, Ordering::AcqRel) >= MAX_CLIENTS {
            shared.clients.fetch_sub(1, Ordering::AcqRel);
            return None;
        }
        Some(Self(shared.clone()))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.clients.fetch_sub(1, Ordering::AcqRel);
    }
}

/// A listening endpoint, driven from the application thread.
pub struct Host {
    endpoint: Endpoint,
    shared: Arc<Shared>,
    jobs: Receiver<Job>,
    stop: Arc<AtomicBool>,
}

impl Host {
    pub fn start(endpoint: Endpoint) -> Result<Self, BindError> {
        let listener = endpoint.listen()?;
        let (jobs_in, jobs) = mpsc::channel();
        let shared = Arc::new(Shared {
            hub: Hub::default(),
            jobs: jobs_in,
            clients: AtomicUsize::new(0),
        });
        let stop = Arc::new(AtomicBool::new(false));
        let spawned = thread::Builder::new().name("control-accept".into()).spawn({
            let (shared, stop) = (shared.clone(), stop.clone());
            move || accept_loop(listener, shared, stop)
        });
        if let Err(error) = spawned {
            endpoint.remove();
            return Err(BindError::Io(error));
        }
        Ok(Self {
            endpoint,
            shared,
            jobs,
            stop,
        })
    }

    #[cfg(all(test, unix))]
    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    /// Hands the text received since the last call to the waiting clients.
    pub fn publish(&self, text: &str) {
        self.shared.hub.publish(text);
    }

    /// The requests clients made since the last call.
    pub fn take_jobs(&self) -> Vec<Job> {
        self.jobs.try_iter().collect()
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.shared.hub.close();
        // `accept` blocks, so a connection wakes the thread to see the flag.
        let _ = self.endpoint.connect();
        self.endpoint.remove();
    }
}

fn accept_loop(listener: Listener, shared: Arc<Shared>, stop: Arc<AtomicBool>) {
    loop {
        let accepted = listener.accept();
        if stop.load(Ordering::Acquire) {
            return;
        }
        match accepted {
            Ok(stream) => spawn_client(stream, &shared),
            Err(_) => thread::sleep(ACCEPT_RETRY),
        }
    }
}

fn spawn_client(stream: Stream, shared: &Arc<Shared>) {
    let Some(slot) = Slot::take(shared) else {
        let _ = write_reply(&mut &stream, &Reply::err("too many clients"));
        return;
    };
    let shared = shared.clone();
    // On failure the closure, and with it the stream and the slot, is dropped.
    let _ = thread::Builder::new()
        .name("control-client".into())
        .spawn(move || {
            let _slot = slot;
            serve_client(&stream, &shared);
        });
}

fn serve_client(stream: &Stream, shared: &Shared) {
    let mut reader = BufReader::new(stream);
    let mut writer = stream;
    loop {
        let line = match read_line(&mut reader, MAX_LINE) {
            Ok(Some(line)) => line,
            Ok(None) => return,
            Err(error) => {
                let _ = write_reply(&mut writer, &Reply::err(error.to_string()));
                return;
            }
        };
        let reply = match parse_request(&line) {
            Ok(Request::Act(action)) => ask_app(&shared.jobs, action),
            Ok(Request::Read(wait)) => collect(&shared.hub, wait),
            Ok(Request::Expect(wait, text)) => expect(&shared.hub, wait, text),
            Ok(Request::Subscribe) => {
                stream_text(&shared.hub, &mut writer);
                return;
            }
            Err(message) => Reply::err(message),
        };
        if write_reply(&mut writer, &reply).is_err() {
            return;
        }
    }
}

fn ask_app(jobs: &Sender<Job>, action: Action) -> Reply {
    let (reply, answer) = mpsc::channel();
    if jobs.send(Job { action, reply }).is_err() {
        return Reply::err(STOPPED);
    }
    answer
        .recv_timeout(APP_TIMEOUT)
        .unwrap_or_else(|_| Reply::err("the terminal did not answer"))
}

enum Received {
    Text(String),
    Timeout,
    Stopped,
}

fn receive(text: &Receiver<String>, deadline: Instant) -> Received {
    let left = deadline.saturating_duration_since(Instant::now());
    match text.recv_timeout(left) {
        // Under a flood the queue never runs dry; the deadline still holds.
        Ok(_) if left.is_zero() => Received::Timeout,
        Ok(chunk) => Received::Text(chunk),
        Err(RecvTimeoutError::Timeout) => Received::Timeout,
        Err(RecvTimeoutError::Disconnected) => Received::Stopped,
    }
}

/// `read`: all text received during `wait`.
fn collect(hub: &Hub, wait: Duration) -> Reply {
    let text = hub.subscribe();
    let deadline = Instant::now() + wait;
    let mut got = String::new();
    loop {
        match receive(&text, deadline) {
            Received::Text(chunk) => got.push_str(&chunk),
            Received::Timeout => return Reply::Ok(got),
            Received::Stopped => return Reply::err(STOPPED),
        }
        if got.len() >= MAX_PAYLOAD {
            return Reply::Ok(got);
        }
    }
}

/// `expect`: the text received until `needle` appeared.
fn expect(hub: &Hub, wait: Duration, needle: String) -> Reply {
    let text = hub.subscribe();
    let deadline = Instant::now() + wait;
    let mut matcher = Matcher::new(needle);
    loop {
        match receive(&text, deadline) {
            Received::Text(chunk) => {
                if let Some(found) = matcher.push(&chunk) {
                    return Reply::Ok(found);
                }
                if matcher.buffered() > MAX_PAYLOAD {
                    return Reply::err("too much text before a match");
                }
            }
            Received::Timeout => return Reply::err("timeout"),
            Received::Stopped => return Reply::err(STOPPED),
        }
    }
}

/// `subscribe`: one frame per received chunk until the client goes away.
fn stream_text(hub: &Hub, out: &mut impl Write) {
    let text = hub.subscribe();
    loop {
        let reply = match text.recv_timeout(HEARTBEAT) {
            Ok(chunk) => Reply::Ok(chunk),
            Err(RecvTimeoutError::Timeout) => Reply::ok(),
            Err(RecvTimeoutError::Disconnected) => Reply::err(STOPPED),
        };
        let stopped = matches!(reply, Reply::Err(_));
        if write_reply(out, &reply).is_err() || stopped {
            return;
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicU32;

    use super::*;
    use crate::control::client;

    static NEXT: AtomicU32 = AtomicU32::new(0);

    /// A short private directory for sockets, removed on drop.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("rst{}-{id}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn endpoint(&self, name: &str) -> Endpoint {
            Endpoint::at(self.0.join(format!("{name}.sock")))
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Runs `request` on another thread.
    fn spawn(host: &Host, request: &str) -> thread::JoinHandle<Reply> {
        let endpoint = host.endpoint().clone();
        let line = request.to_string();
        thread::spawn(move || {
            let stream = endpoint.connect().unwrap();
            client::request_once(&stream, &line).unwrap()
        })
    }

    /// Plays the application until `client` has its reply: answers jobs with
    /// `app` and publishes `feed` (one chunk per entry, over and over, as a
    /// stream with no start to wait for).
    fn pump(
        host: &Host,
        client: thread::JoinHandle<Reply>,
        feed: &[&str],
        mut app: impl FnMut(Action) -> Reply,
    ) -> Reply {
        let mut chunks = feed.iter().cycle();
        while !client.is_finished() {
            for job in host.take_jobs() {
                let reply = app(job.action.clone());
                job.answer(reply);
            }
            if !feed.is_empty() {
                host.publish(chunks.next().unwrap());
            }
            thread::sleep(Duration::from_millis(2));
        }
        client.join().unwrap()
    }

    fn exchange(
        host: &Host,
        request: &str,
        feed: &[&str],
        app: impl FnMut(Action) -> Reply,
    ) -> Reply {
        pump(host, spawn(host, request), feed, app)
    }

    fn nothing(request: Action) -> Reply {
        panic!("unexpected job {request:?}");
    }

    #[test]
    fn send_reaches_the_application_with_its_escapes_resolved() {
        let dir = TempDir::new();
        let host = Host::start(dir.endpoint("a")).unwrap();
        let mut seen = Vec::new();
        let reply = exchange(&host, "sendln AT\\r\\x1b", &[], |request| {
            seen.push(request);
            Reply::ok()
        });
        assert_eq!(reply, Reply::ok());
        assert_eq!(seen, [Action::SendLn("AT\r\u{1b}".into())]);
    }

    #[test]
    fn status_returns_the_payload_the_application_gives() {
        let dir = TempDir::new();
        let host = Host::start(dir.endpoint("a")).unwrap();
        let reply = exchange(&host, "status", &[], |request| {
            assert_eq!(request, Action::Status);
            Reply::Ok("port: /dev/ttyUSB0\nlink: open\n".into())
        });
        assert_eq!(reply, Reply::Ok("port: /dev/ttyUSB0\nlink: open\n".into()));
        let failed = exchange(&host, "break", &[], |_| Reply::err("The port is not open"));
        assert_eq!(failed, Reply::err("The port is not open"));
    }

    #[test]
    fn a_bad_request_is_an_error_reply_and_the_connection_goes_on() {
        let dir = TempDir::new();
        let host = Host::start(dir.endpoint("a")).unwrap();
        let reply = exchange(&host, "frob 1", &[], nothing);
        assert!(matches!(reply, Reply::Err(message) if message.contains("frob")));
        let reply = exchange(&host, "sendhex 4", &[], nothing);
        assert!(matches!(reply, Reply::Err(_)));
    }

    #[test]
    fn expect_matches_text_split_over_chunks() {
        let dir = TempDir::new();
        let host = Host::start(dir.endpoint("a")).unwrap();
        // Wherever the request starts in this stream, a match is split.
        let feed = ["boot\r\nlo", "gin", ": ", "x"];
        let reply = exchange(&host, "expect 5000 login: ", &feed, nothing);
        let Reply::Ok(text) = reply else {
            panic!("{reply:?}");
        };
        assert!(text.ends_with("login: "), "{text:?}");
        assert!(text.len() < 64, "{text:?}");
    }

    #[test]
    fn expect_times_out_and_read_returns_what_came() {
        let dir = TempDir::new();
        let host = Host::start(dir.endpoint("a")).unwrap();
        let reply = exchange(&host, "expect 150 never", &["abc"], nothing);
        assert_eq!(reply, Reply::err("timeout"));
        let Reply::Ok(text) = exchange(&host, "read 100", &["abc"], nothing) else {
            panic!();
        };
        assert!(text.len() >= 3 && text.len() % 3 == 0, "{text:?}");
        assert!(text.starts_with("abc"), "{text:?}");
        assert_eq!(exchange(&host, "read 50", &[], nothing), Reply::ok());
    }

    #[test]
    fn subscribe_streams_until_the_client_leaves() {
        use crate::control::protocol::read_reply;

        let dir = TempDir::new();
        let host = Host::start(dir.endpoint("a")).unwrap();
        let stream = host.endpoint().connect().unwrap();
        (&stream).write_all(b"subscribe\n").unwrap();
        // The subscription starts once the server has read the request.
        let done = Arc::new(AtomicBool::new(false));
        let feeder = thread::spawn({
            let (shared, done) = (host.shared.clone(), done.clone());
            move || {
                while !done.load(Ordering::Relaxed) {
                    shared.hub.publish("tick");
                    thread::sleep(Duration::from_millis(2));
                }
            }
        });
        let mut reader = BufReader::new(&stream);
        let mut got = String::new();
        while got.len() < 8 {
            if let Some(Reply::Ok(text)) = read_reply(&mut reader).unwrap() {
                got.push_str(&text);
            }
        }
        done.store(true, Ordering::Relaxed);
        feeder.join().unwrap();
        assert!(
            got.starts_with("tick") && got.len().is_multiple_of(4),
            "{got:?}"
        );
        drop(reader);
        drop(stream);
        // A publish finds the client gone and drops its subscription.
        for _ in 0..400 {
            host.publish("x");
            if host.shared.hub.lock().waiting.is_empty() {
                return;
            }
            thread::sleep(Duration::from_millis(5));
        }
        panic!("the subscription outlived its client");
    }

    #[test]
    fn several_clients_are_served_at_once() {
        let dir = TempDir::new();
        let host = Host::start(dir.endpoint("a")).unwrap();
        let status = spawn(&host, "status");
        let send = spawn(&host, "send hi");
        // The application holds the first request while the second is served.
        let mut held = None;
        while held.is_none() || !send.is_finished() {
            for job in host.take_jobs() {
                if job.action == Action::Status {
                    held = Some(job);
                } else {
                    job.answer(Reply::ok());
                }
            }
            thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(send.join().unwrap(), Reply::ok());
        assert!(!status.is_finished());
        held.unwrap().answer(Reply::Ok("up".into()));
        assert_eq!(status.join().unwrap(), Reply::Ok("up".into()));
    }

    #[test]
    fn a_live_endpoint_is_in_use_and_a_stale_socket_is_replaced() {
        let dir = TempDir::new();
        let endpoint = dir.endpoint("a");
        let host = Host::start(endpoint.clone()).unwrap();
        assert!(matches!(
            Host::start(endpoint.clone()),
            Err(BindError::InUse)
        ));
        drop(host);
        assert!(!endpoint.path().exists(), "the socket is removed on exit");

        let stale = std::os::unix::net::UnixListener::bind(endpoint.path()).unwrap();
        drop(stale);
        assert!(endpoint.path().exists());
        let host = Host::start(endpoint.clone()).unwrap();
        assert_eq!(
            exchange(&host, "status", &[], |_| Reply::Ok("up".into())),
            Reply::Ok("up".into())
        );
    }

    #[test]
    fn a_file_that_is_not_a_socket_is_left_alone() {
        let dir = TempDir::new();
        let endpoint = dir.endpoint("a");
        std::fs::write(endpoint.path(), b"mine").unwrap();
        assert!(Host::start(endpoint.clone()).is_err());
        assert_eq!(std::fs::read(endpoint.path()).unwrap(), b"mine");
    }

    #[test]
    fn the_socket_directory_is_made_private() {
        let dir = TempDir::new();
        std::fs::set_permissions(&dir.0, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _host = Host::start(dir.endpoint("a")).unwrap();
        let mode = std::fs::metadata(&dir.0).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }

    #[test]
    fn listing_shows_live_endpoints_only() {
        let dir = TempDir::new();
        let live = Host::start(dir.endpoint("live")).unwrap();
        let stale = std::os::unix::net::UnixListener::bind(dir.0.join("dead.sock")).unwrap();
        drop(stale);
        assert_eq!(super::super::endpoint::list_in(&dir.0).unwrap(), ["live"]);
        drop(live);
    }
}
