//! TCP sockets over WASI 0.3, shaped as a queue of events.
//!
//! Each socket is served by small tasks (one reading, one writing) that run alongside the plugin's
//! one long-lived task. They push what happens onto a queue; `Reactor::run` takes events off it
//! and hands them to the `Handler`, so everything the plugin decides happens in one place, one
//! event at a time. Each connection is identified by a `Token`.

use std::any::Any;
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::rc::Rc;
use std::task::{Context, Poll, Waker};

use wasip3::sockets::types::{ErrorCode, IpAddressFamily, IpSocketAddress, Ipv4SocketAddress, Ipv6SocketAddress, TcpSocket};
use wasip3::wit_bindgen::{self, JoinHandle, StreamReader, StreamResult};

pub type Token = u32;

pub enum Event {
    /// A new client connected on the listener.
    Accepted { token: Token, peer: SocketAddr },
    /// An outbound connect finished (Ok) or failed (Err).
    Connected { token: Token, result: Result<(), String> },
    /// Bytes arrived.
    Data { token: Token, data: Vec<u8> },
    /// Peer closed or the stream errored.
    Closed { token: Token, reason: String },
    /// Periodic tick (about every `tick_ms`).
    Tick,
    /// Something started with `spawn_external` finished; take its answer with `take_external`.
    External { id: u32 },
}

pub trait Handler {
    fn handle(&mut self, reactor: &mut Reactor, event: Event);
}

/// The most bytes that may wait to be sent on one connection. Data is queued when the other side
/// reads slower than it arrives; a side that stops reading altogether would otherwise make the
/// queue (and the plugin's memory) grow until the plugin is killed. A player joining with a large
/// view distance has a few megabytes queued at most.
pub const MAX_PENDING_OUT: usize = 48 * 1024 * 1024;

/// How long a closing connection is given to take what is still queued for it. Nothing else
/// counts or times such a connection any more, so one that never reads would otherwise keep its
/// queue in memory for as long as it liked.
pub const CLOSE_GRACE_MS: u64 = 5_000;

/// Wakes whoever waits on it, once per `notify`.
#[derive(Default)]
struct Signal {
    waker: Option<Waker>,
    set: bool,
}

impl Signal {
    fn notify(&mut self) {
        self.set = true;
        if let Some(w) = self.waker.take() {
            w.wake();
        }
    }
}

struct Wait<'a>(&'a RefCell<Signal>);

impl Future for Wait<'_> {
    type Output = ();
    fn poll(self: std::pin::Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let mut s = self.0.borrow_mut();
        if std::mem::take(&mut s.set) {
            Poll::Ready(())
        } else {
            s.waker = Some(cx.waker().clone());
            Poll::Pending
        }
    }
}

struct Conn {
    /// Bytes waiting to be written, and how many that is.
    out: VecDeque<Vec<u8>>,
    queued: usize,
    /// Wakes the writer when `out` has something or the connection is closing.
    writer: Rc<RefCell<Signal>>,
    close_after_flush: bool,
    /// When a connection that is closing is dropped even if the other side has not read what
    /// is queued for it (milliseconds, `platform::now_millis`).
    close_by: Option<u64>,
    tasks: Vec<JoinHandle<()>>,
    /// Kept until the connection is gone: the streams belong to it.
    socket: Option<TcpSocket>,
    open: bool,
    /// The writer has nothing more to do (it wrote everything, or failed).
    writer_done: bool,
}

struct Shared {
    events: VecDeque<Event>,
    wake: Rc<RefCell<Signal>>,
    conns: HashMap<Token, Conn>,
    externals: HashMap<u32, Box<dyn Any>>,
    next_token: Token,
    stop: bool,
}

/// Stops a reactor that is running, from outside its loop.
#[derive(Clone)]
pub struct StopHandle {
    shared: Rc<RefCell<Shared>>,
    wake: Rc<RefCell<Signal>>,
}

impl StopHandle {
    pub fn stop(&self) {
        self.shared.borrow_mut().stop = true;
        self.wake.borrow_mut().notify();
    }
}

pub struct Reactor {
    shared: Rc<RefCell<Shared>>,
    wake: Rc<RefCell<Signal>>,
    listener: Option<StreamReader<TcpSocket>>,
    pub tick_ms: u64,
    pub max_pending_out: usize,
}

fn to_wasi_addr(addr: SocketAddr) -> IpSocketAddress {
    match addr {
        SocketAddr::V4(a) => {
            let o = a.ip().octets();
            IpSocketAddress::Ipv4(Ipv4SocketAddress { port: a.port(), address: (o[0], o[1], o[2], o[3]) })
        }
        SocketAddr::V6(a) => {
            let s = a.ip().segments();
            IpSocketAddress::Ipv6(Ipv6SocketAddress { port: a.port(), flow_info: 0, scope_id: 0, address: (s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]) })
        }
    }
}

fn from_wasi_addr(addr: IpSocketAddress) -> SocketAddr {
    match addr {
        IpSocketAddress::Ipv4(a) => {
            let (o0, o1, o2, o3) = a.address;
            SocketAddr::new(IpAddr::from([o0, o1, o2, o3]), a.port)
        }
        IpSocketAddress::Ipv6(a) => {
            let (s0, s1, s2, s3, s4, s5, s6, s7) = a.address;
            SocketAddr::new(IpAddr::from([s0, s1, s2, s3, s4, s5, s6, s7]), a.port)
        }
    }
}

fn family(addr: SocketAddr) -> IpAddressFamily {
    if addr.is_ipv4() { IpAddressFamily::Ipv4 } else { IpAddressFamily::Ipv6 }
}

pub fn err(e: &ErrorCode) -> String {
    match e {
        ErrorCode::AddressInUse => "address-in-use".into(),
        other => format!("{other:?}"),
    }
}

impl Shared {
    fn push(&mut self, event: Event) {
        self.events.push_back(event);
        self.wake.borrow_mut().notify();
    }
}

/// Reads until the peer is done, pushing what arrives.
async fn read_loop(shared: Rc<RefCell<Shared>>, token: Token, mut rx: StreamReader<u8>, result: wit_bindgen::FutureReader<Result<(), ErrorCode>>) {
    let mut buf = Vec::with_capacity(1 << 16);
    loop {
        let (status, got) = rx.read(buf).await;
        buf = got;
        match status {
            StreamResult::Complete(_) => {
                let data = std::mem::replace(&mut buf, Vec::with_capacity(1 << 16));
                shared.borrow_mut().push(Event::Data { token, data });
            }
            _ => break,
        }
    }
    drop(rx);
    let reason = match result.await {
        Ok(()) => "peer closed".to_string(),
        Err(e) => err(&e),
    };
    shared.borrow_mut().push(Event::Closed { token, reason });
}

/// Writes what is queued, in order, until the connection is closed and the queue is empty.
async fn write_loop(shared: Rc<RefCell<Shared>>, token: Token, mut tx: wit_bindgen::StreamWriter<u8>, signal: Rc<RefCell<Signal>>) {
    loop {
        let next = {
            let mut s = shared.borrow_mut();
            let Some(c) = s.conns.get_mut(&token) else { return };
            match c.out.pop_front() {
                Some(chunk) => {
                    c.queued -= chunk.len();
                    Some(chunk)
                }
                None if c.close_after_flush => {
                    c.writer_done = true;
                    return;
                }
                None => None,
            }
        };
        match next {
            Some(chunk) => {
                let left = tx.write_all(chunk).await;
                if !left.is_empty() {
                    let mut s = shared.borrow_mut();
                    if let Some(c) = s.conns.get_mut(&token) {
                        c.writer_done = true;
                    }
                    s.push(Event::Closed { token, reason: "write failed".into() });
                    return;
                }
            }
            None => Wait(&signal).await,
        }
    }
}

impl Reactor {
    pub fn new() -> Self {
        let wake = Rc::new(RefCell::new(Signal::default()));
        let shared = Rc::new(RefCell::new(Shared { events: VecDeque::new(), wake: wake.clone(), conns: HashMap::new(), externals: HashMap::new(), next_token: 1, stop: false }));
        Self { shared, wake, listener: None, tick_ms: 1000, max_pending_out: MAX_PENDING_OUT }
    }

    /// Binds and listens.
    pub fn listen(&mut self, addr: SocketAddr, _backlog: u64) -> Result<(), String> {
        let socket = TcpSocket::create(family(addr)).map_err(|e| err(&e))?;
        socket.bind(to_wasi_addr(addr)).map_err(|e| format!("bind {addr}: {}", err(&e)))?;
        let accepted = socket.listen().map_err(|e| format!("listen {addr}: {}", err(&e)))?;
        // The listener lives as long as its stream does.
        std::mem::forget(socket);
        self.listener = Some(accepted);
        Ok(())
    }

    fn add_conn(shared: &Rc<RefCell<Shared>>, socket: TcpSocket, token: Token) {
        let _ = socket.set_keep_alive_enabled(true);
        let (rx, result) = socket.receive();
        let (tx, out) = wasip3::wit_stream::new::<u8>();
        let sent = socket.send(out);
        let signal = Rc::new(RefCell::new(Signal::default()));
        let reader = wit_bindgen::spawn_local(read_loop(shared.clone(), token, rx, result));
        let writer = wit_bindgen::spawn_local(write_loop(shared.clone(), token, tx, signal.clone()));
        let keep = wit_bindgen::spawn_local(async move {
            let _ = sent.await;
        });
        let mut s = shared.borrow_mut();
        if let Some(c) = s.conns.get_mut(&token) {
            c.socket = Some(socket);
            c.writer = signal;
            c.tasks = vec![reader, writer, keep];
            c.open = true;
        }
    }

    fn new_conn(&mut self) -> Token {
        let mut s = self.shared.borrow_mut();
        let token = s.next_token;
        s.next_token += 1;
        s.conns.insert(token, Conn { out: VecDeque::new(), queued: 0, writer: Rc::new(RefCell::new(Signal::default())), close_after_flush: false, close_by: None, tasks: Vec::new(), socket: None, open: false, writer_done: false });
        token
    }

    /// Starts an outbound connection; completion arrives as `Event::Connected`.
    pub fn connect(&mut self, addr: SocketAddr) -> Result<Token, String> {
        let socket = TcpSocket::create(family(addr)).map_err(|e| format!("connect {addr}: {}", err(&e)))?;
        let token = self.new_conn();
        let shared = self.shared.clone();
        let task = wit_bindgen::spawn_local(async move {
            match socket.connect(to_wasi_addr(addr)).await {
                Ok(()) => {
                    Self::add_conn(&shared, socket, token);
                    shared.borrow_mut().push(Event::Connected { token, result: Ok(()) });
                }
                Err(e) => {
                    let mut s = shared.borrow_mut();
                    s.conns.remove(&token);
                    s.push(Event::Connected { token, result: Err(err(&e)) });
                }
            }
        });
        if let Some(c) = self.shared.borrow_mut().conns.get_mut(&token) {
            c.tasks.push(task);
        }
        Ok(token)
    }

    /// Queues bytes for sending. Written as the socket takes them.
    pub fn send(&mut self, token: Token, data: &[u8]) {
        let mut s = self.shared.borrow_mut();
        let max = self.max_pending_out;
        let Some(c) = s.conns.get_mut(&token) else { return };
        if c.close_after_flush && c.out.is_empty() {
            return;
        }
        if c.queued + data.len() > max {
            // The other side is not reading. Free the queue now and close the connection.
            c.out.clear();
            c.queued = 0;
            s.push(Event::Closed { token, reason: "stopped reading (send queue full)".into() });
            return;
        }
        c.queued += data.len();
        c.out.push_back(data.to_vec());
        c.writer.borrow_mut().notify();
    }

    /// Closes after everything queued has been written.
    pub fn close_gracefully(&mut self, token: Token) {
        let mut s = self.shared.borrow_mut();
        let Some(c) = s.conns.get_mut(&token) else { return };
        c.close_after_flush = true;
        c.close_by.get_or_insert(crate::platform::now_millis() + CLOSE_GRACE_MS);
        c.writer.borrow_mut().notify();
        // The writer ends on its own once the queue is empty; `sweep` frees the socket after.
    }

    pub fn close_now(&mut self, token: Token) {
        let conn = self.shared.borrow_mut().conns.remove(&token);
        if let Some(mut c) = conn {
            for mut task in c.tasks.drain(..) {
                task.cancel();
            }
            drop(c.socket.take());
        }
    }

    pub fn is_open(&self, token: Token) -> bool {
        self.shared.borrow().conns.get(&token).is_some_and(|c| c.open)
    }

    pub fn connection_count(&self) -> usize {
        self.shared.borrow().conns.len()
    }

    pub fn stop(&mut self) {
        self.shared.borrow_mut().stop = true;
        self.wake.borrow_mut().notify();
    }

    pub fn stop_handle(&self) -> StopHandle {
        StopHandle { shared: self.shared.clone(), wake: self.wake.clone() }
    }

    pub fn stopped(&self) -> bool {
        self.shared.borrow().stop
    }

    /// Runs `future` alongside the loop; when it is done an `Event::External` follows, and its
    /// answer can be had once with `take_external`.
    pub fn spawn_external<T: 'static>(&mut self, future: impl Future<Output = T> + 'static) -> u32 {
        let mut s = self.shared.borrow_mut();
        let id = s.next_token;
        s.next_token += 1;
        drop(s);
        let shared = self.shared.clone();
        // Dropping the handle lets the task run on.
        drop(wit_bindgen::spawn_local(async move {
            let answer = future.await;
            let mut s = shared.borrow_mut();
            s.externals.insert(id, Box::new(answer));
            s.push(Event::External { id });
        }));
        id
    }

    pub fn take_external<T: 'static>(&mut self, id: u32) -> Option<T> {
        self.shared.borrow_mut().externals.remove(&id).and_then(|b| b.downcast::<T>().ok()).map(|b| *b)
    }

    /// Connections that finished closing (their writer is done or their time is up) go.
    fn sweep(&mut self) {
        let now = crate::platform::now_millis();
        let gone: Vec<Token> = {
            let s = self.shared.borrow();
            s.conns
                .iter()
                .filter(|(_, c)| c.close_after_flush && (c.out.is_empty() && c.writer_done || c.close_by.is_some_and(|by| now >= by)))
                .map(|(t, _)| *t)
                .collect()
        };
        for token in gone {
            self.close_now(token);
        }
    }

    /// The loop. Returns when `stop()` was called.
    pub async fn run(&mut self, handler: &mut dyn Handler) {
        let mut last_tick = crate::platform::now_millis();
        // The tick timer: nudges the loop about every `tick_ms`.
        let mut ticker = {
            let wake = self.wake.clone();
            let ms = self.tick_ms.min(250).max(10);
            wit_bindgen::spawn_local(async move {
                loop {
                    wasip3::clocks::monotonic_clock::wait_for(ms * 1_000_000).await;
                    wake.borrow_mut().notify();
                }
            })
        };
        // Takes in new connections.
        let accepter = self.listener.take().map(|mut listener| {
            let shared = self.shared.clone();
            wit_bindgen::spawn_local(async move {
                while let Some(socket) = listener.next().await {
                    let peer = socket.get_remote_address().map(from_wasi_addr).unwrap_or_else(|_| SocketAddr::from(([0, 0, 0, 0], 0)));
                    let token = {
                        let mut s = shared.borrow_mut();
                        let token = s.next_token;
                        s.next_token += 1;
                        s.conns.insert(token, Conn { out: VecDeque::new(), queued: 0, writer: Rc::new(RefCell::new(Signal::default())), close_after_flush: false, close_by: None, tasks: Vec::new(), socket: None, open: false, writer_done: false });
                        token
                    };
                    Self::add_conn(&shared, socket, token);
                    shared.borrow_mut().push(Event::Accepted { token, peer });
                }
                shared.borrow_mut().push(Event::Closed { token: 0, reason: "accept: the listener closed".into() });
            })
        });
        loop {
            let batch: Vec<Event> = self.shared.borrow_mut().events.drain(..).collect();
            for event in batch {
                if let Event::Closed { token, .. } = &event {
                    if *token != 0 {
                        // the connection is over: free it (a closed one has nothing more to say)
                        let known = self.shared.borrow().conns.contains_key(token);
                        if !known {
                            continue;
                        }
                        self.close_now(*token);
                        // The handler may want to answer for it; it decides below.
                        handler.handle(self, event);
                        continue;
                    }
                }
                handler.handle(self, event);
            }
            if self.stopped() {
                break;
            }
            let now = crate::platform::now_millis();
            if now.saturating_sub(last_tick) >= self.tick_ms {
                last_tick = now;
                handler.handle(self, Event::Tick);
                self.sweep();
            }
            if !self.shared.borrow().events.is_empty() {
                continue;
            }
            Wait(&self.wake).await;
        }
        ticker.cancel();
        if let Some(mut a) = accepter {
            a.cancel();
        }
        let tokens: Vec<Token> = self.shared.borrow().conns.keys().copied().collect();
        for token in tokens {
            self.close_now(token);
        }
    }
}
