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
use std::mem;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use interprocess::local_socket::traits::Listener as _;
use interprocess::local_socket::{Listener, Stream};

use super::endpoint::{self, BindError, Claim, Endpoint};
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
/// How long dropping a `Host` waits for its threads before it lets them go.
const SHUTDOWN_WAIT: Duration = Duration::from_secs(1);
const SHUTDOWN_POLL: Duration = Duration::from_millis(2);
const STOPPED: &str = "endpoint closed or receiving too slowly";

/// Not yet taken by the application thread, nor given up by the client.
const PENDING: u8 = 0;
/// The application thread runs it.
const CLAIMED: u8 = 1;
/// The client stopped waiting; it never runs.
const CANCELLED: u8 = 2;

/// A request for the application thread.
pub struct Job {
    pub action: Action,
    reply: Sender<Reply>,
    state: Arc<AtomicU8>,
    deadline: Instant,
}

impl Job {
    /// Answers the client with what `serve` returns for the action, unless
    /// the client already stopped waiting: then nothing runs, because the
    /// client was told it failed.
    pub fn run(self, serve: impl FnOnce(&Action) -> Reply) {
        let claimed = Instant::now() < self.deadline
            && self
                .state
                .compare_exchange(PENDING, CLAIMED, Ordering::AcqRel, Ordering::Acquire)
                .is_ok();
        if claimed {
            // The client waits for a claimed job, so it is still there.
            let _ = self.reply.send(serve(&self.action));
        }
    }
}

#[derive(Default)]
struct HubState {
    closed: bool,
    next: u64,
    waiting: Vec<(u64, SyncSender<String>)>,
}

/// Fans received text out to the clients that wait for it.
#[derive(Default)]
struct Hub {
    state: Mutex<HubState>,
}

/// A client waiting for text; dropping it unsubscribes, however the request
/// ends.
struct Subscription<'a> {
    hub: &'a Hub,
    id: u64,
    text: Receiver<String>,
}

impl Subscription<'_> {
    fn recv_timeout(&self, wait: Duration) -> Result<String, RecvTimeoutError> {
        self.text.recv_timeout(wait)
    }
}

impl Drop for Subscription<'_> {
    fn drop(&mut self) {
        self.hub.lock().waiting.retain(|(id, _)| *id != self.id);
    }
}

impl Hub {
    fn lock(&self) -> MutexGuard<'_, HubState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Text published from now on, until the subscription is dropped.
    fn subscribe(&self) -> Subscription<'_> {
        let (sender, text) = mpsc::sync_channel(CHUNK_QUEUE);
        let mut state = self.lock();
        let id = state.next;
        state.next += 1;
        if !state.closed {
            state.waiting.push((id, sender));
        }
        Subscription {
            hub: self,
            id,
            text,
        }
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
            .retain(|(_, sender)| sender.try_send(text.to_string()).is_ok());
    }

    fn close(&self) {
        let mut state = self.lock();
        state.closed = true;
        state.waiting.clear();
    }
}

/// A client's thread and the stream that wakes it.
struct Client {
    stream: Arc<Stream>,
    thread: JoinHandle<()>,
}

struct Shared {
    hub: Hub,
    jobs: Sender<Job>,
    clients: AtomicUsize,
    stop: AtomicBool,
    threads: Mutex<Vec<Client>>,
}

impl Shared {
    fn threads(&self) -> MutexGuard<'_, Vec<Client>> {
        self.threads.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Wakes the clients and waits for their threads until `deadline`.
    fn stop_clients(&self, deadline: Instant) {
        loop {
            let mut threads = self.threads();
            reap(&mut threads);
            if threads.is_empty() || Instant::now() >= deadline {
                return;
            }
            // A read that starts after an interrupt blocks again, so this
            // repeats until the thread has seen the stop flag.
            for client in threads.iter() {
                endpoint::interrupt(&client.stream);
            }
            drop(threads);
            thread::sleep(SHUTDOWN_POLL);
        }
    }
}

/// Joins the threads that ended.
fn reap(threads: &mut Vec<Client>) {
    for client in threads.extract_if(.., |client| client.thread.is_finished()) {
        let _ = client.thread.join();
    }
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
    claim: Claim,
    shared: Arc<Shared>,
    jobs: Receiver<Job>,
    accept: Option<JoinHandle<()>>,
}

impl Host {
    pub fn start(endpoint: Endpoint) -> Result<Self, BindError> {
        let (listener, claim) = endpoint.listen()?;
        let (jobs_in, jobs) = mpsc::channel();
        let shared = Arc::new(Shared {
            hub: Hub::default(),
            jobs: jobs_in,
            clients: AtomicUsize::new(0),
            stop: AtomicBool::new(false),
            threads: Mutex::new(Vec::new()),
        });
        let spawned = thread::Builder::new().name("control-accept".into()).spawn({
            let shared = shared.clone();
            move || accept_loop(listener, &shared)
        });
        let accept = match spawned {
            Ok(accept) => accept,
            Err(error) => {
                endpoint.release(&claim);
                return Err(BindError::Io(error));
            }
        };
        Ok(Self {
            endpoint,
            claim,
            shared,
            jobs,
            accept: Some(accept),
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
    /// Stops the endpoint: no thread outlives this by more than
    /// `SHUTDOWN_WAIT`, however idle its client is.
    fn drop(&mut self) {
        let deadline = Instant::now() + SHUTDOWN_WAIT;
        let shared = &self.shared;
        shared.stop.store(true, Ordering::Release);
        shared.hub.close();
        // Requests nobody will answer: dropping them ends their clients' wait.
        drop(mem::replace(&mut self.jobs, mpsc::channel().1));
        // `accept` blocks, so a connection wakes the thread to see the flag.
        // A pipe with no free instance is not waited for past the shutdown
        // bound.
        let _ = self.endpoint.connect_within(SHUTDOWN_WAIT);
        self.endpoint.release(&self.claim);
        if let Some(accept) = self.accept.take() {
            while !accept.is_finished() && Instant::now() < deadline {
                thread::sleep(SHUTDOWN_POLL);
            }
            if accept.is_finished() {
                let _ = accept.join();
            }
        }
        shared.stop_clients(deadline);
    }
}

fn accept_loop(listener: Listener, shared: &Arc<Shared>) {
    loop {
        let accepted = listener.accept();
        if shared.stop.load(Ordering::Acquire) {
            return;
        }
        match accepted {
            Ok(stream) => spawn_client(stream, shared),
            Err(_) => thread::sleep(ACCEPT_RETRY),
        }
    }
}

fn spawn_client(stream: Stream, shared: &Arc<Shared>) {
    let Some(slot) = Slot::take(shared) else {
        let _ = write_reply(&mut &stream, &Reply::err("too many clients"));
        return;
    };
    let stream = Arc::new(stream);
    // On failure the closure, and with it the stream and the slot, is dropped.
    let spawned = thread::Builder::new().name("control-client".into()).spawn({
        let (stream, shared) = (stream.clone(), shared.clone());
        move || {
            let _slot = slot;
            serve_client(&stream, &shared);
        }
    });
    if let Ok(thread) = spawned {
        let mut threads = shared.threads();
        reap(&mut threads);
        threads.push(Client { stream, thread });
    }
}

fn serve_client(stream: &Stream, shared: &Shared) {
    let mut reader = BufReader::new(stream);
    let mut writer = stream;
    while !shared.stop.load(Ordering::Acquire) {
        let line = match read_line(&mut reader, MAX_LINE) {
            Ok(Some(line)) => line,
            Ok(None) => return,
            // Stopping interrupts the read; there is nobody to tell.
            Err(_) if shared.stop.load(Ordering::Acquire) => return,
            Err(error) => {
                let _ = write_reply(&mut writer, &Reply::err(error.to_string()));
                return;
            }
        };
        let reply = match parse_request(&line) {
            Ok(Request::Act(action)) => ask_app(&shared.jobs, action, APP_TIMEOUT),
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

/// Hands `action` to the application thread and waits `wait` for the reply.
/// A request that timed out is cancelled and never runs.
fn ask_app(jobs: &Sender<Job>, action: Action, wait: Duration) -> Reply {
    let (reply, answer) = mpsc::channel();
    let state = Arc::new(AtomicU8::new(PENDING));
    let job = Job {
        action,
        reply,
        state: state.clone(),
        deadline: Instant::now() + wait,
    };
    if jobs.send(job).is_err() {
        return Reply::err(STOPPED);
    }
    match answer.recv_timeout(wait) {
        Ok(reply) => reply,
        Err(RecvTimeoutError::Disconnected) => Reply::err(STOPPED),
        Err(RecvTimeoutError::Timeout) => {
            let cancelled = state
                .compare_exchange(PENDING, CANCELLED, Ordering::AcqRel, Ordering::Acquire)
                .is_ok();
            if cancelled {
                return Reply::err("the terminal did not answer");
            }
            // The application thread started it just now: its reply is due.
            answer.recv().unwrap_or_else(|_| Reply::err(STOPPED))
        }
    }
}

enum Received {
    Text(String),
    Timeout,
    Stopped,
}

fn receive(text: &Subscription<'_>, deadline: Instant) -> Received {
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
                job.run(|action| app(action.clone()));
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
                    job.run(|_| Reply::ok());
                }
            }
            thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(send.join().unwrap(), Reply::ok());
        assert!(!status.is_finished());
        held.unwrap().run(|_| Reply::Ok("up".into()));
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

    #[test]
    fn dropping_the_host_ends_idle_waiting_and_subscribed_clients() {
        use interprocess::local_socket::traits::Stream as _;
        use std::io::Read;

        let dir = TempDir::new();
        let host = Host::start(dir.endpoint("a")).unwrap();
        let connect = |request: Option<&str>| {
            let stream = host.endpoint().connect().unwrap();
            stream
                .set_recv_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            if let Some(request) = request {
                (&stream)
                    .write_all(format!("{request}\n").as_bytes())
                    .unwrap();
            }
            stream
        };
        let idle = connect(None);
        let reading = connect(Some("read 3600000"));
        let subscribed = connect(Some("subscribe"));
        for _ in 0..1000 {
            let waiting = host.shared.hub.lock().waiting.len();
            if waiting == 2 && host.shared.threads().len() == 3 {
                break;
            }
            thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(host.shared.threads().len(), 3);

        let started = Instant::now();
        drop(host);
        assert!(started.elapsed() < SHUTDOWN_WAIT, "{:?}", started.elapsed());

        // Every connection is closed: the clients read an end or a final frame.
        for stream in [&idle, &reading, &subscribed] {
            let mut all = Vec::new();
            let _ = (&*stream).read_to_end(&mut all);
            assert!(
                all.is_empty() || all.starts_with(b"err "),
                "{:?}",
                String::from_utf8_lossy(&all)
            );
        }
    }

    #[test]
    fn read_and_expect_leave_no_subscription_behind_on_a_quiet_port() {
        let dir = TempDir::new();
        let host = Host::start(dir.endpoint("a")).unwrap();
        for _ in 0..3 {
            assert_eq!(exchange(&host, "read 10", &[], nothing), Reply::ok());
            assert_eq!(
                exchange(&host, "expect 10 never", &[], nothing),
                Reply::err("timeout")
            );
        }
        assert!(host.shared.hub.lock().waiting.is_empty());
    }

    #[test]
    fn a_job_that_timed_out_is_never_run() {
        let (jobs, queue) = mpsc::channel();
        let reply = ask_app(&jobs, Action::Send("x".into()), Duration::from_millis(30));
        assert_eq!(reply, Reply::err("the terminal did not answer"));
        let mut ran = false;
        queue.try_recv().unwrap().run(|_| {
            ran = true;
            Reply::ok()
        });
        assert!(!ran);
    }

    #[test]
    fn a_job_the_application_started_is_waited_for_past_the_timeout() {
        let (jobs, queue) = mpsc::channel::<Job>();
        let app = thread::spawn(move || {
            queue.recv().unwrap().run(|_| {
                thread::sleep(Duration::from_millis(400));
                Reply::Ok("done".into())
            });
        });
        let reply = ask_app(&jobs, Action::Status, Duration::from_millis(200));
        assert_eq!(reply, Reply::Ok("done".into()));
        app.join().unwrap();
    }

    #[test]
    fn the_lock_file_holds_back_a_second_instance_until_it_is_released() {
        let dir = TempDir::new();
        let endpoint = dir.endpoint("a");
        let lock = std::fs::File::create(dir.0.join("a.lock")).unwrap();
        lock.lock().unwrap();
        let starter = thread::spawn({
            let endpoint = endpoint.clone();
            move || Host::start(endpoint)
        });
        thread::sleep(Duration::from_millis(150));
        assert!(!starter.is_finished(), "bound while the lock was held");
        assert!(!endpoint.path().exists());
        drop(lock);
        let host = starter.join().unwrap().unwrap();
        assert!(host.endpoint().path().exists());
    }

    #[test]
    fn instances_racing_for_a_stale_socket_bind_it_once() {
        use std::sync::Barrier;

        let dir = TempDir::new();
        let endpoint = dir.endpoint("a");
        drop(std::os::unix::net::UnixListener::bind(endpoint.path()).unwrap());
        let start = Arc::new(Barrier::new(8));
        let racers: Vec<_> = (0..8)
            .map(|_| {
                let (endpoint, start) = (endpoint.clone(), start.clone());
                thread::spawn(move || {
                    start.wait();
                    Host::start(endpoint)
                })
            })
            .collect();
        let results: Vec<_> = racers.into_iter().map(|r| r.join().unwrap()).collect();
        let bound = results.iter().filter(|result| result.is_ok()).count();
        assert_eq!(
            bound,
            1,
            "{:?}",
            results.iter().map(|r| r.as_ref().err()).collect::<Vec<_>>()
        );
        assert!(results
            .iter()
            .filter_map(|result| result.as_ref().err())
            .all(|error| matches!(error, BindError::InUse)));
    }

    #[test]
    fn a_host_removes_only_the_socket_it_bound() {
        let dir = TempDir::new();
        let endpoint = dir.endpoint("a");
        let host = Host::start(endpoint.clone()).unwrap();
        std::fs::remove_file(endpoint.path()).unwrap();
        let other = std::os::unix::net::UnixListener::bind(endpoint.path()).unwrap();
        drop(host);
        assert!(
            endpoint.path().exists(),
            "the other instance's socket was removed"
        );
        drop(other);
    }
}
