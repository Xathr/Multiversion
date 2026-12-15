//! TCP sockets over WASI 0.3, shaped as a queue of events.
//!
//! Pumpkin runs a plugin's calls one at a time, each to the end, so nothing here may keep running
//! between calls. The reactor therefore works in slices: `Reactor::run_slice` starts a few small
//! tasks (one reading and one writing for each socket, one taking in new connections), lets them
//! run for the slice's time while the `Handler` is given what they report, and then stops them,
//! taking back every stream with whatever was in flight. The sockets and their streams stay with
//! the reactor from one slice to the next. Each connection is identified by a `Token`.

use std::any::Any;
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::future::{poll_fn, Future};
use std::net::{IpAddr, SocketAddr};
use std::pin::pin;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};

use wasip3::sockets::types::{ErrorCode, IpAddressFamily, IpSocketAddress, Ipv4SocketAddress, Ipv6SocketAddress, TcpSocket};
use wasip3::wit_bindgen::{self, FutureReader, JoinHandle, StreamReader, StreamResult, StreamWriter};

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
    /// Ready if notified since last asked; otherwise remembers `cx` to wake.
    fn poll_set(&mut self, cx: &mut Context<'_>) -> bool {
        if std::mem::take(&mut self.set) {
            true
        } else {
            self.waker = Some(cx.waker().clone());
            false
        }
    }
}

/// Set once, to end the tasks of a slice.
#[derive(Default)]
struct StopFlag {
    set: bool,
    wakers: Vec<Waker>,
}

impl StopFlag {
    fn trigger(&mut self) {
        self.set = true;
        for w in self.wakers.drain(..) {
            w.wake();
        }
    }
    fn poll_set(&mut self, cx: &mut Context<'_>) -> bool {
        if self.set {
            return true;
        }
        if !self.wakers.iter().any(|w| w.will_wake(cx.waker())) {
            self.wakers.push(cx.waker().clone());
        }
        false
    }
}

struct Conn {
    /// Bytes waiting to be written, and how many that is.
    out: VecDeque<Vec<u8>>,
    queued: usize,
    /// Wakes the writer when `out` has something or the connection is closing.
    writer_signal: Rc<RefCell<Signal>>,
    close_after_flush: bool,
    /// When a connection that is closing is dropped even if the other side has not read what
    /// is queued for it (milliseconds, `platform::now_millis`).
    close_by: Option<u64>,
    socket: Option<TcpSocket>,
    /// The streams; the reader's and writer's tasks hold theirs while a slice runs.
    rx: Option<StreamReader<u8>>,
    rx_result: Option<FutureReader<Result<(), ErrorCode>>>,
    tx: Option<StreamWriter<u8>>,
    sent: Option<FutureReader<Result<(), ErrorCode>>>,
    open: bool,
    /// Whether this side opened the connection (to Pumpkin) rather than took it in.
    outbound: bool,
    /// The writer has nothing more to do (it wrote everything and closed, or failed).
    writer_done: bool,
    /// How many of the reader and writer are running right now.
    tasks_running: u8,
}

struct Shared {
    events: VecDeque<Event>,
    wake: Rc<RefCell<Signal>>,
    conns: HashMap<Token, Conn>,
    externals: HashMap<u32, Box<dyn Any>>,
    listener: Option<StreamReader<TcpSocket>>,
    next_token: Token,
    stop: bool,
    /// Set while a slice runs: the flag that ends its tasks, and their handles.
    slice: Option<Rc<RefCell<StopFlag>>>,
    tasks: Vec<JoinHandle<()>>,
    /// Connections closed during a slice, taken apart after the slice's tasks are gone (a
    /// socket must outlive its streams).
    graveyard: Vec<Conn>,
}

pub struct Reactor {
    shared: Rc<RefCell<Shared>>,
    pub tick_ms: u64,
    pub max_pending_out: usize,
    last_tick: u64,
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

/// Lets go of a connection's parts: the socket first, then the streams and futures. (The host
/// traps if a socket is dropped after the streams taken from it, but not the other way round.)
fn teardown(mut c: Conn) {
    std::mem::forget(c.socket.take());
    drop(c.tx.take());
    drop(c.rx.take());
    drop(c.sent.take());
    drop(c.rx_result.take());
}

impl Shared {
    fn push(&mut self, event: Event) {
        self.events.push_back(event);
        self.wake.borrow_mut().notify();
    }

    fn new_conn(&mut self) -> Token {
        let token = self.next_token;
        self.next_token += 1;
        self.conns.insert(
            token,
            Conn {
                out: VecDeque::new(),
                queued: 0,
                writer_signal: Rc::new(RefCell::new(Signal::default())),
                close_after_flush: false,
                close_by: None,
                socket: None,
                rx: None,
                rx_result: None,
                tx: None,
                sent: None,
                open: false,
                outbound: false,
                writer_done: false,
                tasks_running: 0,
            },
        );
        token
    }
}

/// Gives a connected socket its streams and starts its tasks if a slice is running.
fn open_conn(shared: &Rc<RefCell<Shared>>, token: Token, socket: TcpSocket) {
    let _ = socket.set_keep_alive_enabled(true);
    let (rx, rx_result) = socket.receive();
    let (tx, out) = wasip3::wit_stream::new::<u8>();
    let sent = socket.send(out);
    {
        let mut s = shared.borrow_mut();
        let Some(c) = s.conns.get_mut(&token) else {
            // closed while connecting
            drop(s);
            drop(socket);
            drop((rx, rx_result, tx, sent));
            return;
        };
        c.socket = Some(socket);
        c.rx = Some(rx);
        c.rx_result = Some(rx_result);
        c.tx = Some(tx);
        c.sent = Some(sent);
        c.open = true;
    }
    start_io(shared, token);
}

/// Starts the reader and writer of `token`, if a slice is running and they are not already.
fn start_io(shared: &Rc<RefCell<Shared>>, token: Token) {
    let stop = shared.borrow().slice.clone();
    let Some(stop) = stop else { return };
    let (reader, writer) = {
        let mut s = shared.borrow_mut();
        let Some(c) = s.conns.get_mut(&token) else { return };
        let reader = c.rx.is_some();
        let writer = c.tx.is_some();
        c.tasks_running += u8::from(reader) + u8::from(writer);
        (reader, writer)
    };
    if reader {
        let handle = wit_bindgen::spawn_local(read_task(shared.clone(), token, stop.clone()));
        shared.borrow_mut().tasks.push(handle);
    }
    if writer {
        let handle = wit_bindgen::spawn_local(write_task(shared.clone(), token, stop));
        shared.borrow_mut().tasks.push(handle);
    }
}

/// Reads until the peer is done or the slice ends, reporting what arrives.
async fn read_task(shared: Rc<RefCell<Shared>>, token: Token, stop: Rc<RefCell<StopFlag>>) {
    let taken = {
        let mut s = shared.borrow_mut();
        s.conns.get_mut(&token).and_then(|c| c.rx.take())
    };
    let Some(mut rx) = taken else { return };
    let mut buf = Vec::with_capacity(1 << 16);
    let mut ended = false;
    loop {
        if !shared.borrow().conns.contains_key(&token) || stop.borrow().set {
            break;
        }
        let (status, got) = {
            let mut read = pin!(rx.read(buf));
            let done = poll_fn(|cx| {
                if let Poll::Ready(v) = read.as_mut().poll(cx) {
                    return Poll::Ready(Some(v));
                }
                if stop.borrow_mut().poll_set(cx) {
                    return Poll::Ready(None);
                }
                Poll::Pending
            })
            .await;
            match done {
                Some(v) => v,
                // the slice is over: take back what was read so far
                None => read.as_mut().cancel(),
            }
        };
        buf = got;
        match status {
            StreamResult::Complete(n) if n > 0 => {
                let data = std::mem::replace(&mut buf, Vec::with_capacity(1 << 16));
                shared.borrow_mut().push(Event::Data { token, data });
            }
            StreamResult::Dropped => {
                ended = true;
                break;
            }
            _ => buf.clear(),
        }
    }
    let result = {
        let mut s = shared.borrow_mut();
        match s.conns.get_mut(&token) {
            Some(c) => {
                c.tasks_running -= 1;
                if ended {
                    c.rx_result.take()
                } else {
                    c.rx = Some(rx);
                    None
                }
            }
            None => None,
        }
    };
    if ended {
        let reason = match result {
            Some(result) => match result.await {
                Ok(()) => "peer closed".to_string(),
                Err(e) => err(&e),
            },
            None => "peer closed".to_string(),
        };
        shared.borrow_mut().push(Event::Closed { token, reason });
    }
}

/// Writes what is queued, in order, until the slice ends; closes the stream once the connection is
/// closing and the queue is empty.
async fn write_task(shared: Rc<RefCell<Shared>>, token: Token, stop: Rc<RefCell<StopFlag>>) {
    let (taken, signal) = {
        let mut s = shared.borrow_mut();
        match s.conns.get_mut(&token) {
            Some(c) => (c.tx.take(), c.writer_signal.clone()),
            None => return,
        }
    };
    let Some(mut tx) = taken else { return };
    let mut keep = true;
    loop {
        // the next chunk: wait for one, or for the end of the slice
        let chunk = poll_fn(|cx| {
            let mut s = shared.borrow_mut();
            let Some(c) = s.conns.get_mut(&token) else { return Poll::Ready(None) };
            if let Some(chunk) = c.out.pop_front() {
                c.queued -= chunk.len();
                return Poll::Ready(Some(Some(chunk)));
            }
            if c.close_after_flush {
                return Poll::Ready(Some(None));
            }
            drop(s);
            signal.borrow_mut().poll_set(cx);
            if stop.borrow_mut().poll_set(cx) {
                return Poll::Ready(None);
            }
            Poll::Pending
        })
        .await;
        let chunk = match chunk {
            // closed, or the slice is over
            None => break,
            // closing and nothing left: end the stream
            Some(None) => {
                keep = false;
                break;
            }
            Some(Some(chunk)) => chunk,
        };
        let (status, buf) = {
            let mut write = pin!(tx.write(chunk));
            let done = poll_fn(|cx| {
                if let Poll::Ready(v) = write.as_mut().poll(cx) {
                    return Poll::Ready(Some(v));
                }
                if stop.borrow_mut().poll_set(cx) {
                    return Poll::Ready(None);
                }
                Poll::Pending
            })
            .await;
            match done {
                Some(v) => v,
                None => write.as_mut().cancel(),
            }
        };
        let rest = if buf.remaining() > 0 { buf.into_vec() } else { Vec::new() };
        if matches!(status, StreamResult::Dropped) {
            let mut s = shared.borrow_mut();
            if let Some(c) = s.conns.get_mut(&token) {
                c.writer_done = true;
            }
            s.push(Event::Closed { token, reason: "write failed".into() });
            keep = false;
            break;
        }
        if !rest.is_empty() {
            // not all went out before the slice ended: it goes first next time
            let mut s = shared.borrow_mut();
            if let Some(c) = s.conns.get_mut(&token) {
                c.queued += rest.len();
                c.out.push_front(rest);
            }
        }
    }
    let mut s = shared.borrow_mut();
    if let Some(c) = s.conns.get_mut(&token) {
        c.tasks_running -= 1;
        if keep {
            c.tx = Some(tx);
        } else {
            c.writer_done = true;
            drop(tx); // ends the stream: the peer sees the connection close
        }
    }
}

/// Takes in new connections until the slice ends.
async fn accept_task(shared: Rc<RefCell<Shared>>, stop: Rc<RefCell<StopFlag>>) {
    let taken = shared.borrow_mut().listener.take();
    let Some(mut listener) = taken else { return };
    loop {
        if stop.borrow().set {
            break;
        }
        let (status, sockets) = {
            let mut read = pin!(listener.read(Vec::with_capacity(8)));
            let done = poll_fn(|cx| {
                if let Poll::Ready(v) = read.as_mut().poll(cx) {
                    return Poll::Ready(Some(v));
                }
                if stop.borrow_mut().poll_set(cx) {
                    return Poll::Ready(None);
                }
                Poll::Pending
            })
            .await;
            match done {
                Some(v) => v,
                None => read.as_mut().cancel(),
            }
        };
        for socket in sockets {
            let peer = socket.get_remote_address().map(from_wasi_addr).unwrap_or_else(|_| SocketAddr::from(([0, 0, 0, 0], 0)));
            let token = shared.borrow_mut().new_conn();
            open_conn(&shared, token, socket);
            shared.borrow_mut().push(Event::Accepted { token, peer });
        }
        if matches!(status, StreamResult::Dropped) {
            shared.borrow_mut().push(Event::Closed { token: 0, reason: "accept: the listener closed".into() });
            return;
        }
    }
    shared.borrow_mut().listener = Some(listener);
}

/// Stops a reactor from outside its loop.
#[derive(Clone)]
pub struct StopHandle {
    shared: Rc<RefCell<Shared>>,
}

impl StopHandle {
    pub fn stop(&self) {
        let mut s = self.shared.borrow_mut();
        s.stop = true;
        if let Some(flag) = &s.slice {
            flag.borrow_mut().trigger();
        }
        s.wake.borrow_mut().notify();
    }
}

impl Reactor {
    pub fn new() -> Self {
        let wake = Rc::new(RefCell::new(Signal::default()));
        let shared = Rc::new(RefCell::new(Shared {
            events: VecDeque::new(),
            wake,
            conns: HashMap::new(),
            externals: HashMap::new(),
            listener: None,
            next_token: 1,
            stop: false,
            slice: None,
            tasks: Vec::new(),
            graveyard: Vec::new(),
        }));
        Self { shared, tick_ms: 1000, max_pending_out: MAX_PENDING_OUT, last_tick: crate::platform::now_millis() }
    }

    /// Binds and listens.
    pub fn listen(&mut self, addr: SocketAddr, _backlog: u64) -> Result<(), String> {
        let socket = TcpSocket::create(family(addr)).map_err(|e| err(&e))?;
        socket.bind(to_wasi_addr(addr)).map_err(|e| format!("bind {addr}: {}", err(&e)))?;
        let accepted = socket.listen().map_err(|e| format!("listen {addr}: {}", err(&e)))?;
        // The listener lives as long as its stream does.
        std::mem::forget(socket);
        self.shared.borrow_mut().listener = Some(accepted);
        Ok(())
    }

    /// Starts an outbound connection; completion arrives as `Event::Connected`.
    pub fn connect(&mut self, addr: SocketAddr) -> Result<Token, String> {
        let socket = TcpSocket::create(family(addr)).map_err(|e| format!("connect {addr}: {}", err(&e)))?;
        let token = self.shared.borrow_mut().new_conn();
        if let Some(c) = self.shared.borrow_mut().conns.get_mut(&token) {
            c.outbound = true;
        }
        let shared = self.shared.clone();
        let handle = wit_bindgen::spawn_local(async move {
            match socket.connect(to_wasi_addr(addr)).await {
                Ok(()) => {
                    open_conn(&shared, token, socket);
                    shared.borrow_mut().push(Event::Connected { token, result: Ok(()) });
                }
                Err(e) => {
                    let mut s = shared.borrow_mut();
                    s.conns.remove(&token);
                    s.push(Event::Connected { token, result: Err(err(&e)) });
                }
            }
        });
        self.shared.borrow_mut().tasks.push(handle);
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
        c.writer_signal.borrow_mut().notify();
    }

    /// Closes after everything queued has been written.
    pub fn close_gracefully(&mut self, token: Token) {
        let mut s = self.shared.borrow_mut();
        let Some(c) = s.conns.get_mut(&token) else { return };
        c.close_after_flush = true;
        c.close_by.get_or_insert(crate::platform::now_millis() + CLOSE_GRACE_MS);
        c.writer_signal.borrow_mut().notify();
        // The writer ends the stream once the queue is empty; `sweep` frees the socket after.
    }

    pub fn close_now(&mut self, token: Token) {
        let mut s = self.shared.borrow_mut();
        let Some(c) = s.conns.remove(&token) else { return };
        // Its tasks notice the connection is gone and let go of their streams.
        c.writer_signal.borrow_mut().notify();
        drop(s);
        let mut c = c;
        // the socket goes now; the streams its tasks hold go when they notice
        // Not dropped for now: Pumpkin's host stops the whole plugin when a socket that was used
        // in an earlier call is dropped. Its streams are dropped, which closes the connection;
        // the handle itself is left behind.
        std::mem::forget(c.socket.take());
        if c.tasks_running > 0 {
            self.shared.borrow_mut().graveyard.push(c);
            return;
        }
        teardown(c);
    }

    pub fn is_open(&self, token: Token) -> bool {
        self.shared.borrow().conns.get(&token).is_some_and(|c| c.open)
    }

    pub fn connection_count(&self) -> usize {
        self.shared.borrow().conns.len()
    }

    pub fn stop(&mut self) {
        self.stop_handle().stop();
    }

    pub fn stop_handle(&self) -> StopHandle {
        StopHandle { shared: self.shared.clone() }
    }

    pub fn stopped(&self) -> bool {
        self.shared.borrow().stop
    }

    /// Runs `future` in a call of its own (so a slow one holds up the slices only while it runs);
    /// when it is done an `Event::External` follows, and its answer can be had once with
    /// `take_external`.
    pub fn spawn_external<T: 'static>(&mut self, future: impl Future<Output = T> + 'static) -> u32 {
        struct Unsend<T>(T);
        // The plugin is single-threaded WebAssembly.
        unsafe impl<T> Send for Unsend<T> {}
        let id = {
            let mut s = self.shared.borrow_mut();
            let id = s.next_token;
            s.next_token += 1;
            id
        };
        let job = Unsend((self.shared.clone(), future));
        pumpkin_plugin_api::scheduler::schedule_delayed_task(1, move |_server| {
            let job = job; // the whole of it, not its parts
            async move {
                let Unsend((shared, future)) = job;
                let answer = future.await;
                let mut s = shared.borrow_mut();
                s.externals.insert(id, Box::new(answer));
                s.push(Event::External { id });
            }
        });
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

    /// Hands the handler what has happened so far.
    fn dispatch(&mut self, handler: &mut dyn Handler) {
        loop {
            let batch: Vec<Event> = self.shared.borrow_mut().events.drain(..).collect();
            if batch.is_empty() {
                break;
            }
            for event in batch {
                if let Event::Closed { token, .. } = &event {
                    if *token != 0 {
                        // the connection is over: free it (a closed one has nothing more to say)
                        if !self.shared.borrow().conns.contains_key(token) {
                            continue;
                        }
                        self.close_now(*token);
                    }
                }
                handler.handle(self, event);
            }
        }
    }

    /// Runs the reactor for about `budget_ms`: starts the tasks that serve the sockets, hands the
    /// handler their events as they come, then stops the tasks and takes back the streams.
    pub async fn run_slice(&mut self, handler: &mut dyn Handler, budget_ms: u64) {
        if self.stopped() {
            return;
        }
        let stop = Rc::new(RefCell::new(StopFlag::default()));
        {
            let mut s = self.shared.borrow_mut();
            s.slice = Some(stop.clone());
        }
        let tokens: Vec<Token> = self.shared.borrow().conns.keys().copied().collect();
        for token in tokens {
            start_io(&self.shared, token);
        }
        let accepter = wit_bindgen::spawn_local(accept_task(self.shared.clone(), stop.clone()));
        self.shared.borrow_mut().tasks.push(accepter);

        let started = crate::platform::now_millis();
        loop {
            self.dispatch(handler);
            let now = crate::platform::now_millis();
            if now.saturating_sub(self.last_tick) >= self.tick_ms {
                self.last_tick = now;
                handler.handle(self, Event::Tick);
                self.sweep();
            }
            if self.stopped() {
                break;
            }
            let spent = now.saturating_sub(started);
            if spent >= budget_ms {
                break;
            }
            // wait for something to happen, or for the end of the slice
            let wake = self.shared.borrow().wake.clone();
            let mut timer = pin!(wasip3::clocks::monotonic_clock::wait_for((budget_ms - spent) * 1_000_000));
            let shared = self.shared.clone();
            poll_fn(|cx| {
                if !shared.borrow().events.is_empty() || wake.borrow_mut().poll_set(cx) {
                    return Poll::Ready(());
                }
                if timer.as_mut().poll(cx).is_ready() {
                    return Poll::Ready(());
                }
                Poll::Pending
            })
            .await;
        }

        // The slice is over: stop the tasks, let each hand its stream back, and report what they
        // found on the way.
        stop.borrow_mut().trigger();
        loop {
            let handle = self.shared.borrow_mut().tasks.pop();
            match handle {
                Some(handle) => {
                    handle.await;
                }
                None => break,
            }
        }
        {
            let mut s = self.shared.borrow_mut();
            s.slice = None;
            let dead: Vec<Conn> = s.graveyard.drain(..).collect();
            drop(s);
            for c in dead {
                teardown(c);
            }
        }
        self.dispatch(handler);
        self.sweep();
        if self.stopped() {
            let tokens: Vec<Token> = self.shared.borrow().conns.keys().copied().collect();
            for token in tokens {
                self.close_now(token);
            }
        }
    }
}
